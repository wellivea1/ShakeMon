use std::{collections::BTreeSet, sync::Arc};

use serde::{Deserialize, Serialize};

use eew_domain::{ContentHash, RawTransportRecord};

use crate::{
    CAPTURE_FORMAT_VERSION, CaptureError, CaptureFormatV1StorageBudget, CaptureStorage,
    decode_envelope, encode_envelope, envelope::sha256,
};

/// The only manifest schema version currently supported.
pub const MANIFEST_FORMAT_VERSION: u16 = 1;

/// Maximum serialized manifest length accepted by format 1 (64 KiB).
pub const MAX_CAPTURE_MANIFEST_BYTES: usize = 64 * 1024;

const CHUNK_SUFFIX: &str = ".eewc";
const MANIFEST_SUFFIX: &str = ".manifest.json";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ManifestV1 {
    manifest_format_version: u16,
    capture_format_version: u16,
    record_id: String,
    chunk_id: String,
    chunk_file: String,
    chunk_size_bytes: u64,
    payload_sha256: String,
    payload_size_bytes: u64,
}

#[derive(Deserialize)]
struct ManifestVersionProbe {
    manifest_format_version: u16,
}

/// Deterministic result of committing one record and its manifest.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureReceipt {
    /// Version of this machine-readable result schema.
    pub result_schema_version: &'static str,
    /// Synthetic fixture or other evidence classification.
    pub evidence_class: &'static str,
    /// Record identity SHA-256.
    pub record_id: String,
    /// Complete chunk SHA-256.
    pub chunk_id: String,
    /// Exact payload SHA-256.
    pub payload_sha256: String,
    /// Canonical manifest SHA-256.
    pub manifest_sha256: String,
    /// Immutable chunk file name, never an absolute machine path.
    pub chunk_file: String,
    /// Immutable manifest file name, never an absolute machine path.
    pub manifest_file: String,
    /// Exact payload byte count.
    pub payload_size_bytes: u64,
}

/// Exact value-free final-object plan for one format-1 capture record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureFormatV1ObjectPlan {
    record_id: String,
    chunk_id: String,
    payload_sha256: String,
    manifest_sha256: String,
    chunk_file: String,
    manifest_file: String,
    payload_size_bytes: u64,
    chunk_size_bytes: u64,
    manifest_size_bytes: u64,
    storage_budget: CaptureFormatV1StorageBudget,
}

impl CaptureFormatV1ObjectPlan {
    /// Prepares the exact object identities and sizes through the writer's own
    /// canonical envelope/manifest path without retaining any raw bytes.
    pub fn for_record(record: &RawTransportRecord) -> Result<Self, CaptureError> {
        Ok(prepare_capture(record)?.plan)
    }

    /// Record identity SHA-256.
    #[must_use]
    pub fn record_id(&self) -> &str {
        &self.record_id
    }

    /// Complete envelope SHA-256 and chunk stem.
    #[must_use]
    pub fn chunk_id(&self) -> &str {
        &self.chunk_id
    }

    /// Exact original payload SHA-256.
    #[must_use]
    pub fn payload_sha256(&self) -> &str {
        &self.payload_sha256
    }

    /// Canonical manifest SHA-256.
    #[must_use]
    pub fn manifest_sha256(&self) -> &str {
        &self.manifest_sha256
    }

    /// Planned immutable chunk filename.
    #[must_use]
    pub fn chunk_file(&self) -> &str {
        &self.chunk_file
    }

    /// Planned immutable manifest filename.
    #[must_use]
    pub fn manifest_file(&self) -> &str {
        &self.manifest_file
    }

    /// Exact original payload byte count.
    #[must_use]
    pub const fn payload_size_bytes(&self) -> u64 {
        self.payload_size_bytes
    }

    /// Exact encoded chunk byte count.
    #[must_use]
    pub const fn chunk_size_bytes(&self) -> u64 {
        self.chunk_size_bytes
    }

    /// Exact canonical manifest byte count.
    #[must_use]
    pub const fn manifest_size_bytes(&self) -> u64 {
        self.manifest_size_bytes
    }

    /// Conservative registered format-1 budget for this payload length.
    #[must_use]
    pub const fn storage_budget(&self) -> CaptureFormatV1StorageBudget {
        self.storage_budget
    }

