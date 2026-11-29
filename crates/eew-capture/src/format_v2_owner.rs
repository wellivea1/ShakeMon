//! Durable incremental ownership for bounded format-2 capture chunks.
//!
//! The owner persists exact uncompressed format-2 record frames in one
//! append-only provisional object. A record receives a provisional receipt only
//! after file synchronization and exact range read-back. Acquisition commits are
//! released only after the corresponding compressed chunk and manifest, exact
//! staging removal, and a chained ownership-ledger commit all verify.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use eew_domain::{ContentHash, EvidenceClass};
use same_file::Handle;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::Builder;
use thiserror::Error;

use crate::{
    CaptureError, CaptureErrorCategory, CaptureFormatV2ChunkReceipt, CaptureFormatV2Record,
    CaptureFormatV2RecordReceipt, CaptureFormatV2Registration, CaptureFormatV2Writer,
    CaptureRunExecutionContext, CaptureRunExecutionMode, CaptureStorage, CaptureStorageIdentity,
    CaptureStorageInventoryMonitor, CaptureStorageInventoryObjectKind, CaptureStorageSnapshot,
    FilesystemCaptureStorage, MAX_CAPTURE_FORMAT_V2_CHUNK_BYTES,
    MAX_CAPTURE_FORMAT_V2_CHUNK_HEADER_BYTES, MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES,
    MAX_CAPTURE_FORMAT_V2_PAYLOAD_BYTES, MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES,
    MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK, MAX_CAPTURE_FORMAT_V2_RUN_ORIGINAL_BYTES,
    MAX_CAPTURE_FORMAT_V2_RUN_RECORDS, capture_temporary_file_belongs_to,
    capture_temporary_file_prefix, decode_capture_format_v2_record_frame,
    encode_capture_format_v2_record_frame, verify_capture_manifest_v2_file,
};

const PROVISIONAL_MAGIC: [u8; 8] = *b"EEWOPN01";
const PROVISIONAL_VERSION: u16 = 1;
const PROVISIONAL_PREFIX_BYTES: usize = 8 + 2 + 4;
const PROVISIONAL_CHAIN_BYTES: usize = 32;
const RECORD_FRAME_PREFIX_BYTES: u64 = 4 + 8;
const COMPRESSION_EXPANSION_DIVISOR: u64 = 8;
const COMPRESSION_FIXED_RESERVE_BYTES: u64 = 64 * 1024;
const MAX_PROVISIONAL_HEADER_BYTES: usize = 16 * 1024;
const MAX_OWNER_OBJECT_BYTES: usize = 256 * 1024;
const MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK: u64 = 8 * 1024 * 1024;
const MAX_OWNER_FINALIZED_BYTES: u64 = 96 * 1024 * 1024;
const MAX_OWNER_TEMPORARY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_OWNER_FILE_COUNT: u64 = 64;
const MAX_OWNER_STOP_FREE_BYTES: u64 = 96 * 1024 * 1024;
const MAX_OWNER_OPERATOR_RESERVE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_OWNER_FLUSH_INTERVAL_MILLIS: u64 = 1_000;
const MAX_OWNER_CHUNKS: u64 = 24;
const OWNER_CHUNK_COMMIT_SUFFIX: &str = ".capture-v2-owner-chunk.json";
const OWNER_START_SUFFIX: &str = ".capture-v2-owner-start.json";
const OWNER_FINAL_SUFFIX: &str = ".capture-v2-owner-final.json";
const QUALIFICATION: &str = "bounded format-2 incremental ownership component; not provider, latency, scientific, warning, recovery, or operational qualification";

/// Immutable ownership-ledger start schema.
pub const CAPTURE_FORMAT_V2_OWNER_START_SCHEMA: &str = "eew.capture-format2-owner.start/1";
/// Immutable ownership-ledger chunk-commit schema.
pub const CAPTURE_FORMAT_V2_OWNER_CHUNK_COMMIT_SCHEMA: &str =
    "eew.capture-format2-owner.chunk-commit/1";
/// Immutable ownership-ledger final schema.
pub const CAPTURE_FORMAT_V2_OWNER_FINAL_SCHEMA: &str = "eew.capture-format2-owner.final/1";
/// Append-only provisional-object schema.
pub const CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA: &str = "eew.capture-format2-provisional/1";
/// Read-only owner/recovery inspection schema.
pub const CAPTURE_FORMAT_V2_OWNER_INSPECTION_SCHEMA: &str =
    "eew.capture-format2-owner.inspection/1";

/// Owner construction, capacity, mutation, or recovery-inspection failure.
#[derive(Debug, Error)]
pub enum CaptureFormatV2OwnerError {
    #[error("invalid incremental format-2 owner field `{field}`: {reason}")]
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    #[error("incremental format-2 owner is already finalized")]
    AlreadyFinalized,
    #[error("incremental format-2 owner stopped after an earlier failure")]
    Poisoned,
    #[error("monotonic owner time regressed")]
    MonotonicRegression,
    #[error("capture capacity check refused `{reason}`")]
    Capacity { reason: &'static str },
    #[error("capture storage identity mismatch at `{field}`")]
    StorageIdentity { field: &'static str },
    #[error("capture storage operation `{operation}` failed with category `{category:?}`")]
    Capture {
        operation: &'static str,
        category: CaptureErrorCategory,
        #[source]
        source: CaptureError,
    },
    #[error("owner JSON encoding failed for {kind}: {source}")]
    JsonEncode {
        kind: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("owner JSON parsing failed for {kind}: {source}")]
    JsonParse {
        kind: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("noncanonical owner JSON for {kind}")]
    NonCanonical { kind: &'static str },
    #[error("provisional object is truncated after {complete_records} complete records")]
    PartialProvisionalTail { complete_records: u64 },
    #[error("owner recovery inspection found unaccounted raw state")]
    RecoveryRequired,
}

impl CaptureFormatV2OwnerError {
    fn capture(operation: &'static str, source: CaptureError) -> Self {
        Self::Capture {
            operation,
            category: source.category(),
            source,
        }
    }
}

/// Conservative finite bounds selected for one incremental format-2 run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureFormatV2OwnerLimits {
    maximum_records: u64,
    maximum_original_payload_bytes: u64,
    maximum_payload_bytes: u64,
    maximum_finalized_bytes: u64,
    maximum_temporary_bytes: u64,
    maximum_file_count: u64,
    maximum_staging_bytes: u64,
    stop_free_bytes: u64,
    reserved_operator_bytes: u64,
    flush_interval_millis: u64,
    maximum_chunks: u64,
    worst_case_finalized_bytes: u64,
    worst_case_concurrent_temporary_bytes: u64,
}

impl CaptureFormatV2OwnerLimits {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        maximum_records: u64,
        maximum_original_payload_bytes: u64,
        maximum_payload_bytes: u64,
        maximum_finalized_bytes: u64,
        maximum_temporary_bytes: u64,
        maximum_file_count: u64,
        maximum_staging_bytes: u64,
        stop_free_bytes: u64,
        reserved_operator_bytes: u64,
        flush_interval_millis: u64,
    ) -> Result<Self, CaptureFormatV2OwnerError> {
        if maximum_records == 0 || maximum_records > MAX_CAPTURE_FORMAT_V2_RUN_RECORDS {
            return invalid("limits.maximum_records", "must be within 1..=4096");
        }
        if maximum_original_payload_bytes == 0
            || maximum_original_payload_bytes > MAX_CAPTURE_FORMAT_V2_RUN_ORIGINAL_BYTES
        {
            return invalid(
                "limits.maximum_original_payload_bytes",
                "must be within 1 byte..=64 MiB",
            );
        }
        if maximum_payload_bytes == 0
            || maximum_payload_bytes > MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK
            || maximum_payload_bytes
                > u64::try_from(MAX_CAPTURE_FORMAT_V2_PAYLOAD_BYTES).unwrap_or(u64::MAX)
        {
            return invalid(
                "limits.maximum_payload_bytes",
                "must be within 1 byte..=8 MiB for bounded concurrent staging",
            );
        }
        for (field, value) in [
            ("limits.maximum_finalized_bytes", maximum_finalized_bytes),
            ("limits.maximum_temporary_bytes", maximum_temporary_bytes),
            ("limits.maximum_file_count", maximum_file_count),
            ("limits.maximum_staging_bytes", maximum_staging_bytes),
            ("limits.stop_free_bytes", stop_free_bytes),
            ("limits.reserved_operator_bytes", reserved_operator_bytes),
            ("limits.flush_interval_millis", flush_interval_millis),
        ] {
            if value == 0 {
                return invalid(field, "must be nonzero");
            }
        }
        if maximum_finalized_bytes > MAX_OWNER_FINALIZED_BYTES
            || maximum_temporary_bytes > MAX_OWNER_TEMPORARY_BYTES
            || maximum_staging_bytes > MAX_OWNER_TEMPORARY_BYTES
            || maximum_staging_bytes > maximum_temporary_bytes
            || maximum_file_count > MAX_OWNER_FILE_COUNT
            || stop_free_bytes > MAX_OWNER_STOP_FREE_BYTES
            || reserved_operator_bytes > MAX_OWNER_OPERATOR_RESERVE_BYTES
            || flush_interval_millis > MAX_OWNER_FLUSH_INTERVAL_MILLIS
        {
            return invalid(
                "limits.policy_ceiling",
                "owner limit exceeds the conservative RT0 policy ceiling",
            );
        }
        let budget = owner_budget(maximum_records, maximum_original_payload_bytes)?;
        if maximum_finalized_bytes < budget.worst_case_finalized_bytes {
            return invalid(
                "limits.maximum_finalized_bytes",
                "does not cover conservative owner output",
            );
        }
        if maximum_staging_bytes < budget.maximum_staging_bytes {
            return invalid(
                "limits.maximum_staging_bytes",
                "does not cover one maximum provisional chunk",
            );
        }
        if maximum_temporary_bytes < budget.worst_case_concurrent_temporary_bytes {
            return invalid(
                "limits.maximum_temporary_bytes",
                "does not cover provisional plus closed-chunk temporary bytes",
            );
        }
        if maximum_file_count < budget.finalized_file_count.saturating_add(1) {
            return invalid(
                "limits.maximum_file_count",
                "does not cover all final objects plus one provisional object",
            );
        }
        Ok(Self {
            maximum_records,
            maximum_original_payload_bytes,
            maximum_payload_bytes,
            maximum_finalized_bytes,
            maximum_temporary_bytes,
            maximum_file_count,
            maximum_staging_bytes,
            stop_free_bytes,
            reserved_operator_bytes,
            flush_interval_millis,
            maximum_chunks: budget.maximum_chunks,
            worst_case_finalized_bytes: budget.worst_case_finalized_bytes,
            worst_case_concurrent_temporary_bytes: budget.worst_case_concurrent_temporary_bytes,
        })
    }

    #[must_use]
    pub const fn maximum_records(self) -> u64 {
        self.maximum_records
    }

    #[must_use]
    pub const fn maximum_original_payload_bytes(self) -> u64 {
        self.maximum_original_payload_bytes
    }

    #[must_use]
    pub const fn maximum_payload_bytes(self) -> u64 {
        self.maximum_payload_bytes
    }

    #[must_use]
    pub const fn maximum_finalized_bytes(self) -> u64 {
        self.maximum_finalized_bytes
    }

    #[must_use]
    pub const fn maximum_temporary_bytes(self) -> u64 {
        self.maximum_temporary_bytes
    }

    #[must_use]
    pub const fn maximum_file_count(self) -> u64 {
        self.maximum_file_count
    }

    #[must_use]
    pub const fn maximum_staging_bytes(self) -> u64 {
        self.maximum_staging_bytes
    }

    #[must_use]
    pub const fn stop_free_bytes(self) -> u64 {
        self.stop_free_bytes
    }

    #[must_use]
    pub const fn reserved_operator_bytes(self) -> u64 {
        self.reserved_operator_bytes
    }

    #[must_use]
    pub const fn flush_interval_millis(self) -> u64 {
        self.flush_interval_millis
    }

    #[must_use]
    pub const fn maximum_chunks(self) -> u64 {
        self.maximum_chunks
    }

    #[must_use]
    pub const fn worst_case_finalized_bytes(self) -> u64 {
        self.worst_case_finalized_bytes
    }

    #[must_use]
    pub const fn worst_case_concurrent_temporary_bytes(self) -> u64 {
        self.worst_case_concurrent_temporary_bytes
    }
}

#[derive(Clone, Copy, Debug)]
struct OwnerBudget {
    maximum_chunks: u64,
    worst_case_finalized_bytes: u64,
    maximum_staging_bytes: u64,
    worst_case_concurrent_temporary_bytes: u64,
    finalized_file_count: u64,
}

fn owner_budget(
    maximum_records: u64,
    maximum_original_payload_bytes: u64,
) -> Result<OwnerBudget, CaptureFormatV2OwnerError> {
    let record_chunks = ceil_div(
        maximum_records,
        u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK).unwrap_or(u64::MAX),
    );
    let byte_chunks = ceil_div(
        maximum_original_payload_bytes,
        MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK,
    );
    let maximum_chunks = checked_add(record_chunks, byte_chunks, "owner maximum chunks")?;
    let record_overhead = checked_mul(
        maximum_records,
        RECORD_FRAME_PREFIX_BYTES
            .checked_add(
                u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES).unwrap_or(u64::MAX),
            )
            .ok_or_else(|| overflow("owner record overhead"))?,
        "owner record overhead",
    )?;
    let uncompressed = checked_add(
        maximum_original_payload_bytes,
        record_overhead,
        "owner uncompressed bytes",
    )?;
    let compressed = checked_add(
        checked_add(
            uncompressed,
            ceil_div(uncompressed, COMPRESSION_EXPANSION_DIVISOR),
            "owner compression expansion",
        )?,
        checked_mul(
            maximum_chunks,
            COMPRESSION_FIXED_RESERVE_BYTES,
            "owner compression reserve",
        )?,
        "owner compressed bytes",
    )?;
    let chunk_headers = checked_mul(
        maximum_chunks,
        u64::try_from(MAX_CAPTURE_FORMAT_V2_CHUNK_HEADER_BYTES + 30).unwrap_or(u64::MAX),
        "owner chunk headers",
    )?;
    let manifests = checked_mul(
        maximum_chunks,
        u64::try_from(MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES).unwrap_or(u64::MAX),
        "owner manifests",
    )?;
    let worst_case_finalized_bytes = checked_add(
        checked_add(compressed, chunk_headers, "owner chunk objects")?,
        manifests,
        "owner finalized bytes",
    )?;
    let maximum_chunk_uncompressed = checked_add(
        MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK,
        checked_mul(
            u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK).unwrap_or(u64::MAX),
            RECORD_FRAME_PREFIX_BYTES
                .checked_add(
                    u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES).unwrap_or(u64::MAX),
                )
                .ok_or_else(|| overflow("owner chunk record overhead"))?,
            "owner chunk record overhead",
        )?,
        "owner maximum chunk body",
    )?;
    let maximum_staging_bytes = checked_add(
        checked_add(
            u64::try_from(PROVISIONAL_PREFIX_BYTES + MAX_PROVISIONAL_HEADER_BYTES)
                .unwrap_or(u64::MAX),
            maximum_chunk_uncompressed,
            "owner staging body",
        )?,
        checked_mul(
            u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK).unwrap_or(u64::MAX),
            u64::try_from(PROVISIONAL_CHAIN_BYTES).unwrap_or(u64::MAX),
            "owner staging chain",
        )?,
        "owner staging bytes",
    )?;
    let maximum_closed_chunk_temporary = checked_add(
        checked_add(
            maximum_chunk_uncompressed,
            ceil_div(maximum_chunk_uncompressed, COMPRESSION_EXPANSION_DIVISOR),
            "owner maximum closed compression expansion",
        )?,
        COMPRESSION_FIXED_RESERVE_BYTES
            .checked_add(
                u64::try_from(MAX_CAPTURE_FORMAT_V2_CHUNK_HEADER_BYTES + 30).unwrap_or(u64::MAX),
            )
            .ok_or_else(|| overflow("owner maximum closed chunk"))?,
        "owner maximum closed chunk",
    )?;
    Ok(OwnerBudget {
        maximum_chunks,
        worst_case_finalized_bytes,
        maximum_staging_bytes,
        worst_case_concurrent_temporary_bytes: checked_add(
            maximum_staging_bytes,
            maximum_closed_chunk_temporary,
            "owner concurrent temporary bytes",
        )?,
        finalized_file_count: checked_mul(maximum_chunks, 2, "owner finalized files")?,
    })
}

/// Exact activation/control and storage binding for one owner ledger.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureFormatV2OwnerRegistration {
    capture: CaptureFormatV2Registration,
    control_registration_id: Option<String>,
    control_registration_sha256: Option<String>,
    raw_storage_identity: CaptureStorageIdentity,
    ledger_storage_identity: CaptureStorageIdentity,
    limits: CaptureFormatV2OwnerLimits,
}

impl CaptureFormatV2OwnerRegistration {
    pub fn new(
        capture: CaptureFormatV2Registration,
        control_registration: Option<(String, String)>,
        raw_storage_identity: CaptureStorageIdentity,
        ledger_storage_identity: CaptureStorageIdentity,
        limits: CaptureFormatV2OwnerLimits,
    ) -> Result<Self, CaptureFormatV2OwnerError> {
        if raw_storage_identity == ledger_storage_identity {
            return invalid(
                "registration.storage_identities",
                "raw and ledger storage must differ",
            );
        }
        let (control_registration_id, control_registration_sha256) =
            match (capture.execution_context().mode(), control_registration) {
                (CaptureRunExecutionMode::InjectedLocalFixture, None) => (None, None),
                (CaptureRunExecutionMode::RegisteredLive, Some((id, hash))) => {
                    validate_identifier("registration.control_registration_id", &id)?;
                    let hash = canonical_hash("registration.control_registration_sha256", &hash)?;
                    (Some(id), Some(hash))
                }
                (CaptureRunExecutionMode::InjectedLocalFixture, Some(_)) => {
                    return invalid(
                        "registration.control_registration",
                        "injected ownership cannot carry live control authority",
                    );
                }
                (CaptureRunExecutionMode::RegisteredLive, None) => {
                    return invalid(
                        "registration.control_registration",
                        "registered-live ownership requires exact control authority",
                    );
                }
            };
        Ok(Self {
            capture,
            control_registration_id,
            control_registration_sha256,
            raw_storage_identity,
            ledger_storage_identity,
            limits,
        })
    }