    /// Checks every released receipt identity produced by this exact plan.
    #[must_use]
    pub fn matches_receipt(&self, receipt: &CaptureReceipt) -> bool {
        receipt.result_schema_version == "eew.capture.receipt/1"
            && receipt.record_id == self.record_id
            && receipt.chunk_id == self.chunk_id
            && receipt.payload_sha256 == self.payload_sha256
            && receipt.manifest_sha256 == self.manifest_sha256
            && receipt.chunk_file == self.chunk_file
            && receipt.manifest_file == self.manifest_file
            && receipt.payload_size_bytes == self.payload_size_bytes
    }
}

struct PreparedCapture {
    encoded: crate::envelope::EncodedEnvelope,
    manifest_bytes: Vec<u8>,
    plan: CaptureFormatV1ObjectPlan,
}

/// A fully verified manifest, envelope, and exact payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedCapture {
    receipt: CaptureReceipt,
    record: RawTransportRecord,
}

impl VerifiedCapture {
    /// Returns the stable verification summary.
    #[must_use]
    pub const fn receipt(&self) -> &CaptureReceipt {
        &self.receipt
    }

    /// Returns the exact reconstructed record.
    #[must_use]
    pub const fn record(&self) -> &RawTransportRecord {
        &self.record
    }
}

/// Single-record immutable capture writer using a narrow storage seam.
#[derive(Clone)]
pub struct CaptureWriter {
    storage: Arc<dyn CaptureStorage>,
}

impl CaptureWriter {
    /// Constructs a writer with explicit storage ownership.
    #[must_use]
    pub fn new(storage: Arc<dyn CaptureStorage>) -> Self {
        Self { storage }
    }

    /// Encodes, atomically finalizes, and reads back one fully verified record.
    pub fn capture(&self, record: &RawTransportRecord) -> Result<CaptureReceipt, CaptureError> {
        let prepared = prepare_capture(record)?;
        let plan = &prepared.plan;

        if let Some(existing) = self.storage.read_optional(plan.manifest_file())? {
            return classify_existing_manifest(&existing, plan.record_id(), plan.payload_sha256());
        }

        self.storage
            .write_immutable(plan.chunk_file(), prepared.encoded.bytes())?;
        match self
            .storage
            .write_immutable(plan.manifest_file(), &prepared.manifest_bytes)
        {
            Ok(()) => {}
            Err(CaptureError::ImmutableObjectExists { .. }) => {
                if let Some(existing) = self.storage.read_optional(plan.manifest_file())? {
                    return classify_existing_manifest(
                        &existing,
                        plan.record_id(),
                        plan.payload_sha256(),
                    );
                }
                return Err(CaptureError::StorageFailure {
                    operation: "finalize_manifest",
                    message: "manifest collision could not be read back".to_owned(),
                });
            }
            Err(error) => return Err(error),
        }

        let verified = verify_manifest_file(self.storage.as_ref(), plan.manifest_file())?;
        let receipt = verified.receipt().clone();
        if !plan.matches_receipt(&receipt) {
            return Err(CaptureError::FieldMismatch {
                field: "prepared_capture_receipt",
                expected: plan.record_id().to_owned(),
                observed: receipt.record_id,
            });
        }

        tracing::info!(
            component = "capture",
            provider = record.metadata().identity().provider().as_str(),
            endpoint = record.metadata().identity().endpoint().as_str(),
            session = record.metadata().identity().session().as_str(),
            source_identifier = record.metadata().identity().source().original(),
            sequence = record.metadata().identity().sequence().get(),
            evidence_class = evidence_class_name(record.metadata().evidence_class()),
            format_version = CAPTURE_FORMAT_VERSION,
            chunk_identifier = plan.chunk_id(),
            "immutable transport record captured and read back"
        );

        Ok(receipt)
    }
}

fn prepare_capture(record: &RawTransportRecord) -> Result<PreparedCapture, CaptureError> {
    let encoded = encode_envelope(record)?;
    let record_id = encoded.record_id().to_hex();
    let payload_sha256 = encoded.payload_hash().to_hex();
    let chunk_id = encoded.chunk_id().to_hex();
    let chunk_file = format!("{chunk_id}{CHUNK_SUFFIX}");
    let manifest_file = format!("{record_id}{MANIFEST_SUFFIX}");
    let chunk_size_bytes =
        u64::try_from(encoded.bytes().len()).map_err(|_| CaptureError::MalformedLength {
            reason: "chunk length does not fit an unsigned 64-bit manifest field",
        })?;
    let payload_size_bytes =
        u64::try_from(record.payload().len()).map_err(|_| CaptureError::MalformedLength {
            reason: "payload length does not fit an unsigned 64-bit manifest field",
        })?;
    let manifest = ManifestV1 {
        manifest_format_version: MANIFEST_FORMAT_VERSION,
        capture_format_version: CAPTURE_FORMAT_VERSION,
        record_id: record_id.clone(),
        chunk_id: chunk_id.clone(),
        chunk_file: chunk_file.clone(),
        chunk_size_bytes,
        payload_sha256: payload_sha256.clone(),
        payload_size_bytes,
    };
    let manifest_bytes =
        serde_json::to_vec(&manifest).map_err(|source| CaptureError::JsonEncode {
            kind: "capture manifest",
            source,
        })?;
    let manifest_size_bytes =
        u64::try_from(manifest_bytes.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "manifest length does not fit an unsigned 64-bit plan field",
        })?;
    let storage_budget = CaptureFormatV1StorageBudget::for_payload_bytes(record.payload().len())?;
    let plan = CaptureFormatV1ObjectPlan {
        record_id,
        chunk_id,
        payload_sha256,
        manifest_sha256: sha256(&manifest_bytes).to_hex(),
        chunk_file,
        manifest_file,
        payload_size_bytes,
        chunk_size_bytes,
        manifest_size_bytes,
        storage_budget,
    };
    Ok(PreparedCapture {
        encoded,
        manifest_bytes,
        plan,
    })
}

/// Verifies every manifest and rejects temporary or orphaned capture objects.
pub fn verify_capture_directory(
    storage: &dyn CaptureStorage,
) -> Result<Vec<VerifiedCapture>, CaptureError> {
    verify_capture_directory_bounded(storage, usize::MAX)
}

/// Verifies a directory only when its manifest count fits the caller's bound.
///
/// The count check occurs before any manifest-referenced chunk payload is read.
pub fn verify_capture_directory_bounded(
    storage: &dyn CaptureStorage,
    max_records: usize,
) -> Result<Vec<VerifiedCapture>, CaptureError> {
    verify_capture_directory_bounded_with_progress(storage, max_records, || {})
}

/// Verifies a bounded directory and reports each verified record as progress.
/// The returned records are usable only after all inventory checks succeed.
pub fn verify_capture_directory_bounded_with_progress(
    storage: &dyn CaptureStorage,
    max_records: usize,
    mut record_verified: impl FnMut(),
) -> Result<Vec<VerifiedCapture>, CaptureError> {
    let mut verified = Vec::new();
    visit_capture_directory(storage, max_records, |record| {
        verified.push(record);
        record_verified();
    })?;
    verified.sort_by(|left, right| left.receipt().record_id.cmp(&right.receipt().record_id));
    Ok(verified)
}

/// Verifies the same bounded directory while retaining only the verified count.
pub fn verify_capture_directory_count_bounded(
    storage: &dyn CaptureStorage,
    max_records: usize,
) -> Result<usize, CaptureError> {
    verify_capture_directory_count_bounded_with_progress(storage, max_records, || {})
}

/// Verifies a bounded directory and reports progress after each verified record.
/// Only the returned result confirms the entire directory, including orphan checks.
pub fn verify_capture_directory_count_bounded_with_progress(
    storage: &dyn CaptureStorage,
    max_records: usize,
    mut record_verified: impl FnMut(),
) -> Result<usize, CaptureError> {
    visit_capture_directory(storage, max_records, |_| record_verified())
}