    #[must_use]
    pub const fn capture(&self) -> &CaptureFormatV2Registration {
        &self.capture
    }

    #[must_use]
    pub fn control_registration_id(&self) -> Option<&str> {
        self.control_registration_id.as_deref()
    }

    #[must_use]
    pub fn control_registration_sha256(&self) -> Option<&str> {
        self.control_registration_sha256.as_deref()
    }

    #[must_use]
    pub const fn raw_storage_identity(&self) -> CaptureStorageIdentity {
        self.raw_storage_identity
    }

    #[must_use]
    pub const fn ledger_storage_identity(&self) -> CaptureStorageIdentity {
        self.ledger_storage_identity
    }

    #[must_use]
    pub const fn limits(&self) -> CaptureFormatV2OwnerLimits {
        self.limits
    }
}

/// One durable append to a provisional storage object.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureFormatV2StagingAppend {
    pub offset_bytes: u64,
    pub appended_bytes: u64,
    pub resulting_bytes: u64,
}

/// Opaque active provisional object. It permits only append/read/remove of the
/// exact object created by its storage owner.
pub trait CaptureFormatV2StagingObject: Send {
    fn file_name(&self) -> &str;
    fn append_synced_verified(
        &mut self,
        bytes: &[u8],
        maximum_resulting_bytes: u64,
    ) -> Result<CaptureFormatV2StagingAppend, CaptureError>;
    fn read_all_bounded(&self, maximum_bytes: u64) -> Result<Vec<u8>, CaptureError>;
    fn remove_exact(
        self: Box<Self>,
        expected_bytes: u64,
        expected_sha256: ContentHash,
    ) -> Result<(), CaptureError>;
}

/// Narrow staging constructor kept separate from immutable raw-object writes.
pub trait CaptureFormatV2StagingStorage: Send + Sync {
    fn staging_storage_identity(&self) -> Option<CaptureStorageIdentity>;
    fn create_staging(
        &self,
        target_name: &str,
    ) -> Result<Box<dyn CaptureFormatV2StagingObject>, CaptureError>;
}

struct FilesystemFormatV2StagingObject {
    file: File,
    path: PathBuf,
    root: PathBuf,
    file_name: String,
}

impl CaptureFormatV2StagingStorage for FilesystemCaptureStorage {
    fn staging_storage_identity(&self) -> Option<CaptureStorageIdentity> {
        self.storage_identity()
    }

    fn create_staging(
        &self,
        target_name: &str,
    ) -> Result<Box<dyn CaptureFormatV2StagingObject>, CaptureError> {
        let root = self.operation_root();
        let prefix = capture_temporary_file_prefix(target_name)?;
        let temporary = Builder::new()
            .prefix(&prefix)
            .suffix(".tmp")
            .tempfile_in(root)
            .map_err(|source| CaptureError::io("create_format2_staging", root, source))?;
        let (file, path) = temporary.keep().map_err(|error| {
            CaptureError::io("retain_format2_staging", error.file.path(), error.error)
        })?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| CaptureError::UnexpectedStorageEntry {
                file_name: "<non-utf8-format2-staging>".to_owned(),
            })?
            .to_owned();
        if !capture_temporary_file_belongs_to(&file_name, target_name)? {
            return Err(CaptureError::UnexpectedStorageEntry { file_name });
        }
        crate::storage::sync_directory(root)?;
        Ok(Box::new(FilesystemFormatV2StagingObject {
            file,
            path,
            root: root.to_path_buf(),
            file_name,
        }))
    }
}

impl CaptureFormatV2StagingObject for FilesystemFormatV2StagingObject {
    fn file_name(&self) -> &str {
        &self.file_name
    }

    fn append_synced_verified(
        &mut self,
        bytes: &[u8],
        maximum_resulting_bytes: u64,
    ) -> Result<CaptureFormatV2StagingAppend, CaptureError> {
        verify_open_file_identity(&self.file, &self.path)?;
        let offset = self
            .file
            .seek(SeekFrom::End(0))
            .map_err(|source| CaptureError::io("seek_format2_staging", &self.path, source))?;
        let appended = u64::try_from(bytes.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 staging append length does not fit u64",
        })?;
        let resulting = offset
            .checked_add(appended)
            .ok_or(CaptureError::MalformedLength {
                reason: "format-2 staging length overflowed",
            })?;
        if resulting > maximum_resulting_bytes {
            return Err(CaptureError::MalformedLength {
                reason: "format-2 staging object exceeds its registered bound",
            });
        }
        self.file
            .write_all(bytes)
            .map_err(|source| CaptureError::io("append_format2_staging", &self.path, source))?;
        self.file
            .flush()
            .map_err(|source| CaptureError::io("flush_format2_staging", &self.path, source))?;
        self.file
            .sync_all()
            .map_err(|source| CaptureError::io("sync_format2_staging", &self.path, source))?;
        verify_open_file_identity(&self.file, &self.path)?;
        let mut verifier = self
            .file
            .try_clone()
            .map_err(|source| CaptureError::io("clone_format2_staging", &self.path, source))?;
        verifier.seek(SeekFrom::Start(offset)).map_err(|source| {
            CaptureError::io("seek_format2_staging_readback", &self.path, source)
        })?;
        let mut observed = vec![0_u8; bytes.len()];
        verifier.read_exact(&mut observed).map_err(|source| {
            CaptureError::io("read_format2_staging_append", &self.path, source)
        })?;
        if observed != bytes {
            return Err(CaptureError::HashMismatch {
                object: "format-2 staging append",
                expected: hash(bytes).to_hex(),
                observed: hash(&observed).to_hex(),
            });
        }
        Ok(CaptureFormatV2StagingAppend {
            offset_bytes: offset,
            appended_bytes: appended,
            resulting_bytes: resulting,
        })
    }

    fn read_all_bounded(&self, maximum_bytes: u64) -> Result<Vec<u8>, CaptureError> {
        verify_open_file_identity(&self.file, &self.path)?;
        read_file_bounded(&self.file, &self.path, maximum_bytes)
    }

    fn remove_exact(
        self: Box<Self>,
        expected_bytes: u64,
        expected_sha256: ContentHash,
    ) -> Result<(), CaptureError> {
        verify_open_file_identity(&self.file, &self.path)?;
        let observed = read_file_bounded(&self.file, &self.path, expected_bytes)?;
        let observed_bytes = u64::try_from(observed.len()).unwrap_or(u64::MAX);
        if observed_bytes != expected_bytes || hash(&observed) != expected_sha256 {
            return Err(CaptureError::FieldMismatch {
                field: "format2_staging_exact_identity",
                expected: format!("{}:{}", expected_bytes, expected_sha256),
                observed: format!("{}:{}", observed_bytes, hash(&observed)),
            });
        }
        verify_open_file_identity(&self.file, &self.path)?;
        fs::remove_file(&self.path).map_err(|source| {
            CaptureError::io("remove_exact_format2_staging", &self.path, source)
        })?;
        crate::storage::sync_directory(&self.root)?;
        if self.path.exists() {
            return Err(CaptureError::DeletionObjectStillPresent);
        }
        Ok(())
    }
}

fn verify_open_file_identity(file: &File, path: &Path) -> Result<(), CaptureError> {
    let path_metadata = fs::symlink_metadata(path)
        .map_err(|source| CaptureError::io("inspect_format2_staging", path, source))?;
    crate::storage::validate_exact_deletion_metadata(&path_metadata)?;
    let file_metadata = file
        .metadata()
        .map_err(|source| CaptureError::io("measure_format2_staging", path, source))?;
    crate::storage::validate_exact_deletion_metadata(&file_metadata)?;
    let file_handle = Handle::from_file(
        file.try_clone()
            .map_err(|source| CaptureError::io("clone_format2_staging", path, source))?,
    )
    .map_err(|source| CaptureError::io("identify_format2_staging", path, source))?;
    let path_handle = Handle::from_path(path)
        .map_err(|source| CaptureError::io("reidentify_format2_staging", path, source))?;
    if file_handle != path_handle {
        return Err(CaptureError::UnsafeDeletionObject {
            reason: "format-2 staging name changed identity",
        });
    }
    Ok(())
}

fn read_file_bounded(
    file: &File,
    path: &Path,
    maximum_bytes: u64,
) -> Result<Vec<u8>, CaptureError> {
    let maximum = usize::try_from(maximum_bytes).map_err(|_| CaptureError::MalformedLength {
        reason: "format-2 staging bound does not fit usize",
    })?;
    let capacity = maximum
        .checked_add(1)
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 staging read bound overflowed",
        })?;
    let mut reader = file
        .try_clone()
        .map_err(|source| CaptureError::io("clone_format2_staging_reader", path, source))?;
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|source| CaptureError::io("seek_format2_staging_reader", path, source))?;
    let mut bytes = Vec::with_capacity(capacity.min(64 * 1024));
    reader
        .take(u64::try_from(capacity).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)
        .map_err(|source| CaptureError::io("read_format2_staging", path, source))?;
    if bytes.len() > maximum {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 staging object exceeds its registered bound",
        });
    }
    Ok(bytes)
}

fn invalid<T>(field: &'static str, reason: &'static str) -> Result<T, CaptureFormatV2OwnerError> {
    Err(CaptureFormatV2OwnerError::InvalidField { field, reason })
}

fn overflow(reason: &'static str) -> CaptureFormatV2OwnerError {
    CaptureFormatV2OwnerError::InvalidField {
        field: "limits",
        reason,
    }
}

fn checked_add(
    left: u64,
    right: u64,
    reason: &'static str,
) -> Result<u64, CaptureFormatV2OwnerError> {
    left.checked_add(right).ok_or_else(|| overflow(reason))
}

fn checked_mul(
    left: u64,
    right: u64,
    reason: &'static str,
) -> Result<u64, CaptureFormatV2OwnerError> {
    left.checked_mul(right).ok_or_else(|| overflow(reason))
}

fn ceil_div(value: u64, divisor: u64) -> u64 {
    value / divisor + if value.is_multiple_of(divisor) { 0 } else { 1 }
}