/// Verifies a bounded directory using at most four scoped readers. Each lane
/// uses the normal manifest checker and discards payload bytes after checking.
/// Progress may be observed from any lane. Only the terminal result confirms
/// the whole inventory, including temporary and orphan checks.
pub fn verify_capture_directory_count_concurrent_with_progress(
    storage: &dyn CaptureStorage,
    max_records: usize,
    record_verified: impl Fn() + Sync,
) -> Result<usize, CaptureError> {
    const READERS: usize = 4;

    let names = capture_directory_names(storage, max_records)?;
    let (manifests, mut chunks) = capture_directory_inventory(&names, max_records)?;
    let count = manifests.len();
    if count < READERS {
        for name in manifests {
            let verified = verify_manifest_file(storage, name)?;
            chunks.remove(verified.receipt().chunk_file.as_str());
            record_verified();
        }
    } else {
        std::thread::scope(|scope| -> Result<(), CaptureError> {
            let mut workers = Vec::with_capacity(READERS);
            for partition in manifests.chunks(count.div_ceil(READERS)) {
                let report = &record_verified;
                let handle = std::thread::Builder::new()
                    .name("capture-read-back-lane".to_owned())
                    .spawn_scoped(scope, move || -> Result<Vec<String>, CaptureError> {
                        let mut verified_chunks = Vec::with_capacity(partition.len());
                        for name in partition {
                            let verified = verify_manifest_file(storage, name)?;
                            verified_chunks.push(verified.receipt().chunk_file.clone());
                            report();
                        }
                        Ok(verified_chunks)
                    })
                    .map_err(|source| {
                        CaptureError::io("start_capture_read_back", "capture directory", source)
                    })?;
                workers.push(handle);
            }
            // Join every worker before returning. A failed lane cannot leave
            // this count confirmed, and completion never drops storage that
            // another lane still borrows.
            let mut failure = None;
            for worker in workers {
                match worker.join() {
                    Ok(Ok(verified_chunks)) => {
                        for name in verified_chunks {
                            chunks.remove(name.as_str());
                        }
                    }
                    Ok(Err(error)) => {
                        failure.get_or_insert(error);
                    }
                    Err(_) => {
                        failure.get_or_insert_with(|| CaptureError::StorageFailure {
                            operation: "join_capture_read_back",
                            message: "capture read-back verifier panicked".to_owned(),
                        });
                    }
                }
            }
            failure.map_or(Ok(()), Err)
        })?;
    }
    reject_orphan_chunks(&chunks)?;
    Ok(count)
}

fn visit_capture_directory(
    storage: &dyn CaptureStorage,
    max_records: usize,
    mut visit: impl FnMut(VerifiedCapture),
) -> Result<usize, CaptureError> {
    let names = capture_directory_names(storage, max_records)?;
    let (manifests, mut chunks) = capture_directory_inventory(&names, max_records)?;
    let count = manifests.len();
    for manifest in manifests {
        let capture = verify_manifest_file(storage, manifest)?;
        chunks.remove(capture.receipt().chunk_file.as_str());
        visit(capture);
    }
    reject_orphan_chunks(&chunks)?;
    Ok(count)
}

fn capture_directory_names(
    storage: &dyn CaptureStorage,
    max_records: usize,
) -> Result<Vec<String>, CaptureError> {
    if max_records == 0 {
        return Err(CaptureError::InvalidVerificationLimit);
    }
    storage.list_file_names()
}

fn capture_directory_inventory(
    names: &[String],
    max_records: usize,
) -> Result<(Vec<&str>, BTreeSet<&str>), CaptureError> {
    if let Some(name) = names
        .iter()
        .find(|name| name.starts_with(".eew-capture-") && name.ends_with(".tmp"))
    {
        return Err(CaptureError::IncompleteTemporaryWrite {
            file_name: name.clone(),
        });
    }
    let manifests = names
        .iter()
        .map(String::as_str)
        .filter(|name| name.ends_with(MANIFEST_SUFFIX));
    let count = manifests.clone().count();
    if count > max_records {
        return Err(CaptureError::CaptureDirectoryLimitExceeded {
            observed: count,
            maximum: max_records,
        });
    }
    Ok((
        manifests.collect(),
        names
            .iter()
            .map(String::as_str)
            .filter(|name| name.ends_with(CHUNK_SUFFIX))
            .collect(),
    ))
}

fn reject_orphan_chunks(chunks: &BTreeSet<&str>) -> Result<(), CaptureError> {
    if let Some(chunk) = chunks.first() {
        return Err(CaptureError::OrphanChunk {
            file_name: (*chunk).to_owned(),
        });
    }
    Ok(())
}

/// Verifies one versioned manifest and its referenced chunk.
pub fn verify_manifest_file(
    storage: &dyn CaptureStorage,
    manifest_file: &str,
) -> Result<VerifiedCapture, CaptureError> {
    validate_manifest_file_name(manifest_file)?;
    let manifest_bytes = storage.read(manifest_file)?;
    let manifest = parse_manifest_bytes(manifest_file, &manifest_bytes)?;
    let chunk_file = manifest.chunk_file.clone();
    let chunk_bytes = storage
        .read_optional(&chunk_file)?
        .ok_or(CaptureError::MissingChunk {
            file_name: chunk_file,
        })?;
    verify_parsed_manifest(manifest_file, &manifest_bytes, manifest, &chunk_bytes)
}

/// Verifies untrusted format-1 manifest and referenced chunk bytes.
///
/// This is the storage-independent reader boundary. Callers that need missing-
/// object classification should use [`verify_manifest_file`], which resolves the
/// chunk named by the validated manifest before delegating to the same checks.
pub fn verify_manifest_bytes(
    manifest_file: &str,
    manifest_bytes: &[u8],
    chunk_bytes: &[u8],
) -> Result<VerifiedCapture, CaptureError> {
    let manifest = parse_manifest_bytes(manifest_file, manifest_bytes)?;
    verify_parsed_manifest(manifest_file, manifest_bytes, manifest, chunk_bytes)
}

fn parse_manifest_bytes(
    manifest_file: &str,
    manifest_bytes: &[u8],
) -> Result<ManifestV1, CaptureError> {
    validate_manifest_file_name(manifest_file)?;
    if manifest_bytes.len() > MAX_CAPTURE_MANIFEST_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "manifest exceeds the 64 KiB limit",
        });
    }
    let probe: ManifestVersionProbe =
        serde_json::from_slice(manifest_bytes).map_err(|source| CaptureError::JsonParse {
            kind: "capture manifest version",
            source,
        })?;
    if probe.manifest_format_version != MANIFEST_FORMAT_VERSION {
        return Err(CaptureError::UnsupportedVersion {
            kind: "capture manifest",
            found: probe.manifest_format_version,
            supported: MANIFEST_FORMAT_VERSION,
        });
    }
    let manifest: ManifestV1 =
        serde_json::from_slice(manifest_bytes).map_err(|source| CaptureError::JsonParse {
            kind: "capture manifest",
            source,
        })?;
    if manifest.capture_format_version != CAPTURE_FORMAT_VERSION {
        return Err(CaptureError::UnsupportedVersion {
            kind: "capture envelope",
            found: manifest.capture_format_version,
            supported: CAPTURE_FORMAT_VERSION,
        });
    }
    let record_id = ContentHash::from_hex(&manifest.record_id)?;
    let expected_manifest_file = format!("{}{MANIFEST_SUFFIX}", record_id.to_hex());
    compare_field("manifest_file", &expected_manifest_file, manifest_file)?;
    let chunk_id = ContentHash::from_hex(&manifest.chunk_id)?;
    let expected_chunk_file = format!("{}{CHUNK_SUFFIX}", chunk_id.to_hex());
    compare_field("chunk_file", &expected_chunk_file, &manifest.chunk_file)?;
    let _payload_hash = ContentHash::from_hex(&manifest.payload_sha256)?;
    Ok(manifest)
}

fn validate_manifest_file_name(manifest_file: &str) -> Result<(), CaptureError> {
    if !manifest_file.ends_with(MANIFEST_SUFFIX) {
        return Err(CaptureError::InvalidFileName {
            name: manifest_file.to_owned(),
        });
    }
    Ok(())
}

fn verify_parsed_manifest(
    manifest_file: &str,
    manifest_bytes: &[u8],
    manifest: ManifestV1,
    chunk_bytes: &[u8],
) -> Result<VerifiedCapture, CaptureError> {
    let chunk_size =
        u64::try_from(chunk_bytes.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "chunk length does not fit an unsigned 64-bit manifest field",
        })?;
    compare_field(
        "chunk_size_bytes",
        &manifest.chunk_size_bytes.to_string(),
        &chunk_size.to_string(),
    )?;
    let chunk_hash = sha256(chunk_bytes);
    let expected_chunk_hash = ContentHash::from_hex(&manifest.chunk_id)?;
    if chunk_hash != expected_chunk_hash {
        return Err(CaptureError::HashMismatch {
            object: "chunk",
            expected: expected_chunk_hash.to_hex(),
            observed: chunk_hash.to_hex(),
        });
    }

    let decoded = decode_envelope(chunk_bytes)?;
    compare_field(
        "record_id",
        &manifest.record_id,
        &decoded.record_id().to_hex(),
    )?;
    compare_field(
        "payload_sha256",
        &manifest.payload_sha256,
        &decoded.payload_hash().to_hex(),
    )?;
    let payload_size = u64::try_from(decoded.record().payload().len()).map_err(|_| {
        CaptureError::MalformedLength {
            reason: "payload length does not fit an unsigned 64-bit manifest field",
        }
    })?;
    compare_field(
        "payload_size_bytes",
        &manifest.payload_size_bytes.to_string(),
        &payload_size.to_string(),
    )?;
    let receipt = CaptureReceipt {
        result_schema_version: "eew.capture.receipt/1",
        evidence_class: evidence_class_name(decoded.record().metadata().evidence_class()),
        record_id: manifest.record_id,
        chunk_id: manifest.chunk_id,
        payload_sha256: manifest.payload_sha256,
        manifest_sha256: sha256(manifest_bytes).to_hex(),
        chunk_file: manifest.chunk_file,
        manifest_file: manifest_file.to_owned(),
        payload_size_bytes: manifest.payload_size_bytes,
    };
    Ok(VerifiedCapture {
        receipt,
        record: decoded.into_record(),
    })
}