fn hash(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

fn canonical_hash(field: &'static str, value: &str) -> Result<String, CaptureFormatV2OwnerError> {
    let parsed =
        ContentHash::from_hex(value).map_err(|_| CaptureFormatV2OwnerError::InvalidField {
            field,
            reason: "must be canonical lowercase SHA-256",
        })?;
    if parsed.to_hex() != value {
        return invalid(field, "must be canonical lowercase SHA-256");
    }
    Ok(value.to_owned())
}

fn validate_identifier(field: &'static str, value: &str) -> Result<(), CaptureFormatV2OwnerError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return invalid(field, "must be a bounded portable identifier");
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredExecutionContext {
    mode: CaptureRunExecutionMode,
    evidence_class: EvidenceClass,
    activation_registration_id: Option<String>,
    activation_registration_sha256: Option<String>,
    provider_contacted: bool,
}

impl StoredExecutionContext {
    fn from_context(context: &CaptureRunExecutionContext) -> Self {
        Self {
            mode: context.mode(),
            evidence_class: context.evidence_class(),
            activation_registration_id: context.activation_registration_id().map(str::to_owned),
            activation_registration_sha256: context
                .activation_registration_sha256()
                .map(str::to_owned),
            provider_contacted: context.provider_contacted(),
        }
    }

    fn into_context(self) -> Result<CaptureRunExecutionContext, CaptureFormatV2OwnerError> {
        CaptureRunExecutionContext::from_stored(
            self.mode,
            self.evidence_class,
            self.activation_registration_id,
            self.activation_registration_sha256,
            self.provider_contacted,
        )
        .map_err(|_| CaptureFormatV2OwnerError::InvalidField {
            field: "execution_context",
            reason: "stored execution context is inconsistent",
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredCaptureRegistration {
    run_id: String,
    run_id_sha256: String,
    execution_context: StoredExecutionContext,
    provider: String,
    endpoint: String,
    clock_profile_sha256: String,
    parser_profile_sha256: String,
}

impl StoredCaptureRegistration {
    fn from_registration(value: &CaptureFormatV2Registration) -> Self {
        Self {
            run_id: value.run_id().to_owned(),
            run_id_sha256: value.run_id_sha256().to_owned(),
            execution_context: StoredExecutionContext::from_context(value.execution_context()),
            provider: value.provider().as_str().to_owned(),
            endpoint: value.endpoint().as_str().to_owned(),
            clock_profile_sha256: value.clock_profile_sha256().to_owned(),
            parser_profile_sha256: value.parser_profile_sha256().to_owned(),
        }
    }

    fn into_registration(self) -> Result<CaptureFormatV2Registration, CaptureFormatV2OwnerError> {
        let context = self.execution_context.into_context()?;
        let registration = CaptureFormatV2Registration::new(
            self.run_id,
            context,
            eew_domain::ProviderId::new(self.provider).map_err(|_| {
                CaptureFormatV2OwnerError::InvalidField {
                    field: "registration.provider",
                    reason: "stored provider identity is invalid",
                }
            })?,
            eew_domain::EndpointId::new(self.endpoint).map_err(|_| {
                CaptureFormatV2OwnerError::InvalidField {
                    field: "registration.endpoint",
                    reason: "stored endpoint identity is invalid",
                }
            })?,
            self.clock_profile_sha256,
            self.parser_profile_sha256,
        )
        .map_err(|source| CaptureFormatV2OwnerError::capture("rebuild_registration", source))?;
        if registration.run_id_sha256() != self.run_id_sha256 {
            return invalid(
                "registration.run_id_sha256",
                "stored run ID hash does not match the run ID",
            );
        }
        Ok(registration)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredOwnerLimits {
    maximum_records: u64,
    maximum_original_payload_bytes: u64,
    maximum_payload_bytes: u64,
    maximum_finalized_bytes: u64,
    maximum_temporary_bytes: u64,
    maximum_file_count: u64,
    maximum_staging_bytes: u64,
    stop_free_bytes: u64,
    reserved_operator_bytes: u64,
    flush_interval_millis: u64,
    maximum_chunks: u64,
    worst_case_finalized_bytes: u64,
    worst_case_concurrent_temporary_bytes: u64,
}

impl StoredOwnerLimits {
    fn from_limits(value: CaptureFormatV2OwnerLimits) -> Self {
        Self {
            maximum_records: value.maximum_records,
            maximum_original_payload_bytes: value.maximum_original_payload_bytes,
            maximum_payload_bytes: value.maximum_payload_bytes,
            maximum_finalized_bytes: value.maximum_finalized_bytes,
            maximum_temporary_bytes: value.maximum_temporary_bytes,
            maximum_file_count: value.maximum_file_count,
            maximum_staging_bytes: value.maximum_staging_bytes,
            stop_free_bytes: value.stop_free_bytes,
            reserved_operator_bytes: value.reserved_operator_bytes,
            flush_interval_millis: value.flush_interval_millis,
            maximum_chunks: value.maximum_chunks,
            worst_case_finalized_bytes: value.worst_case_finalized_bytes,
            worst_case_concurrent_temporary_bytes: value.worst_case_concurrent_temporary_bytes,
        }
    }

    fn into_limits(self) -> Result<CaptureFormatV2OwnerLimits, CaptureFormatV2OwnerError> {
        let limits = CaptureFormatV2OwnerLimits::new(
            self.maximum_records,
            self.maximum_original_payload_bytes,
            self.maximum_payload_bytes,
            self.maximum_finalized_bytes,
            self.maximum_temporary_bytes,
            self.maximum_file_count,
            self.maximum_staging_bytes,
            self.stop_free_bytes,
            self.reserved_operator_bytes,
            self.flush_interval_millis,
        )?;
        if limits.maximum_chunks != self.maximum_chunks
            || limits.worst_case_finalized_bytes != self.worst_case_finalized_bytes
            || limits.worst_case_concurrent_temporary_bytes
                != self.worst_case_concurrent_temporary_bytes
        {
            return invalid(
                "limits.derived",
                "stored derived limits disagree with checked arithmetic",
            );
        }
        Ok(limits)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct OwnerClaimLimits {
    experimental: bool,
    complete_exposure: bool,
    scientific_processing: bool,
    warning_capability: bool,
    provider_qualified: bool,
    latency_or_throughput_claim: bool,
    availability_claim: bool,
    operationally_qualified: bool,
}

impl OwnerClaimLimits {
    const fn conservative() -> Self {
        Self {
            experimental: true,
            complete_exposure: false,
            scientific_processing: false,
            warning_capability: false,
            provider_qualified: false,
            latency_or_throughput_claim: false,
            availability_claim: false,
            operationally_qualified: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredOwnerStart {
    schema_version: String,
    registration: StoredCaptureRegistration,
    control_registration_id: Option<String>,
    control_registration_sha256: Option<String>,
    raw_storage_identity_sha256: String,
    ledger_storage_identity_sha256: String,
    limits: StoredOwnerLimits,
    provisional_schema: String,
    chunk_commit_schema: String,
    final_schema: String,
    max_original_bytes_per_chunk: u64,
    provider_contacted: bool,
    claims: OwnerClaimLimits,
    qualification: String,
}

impl StoredOwnerStart {
    fn from_registration(value: &CaptureFormatV2OwnerRegistration) -> Self {
        Self {
            schema_version: CAPTURE_FORMAT_V2_OWNER_START_SCHEMA.to_owned(),
            registration: StoredCaptureRegistration::from_registration(&value.capture),
            control_registration_id: value.control_registration_id.clone(),
            control_registration_sha256: value.control_registration_sha256.clone(),
            raw_storage_identity_sha256: value.raw_storage_identity.registration_sha256().to_hex(),
            ledger_storage_identity_sha256: value
                .ledger_storage_identity
                .registration_sha256()
                .to_hex(),
            limits: StoredOwnerLimits::from_limits(value.limits),
            provisional_schema: CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA.to_owned(),
            chunk_commit_schema: CAPTURE_FORMAT_V2_OWNER_CHUNK_COMMIT_SCHEMA.to_owned(),
            final_schema: CAPTURE_FORMAT_V2_OWNER_FINAL_SCHEMA.to_owned(),
            max_original_bytes_per_chunk: MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK,
            provider_contacted: value.capture.execution_context().provider_contacted(),
            claims: OwnerClaimLimits::conservative(),
            qualification: QUALIFICATION.to_owned(),
        }
    }

    fn validate(self) -> Result<VerifiedOwnerStartRegistration, CaptureFormatV2OwnerError> {
        require_exact(
            "start.schema_version",
            CAPTURE_FORMAT_V2_OWNER_START_SCHEMA,
            &self.schema_version,
        )?;
        require_exact(
            "start.provisional_schema",
            CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA,
            &self.provisional_schema,
        )?;
        require_exact(
            "start.chunk_commit_schema",
            CAPTURE_FORMAT_V2_OWNER_CHUNK_COMMIT_SCHEMA,
            &self.chunk_commit_schema,
        )?;
        require_exact(
            "start.final_schema",
            CAPTURE_FORMAT_V2_OWNER_FINAL_SCHEMA,
            &self.final_schema,
        )?;
        if self.max_original_bytes_per_chunk != MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK
            || self.claims != OwnerClaimLimits::conservative()
            || self.qualification != QUALIFICATION
        {
            return invalid("start.policy", "owner policy or claim limits changed");
        }
        let capture = self.registration.into_registration()?;
        if capture.execution_context().provider_contacted() != self.provider_contacted {
            return invalid(
                "start.provider_contacted",
                "contact fact disagrees with execution context",
            );
        }
        let control = match (
            capture.execution_context().mode(),
            self.control_registration_id,
            self.control_registration_sha256,
        ) {
            (CaptureRunExecutionMode::InjectedLocalFixture, None, None) => None,
            (CaptureRunExecutionMode::RegisteredLive, Some(id), Some(hash)) => {
                validate_identifier("start.control_registration_id", &id)?;
                Some((
                    id,
                    canonical_hash("start.control_registration_sha256", &hash)?,
                ))
            }
            _ => {
                return invalid(
                    "start.control_registration",
                    "control registration disagrees with execution mode",
                );
            }
        };
        let raw_hash = canonical_hash(
            "start.raw_storage_identity_sha256",
            &self.raw_storage_identity_sha256,
        )?;
        let ledger_hash = canonical_hash(
            "start.ledger_storage_identity_sha256",
            &self.ledger_storage_identity_sha256,
        )?;
        if raw_hash == ledger_hash {
            return invalid(
                "start.storage_identities",
                "raw and ledger storage identities must differ",
            );
        }
        Ok(VerifiedOwnerStartRegistration {
            capture,
            control_registration: control,
            raw_storage_identity_sha256: raw_hash,
            ledger_storage_identity_sha256: ledger_hash,
            limits: self.limits.into_limits()?,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct VerifiedOwnerStartRegistration {
    capture: CaptureFormatV2Registration,
    control_registration: Option<(String, String)>,
    raw_storage_identity_sha256: String,
    ledger_storage_identity_sha256: String,
    limits: CaptureFormatV2OwnerLimits,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredProvisionalHeader {
    schema_version: String,
    owner_start_sha256: String,
    registration: StoredCaptureRegistration,
    staging_file_name: String,
    target_name: String,
    chunk_ordinal: u64,
    first_ingress_ordinal: u64,
    opened_monotonic_nanos: u64,
    flush_interval_millis: u64,
    maximum_records: u64,
    maximum_original_payload_bytes: u64,
    claims: OwnerClaimLimits,
}

impl StoredProvisionalHeader {
    fn validate(
        &self,
        file_name: &str,
    ) -> Result<CaptureFormatV2Registration, CaptureFormatV2OwnerError> {
        require_exact(
            "provisional.schema_version",
            CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA,
            &self.schema_version,
        )?;
        canonical_hash("provisional.owner_start_sha256", &self.owner_start_sha256)?;
        require_exact(
            "provisional.staging_file_name",
            file_name,
            &self.staging_file_name,
        )?;
        if !capture_temporary_file_belongs_to(file_name, &self.target_name)
            .map_err(|source| CaptureFormatV2OwnerError::capture("validate_staging_name", source))?
        {
            return invalid(
                "provisional.target_name",
                "staging file is not bound to its registered target",
            );
        }
        if self.chunk_ordinal == 0
            || self.first_ingress_ordinal == 0
            || self.opened_monotonic_nanos == 0
            || self.flush_interval_millis == 0
            || self.maximum_records
                != u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK).unwrap_or(u64::MAX)
            || self.maximum_original_payload_bytes != MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK
            || self.claims != OwnerClaimLimits::conservative()
        {
            return invalid(
                "provisional.policy",
                "provisional chunk policy or claim limits changed",
            );
        }
        self.registration.clone().into_registration()
    }
}

/// Why a bounded open chunk was finalized.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFormatV2FlushReason {
    RecordLimit,
    OriginalByteLimit,
    MonotonicDeadline,
    Shutdown,
    Explicit,
}

/// Durable per-record identity while a format-2 chunk remains provisional.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureFormatV2ProvisionalReceipt {
    pub schema_version: &'static str,
    pub run_id_sha256: String,
    pub owner_start_sha256: String,
    pub chunk_ordinal: u64,
    pub ingress_ordinal: u64,
    pub provisional_file: String,
    pub frame_offset_bytes: u64,
    pub frame_size_bytes: u64,
    pub frame_sha256: String,
    pub provisional_head_sha256: String,
    pub record_id: String,
    pub payload_sha256: String,
    pub payload_size_bytes: u64,
    pub record_header_sha256: String,
}

/// Strict state of one standalone provisional object.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFormatV2ProvisionalStatus {
    CompletePrefix,
    PartialTail,
}

/// Bounded read-only inspection of one provisional object.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureFormatV2ProvisionalInspection {
    pub schema_version: &'static str,
    pub status: CaptureFormatV2ProvisionalStatus,
    pub run_id_sha256: String,
    pub owner_start_sha256: String,
    pub chunk_ordinal: u64,
    pub provisional_file: String,
    pub provisional_sha256: String,
    pub provisional_bytes: u64,
    pub complete_record_count: u64,
    pub complete_original_payload_bytes: u64,
    pub partial_tail_bytes: u64,
    pub receipts: Vec<CaptureFormatV2ProvisionalReceipt>,
    pub experimental: bool,
    pub complete_exposure: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
}

struct ParsedProvisional {
    inspection: CaptureFormatV2ProvisionalInspection,
    registration: CaptureFormatV2Registration,
    records: Vec<CaptureFormatV2Record>,
}

/// Strictly inspects an interrupted or active provisional object without
/// mutating, truncating, promoting, or deleting it.
pub fn inspect_capture_format_v2_provisional_bytes(
    file_name: &str,
    bytes: &[u8],
    maximum_bytes: u64,
) -> Result<CaptureFormatV2ProvisionalInspection, CaptureFormatV2OwnerError> {
    Ok(parse_provisional(file_name, bytes, maximum_bytes)?.inspection)
}

/// Standalone owner-ledger object kind. This classification verifies canonical
/// bytes and all context-free bounds, but not a chain or raw-object read-back.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFormatV2OwnerObjectKind {
    Start,
    ChunkCommit,
    Final,
}

/// Verifies one untrusted owner-ledger object without inferring chain or raw
/// storage success.
pub fn verify_capture_format_v2_owner_object_bytes(
    file_name: &str,
    bytes: &[u8],
) -> Result<CaptureFormatV2OwnerObjectKind, CaptureFormatV2OwnerError> {
    if bytes.is_empty() || bytes.len() > MAX_OWNER_OBJECT_BYTES {
        return invalid(
            "owner_object.bytes",
            "owner object is empty or exceeds 256 KiB",
        );
    }
    if file_name.ends_with(OWNER_START_SUFFIX) {
        let record: StoredOwnerStart = parse_canonical(bytes, "format-2 owner start")?;
        let start = record.validate()?;
        require_exact(
            "owner_object.file_name",
            &owner_start_file_name(start.capture.run_id_sha256()),
            file_name,
        )?;
        return Ok(CaptureFormatV2OwnerObjectKind::Start);
    }
    if file_name.ends_with(OWNER_CHUNK_COMMIT_SUFFIX) {
        let record: StoredOwnerChunkCommit = parse_canonical(bytes, "format-2 owner chunk commit")?;
        validate_standalone_chunk_commit(file_name, &record)?;
        return Ok(CaptureFormatV2OwnerObjectKind::ChunkCommit);
    }
    if file_name.ends_with(OWNER_FINAL_SUFFIX) {
        let record: StoredOwnerFinal = parse_canonical(bytes, "format-2 owner final")?;
        validate_standalone_owner_final(file_name, &record)?;
        return Ok(CaptureFormatV2OwnerObjectKind::Final);
    }
    invalid(
        "owner_object.file_name",
        "owner object has an unsupported suffix",
    )
}

fn validate_standalone_chunk_commit(
    file_name: &str,
    record: &StoredOwnerChunkCommit,
) -> Result<(), CaptureFormatV2OwnerError> {
    require_exact(
        "chunk_commit.schema_version",
        CAPTURE_FORMAT_V2_OWNER_CHUNK_COMMIT_SCHEMA,
        &record.schema_version,
    )?;
    let run_id_sha256 = canonical_hash("chunk_commit.run_id_sha256", &record.run_id_sha256)?;
    canonical_hash(
        "chunk_commit.owner_start_sha256",
        &record.owner_start_sha256,
    )?;
    if let Some(previous) = &record.previous_chunk_commit_sha256 {
        canonical_hash("chunk_commit.previous_chunk_commit_sha256", previous)?;
    }
    if record.chunk_ordinal == 0
        || !record.staging_removed_before_commit
        || record.claims != OwnerClaimLimits::conservative()
        || record.provisional_bytes == 0
        || record.provisional_bytes > MAX_OWNER_TEMPORARY_BYTES
        || record.mappings.is_empty()
        || record.mappings.len() > MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK
    {
        return invalid(
            "chunk_commit.policy",
            "chunk commit bounds, ordering, or claims changed",
        );
    }
    require_exact(
        "chunk_commit.file_name",
        &owner_chunk_commit_file_name(&run_id_sha256, record.chunk_ordinal),
        file_name,
    )?;
    canonical_hash(
        "chunk_commit.provisional_sha256",
        &record.provisional_sha256,
    )?;
    if !capture_temporary_file_belongs_to(
        &record.provisional_file,
        &provisional_target_name(&run_id_sha256, record.chunk_ordinal),
    )
    .map_err(|source| {
        CaptureFormatV2OwnerError::capture("validate_standalone_staging_name", source)
    })? {
        return invalid(
            "chunk_commit.provisional_file",
            "provisional file is not target-bound",
        );
    }
    let mapped_records = record
        .mappings
        .iter()
        .map(StoredRecordMapping::clone_into_record_receipt)
        .collect::<Vec<_>>();
    let chunk = record.final_chunk.clone().into_receipt(mapped_records);
    if hash(chunk.run_id.as_bytes()).to_hex() != run_id_sha256
        || chunk.chunk_ordinal != record.chunk_ordinal
        || chunk.record_count != u64::try_from(record.mappings.len()).unwrap_or(u64::MAX)
        || chunk.original_payload_bytes == 0
        || chunk.original_payload_bytes > MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK
        || chunk.chunk_size_bytes == 0
        || chunk.chunk_size_bytes
            > u64::try_from(MAX_CAPTURE_FORMAT_V2_CHUNK_BYTES).unwrap_or(u64::MAX)
        || chunk.manifest_size_bytes == 0
        || chunk.manifest_size_bytes
            > u64::try_from(MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES).unwrap_or(u64::MAX)
    {
        return invalid(
            "chunk_commit.final_chunk",
            "closed chunk identity or bounds are invalid",
        );
    }
    for (field, value) in [
        ("chunk_commit.chunk_id", &chunk.chunk_id),
        ("chunk_commit.manifest_sha256", &chunk.manifest_sha256),
    ] {
        canonical_hash(field, value)?;
    }
    require_exact(
        "chunk_commit.chunk_file",
        &format!("{}.eewc", chunk.chunk_id),
        &chunk.chunk_file,
    )?;
    require_exact(
        "chunk_commit.manifest_file",
        &format!("{}.manifest.json", chunk.manifest_sha256),
        &chunk.manifest_file,
    )?;
    let mut expected_ingress = record.mappings[0].ingress_ordinal;
    if expected_ingress == 0 {
        return invalid(
            "chunk_commit.mapping.ingress_ordinal",
            "first ingress ordinal must be nonzero",
        );
    }
    let mut payload_bytes = 0_u64;
    let mut previous_end = None;
    for mapping in &record.mappings {
        if mapping.ingress_ordinal != expected_ingress
            || mapping.frame_size_bytes == 0
            || (previous_end.is_none()
                && (mapping.frame_offset_bytes
                    < u64::try_from(PROVISIONAL_PREFIX_BYTES + 1).unwrap_or(u64::MAX)
                    || mapping.frame_offset_bytes
                        > u64::try_from(PROVISIONAL_PREFIX_BYTES + MAX_PROVISIONAL_HEADER_BYTES)
                            .unwrap_or(u64::MAX)))
            || mapping.payload_size_bytes == 0
            || mapping.payload_size_bytes > MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK
            || previous_end.is_some_and(|end| mapping.frame_offset_bytes != end)
        {
            return invalid(
                "chunk_commit.mapping",
                "mapping ordinals, offsets, or sizes are invalid",
            );
        }
        for (field, value) in [
            ("mapping.frame_sha256", &mapping.frame_sha256),
            (
                "mapping.provisional_head_sha256",
                &mapping.provisional_head_sha256,
            ),
            ("mapping.record_id", &mapping.record_id),
            ("mapping.payload_sha256", &mapping.payload_sha256),
            (
                "mapping.record_header_sha256",
                &mapping.record_header_sha256,
            ),
        ] {
            canonical_hash(field, value)?;
        }
        payload_bytes = payload_bytes
            .checked_add(mapping.payload_size_bytes)
            .ok_or_else(|| overflow("standalone mapping payload bytes"))?;
        previous_end = mapping
            .frame_offset_bytes
            .checked_add(mapping.frame_size_bytes)
            .and_then(|end| end.checked_add(u64::try_from(PROVISIONAL_CHAIN_BYTES).ok()?));
        if previous_end.is_none() {
            return Err(overflow("standalone mapping offset"));
        }
        expected_ingress = expected_ingress
            .checked_add(1)
            .ok_or_else(|| overflow("standalone mapping ingress ordinal"))?;
    }
    if payload_bytes != chunk.original_payload_bytes {
        return invalid(
            "chunk_commit.mapping.payload_bytes",
            "mapping payload sum differs from the closed chunk",
        );
    }
    if previous_end != Some(record.provisional_bytes) {
        return invalid(
            "chunk_commit.mapping_offsets",
            "mapping does not end at the exact registered provisional frontier",
        );
    }
    Ok(())
}

fn validate_standalone_owner_final(
    file_name: &str,
    record: &StoredOwnerFinal,
) -> Result<(), CaptureFormatV2OwnerError> {
    require_exact(
        "final.schema_version",
        CAPTURE_FORMAT_V2_OWNER_FINAL_SCHEMA,
        &record.schema_version,
    )?;
    let run_id_sha256 = canonical_hash("final.run_id_sha256", &record.run_id_sha256)?;
    canonical_hash("final.owner_start_sha256", &record.owner_start_sha256)?;
    if let Some(head) = &record.chunk_commit_head_sha256 {
        canonical_hash("final.chunk_commit_head_sha256", head)?;
    }
    require_exact(
        "final.file_name",
        &owner_final_file_name(&run_id_sha256),
        file_name,
    )?;
    if record.chunk_count > MAX_OWNER_CHUNKS
        || record.record_count > MAX_CAPTURE_FORMAT_V2_RUN_RECORDS
        || record.original_payload_bytes > MAX_CAPTURE_FORMAT_V2_RUN_ORIGINAL_BYTES
        || record.finalized_raw_object_count != record.chunk_count.saturating_mul(2)
        || record.finalized_raw_bytes > MAX_OWNER_FINALIZED_BYTES
        || record.provisional_objects_remaining != 0
        || !record.normal_shutdown
        || record.claims != OwnerClaimLimits::conservative()
        || record.qualification != QUALIFICATION
        || (record.chunk_count == 0) != record.chunk_commit_head_sha256.is_none()
        || (record.chunk_count == 0)
            != (record.record_count == 0
                && record.original_payload_bytes == 0
                && record.finalized_raw_bytes == 0)
    {
        return invalid(
            "final.accounting",
            "standalone final accounting, policy, or claims are invalid",
        );
    }
    Ok(())
}

fn parse_provisional(
    file_name: &str,
    bytes: &[u8],
    maximum_bytes: u64,
) -> Result<ParsedProvisional, CaptureFormatV2OwnerError> {
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > maximum_bytes {
        return invalid(
            "provisional.bytes",
            "provisional object exceeds its registered bound",
        );
    }
    if bytes.len() < PROVISIONAL_PREFIX_BYTES {
        return Err(CaptureFormatV2OwnerError::PartialProvisionalTail {
            complete_records: 0,
        });
    }
    if bytes.get(..8) != Some(PROVISIONAL_MAGIC.as_slice()) {
        return invalid("provisional.magic", "provisional magic is invalid");
    }
    let version = read_u16(bytes, 8)?;
    if version != PROVISIONAL_VERSION {
        return invalid(
            "provisional.version",
            "unsupported provisional-object version",
        );
    }
    let header_length = usize::try_from(read_u32(bytes, 10)?).map_err(|_| {
        CaptureFormatV2OwnerError::InvalidField {
            field: "provisional.header_length",
            reason: "header length does not fit this platform",
        }
    })?;
    if header_length == 0 || header_length > MAX_PROVISIONAL_HEADER_BYTES {
        return invalid(
            "provisional.header_length",
            "header length is zero or exceeds 16 KiB",
        );
    }
    let header_end = PROVISIONAL_PREFIX_BYTES
        .checked_add(header_length)
        .ok_or_else(|| overflow("provisional header end"))?;
    if bytes.len() < header_end {
        return Err(CaptureFormatV2OwnerError::PartialProvisionalTail {
            complete_records: 0,
        });
    }
    let header: StoredProvisionalHeader = parse_canonical(
        &bytes[PROVISIONAL_PREFIX_BYTES..header_end],
        "format-2 provisional header",
    )?;
    let registration = header.validate(file_name)?;
    let mut previous_head = hash(&bytes[..header_end]);
    let mut offset = header_end;
    let mut records = Vec::new();
    let mut receipts = Vec::new();
    let mut original_payload_bytes = 0_u64;
    let mut partial_tail_bytes = 0_u64;
    while offset < bytes.len() {
        let remaining = bytes.len() - offset;
        if remaining < usize::try_from(RECORD_FRAME_PREFIX_BYTES).unwrap_or(usize::MAX) {
            partial_tail_bytes = u64::try_from(remaining).unwrap_or(u64::MAX);
            break;
        }
        let record_header_length = usize::try_from(read_u32(bytes, offset)?).map_err(|_| {
            CaptureFormatV2OwnerError::InvalidField {
                field: "provisional.record_header_length",
                reason: "record header length does not fit this platform",
            }
        })?;
        let payload_length = usize::try_from(read_u64(bytes, offset + 4)?).map_err(|_| {
            CaptureFormatV2OwnerError::InvalidField {
                field: "provisional.payload_length",
                reason: "payload length does not fit this platform",
            }
        })?;
        if record_header_length == 0
            || record_header_length > MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES
            || payload_length == 0
            || payload_length > MAX_CAPTURE_FORMAT_V2_PAYLOAD_BYTES
        {
            return invalid(
                "provisional.record_frame",
                "record header or payload length is outside format-2 bounds",
            );
        }
        let frame_size = usize::try_from(RECORD_FRAME_PREFIX_BYTES)
            .unwrap_or(usize::MAX)
            .checked_add(record_header_length)
            .and_then(|value| value.checked_add(payload_length))
            .ok_or_else(|| overflow("provisional record frame"))?;
        let complete_size = frame_size
            .checked_add(PROVISIONAL_CHAIN_BYTES)
            .ok_or_else(|| overflow("provisional chained record frame"))?;
        if remaining < complete_size {
            partial_tail_bytes = u64::try_from(remaining).unwrap_or(u64::MAX);
            break;
        }
        let frame_end = offset + frame_size;
        let chain_end = frame_end + PROVISIONAL_CHAIN_BYTES;
        let frame = &bytes[offset..frame_end];
        let index = u64::try_from(records.len())
            .ok()
            .ok_or_else(|| overflow("provisional record ordinal"))?;
        let expected_ordinal = header
            .first_ingress_ordinal
            .checked_add(index)
            .ok_or_else(|| overflow("provisional record ordinal"))?;
        let (record, record_receipt) =
            decode_capture_format_v2_record_frame(&registration, expected_ordinal, frame).map_err(
                |source| CaptureFormatV2OwnerError::capture("decode_provisional_frame", source),
            )?;
        let mut chain_hasher = Sha256::new();
        chain_hasher.update(previous_head.as_bytes());
        chain_hasher.update(frame);
        let observed_head = ContentHash::from_bytes(chain_hasher.finalize().into());
        if bytes[frame_end..chain_end] != *observed_head.as_bytes() {
            return invalid(
                "provisional.record_chain",
                "record-chain hash does not match the complete frame",
            );
        }
        original_payload_bytes = original_payload_bytes
            .checked_add(record_receipt.payload_size_bytes)
            .ok_or_else(|| overflow("provisional original payload bytes"))?;
        if records.len() >= MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK
            || original_payload_bytes > MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK
        {
            return invalid(
                "provisional.chunk_bounds",
                "provisional record or original-byte bound exceeded",
            );
        }
        receipts.push(CaptureFormatV2ProvisionalReceipt {
            schema_version: CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA,
            run_id_sha256: registration.run_id_sha256().to_owned(),
            owner_start_sha256: header.owner_start_sha256.clone(),
            chunk_ordinal: header.chunk_ordinal,
            ingress_ordinal: record_receipt.ingress_ordinal,
            provisional_file: file_name.to_owned(),
            frame_offset_bytes: u64::try_from(offset).unwrap_or(u64::MAX),
            frame_size_bytes: u64::try_from(frame_size).unwrap_or(u64::MAX),
            frame_sha256: hash(frame).to_hex(),
            provisional_head_sha256: observed_head.to_hex(),
            record_id: record_receipt.record_id,
            payload_sha256: record_receipt.payload_sha256,
            payload_size_bytes: record_receipt.payload_size_bytes,
            record_header_sha256: record_receipt.record_header_sha256,
        });
        records.push(record);
        previous_head = observed_head;
        offset = chain_end;
    }
    let status = if partial_tail_bytes == 0 {
        CaptureFormatV2ProvisionalStatus::CompletePrefix
    } else {
        CaptureFormatV2ProvisionalStatus::PartialTail
    };
    let complete_record_count = u64::try_from(records.len()).unwrap_or(u64::MAX);
    Ok(ParsedProvisional {
        inspection: CaptureFormatV2ProvisionalInspection {
            schema_version: CAPTURE_FORMAT_V2_OWNER_INSPECTION_SCHEMA,
            status,
            run_id_sha256: registration.run_id_sha256().to_owned(),
            owner_start_sha256: header.owner_start_sha256,
            chunk_ordinal: header.chunk_ordinal,
            provisional_file: file_name.to_owned(),
            provisional_sha256: hash(bytes).to_hex(),
            provisional_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            complete_record_count,
            complete_original_payload_bytes: original_payload_bytes,
            partial_tail_bytes,
            receipts,
            experimental: true,
            complete_exposure: false,
            scientific_processing: false,
            warning_capability: false,
        },
        registration,
        records,
    })
}

fn canonical_bytes<T: Serialize>(
    value: &T,
    kind: &'static str,
) -> Result<Vec<u8>, CaptureFormatV2OwnerError> {
    serde_json::to_vec(value)
        .map_err(|source| CaptureFormatV2OwnerError::JsonEncode { kind, source })
}

fn parse_canonical<T>(bytes: &[u8], kind: &'static str) -> Result<T, CaptureFormatV2OwnerError>
where
    T: Serialize + for<'de> Deserialize<'de>,
{
    let value = serde_json::from_slice(bytes)
        .map_err(|source| CaptureFormatV2OwnerError::JsonParse { kind, source })?;
    if canonical_bytes(&value, kind)? != bytes {
        return Err(CaptureFormatV2OwnerError::NonCanonical { kind });
    }
    Ok(value)
}

fn require_exact(
    field: &'static str,
    expected: &str,
    observed: &str,
) -> Result<(), CaptureFormatV2OwnerError> {
    if expected != observed {
        return invalid(field, "value differs from the registered identity");
    }
    Ok(())
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, CaptureFormatV2OwnerError> {
    let raw: [u8; 2] = bytes
        .get(offset..offset.saturating_add(2))
        .ok_or(CaptureFormatV2OwnerError::PartialProvisionalTail {
            complete_records: 0,
        })?
        .try_into()
        .map_err(|_| CaptureFormatV2OwnerError::PartialProvisionalTail {
            complete_records: 0,
        })?;
    Ok(u16::from_be_bytes(raw))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, CaptureFormatV2OwnerError> {
    let raw: [u8; 4] = bytes
        .get(offset..offset.saturating_add(4))
        .ok_or(CaptureFormatV2OwnerError::PartialProvisionalTail {
            complete_records: 0,
        })?
        .try_into()
        .map_err(|_| CaptureFormatV2OwnerError::PartialProvisionalTail {
            complete_records: 0,
        })?;
    Ok(u32::from_be_bytes(raw))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, CaptureFormatV2OwnerError> {
    let raw: [u8; 8] = bytes
        .get(offset..offset.saturating_add(8))
        .ok_or(CaptureFormatV2OwnerError::PartialProvisionalTail {
            complete_records: 0,
        })?
        .try_into()
        .map_err(|_| CaptureFormatV2OwnerError::PartialProvisionalTail {
            complete_records: 0,
        })?;
    Ok(u64::from_be_bytes(raw))
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredRecordMapping {
    ingress_ordinal: u64,
    frame_offset_bytes: u64,
    frame_size_bytes: u64,
    frame_sha256: String,
    provisional_head_sha256: String,
    record_id: String,
    payload_sha256: String,
    payload_size_bytes: u64,
    record_header_sha256: String,
}

impl From<&CaptureFormatV2ProvisionalReceipt> for StoredRecordMapping {
    fn from(value: &CaptureFormatV2ProvisionalReceipt) -> Self {
        Self {
            ingress_ordinal: value.ingress_ordinal,
            frame_offset_bytes: value.frame_offset_bytes,
            frame_size_bytes: value.frame_size_bytes,
            frame_sha256: value.frame_sha256.clone(),
            provisional_head_sha256: value.provisional_head_sha256.clone(),
            record_id: value.record_id.clone(),
            payload_sha256: value.payload_sha256.clone(),
            payload_size_bytes: value.payload_size_bytes,
            record_header_sha256: value.record_header_sha256.clone(),
        }
    }
}

impl StoredRecordMapping {
    fn clone_into_provisional_receipt(
        &self,
        run_id_sha256: &str,
        owner_start_sha256: &str,
        chunk_ordinal: u64,
        provisional_file: &str,
    ) -> CaptureFormatV2ProvisionalReceipt {
        CaptureFormatV2ProvisionalReceipt {
            schema_version: CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA,
            run_id_sha256: run_id_sha256.to_owned(),
            owner_start_sha256: owner_start_sha256.to_owned(),
            chunk_ordinal,
            ingress_ordinal: self.ingress_ordinal,
            provisional_file: provisional_file.to_owned(),
            frame_offset_bytes: self.frame_offset_bytes,
            frame_size_bytes: self.frame_size_bytes,
            frame_sha256: self.frame_sha256.clone(),
            provisional_head_sha256: self.provisional_head_sha256.clone(),
            record_id: self.record_id.clone(),
            payload_sha256: self.payload_sha256.clone(),
            payload_size_bytes: self.payload_size_bytes,
            record_header_sha256: self.record_header_sha256.clone(),
        }
    }

    fn clone_into_record_receipt(&self) -> CaptureFormatV2RecordReceipt {
        CaptureFormatV2RecordReceipt {
            ingress_ordinal: self.ingress_ordinal,
            record_id: self.record_id.clone(),
            payload_sha256: self.payload_sha256.clone(),
            payload_size_bytes: self.payload_size_bytes,
            record_header_sha256: self.record_header_sha256.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredChunkReceipt {
    run_id: String,
    chunk_ordinal: u64,
    chunk_id: String,
    manifest_sha256: String,
    chunk_file: String,
    manifest_file: String,
    record_count: u64,
    original_payload_bytes: u64,
    chunk_size_bytes: u64,
    manifest_size_bytes: u64,
}

impl From<&CaptureFormatV2ChunkReceipt> for StoredChunkReceipt {
    fn from(value: &CaptureFormatV2ChunkReceipt) -> Self {
        Self {
            run_id: value.run_id.clone(),
            chunk_ordinal: value.chunk_ordinal,
            chunk_id: value.chunk_id.clone(),
            manifest_sha256: value.manifest_sha256.clone(),
            chunk_file: value.chunk_file.clone(),
            manifest_file: value.manifest_file.clone(),
            record_count: value.record_count,
            original_payload_bytes: value.original_payload_bytes,
            chunk_size_bytes: value.chunk_size_bytes,
            manifest_size_bytes: value.manifest_size_bytes,
        }
    }
}

impl StoredChunkReceipt {
    fn into_receipt(
        self,
        records: Vec<CaptureFormatV2RecordReceipt>,
    ) -> CaptureFormatV2ChunkReceipt {
        CaptureFormatV2ChunkReceipt {
            result_schema_version: crate::CAPTURE_RECEIPT_SCHEMA_V2,
            run_id: self.run_id,
            chunk_ordinal: self.chunk_ordinal,
            chunk_id: self.chunk_id,
            manifest_sha256: self.manifest_sha256,
            chunk_file: self.chunk_file,
            manifest_file: self.manifest_file,
            record_count: self.record_count,
            original_payload_bytes: self.original_payload_bytes,
            chunk_size_bytes: self.chunk_size_bytes,
            manifest_size_bytes: self.manifest_size_bytes,
            records,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredOwnerChunkCommit {
    schema_version: String,
    run_id_sha256: String,
    owner_start_sha256: String,
    chunk_ordinal: u64,
    previous_chunk_commit_sha256: Option<String>,
    flush_reason: CaptureFormatV2FlushReason,
    provisional_file: String,
    provisional_sha256: String,
    provisional_bytes: u64,
    staging_removed_before_commit: bool,
    final_chunk: StoredChunkReceipt,
    mappings: Vec<StoredRecordMapping>,
    claims: OwnerClaimLimits,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredOwnerFinal {
    schema_version: String,
    run_id_sha256: String,
    owner_start_sha256: String,
    chunk_commit_head_sha256: Option<String>,
    chunk_count: u64,
    record_count: u64,
    original_payload_bytes: u64,
    finalized_raw_object_count: u64,
    finalized_raw_bytes: u64,
    provisional_objects_remaining: u64,
    normal_shutdown: bool,
    provider_contacted: bool,
    claims: OwnerClaimLimits,
    qualification: String,
}

/// Receipt for one immutable owner-ledger object.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureFormatV2OwnerLedgerReceipt {
    pub file_name: String,
    pub sha256: String,
    pub bytes: u64,
}

/// Final, durable mapping that may advance one acquisition record.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureFormatV2AcquisitionCommit {
    pub provisional: CaptureFormatV2ProvisionalReceipt,
    pub final_chunk: CaptureFormatV2ChunkReceipt,
    pub final_record: CaptureFormatV2RecordReceipt,
    pub ownership_commit: CaptureFormatV2OwnerLedgerReceipt,
}

/// One incremental admission and any older chunk commits flushed first.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureFormatV2AdmissionOutcome {
    pub provisional: CaptureFormatV2ProvisionalReceipt,
    pub acquisition_commits: Vec<CaptureFormatV2AcquisitionCommit>,
}

/// Clean owner finalization evidence.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureFormatV2OwnerFinalization {
    pub schema_version: &'static str,
    pub run_id_sha256: String,
    pub start: CaptureFormatV2OwnerLedgerReceipt,
    pub final_receipt: CaptureFormatV2OwnerLedgerReceipt,
    pub final_flush_commits: Vec<CaptureFormatV2AcquisitionCommit>,
    pub chunk_count: u64,
    pub record_count: u64,
    pub original_payload_bytes: u64,
    pub finalized_raw_object_count: u64,
    pub finalized_raw_bytes: u64,
    pub provider_contacted: bool,
    pub experimental: bool,
    pub complete_exposure: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
}

struct OpenChunk {
    staging: Box<dyn CaptureFormatV2StagingObject>,
    chunk_ordinal: u64,
    opened_monotonic_nanos: u64,
    bytes: u64,
    original_payload_bytes: u64,
    records: Vec<CaptureFormatV2Record>,
    receipts: Vec<CaptureFormatV2ProvisionalReceipt>,
    head: ContentHash,
}

/// Single-owner incremental format-2 persistence boundary.
pub struct CaptureFormatV2IncrementalOwner {
    registration: CaptureFormatV2OwnerRegistration,
    raw: Arc<dyn CaptureStorage>,
    monitor: Arc<dyn CaptureStorageInventoryMonitor>,
    staging_storage: Arc<dyn CaptureFormatV2StagingStorage>,
    ledger: Arc<dyn CaptureStorage>,
    start_receipt: CaptureFormatV2OwnerLedgerReceipt,
    open: Option<OpenChunk>,
    next_ingress_ordinal: u64,
    next_chunk_ordinal: u64,
    admitted_records: u64,
    admitted_original_payload_bytes: u64,
    committed_records: u64,
    committed_original_payload_bytes: u64,
    committed_chunks: u64,
    finalized_raw_bytes: u64,
    finalized_raw_files: u64,
    finalized_raw_objects: BTreeMap<String, u64>,
    previous_chunk_commit_sha256: Option<String>,
    last_monotonic_nanos: u64,
    poisoned: bool,
    finalized: bool,
}

impl CaptureFormatV2IncrementalOwner {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        registration: CaptureFormatV2OwnerRegistration,
        raw: Arc<dyn CaptureStorage>,
        monitor: Arc<dyn CaptureStorageInventoryMonitor>,
        staging_storage: Arc<dyn CaptureFormatV2StagingStorage>,
        ledger: Arc<dyn CaptureStorage>,
        started_monotonic_nanos: u64,
    ) -> Result<Self, CaptureFormatV2OwnerError> {
        if started_monotonic_nanos == 0 {
            return invalid(
                "started_monotonic_nanos",
                "owner start time must be nonzero",
            );
        }
        require_storage_identity(
            "raw",
            raw.storage_identity(),
            registration.raw_storage_identity,
        )?;
        require_storage_identity(
            "staging",
            staging_storage.staging_storage_identity(),
            registration.raw_storage_identity,
        )?;
        require_storage_identity(
            "monitor",
            monitor.inventory_storage_identity(),
            registration.raw_storage_identity,
        )?;
        require_storage_identity(
            "ledger",
            ledger.storage_identity(),
            registration.ledger_storage_identity,
        )?;
        let names = raw.list_file_names().map_err(|source| {
            CaptureFormatV2OwnerError::capture("initial_raw_inventory", source)
        })?;
        if !names.is_empty() {
            return invalid("raw_root", "new owner requires an empty raw root");
        }
        let maximum_inventory_objects = usize::try_from(registration.limits.maximum_file_count)
            .map_err(|_| CaptureFormatV2OwnerError::InvalidField {
                field: "limits.maximum_file_count",
                reason: "registered file count does not fit this platform",
            })?;
        let inventory = monitor
            .inventory(maximum_inventory_objects)
            .map_err(|source| {
                CaptureFormatV2OwnerError::capture("initial_raw_inventory_monitor", source)
            })?;
        let snapshot = inventory.snapshot();
        if !inventory.objects().is_empty() {
            return invalid(
                "raw_inventory",
                "new owner requires an exact empty monitored inventory",
            );
        }
        if snapshot.finalized_bytes() != 0
            || snapshot.temporary_bytes() != 0
            || snapshot.finalized_file_count() != 0
            || snapshot.temporary_file_count() != 0
        {
            return invalid(
                "raw_snapshot",
                "new owner requires an exact empty storage snapshot",
            );
        }
        check_available_capacity(registration.limits, snapshot, 0, 0)?;
        let start = StoredOwnerStart::from_registration(&registration);
        let start_bytes = canonical_bytes(&start, "format-2 owner start")?;
        let start_file = owner_start_file_name(registration.capture.run_id_sha256());
        let start_receipt = write_owner_object(
            ledger.as_ref(),
            &start_file,
            &start_bytes,
            "write_owner_start",
        )?;
        Ok(Self {
            registration,
            raw,
            monitor,
            staging_storage,
            ledger,
            start_receipt,
            open: None,
            next_ingress_ordinal: 1,
            next_chunk_ordinal: 1,
            admitted_records: 0,
            admitted_original_payload_bytes: 0,
            committed_records: 0,
            committed_original_payload_bytes: 0,
            committed_chunks: 0,
            finalized_raw_bytes: 0,
            finalized_raw_files: 0,
            finalized_raw_objects: BTreeMap::new(),
            previous_chunk_commit_sha256: None,
            last_monotonic_nanos: started_monotonic_nanos,
            poisoned: false,
            finalized: false,
        })
    }

    #[must_use]
    pub const fn registration(&self) -> &CaptureFormatV2OwnerRegistration {
        &self.registration
    }

    #[must_use]
    pub const fn start_receipt(&self) -> &CaptureFormatV2OwnerLedgerReceipt {
        &self.start_receipt
    }

    #[must_use]
    pub fn next_flush_deadline_monotonic_nanos(&self) -> Option<u64> {
        let open = self.open.as_ref()?;
        open.opened_monotonic_nanos.checked_add(
            self.registration
                .limits
                .flush_interval_millis
                .saturating_mul(1_000_000),
        )
    }

    pub fn admit(
        &mut self,
        record: CaptureFormatV2Record,
        now_monotonic_nanos: u64,
    ) -> Result<CaptureFormatV2AdmissionOutcome, CaptureFormatV2OwnerError> {
        self.require_active(now_monotonic_nanos)?;
        if record.ingress_ordinal() != self.next_ingress_ordinal {
            return invalid(
                "record.ingress_ordinal",
                "record ordinal is not the next contiguous owner ordinal",
            );
        }
        let payload_bytes = u64::try_from(record.record().payload().len()).map_err(|_| {
            CaptureFormatV2OwnerError::InvalidField {
                field: "record.payload_bytes",
                reason: "payload length does not fit u64",
            }
        })?;
        if payload_bytes == 0 || payload_bytes > self.registration.limits.maximum_payload_bytes {
            return invalid(
                "record.payload_bytes",
                "payload is empty or exceeds the registered owner maximum",
            );
        }
        if self.admitted_records >= self.registration.limits.maximum_records
            || self
                .admitted_original_payload_bytes
                .checked_add(payload_bytes)
                .is_none_or(|bytes| bytes > self.registration.limits.maximum_original_payload_bytes)
        {
            self.poisoned = true;
            return Err(CaptureFormatV2OwnerError::Capacity {
                reason: "registered run record or original-byte limit reached",
            });
        }
        let result = self.admit_inner(record, payload_bytes, now_monotonic_nanos);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn admit_inner(
        &mut self,
        record: CaptureFormatV2Record,
        payload_bytes: u64,
        now_monotonic_nanos: u64,
    ) -> Result<CaptureFormatV2AdmissionOutcome, CaptureFormatV2OwnerError> {
        let mut acquisition_commits = Vec::new();
        if self.open.is_some() && self.flush_deadline_reached(now_monotonic_nanos) {
            acquisition_commits
                .extend(self.flush_open(CaptureFormatV2FlushReason::MonotonicDeadline)?);
        }
        if let Some(open) = &self.open {
            let record_limit = open.records.len() >= MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK;
            let byte_limit = open
                .original_payload_bytes
                .checked_add(payload_bytes)
                .is_none_or(|bytes| bytes > MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK);
            if record_limit || byte_limit {
                let reason = if record_limit {
                    CaptureFormatV2FlushReason::RecordLimit
                } else {
                    CaptureFormatV2FlushReason::OriginalByteLimit
                };
                acquisition_commits.extend(self.flush_open(reason)?);
            }
        }
        self.check_capacity()?;
        if self.open.is_none() {
            self.open_chunk(now_monotonic_nanos)?;
        }
        let encoded = encode_capture_format_v2_record_frame(&self.registration.capture, &record)
            .map_err(|source| CaptureFormatV2OwnerError::capture("encode_owner_frame", source))?;
        let open = self
            .open
            .as_mut()
            .ok_or(CaptureFormatV2OwnerError::InvalidField {
                field: "owner.open_chunk",
                reason: "open chunk disappeared during admission",
            })?;
        let mut chain_hasher = Sha256::new();
        chain_hasher.update(open.head.as_bytes());
        chain_hasher.update(encoded.bytes());
        let next_head = ContentHash::from_bytes(chain_hasher.finalize().into());
        let mut appended = Vec::with_capacity(
            encoded
                .bytes()
                .len()
                .checked_add(PROVISIONAL_CHAIN_BYTES)
                .ok_or_else(|| overflow("provisional append capacity"))?,
        );
        appended.extend_from_slice(encoded.bytes());
        appended.extend_from_slice(next_head.as_bytes());
        let append = open
            .staging
            .append_synced_verified(&appended, self.registration.limits.maximum_staging_bytes)
            .map_err(|source| CaptureFormatV2OwnerError::capture("append_owner_staging", source))?;
        if append.offset_bytes != open.bytes {
            return invalid(
                "provisional.offset",
                "staging append did not begin at the owned durable frontier",
            );
        }
        let receipt = CaptureFormatV2ProvisionalReceipt {
            schema_version: CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA,
            run_id_sha256: self.registration.capture.run_id_sha256().to_owned(),
            owner_start_sha256: self.start_receipt.sha256.clone(),
            chunk_ordinal: open.chunk_ordinal,
            ingress_ordinal: record.ingress_ordinal(),
            provisional_file: open.staging.file_name().to_owned(),
            frame_offset_bytes: append.offset_bytes,
            frame_size_bytes: u64::try_from(encoded.bytes().len()).unwrap_or(u64::MAX),
            frame_sha256: hash(encoded.bytes()).to_hex(),
            provisional_head_sha256: next_head.to_hex(),
            record_id: encoded.receipt().record_id.clone(),
            payload_sha256: encoded.receipt().payload_sha256.clone(),
            payload_size_bytes: encoded.receipt().payload_size_bytes,
            record_header_sha256: encoded.receipt().record_header_sha256.clone(),
        };
        open.bytes = append.resulting_bytes;
        open.original_payload_bytes = open
            .original_payload_bytes
            .checked_add(payload_bytes)
            .ok_or_else(|| overflow("open original payload bytes"))?;
        open.records.push(record);
        open.receipts.push(receipt.clone());
        open.head = next_head;
        self.admitted_records = self
            .admitted_records
            .checked_add(1)
            .ok_or_else(|| overflow("admitted record count"))?;
        self.admitted_original_payload_bytes = self
            .admitted_original_payload_bytes
            .checked_add(payload_bytes)
            .ok_or_else(|| overflow("admitted original payload bytes"))?;
        self.next_ingress_ordinal = self
            .next_ingress_ordinal
            .checked_add(1)
            .ok_or_else(|| overflow("next ingress ordinal"))?;
        let should_flush_records = open.records.len() == MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK;
        let should_flush_bytes = open.original_payload_bytes == MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK;
        if should_flush_records || should_flush_bytes {
            let reason = if should_flush_records {
                CaptureFormatV2FlushReason::RecordLimit
            } else {
                CaptureFormatV2FlushReason::OriginalByteLimit
            };
            acquisition_commits.extend(self.flush_open(reason)?);
        }
        Ok(CaptureFormatV2AdmissionOutcome {
            provisional: receipt,
            acquisition_commits,
        })
    }

    pub fn poll_flush(
        &mut self,
        now_monotonic_nanos: u64,
    ) -> Result<Vec<CaptureFormatV2AcquisitionCommit>, CaptureFormatV2OwnerError> {
        self.require_active(now_monotonic_nanos)?;
        if self.open.is_none() || !self.flush_deadline_reached(now_monotonic_nanos) {
            return Ok(Vec::new());
        }
        let result = self.flush_open(CaptureFormatV2FlushReason::MonotonicDeadline);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    pub fn flush_explicit(
        &mut self,
        now_monotonic_nanos: u64,
    ) -> Result<Vec<CaptureFormatV2AcquisitionCommit>, CaptureFormatV2OwnerError> {
        self.require_active(now_monotonic_nanos)?;
        if self.open.is_none() {
            return Ok(Vec::new());
        }
        let result = self.flush_open(CaptureFormatV2FlushReason::Explicit);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    pub fn finalize_normal(
        &mut self,
        now_monotonic_nanos: u64,
    ) -> Result<CaptureFormatV2OwnerFinalization, CaptureFormatV2OwnerError> {
        self.require_active(now_monotonic_nanos)?;
        let final_flush_commits = if self.open.is_some() {
            match self.flush_open(CaptureFormatV2FlushReason::Shutdown) {
                Ok(commits) => commits,
                Err(error) => {
                    self.poisoned = true;
                    return Err(error);
                }
            }
        } else {
            Vec::new()
        };
        if self.committed_records != self.admitted_records
            || self.committed_original_payload_bytes != self.admitted_original_payload_bytes
        {
            self.poisoned = true;
            return invalid(
                "owner.final_accounting",
                "not every provisional record has a durable chunk commitment",
            );
        }
        let final_record = StoredOwnerFinal {
            schema_version: CAPTURE_FORMAT_V2_OWNER_FINAL_SCHEMA.to_owned(),
            run_id_sha256: self.registration.capture.run_id_sha256().to_owned(),
            owner_start_sha256: self.start_receipt.sha256.clone(),
            chunk_commit_head_sha256: self.previous_chunk_commit_sha256.clone(),
            chunk_count: self.committed_chunks,
            record_count: self.committed_records,
            original_payload_bytes: self.committed_original_payload_bytes,
            finalized_raw_object_count: self.finalized_raw_files,
            finalized_raw_bytes: self.finalized_raw_bytes,
            provisional_objects_remaining: 0,
            normal_shutdown: true,
            provider_contacted: self
                .registration
                .capture
                .execution_context()
                .provider_contacted(),
            claims: OwnerClaimLimits::conservative(),
            qualification: QUALIFICATION.to_owned(),
        };
        let final_bytes = canonical_bytes(&final_record, "format-2 owner final")?;
        let final_file = owner_final_file_name(self.registration.capture.run_id_sha256());
        let final_receipt = match write_owner_object(
            self.ledger.as_ref(),
            &final_file,
            &final_bytes,
            "write_owner_final",
        ) {
            Ok(receipt) => receipt,
            Err(error) => {
                self.poisoned = true;
                return Err(error);
            }
        };
        self.finalized = true;
        Ok(CaptureFormatV2OwnerFinalization {
            schema_version: CAPTURE_FORMAT_V2_OWNER_FINAL_SCHEMA,
            run_id_sha256: self.registration.capture.run_id_sha256().to_owned(),
            start: self.start_receipt.clone(),
            final_receipt,
            final_flush_commits,
            chunk_count: self.committed_chunks,
            record_count: self.committed_records,
            original_payload_bytes: self.committed_original_payload_bytes,
            finalized_raw_object_count: self.finalized_raw_files,
            finalized_raw_bytes: self.finalized_raw_bytes,
            provider_contacted: self
                .registration
                .capture
                .execution_context()
                .provider_contacted(),
            experimental: true,
            complete_exposure: false,
            scientific_processing: false,
            warning_capability: false,
        })
    }

    fn require_active(
        &mut self,
        now_monotonic_nanos: u64,
    ) -> Result<(), CaptureFormatV2OwnerError> {
        if self.finalized {
            return Err(CaptureFormatV2OwnerError::AlreadyFinalized);
        }
        if self.poisoned {
            return Err(CaptureFormatV2OwnerError::Poisoned);
        }
        if now_monotonic_nanos < self.last_monotonic_nanos {
            self.poisoned = true;
            return Err(CaptureFormatV2OwnerError::MonotonicRegression);
        }
        self.last_monotonic_nanos = now_monotonic_nanos;
        Ok(())
    }

    fn flush_deadline_reached(&self, now_monotonic_nanos: u64) -> bool {
        self.next_flush_deadline_monotonic_nanos()
            .is_none_or(|deadline| now_monotonic_nanos >= deadline)
    }

    fn open_chunk(&mut self, opened_monotonic_nanos: u64) -> Result<(), CaptureFormatV2OwnerError> {
        if self.next_chunk_ordinal > self.registration.limits.maximum_chunks {
            return Err(CaptureFormatV2OwnerError::Capacity {
                reason: "registered conservative chunk count reached",
            });
        }
        let target_name = provisional_target_name(
            self.registration.capture.run_id_sha256(),
            self.next_chunk_ordinal,
        );
        let mut staging = self
            .staging_storage
            .create_staging(&target_name)
            .map_err(|source| CaptureFormatV2OwnerError::capture("create_owner_staging", source))?;
        let header = StoredProvisionalHeader {
            schema_version: CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA.to_owned(),
            owner_start_sha256: self.start_receipt.sha256.clone(),
            registration: StoredCaptureRegistration::from_registration(&self.registration.capture),
            staging_file_name: staging.file_name().to_owned(),
            target_name,
            chunk_ordinal: self.next_chunk_ordinal,
            first_ingress_ordinal: self.next_ingress_ordinal,
            opened_monotonic_nanos,
            flush_interval_millis: self.registration.limits.flush_interval_millis,
            maximum_records: u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK)
                .unwrap_or(u64::MAX),
            maximum_original_payload_bytes: MAX_OWNER_ORIGINAL_BYTES_PER_CHUNK,
            claims: OwnerClaimLimits::conservative(),
        };
        let header_bytes = canonical_bytes(&header, "format-2 provisional header")?;
        if header_bytes.len() > MAX_PROVISIONAL_HEADER_BYTES {
            return invalid(
                "provisional.header_bytes",
                "canonical provisional header exceeds 16 KiB",
            );
        }
        let mut bytes = Vec::with_capacity(
            PROVISIONAL_PREFIX_BYTES
                .checked_add(header_bytes.len())
                .ok_or_else(|| overflow("provisional header capacity"))?,
        );
        bytes.extend_from_slice(&PROVISIONAL_MAGIC);
        bytes.extend_from_slice(&PROVISIONAL_VERSION.to_be_bytes());
        bytes.extend_from_slice(
            &u32::try_from(header_bytes.len())
                .map_err(|_| CaptureFormatV2OwnerError::InvalidField {
                    field: "provisional.header_bytes",
                    reason: "header length does not fit u32",
                })?
                .to_be_bytes(),
        );
        bytes.extend_from_slice(&header_bytes);
        let append = staging
            .append_synced_verified(&bytes, self.registration.limits.maximum_staging_bytes)
            .map_err(|source| {
                CaptureFormatV2OwnerError::capture("initialize_owner_staging", source)
            })?;
        if append.offset_bytes != 0 {
            return invalid(
                "provisional.initial_offset",
                "new staging object was not empty",
            );
        }
        self.open = Some(OpenChunk {
            staging,
            chunk_ordinal: self.next_chunk_ordinal,
            opened_monotonic_nanos,
            bytes: append.resulting_bytes,
            original_payload_bytes: 0,
            records: Vec::with_capacity(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK),
            receipts: Vec::with_capacity(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK),
            head: hash(&bytes),
        });
        Ok(())
    }

    fn flush_open(
        &mut self,
        reason: CaptureFormatV2FlushReason,
    ) -> Result<Vec<CaptureFormatV2AcquisitionCommit>, CaptureFormatV2OwnerError> {
        self.check_capacity()?;
        let open = self
            .open
            .take()
            .ok_or(CaptureFormatV2OwnerError::InvalidField {
                field: "owner.open_chunk",
                reason: "flush requires one open provisional chunk",
            })?;
        if open.records.is_empty() {
            return invalid(
                "owner.open_chunk",
                "an empty provisional chunk cannot be finalized",
            );
        }
        let provisional_bytes = open
            .staging
            .read_all_bounded(self.registration.limits.maximum_staging_bytes)
            .map_err(|source| CaptureFormatV2OwnerError::capture("read_owner_staging", source))?;
        let parsed = parse_provisional(
            open.staging.file_name(),
            &provisional_bytes,
            self.registration.limits.maximum_staging_bytes,
        )?;
        if parsed.inspection.status != CaptureFormatV2ProvisionalStatus::CompletePrefix
            || parsed.registration != self.registration.capture
            || parsed.inspection.owner_start_sha256 != self.start_receipt.sha256
            || parsed.inspection.chunk_ordinal != open.chunk_ordinal
            || parsed.records != open.records
            || parsed.inspection.receipts != open.receipts
        {
            return invalid(
                "owner.provisional_readback",
                "provisional read-back differs from the owned durable state",
            );
        }
        let chunk_receipt = CaptureFormatV2Writer::new(self.raw.clone())
            .capture_chunk(
                &self.registration.capture,
                open.chunk_ordinal,
                &parsed.records,
            )
            .map_err(|source| CaptureFormatV2OwnerError::capture("finalize_owner_chunk", source))?;
        let added_finalized_bytes = chunk_receipt
            .chunk_size_bytes
            .checked_add(chunk_receipt.manifest_size_bytes)
            .ok_or_else(|| overflow("owner finalized raw bytes"))?;
        let next_finalized_bytes = self
            .finalized_raw_bytes
            .checked_add(added_finalized_bytes)
            .ok_or_else(|| overflow("owner finalized raw bytes"))?;
        let next_finalized_files = self
            .finalized_raw_files
            .checked_add(2)
            .ok_or_else(|| overflow("owner finalized raw files"))?;
        if next_finalized_bytes > self.registration.limits.maximum_finalized_bytes
            || next_finalized_files > self.registration.limits.maximum_file_count
        {
            return Err(CaptureFormatV2OwnerError::Capacity {
                reason: "verified final objects crossed a registered run limit",
            });
        }
        if chunk_receipt.records.len() != open.receipts.len() {
            return invalid(
                "owner.chunk_mapping",
                "final chunk record count differs from provisional count",
            );
        }
        for file_name in [&chunk_receipt.chunk_file, &chunk_receipt.manifest_file] {
            if self.finalized_raw_objects.contains_key(file_name) {
                return invalid(
                    "owner.finalized_raw_objects",
                    "final chunk attempted to reuse an owned raw object name",
                );
            }
        }
        let mut mappings = Vec::with_capacity(open.receipts.len());
        for (provisional, final_record) in open.receipts.iter().zip(chunk_receipt.records.iter()) {
            if provisional.ingress_ordinal != final_record.ingress_ordinal
                || provisional.record_id != final_record.record_id
                || provisional.payload_sha256 != final_record.payload_sha256
                || provisional.payload_size_bytes != final_record.payload_size_bytes
                || provisional.record_header_sha256 != final_record.record_header_sha256
            {
                return invalid(
                    "owner.chunk_mapping",
                    "provisional and final per-record identities differ",
                );
            }
            mappings.push(StoredRecordMapping::from(provisional));
        }
        let provisional_sha256 = hash(&provisional_bytes);
        let provisional_size = u64::try_from(provisional_bytes.len()).unwrap_or(u64::MAX);
        open.staging
            .remove_exact(provisional_size, provisional_sha256)
            .map_err(|source| CaptureFormatV2OwnerError::capture("remove_owner_staging", source))?;
        let commit = StoredOwnerChunkCommit {
            schema_version: CAPTURE_FORMAT_V2_OWNER_CHUNK_COMMIT_SCHEMA.to_owned(),
            run_id_sha256: self.registration.capture.run_id_sha256().to_owned(),
            owner_start_sha256: self.start_receipt.sha256.clone(),
            chunk_ordinal: open.chunk_ordinal,
            previous_chunk_commit_sha256: self.previous_chunk_commit_sha256.clone(),
            flush_reason: reason,
            provisional_file: parsed.inspection.provisional_file,
            provisional_sha256: provisional_sha256.to_hex(),
            provisional_bytes: provisional_size,
            staging_removed_before_commit: true,
            final_chunk: StoredChunkReceipt::from(&chunk_receipt),
            mappings,
            claims: OwnerClaimLimits::conservative(),
        };
        let commit_bytes = canonical_bytes(&commit, "format-2 owner chunk commit")?;
        let commit_file = owner_chunk_commit_file_name(
            self.registration.capture.run_id_sha256(),
            open.chunk_ordinal,
        );
        let commit_receipt = write_owner_object(
            self.ledger.as_ref(),
            &commit_file,
            &commit_bytes,
            "write_owner_chunk_commit",
        )?;
        let commits = open
            .receipts
            .into_iter()
            .zip(chunk_receipt.records.iter().cloned())
            .map(
                |(provisional, final_record)| CaptureFormatV2AcquisitionCommit {
                    provisional,
                    final_chunk: chunk_receipt.clone(),
                    final_record,
                    ownership_commit: commit_receipt.clone(),
                },
            )
            .collect::<Vec<_>>();
        self.committed_chunks = self
            .committed_chunks
            .checked_add(1)
            .ok_or_else(|| overflow("committed chunk count"))?;
        self.committed_records = self
            .committed_records
            .checked_add(chunk_receipt.record_count)
            .ok_or_else(|| overflow("committed record count"))?;
        self.committed_original_payload_bytes = self
            .committed_original_payload_bytes
            .checked_add(chunk_receipt.original_payload_bytes)
            .ok_or_else(|| overflow("committed original payload bytes"))?;
        self.finalized_raw_bytes = next_finalized_bytes;
        self.finalized_raw_files = next_finalized_files;
        self.finalized_raw_objects.insert(
            chunk_receipt.chunk_file.clone(),
            chunk_receipt.chunk_size_bytes,
        );
        self.finalized_raw_objects.insert(
            chunk_receipt.manifest_file.clone(),
            chunk_receipt.manifest_size_bytes,
        );
        self.previous_chunk_commit_sha256 = Some(commit_receipt.sha256);
        self.next_chunk_ordinal = self
            .next_chunk_ordinal
            .checked_add(1)
            .ok_or_else(|| overflow("next chunk ordinal"))?;
        self.check_capacity()?;
        Ok(commits)
    }

    fn check_capacity(&self) -> Result<(), CaptureFormatV2OwnerError> {
        let maximum_inventory_objects =
            usize::try_from(self.registration.limits.maximum_file_count).map_err(|_| {
                CaptureFormatV2OwnerError::InvalidField {
                    field: "limits.maximum_file_count",
                    reason: "registered file count does not fit this platform",
                }
            })?;
        let inventory = self
            .monitor
            .inventory(maximum_inventory_objects)
            .map_err(|source| CaptureFormatV2OwnerError::capture("owner_capacity", source))?;
        let snapshot = inventory.snapshot();
        let expected_temporary_files = u64::from(self.open.is_some());
        let expected_temporary_bytes = self.open.as_ref().map_or(0, |open| open.bytes);
        if snapshot.finalized_bytes() != self.finalized_raw_bytes
            || snapshot.finalized_file_count() != self.finalized_raw_files
            || snapshot.temporary_bytes() != expected_temporary_bytes
            || snapshot.temporary_file_count() != expected_temporary_files
        {
            return Err(CaptureFormatV2OwnerError::RecoveryRequired);
        }
        for object in inventory.objects() {
            let finalized_matches = self
                .finalized_raw_objects
                .get(object.file_name())
                .is_some_and(|bytes| {
                    object.kind() == CaptureStorageInventoryObjectKind::Finalized
                        && *bytes == object.size_bytes()
                });
            let temporary_matches = self.open.as_ref().is_some_and(|open| {
                object.kind() == CaptureStorageInventoryObjectKind::Temporary
                    && object.file_name() == open.staging.file_name()
                    && object.size_bytes() == open.bytes
            });
            if !finalized_matches && !temporary_matches {
                return Err(CaptureFormatV2OwnerError::RecoveryRequired);
            }
        }
        check_available_capacity(
            self.registration.limits,
            snapshot,
            self.admitted_records,
            self.admitted_original_payload_bytes,
        )
    }
}

fn check_available_capacity(
    limits: CaptureFormatV2OwnerLimits,
    snapshot: CaptureStorageSnapshot,
    admitted_records: u64,
    admitted_original_payload_bytes: u64,
) -> Result<(), CaptureFormatV2OwnerError> {
    if snapshot.available_bytes() < limits.stop_free_bytes {
        return Err(CaptureFormatV2OwnerError::Capacity {
            reason: "available bytes crossed the registered stop threshold",
        });
    }
    if snapshot.finalized_bytes() > limits.maximum_finalized_bytes
        || snapshot.temporary_bytes() > limits.maximum_temporary_bytes
        || snapshot
            .finalized_file_count()
            .checked_add(snapshot.temporary_file_count())
            .is_none_or(|count| count > limits.maximum_file_count)
    {
        return Err(CaptureFormatV2OwnerError::Capacity {
            reason: "observed raw storage crossed a registered object limit",
        });
    }
    let remaining_records = limits.maximum_records.saturating_sub(admitted_records);
    let remaining_original = limits
        .maximum_original_payload_bytes
        .saturating_sub(admitted_original_payload_bytes);
    let remaining_finalized = if remaining_records == 0 || remaining_original == 0 {
        0
    } else {
        owner_budget(remaining_records, remaining_original)?.worst_case_finalized_bytes
    };
    let required = checked_add(
        checked_add(
            remaining_finalized,
            limits.worst_case_concurrent_temporary_bytes,
            "owner remaining staging reservation",
        )?,
        limits.reserved_operator_bytes,
        "owner remaining operator reservation",
    )?;
    if snapshot.available_bytes() < required {
        return Err(CaptureFormatV2OwnerError::Capacity {
            reason: "available bytes cannot cover remaining output, staging, and operator reserve",
        });
    }
    Ok(())
}

fn require_storage_identity(
    field: &'static str,
    observed: Option<CaptureStorageIdentity>,
    expected: CaptureStorageIdentity,
) -> Result<(), CaptureFormatV2OwnerError> {
    if observed != Some(expected) {
        return Err(CaptureFormatV2OwnerError::StorageIdentity { field });
    }
    Ok(())
}

fn write_owner_object(
    storage: &dyn CaptureStorage,
    file_name: &str,
    bytes: &[u8],
    operation: &'static str,
) -> Result<CaptureFormatV2OwnerLedgerReceipt, CaptureFormatV2OwnerError> {
    if bytes.is_empty() || bytes.len() > MAX_OWNER_OBJECT_BYTES {
        return invalid(
            "owner_object.bytes",
            "owner object is empty or exceeds 256 KiB",
        );
    }
    storage
        .write_immutable(file_name, bytes)
        .map_err(|source| CaptureFormatV2OwnerError::capture(operation, source))?;
    let observed = storage
        .read(file_name)
        .map_err(|source| CaptureFormatV2OwnerError::capture(operation, source))?;
    if observed != bytes {
        return invalid(
            "owner_object.readback",
            "immutable owner object differs on read-back",
        );
    }
    Ok(CaptureFormatV2OwnerLedgerReceipt {
        file_name: file_name.to_owned(),
        sha256: hash(bytes).to_hex(),
        bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
    })
}

fn owner_start_file_name(run_id_sha256: &str) -> String {
    format!("{run_id_sha256}{OWNER_START_SUFFIX}")
}

fn owner_chunk_commit_file_name(run_id_sha256: &str, chunk_ordinal: u64) -> String {
    format!("{run_id_sha256}-{chunk_ordinal:020}{OWNER_CHUNK_COMMIT_SUFFIX}")
}

fn owner_final_file_name(run_id_sha256: &str) -> String {
    format!("{run_id_sha256}{OWNER_FINAL_SUFFIX}")
}

fn provisional_target_name(run_id_sha256: &str, chunk_ordinal: u64) -> String {
    format!("{run_id_sha256}-{chunk_ordinal:020}.capture-v2-provisional.eewc")
}

/// Strict restart disposition. An open or ambiguous owner is never resumed or
/// finalized by inspection.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFormatV2OwnerInspectionStatus {
    FinalizedNormal,
    RecoveryRequired,
}

/// Read-only cross-check of owner ledger, finalized raw objects, and any
/// preserved provisional object.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureFormatV2OwnerInspection {
    pub schema_version: &'static str,
    pub status: CaptureFormatV2OwnerInspectionStatus,
    pub run_id_sha256: String,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub provider_contacted: bool,
    pub start: CaptureFormatV2OwnerLedgerReceipt,
    pub chunk_commits: Vec<CaptureFormatV2OwnerLedgerReceipt>,
    pub final_receipt: Option<CaptureFormatV2OwnerLedgerReceipt>,
    pub committed_chunks: u64,
    pub committed_records: u64,
    pub committed_original_payload_bytes: u64,
    pub verified_finalized_raw_objects: u64,
    pub verified_finalized_raw_bytes: u64,
    pub provisional_objects: Vec<CaptureFormatV2ProvisionalInspection>,
    pub unrecognized_or_corrupt_temporary_objects: u64,
    pub unreferenced_finalized_objects: u64,
    pub experimental: bool,
    pub complete_exposure: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub operationally_qualified: bool,
}

struct VerifiedChunkCommit {
    receipt: CaptureFormatV2OwnerLedgerReceipt,
    chunk: CaptureFormatV2ChunkReceipt,
}

/// Inspects one prior owner lifetime without modifying any raw or ledger object.
/// The caller must first establish that the prior process and staging handle no
/// longer exist.
pub fn inspect_capture_format_v2_owner(
    ledger: &dyn CaptureStorage,
    raw: &dyn CaptureStorage,
    raw_inventory: &dyn CaptureStorageInventoryMonitor,
    owner_start_file: &str,
) -> Result<CaptureFormatV2OwnerInspection, CaptureFormatV2OwnerError> {
    if !owner_start_file.ends_with(OWNER_START_SUFFIX) {
        return invalid(
            "inspection.owner_start_file",
            "owner start file has the wrong suffix",
        );
    }
    let start_bytes = read_owner_object(ledger, owner_start_file, "read_owner_start")?;
    let start_record: StoredOwnerStart = parse_canonical(&start_bytes, "format-2 owner start")?;
    let start = start_record.validate()?;
    let run_id_sha256 = start.capture.run_id_sha256().to_owned();
    require_exact(
        "inspection.owner_start_file",
        &owner_start_file_name(&run_id_sha256),
        owner_start_file,
    )?;
    if !raw.storage_identity().is_some_and(|identity| {
        identity.matches_registered_sha256(&start.raw_storage_identity_sha256)
    }) {
        return Err(CaptureFormatV2OwnerError::StorageIdentity { field: "raw" });
    }
    if raw_inventory.inventory_storage_identity() != raw.storage_identity() {
        return Err(CaptureFormatV2OwnerError::StorageIdentity {
            field: "raw_inventory",
        });
    }
    if !ledger.storage_identity().is_some_and(|identity| {
        identity.matches_registered_sha256(&start.ledger_storage_identity_sha256)
    }) {
        return Err(CaptureFormatV2OwnerError::StorageIdentity { field: "ledger" });
    }
    let start_receipt = CaptureFormatV2OwnerLedgerReceipt {
        file_name: owner_start_file.to_owned(),
        sha256: hash(&start_bytes).to_hex(),
        bytes: u64::try_from(start_bytes.len()).unwrap_or(u64::MAX),
    };
    let maximum_inventory_objects =
        usize::try_from(start.limits.maximum_file_count).map_err(|_| {
            CaptureFormatV2OwnerError::InvalidField {
                field: "inspection.maximum_file_count",
                reason: "registered file count does not fit this platform",
            }
        })?;
    let raw_inventory = raw_inventory
        .inventory(maximum_inventory_objects)
        .map_err(|source| CaptureFormatV2OwnerError::capture("inventory_owner_raw", source))?;
    let raw_objects = raw_inventory
        .objects()
        .iter()
        .map(|object| (object.file_name().to_owned(), object.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut commits = Vec::new();
    let mut missing_seen = false;
    let mut previous_commit_sha256 = None;
    let mut next_ingress_ordinal = 1_u64;
    let mut committed_original_payload_bytes = 0_u64;
    let mut known_raw_names = BTreeSet::new();
    let mut verified_finalized_raw_bytes = 0_u64;
    for chunk_ordinal in 1..=start.limits.maximum_chunks {
        let file_name = owner_chunk_commit_file_name(&run_id_sha256, chunk_ordinal);
        let bytes = ledger.read_optional(&file_name).map_err(|source| {
            CaptureFormatV2OwnerError::capture("read_owner_chunk_commit", source)
        })?;
        let Some(bytes) = bytes else {
            missing_seen = true;
            continue;
        };
        if missing_seen {
            return invalid(
                "inspection.chunk_commit_order",
                "owner chunk-commit ordinals contain a gap",
            );
        }
        if bytes.len() > MAX_OWNER_OBJECT_BYTES {
            return invalid(
                "inspection.chunk_commit_bytes",
                "owner chunk commit exceeds 256 KiB",
            );
        }
        let record: StoredOwnerChunkCommit =
            parse_canonical(&bytes, "format-2 owner chunk commit")?;
        let verified = validate_chunk_commit(
            record,
            &start,
            &start_receipt.sha256,
            chunk_ordinal,
            previous_commit_sha256.as_deref(),
            next_ingress_ordinal,
            raw,
            &raw_objects,
            &file_name,
            &bytes,
        )?;
        next_ingress_ordinal = next_ingress_ordinal
            .checked_add(verified.chunk.record_count)
            .ok_or_else(|| overflow("inspection next ingress ordinal"))?;
        committed_original_payload_bytes = committed_original_payload_bytes
            .checked_add(verified.chunk.original_payload_bytes)
            .ok_or_else(|| overflow("inspection original payload bytes"))?;
        verified_finalized_raw_bytes = verified_finalized_raw_bytes
            .checked_add(verified.chunk.chunk_size_bytes)
            .and_then(|value| value.checked_add(verified.chunk.manifest_size_bytes))
            .ok_or_else(|| overflow("inspection finalized raw bytes"))?;
        if !known_raw_names.insert(verified.chunk.chunk_file.clone())
            || !known_raw_names.insert(verified.chunk.manifest_file.clone())
        {
            return invalid(
                "inspection.raw_object_names",
                "two chunk commits reference the same raw object",
            );
        }
        previous_commit_sha256 = Some(verified.receipt.sha256.clone());
        commits.push(verified);
    }
    let final_file = owner_final_file_name(&run_id_sha256);
    let final_bytes = ledger
        .read_optional(&final_file)
        .map_err(|source| CaptureFormatV2OwnerError::capture("read_owner_final", source))?;
    let final_receipt = if let Some(bytes) = final_bytes {
        if bytes.len() > MAX_OWNER_OBJECT_BYTES {
            return invalid("inspection.final_bytes", "owner final exceeds 256 KiB");
        }
        let final_record: StoredOwnerFinal = parse_canonical(&bytes, "format-2 owner final")?;
        validate_owner_final(
            &final_record,
            &start,
            &start_receipt.sha256,
            previous_commit_sha256.as_deref(),
            &commits,
            committed_original_payload_bytes,
            verified_finalized_raw_bytes,
        )?;
        Some(CaptureFormatV2OwnerLedgerReceipt {
            file_name: final_file,
            sha256: hash(&bytes).to_hex(),
            bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        })
    } else {
        None
    };

    let mut provisional_objects = Vec::new();
    let mut unrecognized_or_corrupt_temporary_objects = 0_u64;
    let mut unreferenced_finalized_objects = 0_u64;
    for (file_name, object) in raw_objects {
        if known_raw_names.contains(&file_name) {
            continue;
        }
        if object.kind() == CaptureStorageInventoryObjectKind::Temporary {
            if object.size_bytes() > start.limits.maximum_staging_bytes {
                unrecognized_or_corrupt_temporary_objects =
                    unrecognized_or_corrupt_temporary_objects
                        .checked_add(1)
                        .ok_or_else(|| overflow("unrecognized temporary object count"))?;
                continue;
            }
            let bytes = raw.read(&file_name).map_err(|source| {
                CaptureFormatV2OwnerError::capture("read_recovery_provisional", source)
            })?;
            match parse_provisional(&file_name, &bytes, start.limits.maximum_staging_bytes) {
                Ok(parsed)
                    if parsed.inspection.run_id_sha256 == run_id_sha256
                        && parsed.inspection.owner_start_sha256 == start_receipt.sha256 =>
                {
                    provisional_objects.push(parsed.inspection);
                }
                Err(_) | Ok(_) => {
                    unrecognized_or_corrupt_temporary_objects =
                        unrecognized_or_corrupt_temporary_objects
                            .checked_add(1)
                            .ok_or_else(|| overflow("unrecognized temporary object count"))?;
                }
            }
        } else {
            unreferenced_finalized_objects = unreferenced_finalized_objects
                .checked_add(1)
                .ok_or_else(|| overflow("unreferenced raw object count"))?;
        }
    }
    provisional_objects.sort_by_key(|value| value.chunk_ordinal);
    let finalized_is_exact = final_receipt.is_some()
        && provisional_objects.is_empty()
        && unrecognized_or_corrupt_temporary_objects == 0
        && unreferenced_finalized_objects == 0
        && u64::try_from(known_raw_names.len()).unwrap_or(u64::MAX)
            == u64::try_from(commits.len())
                .unwrap_or(u64::MAX)
                .saturating_mul(2);
    let committed_records = next_ingress_ordinal.saturating_sub(1);
    Ok(CaptureFormatV2OwnerInspection {
        schema_version: CAPTURE_FORMAT_V2_OWNER_INSPECTION_SCHEMA,
        status: if finalized_is_exact {
            CaptureFormatV2OwnerInspectionStatus::FinalizedNormal
        } else {
            CaptureFormatV2OwnerInspectionStatus::RecoveryRequired
        },
        run_id_sha256,
        execution_mode: start.capture.execution_context().mode(),
        evidence_class: start.capture.execution_context().evidence_class(),
        provider_contacted: start.capture.execution_context().provider_contacted(),
        start: start_receipt,
        chunk_commits: commits.iter().map(|value| value.receipt.clone()).collect(),
        final_receipt,
        committed_chunks: u64::try_from(commits.len()).unwrap_or(u64::MAX),
        committed_records,
        committed_original_payload_bytes,
        verified_finalized_raw_objects: u64::try_from(known_raw_names.len()).unwrap_or(u64::MAX),
        verified_finalized_raw_bytes,
        provisional_objects,
        unrecognized_or_corrupt_temporary_objects,
        unreferenced_finalized_objects,
        experimental: true,
        complete_exposure: false,
        scientific_processing: false,
        warning_capability: false,
        operationally_qualified: false,
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_chunk_commit(
    record: StoredOwnerChunkCommit,
    start: &VerifiedOwnerStartRegistration,
    start_sha256: &str,
    expected_chunk_ordinal: u64,
    expected_previous_sha256: Option<&str>,
    expected_first_ingress_ordinal: u64,
    raw: &dyn CaptureStorage,
    raw_objects: &BTreeMap<String, crate::CaptureStorageInventoryObject>,
    file_name: &str,
    bytes: &[u8],
) -> Result<VerifiedChunkCommit, CaptureFormatV2OwnerError> {
    require_exact(
        "chunk_commit.schema_version",
        CAPTURE_FORMAT_V2_OWNER_CHUNK_COMMIT_SCHEMA,
        &record.schema_version,
    )?;
    require_exact(
        "chunk_commit.run_id_sha256",
        start.capture.run_id_sha256(),
        &record.run_id_sha256,
    )?;
    require_exact(
        "chunk_commit.owner_start_sha256",
        start_sha256,
        &record.owner_start_sha256,
    )?;
    if record.chunk_ordinal != expected_chunk_ordinal
        || !record.staging_removed_before_commit
        || record.claims != OwnerClaimLimits::conservative()
    {
        return invalid(
            "chunk_commit.policy",
            "chunk ordinal, staging-removal ordering, or claims changed",
        );
    }
    match (
        expected_previous_sha256,
        record.previous_chunk_commit_sha256.as_deref(),
    ) {
        (None, None) => {}
        (Some(expected), Some(observed)) => require_exact(
            "chunk_commit.previous_chunk_commit_sha256",
            expected,
            observed,
        )?,
        _ => {
            return invalid(
                "chunk_commit.previous_chunk_commit_sha256",
                "chunk-commit chain presence changed",
            );
        }
    }
    canonical_hash(
        "chunk_commit.provisional_sha256",
        &record.provisional_sha256,
    )?;
    if record.provisional_bytes == 0
        || record.provisional_bytes > start.limits.maximum_staging_bytes
        || !capture_temporary_file_belongs_to(
            &record.provisional_file,
            &provisional_target_name(start.capture.run_id_sha256(), record.chunk_ordinal),
        )
        .map_err(|source| {
            CaptureFormatV2OwnerError::capture("validate_committed_staging_name", source)
        })?
    {
        return invalid(
            "chunk_commit.provisional",
            "committed provisional identity is invalid",
        );
    }
    let mapped_records = record
        .mappings
        .iter()
        .map(StoredRecordMapping::clone_into_record_receipt)
        .collect();
    let chunk = record.final_chunk.clone().into_receipt(mapped_records);
    if chunk.chunk_ordinal != record.chunk_ordinal
        || chunk.run_id != start.capture.run_id()
        || chunk.records.is_empty()
        || chunk.records.len() > MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK
        || chunk.records.len() != record.mappings.len()
    {
        return invalid(
            "chunk_commit.final_chunk",
            "final chunk registration or record count differs",
        );
    }
    for (name, expected_bytes) in [
        (&chunk.chunk_file, chunk.chunk_size_bytes),
        (&chunk.manifest_file, chunk.manifest_size_bytes),
    ] {
        let object = raw_objects
            .get(name)
            .ok_or(CaptureFormatV2OwnerError::InvalidField {
                field: "chunk_commit.final_chunk",
                reason: "committed raw object is absent from the bounded inventory",
            })?;
        if object.kind() != CaptureStorageInventoryObjectKind::Finalized
            || object.size_bytes() != expected_bytes
        {
            return invalid(
                "chunk_commit.final_chunk",
                "committed raw object kind or length differs from inventory",
            );
        }
    }
    let verified = verify_capture_manifest_v2_file(raw, &chunk.manifest_file)
        .map_err(|source| CaptureFormatV2OwnerError::capture("verify_committed_chunk", source))?;
    if verified.receipt() != &chunk || verified.decoded().registration() != &start.capture {
        return invalid(
            "chunk_commit.final_chunk",
            "raw manifest/chunk read-back differs from the owner commitment",
        );
    }
    let mut next_ingress = expected_first_ingress_ordinal;
    let mut previous_frame_end = None;
    for ((mapping, final_record), decoded_record) in record
        .mappings
        .into_iter()
        .zip(chunk.records.iter())
        .zip(verified.decoded().records().iter())
    {
        let provisional = mapping.clone_into_provisional_receipt(
            start.capture.run_id_sha256(),
            start_sha256,
            record.chunk_ordinal,
            &record.provisional_file,
        );
        let encoded = encode_capture_format_v2_record_frame(&start.capture, decoded_record)
            .map_err(|source| {
                CaptureFormatV2OwnerError::capture("reencode_committed_frame", source)
            })?;
        if provisional.ingress_ordinal != next_ingress
            || decoded_record.ingress_ordinal() != next_ingress
            || provisional.chunk_ordinal != record.chunk_ordinal
            || provisional.run_id_sha256 != start.capture.run_id_sha256()
            || provisional.owner_start_sha256 != start_sha256
            || provisional.provisional_file != record.provisional_file
            || provisional.record_id != final_record.record_id
            || provisional.payload_sha256 != final_record.payload_sha256
            || provisional.payload_size_bytes != final_record.payload_size_bytes
            || provisional.record_header_sha256 != final_record.record_header_sha256
            || provisional.frame_size_bytes
                != u64::try_from(encoded.bytes().len()).unwrap_or(u64::MAX)
            || provisional.frame_sha256 != hash(encoded.bytes()).to_hex()
        {
            return invalid(
                "chunk_commit.mapping",
                "provisional/final record mapping is inconsistent",
            );
        }
        for (field, value) in [
            ("mapping.frame_sha256", &provisional.frame_sha256),
            (
                "mapping.provisional_head_sha256",
                &provisional.provisional_head_sha256,
            ),
        ] {
            canonical_hash(field, value)?;
        }
        if provisional.frame_size_bytes == 0
            || (previous_frame_end.is_none()
                && (provisional.frame_offset_bytes
                    < u64::try_from(PROVISIONAL_PREFIX_BYTES + 1).unwrap_or(u64::MAX)
                    || provisional.frame_offset_bytes
                        > u64::try_from(PROVISIONAL_PREFIX_BYTES + MAX_PROVISIONAL_HEADER_BYTES)
                            .unwrap_or(u64::MAX)))
            || previous_frame_end.is_some_and(|end| provisional.frame_offset_bytes != end)
        {
            return invalid(
                "chunk_commit.mapping_offsets",
                "provisional frame offsets are empty or unordered",
            );
        }
        previous_frame_end = provisional
            .frame_offset_bytes
            .checked_add(provisional.frame_size_bytes)
            .and_then(|end| end.checked_add(u64::try_from(PROVISIONAL_CHAIN_BYTES).ok()?));
        if previous_frame_end.is_none() {
            return Err(overflow("chunk commit mapping offset"));
        }
        next_ingress = next_ingress
            .checked_add(1)
            .ok_or_else(|| overflow("chunk commit ingress ordinal"))?;
    }
    if previous_frame_end != Some(record.provisional_bytes) {
        return invalid(
            "chunk_commit.mapping_offsets",
            "mapping does not end at the exact registered provisional frontier",
        );
    }
    Ok(VerifiedChunkCommit {
        receipt: CaptureFormatV2OwnerLedgerReceipt {
            file_name: file_name.to_owned(),
            sha256: hash(bytes).to_hex(),
            bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        },
        chunk,
    })
}

fn validate_owner_final(
    record: &StoredOwnerFinal,
    start: &VerifiedOwnerStartRegistration,
    start_sha256: &str,
    chunk_commit_head_sha256: Option<&str>,
    commits: &[VerifiedChunkCommit],
    original_payload_bytes: u64,
    finalized_raw_bytes: u64,
) -> Result<(), CaptureFormatV2OwnerError> {
    require_exact(
        "final.schema_version",
        CAPTURE_FORMAT_V2_OWNER_FINAL_SCHEMA,
        &record.schema_version,
    )?;
    require_exact(
        "final.run_id_sha256",
        start.capture.run_id_sha256(),
        &record.run_id_sha256,
    )?;
    require_exact(
        "final.owner_start_sha256",
        start_sha256,
        &record.owner_start_sha256,
    )?;
    match (
        chunk_commit_head_sha256,
        record.chunk_commit_head_sha256.as_deref(),
    ) {
        (None, None) => {}
        (Some(expected), Some(observed)) => {
            require_exact("final.chunk_commit_head_sha256", expected, observed)?;
        }
        _ => {
            return invalid(
                "final.chunk_commit_head_sha256",
                "final chunk-commit head presence changed",
            );
        }
    }
    let record_count = commits.iter().try_fold(0_u64, |count, commit| {
        count
            .checked_add(commit.chunk.record_count)
            .ok_or_else(|| overflow("final committed record count"))
    })?;
    let chunk_count = u64::try_from(commits.len()).unwrap_or(u64::MAX);
    let raw_object_count = chunk_count.saturating_mul(2);
    if record.chunk_count != chunk_count
        || record.record_count != record_count
        || record.original_payload_bytes != original_payload_bytes
        || record.finalized_raw_object_count != raw_object_count
        || record.finalized_raw_bytes != finalized_raw_bytes
        || record.provisional_objects_remaining != 0
        || !record.normal_shutdown
        || record.provider_contacted != start.capture.execution_context().provider_contacted()
        || record.claims != OwnerClaimLimits::conservative()
        || record.qualification != QUALIFICATION
    {
        return invalid(
            "final.accounting",
            "owner final accounting, policy, or claims differ",
        );
    }
    Ok(())
}

fn read_owner_object(
    storage: &dyn CaptureStorage,
    file_name: &str,
    operation: &'static str,
) -> Result<Vec<u8>, CaptureFormatV2OwnerError> {
    let bytes = storage
        .read(file_name)
        .map_err(|source| CaptureFormatV2OwnerError::capture(operation, source))?;
    if bytes.is_empty() || bytes.len() > MAX_OWNER_OBJECT_BYTES {
        return invalid(
            "owner_object.bytes",
            "owner object is empty or exceeds 256 KiB",
        );
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::{
        error::Error,
        fs::{self, OpenOptions},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
        TransportSessionId, UtcTimestamp,
    };
    use tempfile::TempDir;

    use crate::{
        CaptureClockObservationV2, CaptureClockStateV2, CaptureConnectionObservationV2,
        CaptureExposureReferenceV2, CaptureGapLossDispositionV2, CaptureParserDispositionV2,
        CaptureResumeDispositionV2, CaptureResumeObservationV2, CaptureSequenceDispositionV2,
        CaptureTransportObservationV2,
    };

    use super::*;

    const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const HASH_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn registration() -> Result<CaptureFormatV2Registration, Box<dyn Error>> {
        Ok(CaptureFormatV2Registration::new(
            "format2-owner-fixture",
            CaptureRunExecutionContext::injected_local_fixture(
                EvidenceClass::SyntheticFaultInjection,
            )?,
            ProviderId::new("fixture-provider")?,
            EndpointId::new("fixture://local")?,
            HASH_A,
            HASH_B,
        )?)
    }

    fn live_registration() -> Result<CaptureFormatV2Registration, Box<dyn Error>> {
        Ok(CaptureFormatV2Registration::new(
            "format2-owner-live-shape",
            CaptureRunExecutionContext::registered_live(
                EvidenceClass::Prospective,
                "activation-fixture",
                HASH_A,
            )?,
            ProviderId::new("fixture-provider")?,
            EndpointId::new("seedlink3.1+plaintext://fixture.invalid:18000")?,
            HASH_B,
            HASH_C,
        )?)
    }

    fn limits(flush_interval_millis: u64) -> Result<CaptureFormatV2OwnerLimits, Box<dyn Error>> {
        Ok(CaptureFormatV2OwnerLimits::new(
            4_096,
            64 * 1024 * 1024,
            1024 * 1024,
            96 * 1024 * 1024,
            32 * 1024 * 1024,
            64,
            32 * 1024 * 1024,
            1,
            64 * 1024 * 1024,
            flush_interval_millis,
        )?)
    }

    fn record(
        ordinal: u64,
        payload: &[u8],
        evidence_class: EvidenceClass,
        endpoint: &str,
    ) -> Result<CaptureFormatV2Record, Box<dyn Error>> {
        let identity = RecordIdentity::new(
            ProviderId::new("fixture-provider")?,
            EndpointId::new(endpoint)?,
            TransportSessionId::new("fixture-session-1")?,
            SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
            RecordSequence::new(ordinal)?,
        );
        let metadata = RawRecordMetadata::new(
            identity,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                1_800_000_000_000_000_000_i64 + i64::try_from(ordinal)?,
            )?),
            MonotonicTimestamp::from_nanos(1_000 + ordinal),
            evidence_class,
        );
        let clock = CaptureClockObservationV2::new(CaptureClockStateV2::Valid, Some(4), Some(7))?;
        let resume =
            CaptureResumeObservationV2::new(CaptureResumeDispositionV2::NotRequested, None, None)?;
        let sequence = if ordinal == 1 {
            CaptureSequenceDispositionV2::First
        } else {
            CaptureSequenceDispositionV2::Contiguous
        };
        let transport = CaptureTransportObservationV2::new(
            CaptureConnectionObservationV2::new(1, 0)?,
            resume,
            sequence,
            CaptureGapLossDispositionV2::NoneObserved,
            CaptureParserDispositionV2::TransportFrameAcceptedOpaque,
            1,
            CaptureExposureReferenceV2::new(4 + ordinal, HASH_C)?,
        )?;
        Ok(CaptureFormatV2Record::new(
            ordinal,
            RawTransportRecord::new(metadata, payload.to_vec())?,
            clock,
            transport,
        )?)
    }

    struct OwnerFixture {
        _raw_dir: TempDir,
        _ledger_dir: TempDir,
        raw: Arc<FilesystemCaptureStorage>,
        ledger: Arc<FilesystemCaptureStorage>,
        owner: CaptureFormatV2IncrementalOwner,
    }

    fn owner_fixture(flush_interval_millis: u64) -> Result<OwnerFixture, Box<dyn Error>> {
        let raw_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let raw = Arc::new(FilesystemCaptureStorage::new(raw_dir.path())?);
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let owner_registration = CaptureFormatV2OwnerRegistration::new(
            registration()?,
            None,
            raw.storage_identity().ok_or("raw identity missing")?,
            ledger.storage_identity().ok_or("ledger identity missing")?,
            limits(flush_interval_millis)?,
        )?;
        let owner = CaptureFormatV2IncrementalOwner::start(
            owner_registration,
            raw.clone(),
            raw.clone(),
            raw.clone(),
            ledger.clone(),
            1_000_000,
        )?;
        Ok(OwnerFixture {
            _raw_dir: raw_dir,
            _ledger_dir: ledger_dir,
            raw,
            ledger,
            owner,
        })
    }

    #[test]
    fn policy_ceiling_fits_final_file_and_concurrent_temporary_bounds() -> Result<(), Box<dyn Error>>
    {
        let limits = limits(1_000)?;
        assert_eq!(limits.maximum_chunks(), 24);
        assert!(limits.worst_case_finalized_bytes() <= 96 * 1024 * 1024);
        assert!(limits.worst_case_concurrent_temporary_bytes() < 32 * 1024 * 1024);
        assert!(limits.maximum_file_count() > limits.maximum_chunks() * 2);
        assert!(
            CaptureFormatV2OwnerLimits::new(
                4_096,
                64 * 1024 * 1024,
                8 * 1024 * 1024 + 1,
                96 * 1024 * 1024,
                32 * 1024 * 1024,
                64,
                32 * 1024 * 1024,
                1,
                64 * 1024 * 1024,
                1_000,
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn incremental_receipts_map_to_verified_final_chunk_before_commit() -> Result<(), Box<dyn Error>>
    {
        let mut fixture = owner_fixture(1_000)?;
        assert_eq!(
            verify_capture_format_v2_owner_object_bytes(
                &fixture.owner.start_receipt().file_name,
                &fixture
                    .ledger
                    .read(&fixture.owner.start_receipt().file_name)?,
            )?,
            CaptureFormatV2OwnerObjectKind::Start
        );
        let first = fixture.owner.admit(
            record(
                1,
                b"first exact opaque frame",
                EvidenceClass::SyntheticFaultInjection,
                "fixture://local",
            )?,
            1_000_100,
        )?;
        assert!(first.acquisition_commits.is_empty());
        let temporary_name = fixture
            .raw
            .list_file_names()?
            .into_iter()
            .find(|name| name.ends_with(".tmp"))
            .ok_or("provisional object missing")?;
        let provisional = inspect_capture_format_v2_provisional_bytes(
            &temporary_name,
            &fixture.raw.read(&temporary_name)?,
            fixture
                .owner
                .registration()
                .limits()
                .maximum_staging_bytes(),
        )?;
        assert_eq!(
            provisional.status,
            CaptureFormatV2ProvisionalStatus::CompletePrefix
        );
        assert_eq!(provisional.receipts, vec![first.provisional.clone()]);

        let second = fixture.owner.admit(
            record(
                2,
                b"second exact opaque frame",
                EvidenceClass::SyntheticFaultInjection,
                "fixture://local",
            )?,
            1_000_200,
        )?;
        assert!(second.acquisition_commits.is_empty());
        let commits = fixture.owner.flush_explicit(1_000_300)?;
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].provisional, first.provisional);
        assert_eq!(commits[1].provisional, second.provisional);
        assert_eq!(commits[0].final_record.ingress_ordinal, 1);
        assert_eq!(commits[1].final_record.ingress_ordinal, 2);
        assert_eq!(commits[0].final_chunk, commits[1].final_chunk);
        let commit_bytes = fixture
            .ledger
            .read(&commits[0].ownership_commit.file_name)?;
        assert_eq!(
            verify_capture_format_v2_owner_object_bytes(
                &commits[0].ownership_commit.file_name,
                &commit_bytes,
            )?,
            CaptureFormatV2OwnerObjectKind::ChunkCommit
        );
        let mut shortened: StoredOwnerChunkCommit =
            parse_canonical(&commit_bytes, "format-2 owner chunk commit")?;
        shortened
            .mappings
            .last_mut()
            .ok_or("chunk mapping absent")?
            .frame_size_bytes -= 1;
        assert!(
            verify_capture_format_v2_owner_object_bytes(
                &commits[0].ownership_commit.file_name,
                &canonical_bytes(&shortened, "format-2 owner chunk commit")?,
            )
            .is_err()
        );
        assert!(
            fixture
                .raw
                .list_file_names()?
                .iter()
                .all(|name| !name.ends_with(".tmp"))
        );

        let finalization = fixture.owner.finalize_normal(1_000_400)?;
        assert_eq!(finalization.record_count, 2);
        assert_eq!(finalization.chunk_count, 1);
        assert_eq!(
            verify_capture_format_v2_owner_object_bytes(
                &finalization.final_receipt.file_name,
                &fixture.ledger.read(&finalization.final_receipt.file_name)?,
            )?,
            CaptureFormatV2OwnerObjectKind::Final
        );
        let inspection = inspect_capture_format_v2_owner(
            fixture.ledger.as_ref(),
            fixture.raw.as_ref(),
            fixture.raw.as_ref(),
            &finalization.start.file_name,
        )?;
        assert_eq!(
            inspection.status,
            CaptureFormatV2OwnerInspectionStatus::FinalizedNormal
        );
        assert_eq!(inspection.committed_records, 2);
        assert_eq!(inspection.verified_finalized_raw_objects, 2);
        Ok(())
    }

    #[test]
    fn monotonic_deadline_flushes_a_quiet_open_chunk() -> Result<(), Box<dyn Error>> {
        let mut fixture = owner_fixture(1)?;
        fixture.owner.admit(
            record(
                1,
                b"deadline frame",
                EvidenceClass::SyntheticFaultInjection,
                "fixture://local",
            )?,
            1_000_000,
        )?;
        assert!(fixture.owner.poll_flush(1_999_999)?.is_empty());
        let commits = fixture.owner.poll_flush(2_000_000)?;
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].final_record.ingress_ordinal, 1);
        Ok(())
    }

    #[test]
    fn maximum_record_chunk_auto_flushes_within_owner_object_bound() -> Result<(), Box<dyn Error>> {
        let mut fixture = owner_fixture(1_000)?;
        let mut final_commits = Vec::new();
        for ordinal in 1..=u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK)? {
            let outcome = fixture.owner.admit(
                record(
                    ordinal,
                    &[u8::try_from(ordinal % 251)?],
                    EvidenceClass::SyntheticFaultInjection,
                    "fixture://local",
                )?,
                1_000_000 + ordinal,
            )?;
            if !outcome.acquisition_commits.is_empty() {
                final_commits = outcome.acquisition_commits;
            }
        }
        assert_eq!(final_commits.len(), MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK);
        let commit = &final_commits[0].ownership_commit;
        assert!(usize::try_from(commit.bytes)? <= MAX_OWNER_OBJECT_BYTES);
        assert_eq!(
            fixture.ledger.read(&commit.file_name)?.len(),
            usize::try_from(commit.bytes)?
        );
        let finalization = fixture.owner.finalize_normal(2_000_000)?;
        assert_eq!(
            finalization.record_count,
            u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK)?
        );
        Ok(())
    }

    #[test]
    fn abrupt_exit_inspection_preserves_complete_prefix_and_partial_tail()
    -> Result<(), Box<dyn Error>> {
        let mut fixture = owner_fixture(1_000)?;
        let start_file = fixture.owner.start_receipt().file_name.clone();
        fixture.owner.admit(
            record(
                1,
                b"durable before abrupt exit",
                EvidenceClass::SyntheticFaultInjection,
                "fixture://local",
            )?,
            1_000_100,
        )?;
        let provisional_file = fixture
            .raw
            .list_file_names()?
            .into_iter()
            .find(|name| name.ends_with(".tmp"))
            .ok_or("provisional object missing")?;
        drop(fixture.owner);
        let mut file = OpenOptions::new()
            .append(true)
            .open(fixture.raw.root().join(&provisional_file))?;
        file.write_all(&[0x00, 0x01, 0x02])?;
        file.sync_all()?;
        let inspection = inspect_capture_format_v2_owner(
            fixture.ledger.as_ref(),
            fixture.raw.as_ref(),
            fixture.raw.as_ref(),
            &start_file,
        )?;
        assert_eq!(
            inspection.status,
            CaptureFormatV2OwnerInspectionStatus::RecoveryRequired
        );
        assert_eq!(inspection.provisional_objects.len(), 1);
        assert_eq!(
            inspection.provisional_objects[0].status,
            CaptureFormatV2ProvisionalStatus::PartialTail
        );
        assert_eq!(inspection.provisional_objects[0].complete_record_count, 1);
        assert_eq!(inspection.provisional_objects[0].partial_tail_bytes, 3);
        assert!(fixture.raw.root().join(provisional_file).exists());
        Ok(())
    }

    #[test]
    fn recovery_inspection_preserves_and_classifies_corrupt_temporary_object()
    -> Result<(), Box<dyn Error>> {
        let fixture = owner_fixture(1_000)?;
        let start_file = fixture.owner.start_receipt().file_name.clone();
        let corrupt_file = ".eew-capture-corrupt.tmp";
        fs::write(
            fixture.raw.root().join(corrupt_file),
            b"not a provisional object",
        )?;
        drop(fixture.owner);

        let inspection = inspect_capture_format_v2_owner(
            fixture.ledger.as_ref(),
            fixture.raw.as_ref(),
            fixture.raw.as_ref(),
            &start_file,
        )?;
        assert_eq!(
            inspection.status,
            CaptureFormatV2OwnerInspectionStatus::RecoveryRequired
        );
        assert!(inspection.provisional_objects.is_empty());
        assert_eq!(inspection.unrecognized_or_corrupt_temporary_objects, 1);
        assert!(fixture.raw.root().join(corrupt_file).exists());
        Ok(())
    }

    #[derive(Clone)]
    struct FailingImmutableStorage {
        inner: Arc<FilesystemCaptureStorage>,
        writes: Arc<AtomicUsize>,
        fail_at: usize,
    }

    impl CaptureStorage for FailingImmutableStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            self.inner.storage_identity()
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            let ordinal = self.writes.fetch_add(1, Ordering::SeqCst);
            if ordinal == self.fail_at {
                return Err(CaptureError::StorageFailure {
                    operation: "injected_owner_write",
                    message: "registered injected failure".to_owned(),
                });
            }
            self.inner.write_immutable(file_name, bytes)
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.inner.list_file_names()
        }
    }

    #[test]
    fn final_raw_write_failure_preserves_provisional_and_returns_no_commit()
    -> Result<(), Box<dyn Error>> {
        let raw_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let raw = Arc::new(FilesystemCaptureStorage::new(raw_dir.path())?);
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let failing_raw = Arc::new(FailingImmutableStorage {
            inner: raw.clone(),
            writes: Arc::new(AtomicUsize::new(0)),
            fail_at: 0,
        });
        let owner_registration = CaptureFormatV2OwnerRegistration::new(
            registration()?,
            None,
            raw.storage_identity().ok_or("raw identity missing")?,
            ledger.storage_identity().ok_or("ledger identity missing")?,
            limits(1_000)?,
        )?;
        let mut owner = CaptureFormatV2IncrementalOwner::start(
            owner_registration,
            failing_raw,
            raw.clone(),
            raw.clone(),
            ledger.clone(),
            1_000_000,
        )?;
        let start_file = owner.start_receipt().file_name.clone();
        owner.admit(
            record(
                1,
                b"must remain provisional",
                EvidenceClass::SyntheticFaultInjection,
                "fixture://local",
            )?,
            1_000_100,
        )?;
        assert!(owner.flush_explicit(1_000_200).is_err());
        assert!(matches!(
            owner.flush_explicit(1_000_300),
            Err(CaptureFormatV2OwnerError::Poisoned)
        ));
        let inspection = inspect_capture_format_v2_owner(
            ledger.as_ref(),
            raw.as_ref(),
            raw.as_ref(),
            &start_file,
        )?;
        assert_eq!(inspection.provisional_objects.len(), 1);
        assert_eq!(inspection.unreferenced_finalized_objects, 0);
        Ok(())
    }

    #[test]
    fn owner_commit_failure_leaves_verified_final_raw_unreferenced_and_no_commit()
    -> Result<(), Box<dyn Error>> {
        let raw_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let raw = Arc::new(FilesystemCaptureStorage::new(raw_dir.path())?);
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let failing_ledger = Arc::new(FailingImmutableStorage {
            inner: ledger.clone(),
            writes: Arc::new(AtomicUsize::new(0)),
            fail_at: 1,
        });
        let owner_registration = CaptureFormatV2OwnerRegistration::new(
            registration()?,
            None,
            raw.storage_identity().ok_or("raw identity missing")?,
            ledger.storage_identity().ok_or("ledger identity missing")?,
            limits(1_000)?,
        )?;
        let mut owner = CaptureFormatV2IncrementalOwner::start(
            owner_registration,
            raw.clone(),
            raw.clone(),
            raw.clone(),
            failing_ledger,
            1_000_000,
        )?;
        let start_file = owner.start_receipt().file_name.clone();
        owner.admit(
            record(
                1,
                b"final raw without owner commit",
                EvidenceClass::SyntheticFaultInjection,
                "fixture://local",
            )?,
            1_000_100,
        )?;
        assert!(owner.flush_explicit(1_000_200).is_err());
        let inspection = inspect_capture_format_v2_owner(
            ledger.as_ref(),
            raw.as_ref(),
            raw.as_ref(),
            &start_file,
        )?;
        assert_eq!(inspection.provisional_objects.len(), 0);
        assert_eq!(inspection.unreferenced_finalized_objects, 2);
        assert_eq!(
            inspection.status,
            CaptureFormatV2OwnerInspectionStatus::RecoveryRequired
        );
        Ok(())
    }

    #[test]
    fn capacity_inventory_drift_stops_before_new_provisional_admission()
    -> Result<(), Box<dyn Error>> {
        let mut fixture = owner_fixture(1_000)?;
        fixture.raw.write_immutable("unknown.bin", b"unknown")?;
        assert!(matches!(
            fixture.owner.admit(
                record(
                    1,
                    b"not admitted",
                    EvidenceClass::SyntheticFaultInjection,
                    "fixture://local",
                )?,
                1_000_100,
            ),
            Err(CaptureFormatV2OwnerError::RecoveryRequired)
        ));
        assert_eq!(fixture.raw.list_file_names()?, vec!["unknown.bin"]);
        Ok(())
    }

    #[test]
    fn exact_inventory_rejects_same_size_finalized_object_substitution()
    -> Result<(), Box<dyn Error>> {
        let mut fixture = owner_fixture(1_000)?;
        fixture.owner.admit(
            record(
                1,
                b"first owned record",
                EvidenceClass::SyntheticFaultInjection,
                "fixture://local",
            )?,
            1_000_100,
        )?;
        fixture.owner.flush_explicit(1_000_200)?;
        let replaced_name = fixture
            .raw
            .list_file_names()?
            .into_iter()
            .next()
            .ok_or("finalized raw object absent")?;
        let replaced_path = fixture.raw.root().join(&replaced_name);
        let replaced_bytes = fs::metadata(&replaced_path)?.len();
        fs::remove_file(replaced_path)?;
        fs::write(
            fixture.raw.root().join("same-size-foreign.bin"),
            vec![0_u8; usize::try_from(replaced_bytes)?],
        )?;

        assert!(matches!(
            fixture.owner.admit(
                record(
                    2,
                    b"must not be admitted",
                    EvidenceClass::SyntheticFaultInjection,
                    "fixture://local",
                )?,
                1_000_300,
            ),
            Err(CaptureFormatV2OwnerError::RecoveryRequired)
        ));
        Ok(())
    }

    #[test]
    fn registered_live_shape_requires_control_binding_but_constructs_no_provider()
    -> Result<(), Box<dyn Error>> {
        let raw_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let raw = Arc::new(FilesystemCaptureStorage::new(raw_dir.path())?);
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        assert!(
            CaptureFormatV2OwnerRegistration::new(
                live_registration()?,
                None,
                raw.storage_identity().ok_or("raw identity missing")?,
                ledger.storage_identity().ok_or("ledger identity missing")?,
                limits(1_000)?,
            )
            .is_err()
        );
        let owner_registration = CaptureFormatV2OwnerRegistration::new(
            live_registration()?,
            Some(("control-fixture".to_owned(), HASH_C.to_owned())),
            raw.storage_identity().ok_or("raw identity missing")?,
            ledger.storage_identity().ok_or("ledger identity missing")?,
            limits(1_000)?,
        )?;
        let mut owner = CaptureFormatV2IncrementalOwner::start(
            owner_registration,
            raw.clone(),
            raw.clone(),
            raw.clone(),
            ledger.clone(),
            1_000_000,
        )?;
        let finalization = owner.finalize_normal(1_000_100)?;
        assert!(finalization.provider_contacted);
        assert_eq!(finalization.record_count, 0);
        assert!(raw.list_file_names()?.is_empty());
        Ok(())
    }

    #[test]
    fn frame_codec_round_trip_is_the_exact_closed_chunk_frame() -> Result<(), Box<dyn Error>> {
        let registration = registration()?;
        let record = record(
            1,
            b"canonical frame",
            EvidenceClass::SyntheticFaultInjection,
            "fixture://local",
        )?;
        let encoded = encode_capture_format_v2_record_frame(&registration, &record)?;
        let (decoded, receipt) =
            decode_capture_format_v2_record_frame(&registration, 1, encoded.bytes())?;
        assert_eq!(decoded, record);
        assert_eq!(&receipt, encoded.receipt());
        Ok(())
    }
}