fn classify_existing_manifest(
    bytes: &[u8],
    record_id: &str,
    new_payload_hash: &str,
) -> Result<CaptureReceipt, CaptureError> {
    let manifest: ManifestV1 =
        serde_json::from_slice(bytes).map_err(|source| CaptureError::JsonParse {
            kind: "existing capture manifest",
            source,
        })?;
    if manifest.record_id != record_id {
        return Err(CaptureError::FieldMismatch {
            field: "record_id",
            expected: record_id.to_owned(),
            observed: manifest.record_id,
        });
    }
    if manifest.payload_sha256 == new_payload_hash {
        Err(CaptureError::DuplicateRecord {
            record_id: record_id.to_owned(),
        })
    } else {
        Err(CaptureError::IdentityConflict {
            record_id: record_id.to_owned(),
            existing_payload_hash: manifest.payload_sha256,
            new_payload_hash: new_payload_hash.to_owned(),
        })
    }
}

fn compare_field(field: &'static str, expected: &str, observed: &str) -> Result<(), CaptureError> {
    if expected == observed {
        Ok(())
    } else {
        Err(CaptureError::FieldMismatch {
            field,
            expected: expected.to_owned(),
            observed: observed.to_owned(),
        })
    }
}

const fn evidence_class_name(value: eew_domain::EvidenceClass) -> &'static str {
    match value {
        eew_domain::EvidenceClass::Prospective => "prospective",
        eew_domain::EvidenceClass::CapturedLatencyReplay => "captured_latency_replay",
        eew_domain::EvidenceClass::ModeledLatencyReplay => "modeled_latency_replay",
        eew_domain::EvidenceClass::HistoricalScientificReplay => "historical_scientific_replay",
        eew_domain::EvidenceClass::SyntheticFaultInjection => "synthetic_fault_injection",
        eew_domain::EvidenceClass::ComponentOnly => "component_only",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tempfile::TempDir;

    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
        TransportSessionId, UtcTimestamp,
    };

    use crate::{
        CaptureError, CaptureFormatV1ObjectPlan, CaptureStorage, CaptureWriter,
        FilesystemCaptureStorage, MAX_CAPTURE_MANIFEST_BYTES, verify_capture_directory,
        verify_capture_directory_bounded, verify_capture_directory_count_bounded,
        verify_capture_directory_count_bounded_with_progress,
        verify_capture_directory_count_concurrent_with_progress, verify_manifest_bytes,
        verify_manifest_file,
    };

    fn record(payload: &[u8]) -> Result<RawTransportRecord, Box<dyn std::error::Error>> {
        record_for_sequence(payload, 1)
    }

    fn record_for_sequence(
        payload: &[u8],
        sequence: u64,
    ) -> Result<RawTransportRecord, Box<dyn std::error::Error>> {
        let identity = RecordIdentity::new(
            ProviderId::new("fixture-provider")?,
            EndpointId::new("fixture://local")?,
            TransportSessionId::new("fixture-session-1")?,
            SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
            RecordSequence::new(sequence)?,
        );
        let metadata = RawRecordMetadata::new(
            identity,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(42),
            EvidenceClass::SyntheticFaultInjection,
        );
        Ok(RawTransportRecord::new(metadata, payload.to_vec())?)
    }

    #[test]
    fn round_trip_and_duplicate_policy_are_explicit() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let writer = CaptureWriter::new(storage.clone());
        let original = record(&[0, 1, 0, 2, 255])?;
        let receipt = writer.capture(&original)?;
        let verified = verify_capture_directory(storage.as_ref())?;
        assert_eq!(verified.len(), 1);
        assert_eq!(
            verify_capture_directory_count_bounded(storage.as_ref(), 1)?,
            1
        );
        let mut progress = 0;
        let count =
            verify_capture_directory_count_bounded_with_progress(storage.as_ref(), 1, || {
                progress += 1;
            })?;
        assert_eq!((progress, count), (1, 1));
        assert_eq!(verified[0].record().payload(), original.payload());
        assert_eq!(verified[0].receipt(), &receipt);

        let duplicate = writer.capture(&original).expect_err("duplicate must fail");
        assert!(matches!(duplicate, CaptureError::DuplicateRecord { .. }));
        let conflict = writer
            .capture(&record(&[9, 9, 9])?)
            .expect_err("same identity with different bytes must fail");
        assert!(matches!(conflict, CaptureError::IdentityConflict { .. }));
        Ok(())
    }

    #[test]
    fn concurrent_read_back_checks_each_manifest_and_preserves_directory_refusals()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let writer = CaptureWriter::new(storage.clone());
        let mut receipts = Vec::new();
        for sequence in 1..=8_u8 {
            receipts
                .push(writer.capture(&record_for_sequence(&[sequence, 42], u64::from(sequence))?)?);
        }
        let progress = AtomicUsize::new(0);
        let verify = |limit| {
            verify_capture_directory_count_concurrent_with_progress(storage.as_ref(), limit, || {
                progress.fetch_add(1, Ordering::Relaxed);
            })
        };
        assert!(matches!(
            verify(7),
            Err(CaptureError::CaptureDirectoryLimitExceeded {
                observed: 8,
                maximum: 7
            })
        ));
        assert_eq!(progress.load(Ordering::Relaxed), 0);

        assert_eq!(verify(8)?, 8);
        assert_eq!(progress.load(Ordering::Relaxed), 8);
        assert_eq!(
            verify_capture_directory_count_bounded(storage.as_ref(), 8)?,
            8
        );

        storage.write_immutable("orphan.eewc", b"unreferenced")?;
        assert!(
            matches!(verify(8), Err(CaptureError::OrphanChunk { file_name }) if file_name == "orphan.eewc")
        );
        assert_eq!(progress.load(Ordering::Relaxed), 16);

        storage.write_immutable(".eew-capture-unfinished.tmp", b"unconfirmed")?;
        assert!(matches!(
            verify(8),
            Err(CaptureError::IncompleteTemporaryWrite { .. })
        ));
        assert_eq!(progress.load(Ordering::Relaxed), 16);
        std::fs::remove_file(directory.path().join(".eew-capture-unfinished.tmp"))?;

        let receipt = &receipts[3];
        let mut corrupted = storage.read(&receipt.chunk_file)?;
        *corrupted.last_mut().ok_or("missing capture bytes")? ^= 1;
        std::fs::write(directory.path().join(&receipt.chunk_file), corrupted)?;
        assert!(matches!(
            verify(8),
            Err(CaptureError::HashMismatch {
                object: "chunk",
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn value_free_object_plan_is_the_exact_writer_plan() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let original = record(&[0, 1, 0, 2, 255])?;
        let plan = CaptureFormatV1ObjectPlan::for_record(&original)?;
        let receipt = CaptureWriter::new(storage.clone()).capture(&original)?;
        assert!(plan.matches_receipt(&receipt));
        assert_eq!(
            u64::try_from(storage.read(plan.chunk_file())?.len())?,
            plan.chunk_size_bytes()
        );
        assert_eq!(
            u64::try_from(storage.read(plan.manifest_file())?.len())?,
            plan.manifest_size_bytes()
        );
        assert_eq!(plan.payload_size_bytes(), 5);
        assert_eq!(
            plan.storage_budget().original_payload_bytes(),
            plan.payload_size_bytes()
        );
        assert!(plan.storage_budget().worst_case_finalized_bytes() >= 5);
        Ok(())
    }

    #[test]
    fn byte_slice_verifier_matches_storage_verifier() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let receipt = CaptureWriter::new(storage.clone()).capture(&record(&[0, 1, 2, 255])?)?;
        let manifest_bytes = storage.read(&receipt.manifest_file)?;
        let chunk_bytes = storage.read(&receipt.chunk_file)?;

        let verified =
            verify_manifest_bytes(&receipt.manifest_file, &manifest_bytes, &chunk_bytes)?;
        assert_eq!(verified.receipt(), &receipt);
        assert_eq!(verified.record().payload(), [0, 1, 2, 255]);
        Ok(())
    }

    #[test]
    fn bounded_directory_verifier_rejects_manifest_count_before_payload_reads()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(directory.path())?;
        storage.write_immutable("a.manifest.json", b"not parsed")?;
        storage.write_immutable("b.manifest.json", b"not parsed")?;
        assert!(matches!(
            verify_capture_directory_bounded(&storage, 1),
            Err(CaptureError::CaptureDirectoryLimitExceeded {
                observed: 2,
                maximum: 1
            })
        ));
        assert!(matches!(
            verify_capture_directory_bounded(&storage, 0),
            Err(CaptureError::InvalidVerificationLimit)
        ));
        assert!(matches!(
            verify_capture_directory_count_bounded(&storage, 1),
            Err(CaptureError::CaptureDirectoryLimitExceeded {
                observed: 2,
                maximum: 1
            })
        ));
        Ok(())
    }

    #[test]
    fn byte_slice_verifier_rejects_manifest_above_limit() {
        let oversized = vec![b' '; MAX_CAPTURE_MANIFEST_BYTES + 1];
        let error = verify_manifest_bytes("invalid.manifest.json", &oversized, &[])
            .expect_err("oversized manifest must fail before JSON parsing");
        assert!(matches!(error, CaptureError::MalformedLength { .. }));
    }

    #[test]
    fn incomplete_temporary_write_is_detected() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        std::fs::write(
            directory.path().join(".eew-capture-interrupted.tmp"),
            b"partial",
        )?;
        let storage = FilesystemCaptureStorage::new(directory.path())?;
        let error = verify_capture_directory(&storage).expect_err("temporary file must fail");
        assert!(matches!(
            error,
            CaptureError::IncompleteTemporaryWrite { .. }
        ));
        assert!(matches!(
            verify_capture_directory_count_bounded(&storage, 1),
            Err(CaptureError::IncompleteTemporaryWrite { .. })
        ));
        Ok(())
    }

    #[derive(Default)]
    struct FailingStorage {
        writes: Mutex<usize>,
    }

    struct ReadbackFailingStorage {
        inner: FilesystemCaptureStorage,
    }

    impl CaptureStorage for ReadbackFailingStorage {
        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            self.inner.write_immutable(file_name, bytes)
        }

        fn read(&self, _file_name: &str) -> Result<Vec<u8>, CaptureError> {
            Err(CaptureError::StorageFailure {
                operation: "simulated_readback",
                message: "registered post-finalization read fault".to_owned(),
            })
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.inner.list_file_names()
        }
    }

    impl CaptureStorage for FailingStorage {
        fn write_immutable(&self, _file_name: &str, _bytes: &[u8]) -> Result<(), CaptureError> {
            let mut writes = self
                .writes
                .lock()
                .map_err(|_| CaptureError::StorageFailure {
                    operation: "test_lock",
                    message: "poisoned test lock".to_owned(),
                })?;
            *writes += 1;
            Err(CaptureError::StorageFailure {
                operation: "simulated_write",
                message: "registered storage fault".to_owned(),
            })
        }

        fn read(&self, _file_name: &str) -> Result<Vec<u8>, CaptureError> {
            Err(CaptureError::StorageFailure {
                operation: "simulated_read",
                message: "registered storage fault".to_owned(),
            })
        }

        fn read_optional(&self, _file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            Ok(None)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn simulated_storage_error_is_propagated() -> Result<(), Box<dyn std::error::Error>> {
        let writer = CaptureWriter::new(Arc::new(FailingStorage::default()));
        let error = writer
            .capture(&record(&[1, 2, 3])?)
            .expect_err("storage fault must not look successful");
        assert_eq!(error.category().as_str(), "storage");
        Ok(())
    }

    #[test]
    fn acknowledgement_requires_post_finalization_readback()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(ReadbackFailingStorage {
            inner: FilesystemCaptureStorage::new(directory.path())?,
        });
        let error = CaptureWriter::new(storage)
            .capture(&record(&[1, 2, 3])?)
            .expect_err("a readback failure must prevent acknowledgement");
        assert!(matches!(
            error,
            CaptureError::StorageFailure {
                operation: "simulated_readback",
                ..
            }
        ));

        let independent = FilesystemCaptureStorage::new(directory.path())?;
        assert_eq!(verify_capture_directory(&independent)?.len(), 1);
        Ok(())
    }

    #[test]
    fn invalid_manifest_name_fails_before_storage_read() {
        let storage = FailingStorage::default();
        let error = verify_manifest_file(&storage, "not-a-manifest")
            .expect_err("invalid name must fail before the injected read error");
        assert!(matches!(error, CaptureError::InvalidFileName { .. }));
    }
}
