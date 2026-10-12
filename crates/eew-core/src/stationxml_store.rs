//! Immutable content-addressed StationXML bytes and hash-chained transition records.
//!
//! This storage boundary performs no retrieval and never restores live freshness.
//! A process must still obtain a fresh candidate before the live registry can
//! issue pins after restart. Stored objects preserve exact bytes and transition
//! evidence for audit, deterministic replay, and explicit rollback selection.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
};

use eew_capture::{CaptureError, CaptureStorage, FilesystemCaptureStorage};
use eew_domain::{
    ContentHash, EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    AdmittedStationXmlSnapshot, StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    LIVE_STATIONXML_TRANSITION_SCHEMA, LiveStationXmlRetrievalAdapterOutcome,
    LiveStationXmlRetrievalAttemptEvidence, LiveStationXmlTransition,
    LiveStationXmlTransitionOutcome,
};

/// Schema for the immutable snapshot manifest.
pub const STATIONXML_SNAPSHOT_MANIFEST_SCHEMA: &str = "eew.stationxml.snapshot-manifest/1";

/// Schema for one persisted live-registry transition record.
pub const STATIONXML_TRANSITION_RECORD_SCHEMA: &str = "eew.stationxml.persisted-transition/1";

/// Schema for one transition atomically paired with exact retrieval-attempt evidence.
pub const STATIONXML_RETRIEVAL_TRANSITION_RECORD_SCHEMA: &str =
    "eew.stationxml.persisted-transition/2";

/// Schema for one verified immutable snapshot write receipt.
pub const STATIONXML_SNAPSHOT_RECEIPT_SCHEMA: &str = "eew.stationxml.snapshot-receipt/1";

/// Schema for one verified immutable transition write receipt.
pub const STATIONXML_TRANSITION_RECEIPT_SCHEMA: &str = "eew.stationxml.transition-receipt/1";

/// Schema for a complete strict store verification summary.
pub const STATIONXML_STORE_VERIFICATION_SCHEMA: &str = "eew.stationxml.store-verification/1";

/// Maximum canonical snapshot-manifest bytes.
pub const MAX_STATIONXML_SNAPSHOT_MANIFEST_BYTES: usize = 64 * 1024;

/// Maximum canonical persisted-transition bytes.
pub const MAX_STATIONXML_TRANSITION_RECORD_BYTES: usize = 64 * 1024;

/// Compiled upper bound for snapshots verified in one store.
pub const MAX_STATIONXML_STORE_SNAPSHOTS: usize = 100_000;

/// Compiled upper bound for transition records verified in one store.
pub const MAX_STATIONXML_STORE_TRANSITIONS: usize = 1_000_000;

const SNAPSHOT_SUFFIX: &str = ".stationxml";
const SNAPSHOT_MANIFEST_SUFFIX: &str = ".stationxml-manifest.json";
const TRANSITION_SUFFIX: &str = ".stationxml-transition.json";
const TRANSITION_ORDINAL_WIDTH: usize = 20;
const STORE_QUALIFICATION: &str = "immutable metadata storage evidence only; provider retrieval, live restart freshness, scientific performance, and warning capability remain unavailable";

/// Explicit parser and directory-count bounds for one StationXML store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StationXmlStoreLimits {
    stationxml: StationXmlLimits,
    maximum_snapshots: usize,
    maximum_transitions: usize,
}

impl StationXmlStoreLimits {
    /// Validates parser and directory-count bounds.
    pub fn new(
        stationxml: StationXmlLimits,
        maximum_snapshots: usize,
        maximum_transitions: usize,
    ) -> Result<Self, StationXmlStoreError> {
        if !(1..=MAX_STATIONXML_STORE_SNAPSHOTS).contains(&maximum_snapshots) {
            return Err(StationXmlStoreError::InvalidLimits {
                field: "maximum_snapshots",
                reason: "must be between 1 and 100000",
            });
        }
        if !(1..=MAX_STATIONXML_STORE_TRANSITIONS).contains(&maximum_transitions) {
            return Err(StationXmlStoreError::InvalidLimits {
                field: "maximum_transitions",
                reason: "must be between 1 and 1000000",
            });
        }
        let _maximum_files = maximum_snapshots
            .checked_mul(2)
            .and_then(|value| value.checked_add(maximum_transitions))
            .ok_or(StationXmlStoreError::InvalidLimits {
                field: "store file counts",
                reason: "combined file-count bound overflowed",
            })?;
        Ok(Self {
            stationxml,
            maximum_snapshots,
            maximum_transitions,
        })
    }

    /// Exact StationXML admission limits used again on read-back.
    #[must_use]
    pub const fn stationxml(self) -> StationXmlLimits {
        self.stationxml
    }

    /// Maximum complete immutable snapshots in the directory.
    #[must_use]
    pub const fn maximum_snapshots(self) -> usize {
        self.maximum_snapshots
    }

    /// Maximum persisted transition records in the directory.
    #[must_use]
    pub const fn maximum_transitions(self) -> usize {
        self.maximum_transitions
    }

    fn maximum_files(self) -> Result<usize, StationXmlStoreError> {
        self.maximum_snapshots
            .checked_mul(2)
            .and_then(|value| value.checked_add(self.maximum_transitions))
            .ok_or(StationXmlStoreError::InvalidLimits {
                field: "store file counts",
                reason: "combined file-count bound overflowed",
            })
    }
}

/// Whether an immutable object was created or matched exact existing bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StationXmlImmutableWriteDisposition {
    /// The create-only write produced a new final object.
    Created,
    /// The final name already contained exactly the same bytes.
    AlreadyPresent,
}

/// Verified result of persisting one exact snapshot and its manifest.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StationXmlSnapshotReceipt {
    /// Versioned receipt schema.
    pub schema_version: &'static str,
    /// Exact raw StationXML SHA-256.
    pub snapshot_sha256: String,
    /// Content-addressed snapshot file name, never an absolute path.
    pub snapshot_file: String,
    /// Content-addressed manifest file name, never an absolute path.
    pub manifest_file: String,
    /// Exact canonical manifest SHA-256.
    pub manifest_sha256: String,
    /// Exact raw document size.
    pub snapshot_bytes: u64,
    /// Result for the raw snapshot object.
    pub snapshot_disposition: StationXmlImmutableWriteDisposition,
    /// Result for the manifest object.
    pub manifest_disposition: StationXmlImmutableWriteDisposition,
    /// Component-only claim marker.
    pub experimental: bool,
    /// No network operation occurs in this storage boundary.
    pub network_access: bool,
    /// No warning capability follows from storage.
    pub warning_capability: bool,
    /// Exact claim limit.
    pub qualification: &'static str,
}

/// Verified result of persisting one hash-chained transition record.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StationXmlTransitionReceipt {
    /// Versioned receipt schema.
    pub schema_version: &'static str,
    /// Hash of the exact registry-session identity.
    pub registry_session_sha256: String,
    /// Strict transition ordinal within the registry session.
    pub transition_ordinal: u64,
    /// Deterministic immutable transition file name.
    pub transition_file: String,
    /// SHA-256 of the exact canonical transition-record bytes.
    pub transition_record_sha256: String,
    /// Prior record hash in this session, absent only for ordinal one.
    pub previous_record_sha256: Option<String>,
    /// Create-only write result.
    pub disposition: StationXmlImmutableWriteDisposition,
    /// Component-only claim marker.
    pub experimental: bool,
    /// No network operation occurs in this storage boundary.
    pub network_access: bool,
    /// No warning capability follows from storage.
    pub warning_capability: bool,
    /// Exact claim limit.
    pub qualification: &'static str,
}

/// Fixed-size result of strict whole-directory verification.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StationXmlStoreVerificationSummary {
    /// Versioned verification schema.
    pub schema_version: &'static str,
    /// Number of complete verified snapshots.
    pub snapshot_count: usize,
    /// Number of complete verified transition records.
    pub transition_count: usize,
    /// Number of distinct registry sessions.
    pub registry_session_count: usize,
    /// Hash of sorted snapshot identities and manifest hashes.
    pub snapshot_set_sha256: String,
    /// Hash of sorted transition file identities and record hashes.
    pub transition_set_sha256: String,
    /// Component-only claim marker.
    pub experimental: bool,
    /// No network operation occurs in this storage boundary.
    pub network_access: bool,
    /// Restart never restores freshness from this store alone.
    pub restart_requires_fresh_confirmation: bool,
    /// No warning capability follows from storage.
    pub warning_capability: bool,
    /// Exact claim limit.
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StationXmlSnapshotManifestV1 {
    schema_version: String,
    snapshot_sha256: String,
    snapshot_file: String,
    snapshot_bytes: u64,
    metadata_provider_id: String,
    metadata_endpoint_id: String,
    metadata_session_id: String,
    metadata_retrieved_utc_unix_nanos: i64,
    metadata_source_url: String,
    metadata_parser_identity: String,
    stationxml_namespace: String,
    stationxml_schema_version: String,
}

#[derive(Deserialize)]
struct SchemaProbe {
    schema_version: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedStationXmlTransitionV1 {
    schema_version: String,
    registry_session_id: String,
    registry_session_sha256: String,
    previous_record_sha256: Option<String>,
    transition: LiveStationXmlTransition,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedStationXmlTransitionV2 {
    schema_version: String,
    registry_session_id: String,
    registry_session_sha256: String,
    previous_record_sha256: Option<String>,
    retrieval_attempt: LiveStationXmlRetrievalAttemptEvidence,
    transition: LiveStationXmlTransition,
}

/// One snapshot re-admitted from exact stored bytes and strict provenance.
#[derive(Clone, Debug)]
pub struct VerifiedStoredStationXmlSnapshot {
    snapshot: AdmittedStationXmlSnapshot,
    snapshot_file: String,
    manifest_file: String,
    manifest_sha256: ContentHash,
}

impl VerifiedStoredStationXmlSnapshot {
    /// Re-admitted exact snapshot.
    #[must_use]
    pub const fn snapshot(&self) -> &AdmittedStationXmlSnapshot {
        &self.snapshot
    }

    /// Content-addressed raw snapshot file name.
    #[must_use]
    pub fn snapshot_file(&self) -> &str {
        &self.snapshot_file
    }

    /// Content-addressed manifest file name.
    #[must_use]
    pub fn manifest_file(&self) -> &str {
        &self.manifest_file
    }

    /// Exact canonical manifest SHA-256.
    #[must_use]
    pub const fn manifest_sha256(&self) -> ContentHash {
        self.manifest_sha256
    }
}

/// One strictly decoded and hash-verified transition record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedStoredStationXmlTransition {
    transition_file: String,
    registry_session: TransportSessionId,
    registry_session_sha256: ContentHash,
    previous_record_sha256: Option<ContentHash>,
    record_schema_version: &'static str,
    retrieval_attempt: Option<LiveStationXmlRetrievalAttemptEvidence>,
    transition: LiveStationXmlTransition,
    transition_record_sha256: ContentHash,
}

impl VerifiedStoredStationXmlTransition {
    /// Deterministic transition file name.
    #[must_use]
    pub fn transition_file(&self) -> &str {
        &self.transition_file
    }

    /// Exact registry-session identity.
    #[must_use]
    pub const fn registry_session(&self) -> &TransportSessionId {
        &self.registry_session
    }

    /// Hash of the exact registry-session identity.
    #[must_use]
    pub const fn registry_session_sha256(&self) -> ContentHash {
        self.registry_session_sha256
    }

    /// Prior record hash, absent only for ordinal one.
    #[must_use]
    pub const fn previous_record_sha256(&self) -> Option<ContentHash> {
        self.previous_record_sha256
    }

    /// Persisted record schema selected by the strict reader.
    #[must_use]
    pub const fn record_schema_version(&self) -> &'static str {
        self.record_schema_version
    }

    /// Exact retrieval attempt paired with schema-2 records; absent for legacy
    /// transitions and explicit operator rollbacks.
    #[must_use]
    pub const fn retrieval_attempt(&self) -> Option<&LiveStationXmlRetrievalAttemptEvidence> {
        self.retrieval_attempt.as_ref()
    }

    /// Strict live-registry transition payload.
    #[must_use]
    pub const fn transition(&self) -> &LiveStationXmlTransition {
        &self.transition
    }

    /// SHA-256 of exact canonical record bytes.
    #[must_use]
    pub const fn transition_record_sha256(&self) -> ContentHash {
        self.transition_record_sha256
    }
}

/// Concrete create-only StationXML store rooted in one operator-selected directory.
#[derive(Clone, Debug)]
pub struct FilesystemStationXmlStore {
    storage: FilesystemCaptureStorage,
    limits: StationXmlStoreLimits,
}

impl FilesystemStationXmlStore {
    /// Creates the store directory if needed without reading or contacting a provider.
    pub fn new(
        root: impl Into<PathBuf>,
        limits: StationXmlStoreLimits,
    ) -> Result<Self, StationXmlStoreError> {
        Ok(Self {
            storage: FilesystemCaptureStorage::new(root)?,
            limits,
        })
    }

    /// Operator-selected local root. It is never included in receipts or summaries.
    #[must_use]
    pub fn root(&self) -> &Path {
        self.storage.root()
    }

    /// Exact validated store limits.
    #[must_use]
    pub const fn limits(&self) -> StationXmlStoreLimits {
        self.limits
    }

    /// Persists exact admitted bytes and their first strict provenance manifest,
    /// then reads both back.
    ///
    /// A later retrieval of identical content must preserve its new provenance in
    /// the confirmation transition; it never rewrites this content manifest.
    pub fn persist_snapshot(
        &self,
        snapshot: &AdmittedStationXmlSnapshot,
    ) -> Result<StationXmlSnapshotReceipt, StationXmlStoreError> {
        let maximum = self.limits.stationxml.config().max_document_bytes;
        if snapshot.raw_document().len() > maximum {
            return Err(StationXmlStoreError::ObjectTooLarge {
                file_name: "candidate StationXML snapshot".to_owned(),
                observed: u64::try_from(snapshot.raw_document().len()).unwrap_or(u64::MAX),
                maximum: u64::try_from(maximum).unwrap_or(u64::MAX),
            });
        }
        let hash = snapshot.raw_sha256();
        let snapshot_file = snapshot_file_name(hash);
        let manifest_file = snapshot_manifest_file_name(hash);
        let names = scan_store_names(self.root(), self.limits)?;
        let existing_snapshot = names.snapshots.contains(&snapshot_file);
        if !existing_snapshot && names.snapshots.len() >= self.limits.maximum_snapshots {
            return Err(StationXmlStoreError::DirectoryLimitExceeded {
                kind: "snapshots",
                observed: names.snapshots.len().saturating_add(1),
                maximum: self.limits.maximum_snapshots,
            });
        }
        let provenance = snapshot.provenance();
        let manifest = StationXmlSnapshotManifestV1 {
            schema_version: STATIONXML_SNAPSHOT_MANIFEST_SCHEMA.to_owned(),
            snapshot_sha256: hash.to_hex(),
            snapshot_file: snapshot_file.clone(),
            snapshot_bytes: u64::try_from(snapshot.raw_document().len()).map_err(|_| {
                StationXmlStoreError::ObjectTooLarge {
                    file_name: snapshot_file.clone(),
                    observed: u64::MAX,
                    maximum: u64::try_from(maximum).unwrap_or(u64::MAX),
                }
            })?,
            metadata_provider_id: provenance.provider().as_str().to_owned(),
            metadata_endpoint_id: provenance.endpoint().as_str().to_owned(),
            metadata_session_id: provenance.session().as_str().to_owned(),
            metadata_retrieved_utc_unix_nanos: provenance.retrieved_at().utc().unix_nanos(),
            metadata_source_url: provenance.source_url().to_owned(),
            metadata_parser_identity: provenance.parser_identity().to_owned(),
            stationxml_namespace: snapshot.namespace().to_owned(),
            stationxml_schema_version: snapshot.schema_version().to_owned(),
        };
        let manifest_bytes =
            serde_json::to_vec(&manifest).map_err(|source| StationXmlStoreError::JsonEncode {
                kind: "StationXML snapshot manifest",
                source,
            })?;
        if manifest_bytes.len() > MAX_STATIONXML_SNAPSHOT_MANIFEST_BYTES {
            return Err(StationXmlStoreError::ObjectTooLarge {
                file_name: manifest_file,
                observed: u64::try_from(manifest_bytes.len()).unwrap_or(u64::MAX),
                maximum: MAX_STATIONXML_SNAPSHOT_MANIFEST_BYTES as u64,
            });
        }
        let snapshot_disposition =
            self.write_or_verify(&snapshot_file, snapshot.raw_document(), maximum)?;
        let manifest_disposition = self.write_or_verify(
            &snapshot_manifest_file_name(hash),
            &manifest_bytes,
            MAX_STATIONXML_SNAPSHOT_MANIFEST_BYTES,
        )?;
        let verified = self.load_snapshot(hash)?;
        Ok(StationXmlSnapshotReceipt {
            schema_version: STATIONXML_SNAPSHOT_RECEIPT_SCHEMA,
            snapshot_sha256: hash.to_hex(),
            snapshot_file,
            manifest_file: verified.manifest_file.clone(),
            manifest_sha256: verified.manifest_sha256.to_hex(),
            snapshot_bytes: manifest.snapshot_bytes,
            snapshot_disposition,
            manifest_disposition,
            experimental: true,
            network_access: false,
            warning_capability: false,
            qualification: STORE_QUALIFICATION,
        })
    }

    /// Ensures exact content bytes have one complete, strictly readable
    /// snapshot/first-admission-manifest pair.
    ///
    /// When the same raw bytes are retrieved with later provenance, this reads
    /// and verifies the original content pair instead of trying to rewrite its
    /// immutable first-admission manifest. The later retrieval provenance must
    /// be retained by the paired confirmation transition.
    pub fn ensure_snapshot_content(
        &self,
        snapshot: &AdmittedStationXmlSnapshot,
    ) -> Result<StationXmlSnapshotReceipt, StationXmlStoreError> {
        let hash = snapshot.raw_sha256();
        let snapshot_file = snapshot_file_name(hash);
        let manifest_file = snapshot_manifest_file_name(hash);
        let names = scan_store_names(self.root(), self.limits)?;
        let object_exists = names.snapshots.contains(&snapshot_file);
        let manifest_exists = names.manifests.contains(&manifest_file);
        match (object_exists, manifest_exists) {
            (false, false) => self.persist_snapshot(snapshot),
            (true, true) => {
                let verified = self.load_snapshot(hash)?;
                if verified.snapshot().raw_document() != snapshot.raw_document() {
                    return Err(StationXmlStoreError::ImmutableConflict {
                        file_name: snapshot_file,
                    });
                }
                if verified.snapshot().provenance().parser_identity()
                    != snapshot.provenance().parser_identity()
                {
                    return Err(StationXmlStoreError::ImmutableConflict {
                        file_name: manifest_file,
                    });
                }
                Ok(StationXmlSnapshotReceipt {
                    schema_version: STATIONXML_SNAPSHOT_RECEIPT_SCHEMA,
                    snapshot_sha256: hash.to_hex(),
                    snapshot_file,
                    manifest_file,
                    manifest_sha256: verified.manifest_sha256().to_hex(),
                    snapshot_bytes: u64::try_from(snapshot.raw_document().len()).map_err(|_| {
                        StationXmlStoreError::ObjectTooLarge {
                            file_name: "candidate StationXML snapshot".to_owned(),
                            observed: u64::MAX,
                            maximum: u64::try_from(
                                self.limits.stationxml.config().max_document_bytes,
                            )
                            .unwrap_or(u64::MAX),
                        }
                    })?,
                    snapshot_disposition: StationXmlImmutableWriteDisposition::AlreadyPresent,
                    manifest_disposition: StationXmlImmutableWriteDisposition::AlreadyPresent,
                    experimental: true,
                    network_access: false,
                    warning_capability: false,
                    qualification: STORE_QUALIFICATION,
                })
            }
            _ => Err(StationXmlStoreError::OrphanOrMissingSnapshot),
        }
    }

    /// Reopens, bounds, strictly verifies, and re-admits one content hash.
    pub fn load_snapshot(
        &self,
        snapshot_sha256: ContentHash,
    ) -> Result<VerifiedStoredStationXmlSnapshot, StationXmlStoreError> {
        let manifest_file = snapshot_manifest_file_name(snapshot_sha256);
        let snapshot_file = snapshot_file_name(snapshot_sha256);
        let manifest_bytes = read_bounded_file(
            self.root(),
            &manifest_file,
            MAX_STATIONXML_SNAPSHOT_MANIFEST_BYTES,
        )?;
        let snapshot_bytes = read_bounded_file(
            self.root(),
            &snapshot_file,
            self.limits.stationxml.config().max_document_bytes,
        )?;
        verify_stationxml_snapshot_bytes(
            &manifest_file,
            &manifest_bytes,
            &snapshot_bytes,
            self.limits.stationxml,
        )
    }

    /// Appends one canonical transition under a deterministic session/ordinal name.
    ///
    /// Successful activation, confirmation, and rollback records require their
    /// referenced snapshot to have passed immutable read-back first.
    pub fn persist_transition(
        &self,
        registry_session: &TransportSessionId,
        transition: &LiveStationXmlTransition,
    ) -> Result<StationXmlTransitionReceipt, StationXmlStoreError> {
        validate_transition_snapshot_reference(self, transition)?;
        let session_hash = registry_session_hash(registry_session);
        let file_name = transition_file_name(session_hash, transition.transition_ordinal)?;
        let names = scan_store_names(self.root(), self.limits)?;
        let existing_current = names.transitions.contains(&file_name);
        if !existing_current && names.transitions.len() >= self.limits.maximum_transitions {
            return Err(StationXmlStoreError::DirectoryLimitExceeded {
                kind: "transition records",
                observed: names.transitions.len().saturating_add(1),
                maximum: self.limits.maximum_transitions,
            });
        }
        let previous_record_sha256 = if transition.transition_ordinal == 1 {
            None
        } else {
            let previous_ordinal = transition.transition_ordinal - 1;
            let previous_file = transition_file_name(session_hash, previous_ordinal)?;
            let previous = self.load_transition(&previous_file).map_err(|error| {
                StationXmlStoreError::MissingPreviousTransition {
                    registry_session_sha256: session_hash.to_hex(),
                    transition_ordinal: transition.transition_ordinal,
                    detail: error.to_string(),
                }
            })?;
            if previous.registry_session != *registry_session
                || previous.transition.transition_ordinal != previous_ordinal
            {
                return Err(StationXmlStoreError::TransitionSequence {
                    reason: "previous transition belongs to another session or ordinal",
                });
            }
            Some(previous.transition_record_sha256)
        };
        let record = PersistedStationXmlTransitionV1 {
            schema_version: STATIONXML_TRANSITION_RECORD_SCHEMA.to_owned(),
            registry_session_id: registry_session.as_str().to_owned(),
            registry_session_sha256: session_hash.to_hex(),
            previous_record_sha256: previous_record_sha256.map(ContentHash::to_hex),
            transition: transition.clone(),
        };
        let bytes =
            serde_json::to_vec(&record).map_err(|source| StationXmlStoreError::JsonEncode {
                kind: "StationXML transition record",
                source,
            })?;
        if bytes.len() > MAX_STATIONXML_TRANSITION_RECORD_BYTES {
            return Err(StationXmlStoreError::ObjectTooLarge {
                file_name: file_name.clone(),
                observed: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                maximum: MAX_STATIONXML_TRANSITION_RECORD_BYTES as u64,
            });
        }
        let mut proposed = Some(verify_stationxml_transition_bytes(&file_name, &bytes)?);
        let mut session_verifier = TransitionSessionVerifier::new();
        for existing in &names.transitions {
            let (existing_session, existing_ordinal) = parse_transition_file_name(existing)?;
            if existing_session != session_hash {
                continue;
            }
            if existing_ordinal > transition.transition_ordinal && !existing_current {
                return Err(StationXmlStoreError::TransitionSequence {
                    reason: "a later transition already exists before this append",
                });
            }
            if existing_ordinal > transition.transition_ordinal
                && let Some(record) = proposed.take()
            {
                session_verifier.advance(&record)?;
            }
            if existing != &file_name {
                let record = self.load_transition(existing)?;
                validate_transition_snapshot_reference(self, record.transition())?;
                session_verifier.advance(&record)?;
            }
        }
        if let Some(record) = proposed {
            session_verifier.advance(&record)?;
        }
        let disposition =
            self.write_or_verify(&file_name, &bytes, MAX_STATIONXML_TRANSITION_RECORD_BYTES)?;
        let verified = self.load_transition(&file_name)?;
        if verified.registry_session != *registry_session || verified.transition != *transition {
            return Err(StationXmlStoreError::FieldMismatch {
                field: "transition read-back",
                expected: "exact submitted registry session and transition".to_owned(),
                observed: "different decoded record".to_owned(),
            });
        }
        Ok(StationXmlTransitionReceipt {
            schema_version: STATIONXML_TRANSITION_RECEIPT_SCHEMA,
            registry_session_sha256: session_hash.to_hex(),
            transition_ordinal: transition.transition_ordinal,
            transition_file: file_name,
            transition_record_sha256: verified.transition_record_sha256.to_hex(),
            previous_record_sha256: verified.previous_record_sha256.map(ContentHash::to_hex),
            disposition,
            experimental: true,
            network_access: false,
            warning_capability: false,
            qualification: STORE_QUALIFICATION,
        })
    }

    /// Appends one canonical schema-2 record that atomically pairs an executed
    /// retrieval attempt with the exact registry transition it caused.
    ///
    /// Successful candidate transitions still require their immutable snapshot
    /// to pass read-back first. The attempt is validated against the transition
    /// both before serialization and after strict read-back.
    pub fn persist_retrieval_transition(
        &self,
        registry_session: &TransportSessionId,
        retrieval_attempt: &LiveStationXmlRetrievalAttemptEvidence,
        transition: &LiveStationXmlTransition,
    ) -> Result<StationXmlTransitionReceipt, StationXmlStoreError> {
        retrieval_attempt
            .validate_against_transition(transition)
            .map_err(|error| StationXmlStoreError::RetrievalAttempt {
                reason: error.to_string(),
            })?;
        validate_retrieval_attempt_snapshot_reference(self, retrieval_attempt)?;
        validate_transition_snapshot_reference(self, transition)?;
        let session_hash = registry_session_hash(registry_session);
        let file_name = transition_file_name(session_hash, transition.transition_ordinal)?;
        let names = scan_store_names(self.root(), self.limits)?;
        let existing_current = names.transitions.contains(&file_name);
        if !existing_current && names.transitions.len() >= self.limits.maximum_transitions {
            return Err(StationXmlStoreError::DirectoryLimitExceeded {
                kind: "transition records",
                observed: names.transitions.len().saturating_add(1),
                maximum: self.limits.maximum_transitions,
            });
        }
        let previous_record_sha256 = if transition.transition_ordinal == 1 {
            None
        } else {
            let previous_ordinal = transition.transition_ordinal - 1;
            let previous_file = transition_file_name(session_hash, previous_ordinal)?;
            let previous = self.load_transition(&previous_file).map_err(|error| {
                StationXmlStoreError::MissingPreviousTransition {
                    registry_session_sha256: session_hash.to_hex(),
                    transition_ordinal: transition.transition_ordinal,
                    detail: error.to_string(),
                }
            })?;
            if previous.registry_session != *registry_session
                || previous.transition.transition_ordinal != previous_ordinal
            {
                return Err(StationXmlStoreError::TransitionSequence {
                    reason: "previous transition belongs to another session or ordinal",
                });
            }
            Some(previous.transition_record_sha256)
        };
        let record = PersistedStationXmlTransitionV2 {
            schema_version: STATIONXML_RETRIEVAL_TRANSITION_RECORD_SCHEMA.to_owned(),
            registry_session_id: registry_session.as_str().to_owned(),
            registry_session_sha256: session_hash.to_hex(),
            previous_record_sha256: previous_record_sha256.map(ContentHash::to_hex),
            retrieval_attempt: retrieval_attempt.clone(),
            transition: transition.clone(),
        };
        let bytes =
            serde_json::to_vec(&record).map_err(|source| StationXmlStoreError::JsonEncode {
                kind: "StationXML retrieval transition record",
                source,
            })?;
        if bytes.len() > MAX_STATIONXML_TRANSITION_RECORD_BYTES {
            return Err(StationXmlStoreError::ObjectTooLarge {
                file_name: file_name.clone(),
                observed: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                maximum: MAX_STATIONXML_TRANSITION_RECORD_BYTES as u64,
            });
        }
        let mut proposed = Some(verify_stationxml_transition_bytes(&file_name, &bytes)?);
        let mut session_verifier = TransitionSessionVerifier::new();
        for existing in &names.transitions {
            let (existing_session, existing_ordinal) = parse_transition_file_name(existing)?;
            if existing_session != session_hash {
                continue;
            }
            if existing_ordinal > transition.transition_ordinal && !existing_current {
                return Err(StationXmlStoreError::TransitionSequence {
                    reason: "a later transition already exists before this append",
                });
            }
            if existing_ordinal > transition.transition_ordinal
                && let Some(record) = proposed.take()
            {
                session_verifier.advance(&record)?;
            }
            if existing != &file_name {
                let record = self.load_transition(existing)?;
                validate_transition_snapshot_reference(self, record.transition())?;
                session_verifier.advance(&record)?;
            }
        }
        if let Some(record) = proposed {
            session_verifier.advance(&record)?;
        }
        let disposition =
            self.write_or_verify(&file_name, &bytes, MAX_STATIONXML_TRANSITION_RECORD_BYTES)?;
        let verified = self.load_transition(&file_name)?;
        if verified.registry_session != *registry_session
            || verified.transition != *transition
            || verified.retrieval_attempt.as_ref() != Some(retrieval_attempt)
        {
            return Err(StationXmlStoreError::FieldMismatch {
                field: "retrieval transition read-back",
                expected: "exact submitted registry session, attempt, and transition".to_owned(),
                observed: "different decoded record".to_owned(),
            });
        }
        Ok(StationXmlTransitionReceipt {
            schema_version: STATIONXML_TRANSITION_RECEIPT_SCHEMA,
            registry_session_sha256: session_hash.to_hex(),
            transition_ordinal: transition.transition_ordinal,
            transition_file: file_name,
            transition_record_sha256: verified.transition_record_sha256.to_hex(),
            previous_record_sha256: verified.previous_record_sha256.map(ContentHash::to_hex),
            disposition,
            experimental: true,
            network_access: false,
            warning_capability: false,
            qualification: STORE_QUALIFICATION,
        })
    }

    /// Strictly decodes one deterministic persisted-transition file.
    pub fn load_transition(
        &self,
        transition_file: &str,
    ) -> Result<VerifiedStoredStationXmlTransition, StationXmlStoreError> {
        let bytes = read_bounded_file(
            self.root(),
            transition_file,
            MAX_STATIONXML_TRANSITION_RECORD_BYTES,
        )?;
        verify_stationxml_transition_bytes(transition_file, &bytes)
    }

    /// Verifies every immediate object, rejects incomplete/unknown/orphan files,
    /// and checks every per-session transition hash chain.
    pub fn verify_all(&self) -> Result<StationXmlStoreVerificationSummary, StationXmlStoreError> {
        let names = scan_store_names(self.root(), self.limits)?;
        let mut snapshot_hashes = BTreeSet::new();
        let mut snapshot_set_hasher = OrderedEntryHasher::new(b"eew-stationxml-snapshot-set-v1\0");
        for manifest_file in &names.manifests {
            let hash = snapshot_hash_from_manifest_file(manifest_file)?;
            let verified = self.load_snapshot(hash)?;
            snapshot_hashes.insert(hash);
            snapshot_set_hasher.update(&format!("{}:{}", hash, verified.manifest_sha256()));
        }
        let object_hashes = names
            .snapshots
            .iter()
            .map(|file| snapshot_hash_from_object_file(file))
            .collect::<Result<BTreeSet<_>, _>>()?;
        if object_hashes != snapshot_hashes {
            return Err(StationXmlStoreError::OrphanOrMissingSnapshot);
        }

        let mut sessions: BTreeMap<ContentHash, TransitionSessionVerifier> = BTreeMap::new();
        let mut transition_set_hasher =
            OrderedEntryHasher::new(b"eew-stationxml-transition-set-v1\0");
        for transition_file in &names.transitions {
            let verified = self.load_transition(transition_file)?;
            validate_verified_transition_snapshot_reference(&snapshot_hashes, &verified)?;
            transition_set_hasher.update(&format!(
                "{}:{}",
                transition_file,
                verified.transition_record_sha256()
            ));
            sessions
                .entry(verified.registry_session_sha256())
                .or_insert_with(TransitionSessionVerifier::new)
                .advance(&verified)?;
        }
        Ok(StationXmlStoreVerificationSummary {
            schema_version: STATIONXML_STORE_VERIFICATION_SCHEMA,
            snapshot_count: snapshot_hashes.len(),
            transition_count: names.transitions.len(),
            registry_session_count: sessions.len(),
            snapshot_set_sha256: snapshot_set_hasher.finish(),
            transition_set_sha256: transition_set_hasher.finish(),
            experimental: true,
            network_access: false,
            restart_requires_fresh_confirmation: true,
            warning_capability: false,
            qualification: STORE_QUALIFICATION,
        })
    }

    fn write_or_verify(
        &self,
        file_name: &str,
        bytes: &[u8],
        maximum: usize,
    ) -> Result<StationXmlImmutableWriteDisposition, StationXmlStoreError> {
        match self.storage.write_immutable(file_name, bytes) {
            Ok(()) => Ok(StationXmlImmutableWriteDisposition::Created),
            Err(CaptureError::ImmutableObjectExists { .. }) => {
                let existing = read_bounded_file(self.root(), file_name, maximum)?;
                if existing == bytes {
                    Ok(StationXmlImmutableWriteDisposition::AlreadyPresent)
                } else {
                    Err(StationXmlStoreError::ImmutableConflict {
                        file_name: file_name.to_owned(),
                    })
                }
            }
            Err(error) => Err(error.into()),
        }
    }
}

/// Strictly verifies manifest and raw bytes without a filesystem dependency.
pub fn verify_stationxml_snapshot_bytes(
    manifest_file: &str,
    manifest_bytes: &[u8],
    snapshot_bytes: &[u8],
    limits: StationXmlLimits,
) -> Result<VerifiedStoredStationXmlSnapshot, StationXmlStoreError> {
    validate_file_name(manifest_file)?;
    if manifest_bytes.len() > MAX_STATIONXML_SNAPSHOT_MANIFEST_BYTES {
        return Err(StationXmlStoreError::ObjectTooLarge {
            file_name: manifest_file.to_owned(),
            observed: u64::try_from(manifest_bytes.len()).unwrap_or(u64::MAX),
            maximum: MAX_STATIONXML_SNAPSHOT_MANIFEST_BYTES as u64,
        });
    }
    let maximum_snapshot_bytes = limits.config().max_document_bytes;
    if snapshot_bytes.len() > maximum_snapshot_bytes {
        return Err(StationXmlStoreError::ObjectTooLarge {
            file_name: "stored StationXML snapshot".to_owned(),
            observed: u64::try_from(snapshot_bytes.len()).unwrap_or(u64::MAX),
            maximum: u64::try_from(maximum_snapshot_bytes).unwrap_or(u64::MAX),
        });
    }
    let probe: SchemaProbe = serde_json::from_slice(manifest_bytes).map_err(|source| {
        StationXmlStoreError::JsonParse {
            kind: "StationXML snapshot manifest schema",
            source,
        }
    })?;
    if probe.schema_version != STATIONXML_SNAPSHOT_MANIFEST_SCHEMA {
        return Err(StationXmlStoreError::UnsupportedSchema {
            kind: "StationXML snapshot manifest",
            observed: probe.schema_version,
            supported: STATIONXML_SNAPSHOT_MANIFEST_SCHEMA,
        });
    }
    let manifest: StationXmlSnapshotManifestV1 =
        serde_json::from_slice(manifest_bytes).map_err(|source| {
            StationXmlStoreError::JsonParse {
                kind: "StationXML snapshot manifest",
                source,
            }
        })?;
    require_canonical_json("StationXML snapshot manifest", manifest_bytes, &manifest)?;
    let snapshot_hash = ContentHash::from_hex(&manifest.snapshot_sha256)?;
    let expected_manifest_file = snapshot_manifest_file_name(snapshot_hash);
    compare_field("manifest_file", &expected_manifest_file, manifest_file)?;
    let expected_snapshot_file = snapshot_file_name(snapshot_hash);
    compare_field(
        "snapshot_file",
        &expected_snapshot_file,
        &manifest.snapshot_file,
    )?;
    let observed_hash = sha256(snapshot_bytes);
    if observed_hash != snapshot_hash {
        return Err(StationXmlStoreError::HashMismatch {
            object: "StationXML snapshot",
            expected: snapshot_hash.to_hex(),
            observed: observed_hash.to_hex(),
        });
    }
    let observed_bytes = u64::try_from(snapshot_bytes.len()).unwrap_or(u64::MAX);
    if observed_bytes != manifest.snapshot_bytes {
        return Err(StationXmlStoreError::FieldMismatch {
            field: "snapshot_bytes",
            expected: manifest.snapshot_bytes.to_string(),
            observed: observed_bytes.to_string(),
        });
    }
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new(manifest.metadata_provider_id)?,
        EndpointId::new(manifest.metadata_endpoint_id)?,
        TransportSessionId::new(manifest.metadata_session_id)?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            manifest.metadata_retrieved_utc_unix_nanos,
        )?),
        manifest.metadata_source_url,
    )?
    .with_admission_profile(
        eew_ingest::StationXmlAdmissionProfile::from_parser_identity(
            &manifest.metadata_parser_identity,
        )?,
    );
    let snapshot = admit_stationxml(snapshot_bytes, provenance, limits)?;
    if snapshot.raw_sha256() != snapshot_hash
        || snapshot.provenance().parser_identity() != manifest.metadata_parser_identity
        || snapshot.namespace() != manifest.stationxml_namespace
        || snapshot.schema_version() != manifest.stationxml_schema_version
    {
        return Err(StationXmlStoreError::FieldMismatch {
            field: "re-admitted StationXML identity",
            expected: "manifest parser, namespace, schema, and content identity".to_owned(),
            observed: "different re-admitted identity".to_owned(),
        });
    }
    Ok(VerifiedStoredStationXmlSnapshot {
        snapshot,
        snapshot_file: expected_snapshot_file,
        manifest_file: expected_manifest_file,
        manifest_sha256: sha256(manifest_bytes),
    })
}

/// Strictly verifies one canonical persisted transition without filesystem access.
pub fn verify_stationxml_transition_bytes(
    transition_file: &str,
    bytes: &[u8],
) -> Result<VerifiedStoredStationXmlTransition, StationXmlStoreError> {
    validate_file_name(transition_file)?;
    if bytes.len() > MAX_STATIONXML_TRANSITION_RECORD_BYTES {
        return Err(StationXmlStoreError::ObjectTooLarge {
            file_name: transition_file.to_owned(),
            observed: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            maximum: MAX_STATIONXML_TRANSITION_RECORD_BYTES as u64,
        });
    }
    let probe: SchemaProbe =
        serde_json::from_slice(bytes).map_err(|source| StationXmlStoreError::JsonParse {
            kind: "StationXML transition record schema",
            source,
        })?;
    let (
        record_schema_version,
        registry_session_id,
        registry_session_sha256,
        previous_record_sha256_text,
        retrieval_attempt,
        transition,
    ) =
        match probe.schema_version.as_str() {
            STATIONXML_TRANSITION_RECORD_SCHEMA => {
                let record: PersistedStationXmlTransitionV1 = serde_json::from_slice(bytes)
                    .map_err(|source| StationXmlStoreError::JsonParse {
                        kind: "StationXML transition record",
                        source,
                    })?;
                require_canonical_json("StationXML transition record", bytes, &record)?;
                (
                    STATIONXML_TRANSITION_RECORD_SCHEMA,
                    record.registry_session_id,
                    record.registry_session_sha256,
                    record.previous_record_sha256,
                    None,
                    record.transition,
                )
            }
            STATIONXML_RETRIEVAL_TRANSITION_RECORD_SCHEMA => {
                let record: PersistedStationXmlTransitionV2 = serde_json::from_slice(bytes)
                    .map_err(|source| StationXmlStoreError::JsonParse {
                        kind: "StationXML retrieval transition record",
                        source,
                    })?;
                require_canonical_json("StationXML retrieval transition record", bytes, &record)?;
                record
                    .retrieval_attempt
                    .validate_against_transition(&record.transition)
                    .map_err(|error| StationXmlStoreError::RetrievalAttempt {
                        reason: error.to_string(),
                    })?;
                (
                    STATIONXML_RETRIEVAL_TRANSITION_RECORD_SCHEMA,
                    record.registry_session_id,
                    record.registry_session_sha256,
                    record.previous_record_sha256,
                    Some(record.retrieval_attempt),
                    record.transition,
                )
            }
            _ => {
                return Err(StationXmlStoreError::UnsupportedSchema {
                    kind: "StationXML transition record",
                    observed: probe.schema_version,
                    supported: "eew.stationxml.persisted-transition/1 or /2",
                });
            }
        };
    let registry_session = TransportSessionId::new(registry_session_id)?;
    let expected_session_hash = registry_session_hash(&registry_session);
    let observed_session_hash = ContentHash::from_hex(&registry_session_sha256)?;
    if observed_session_hash != expected_session_hash {
        return Err(StationXmlStoreError::HashMismatch {
            object: "registry session",
            expected: expected_session_hash.to_hex(),
            observed: observed_session_hash.to_hex(),
        });
    }
    let (file_session_hash, file_ordinal) = parse_transition_file_name(transition_file)?;
    if file_session_hash != expected_session_hash || file_ordinal != transition.transition_ordinal {
        return Err(StationXmlStoreError::FieldMismatch {
            field: "transition_file",
            expected: transition_file_name(expected_session_hash, transition.transition_ordinal)?,
            observed: transition_file.to_owned(),
        });
    }
    let previous_record_sha256 = previous_record_sha256_text
        .as_deref()
        .map(ContentHash::from_hex)
        .transpose()?;
    if (transition.transition_ordinal == 1) != previous_record_sha256.is_none() {
        return Err(StationXmlStoreError::TransitionSequence {
            reason: "only transition ordinal one may omit the previous record hash",
        });
    }
    Ok(VerifiedStoredStationXmlTransition {
        transition_file: transition_file.to_owned(),
        registry_session,
        registry_session_sha256: expected_session_hash,
        previous_record_sha256,
        record_schema_version,
        retrieval_attempt,
        transition,
        transition_record_sha256: sha256(bytes),
    })
}

/// Storage and strict-reader failures for immutable StationXML evidence.
#[derive(Debug, Error)]
pub enum StationXmlStoreError {
    /// One explicit store limit was invalid.
    #[error("invalid StationXML store limit `{field}`: {reason}")]
    InvalidLimits {
        /// Stable field name.
        field: &'static str,
        /// Stable reason.
        reason: &'static str,
    },
    /// A file exceeded its read or schema bound.
    #[error("StationXML store object `{file_name}` is {observed} bytes; maximum is {maximum}")]
    ObjectTooLarge {
        /// Claim-safe file identity.
        file_name: String,
        /// Observed bytes.
        observed: u64,
        /// Maximum bytes.
        maximum: u64,
    },
    /// An immutable name already contained different bytes.
    #[error("StationXML immutable object `{file_name}` already exists with different bytes")]
    ImmutableConflict {
        /// Conflicting file name without a directory path.
        file_name: String,
    },
    /// A file name was not one safe immediate normal component.
    #[error("invalid StationXML store file name `{file_name}`")]
    InvalidFileName {
        /// Rejected file name.
        file_name: String,
    },
    /// A directory entry is unknown or not a regular file.
    #[error("unexpected StationXML store entry `{file_name}`")]
    UnexpectedEntry {
        /// Entry name only.
        file_name: String,
    },
    /// A temporary object proves interrupted finalization.
    #[error("incomplete StationXML store temporary object `{file_name}`")]
    IncompleteTemporaryWrite {
        /// Temporary file name only.
        file_name: String,
    },
    /// Directory object counts exceeded explicit limits.
    #[error("StationXML store {kind} count {observed} exceeds maximum {maximum}")]
    DirectoryLimitExceeded {
        /// Object class.
        kind: &'static str,
        /// Observed count.
        observed: usize,
        /// Configured maximum.
        maximum: usize,
    },
    /// Snapshot object and manifest sets did not match exactly.
    #[error("StationXML store contains an orphan snapshot or missing snapshot object")]
    OrphanOrMissingSnapshot,
    /// A transition append could not find its exact predecessor.
    #[error(
        "StationXML transition {transition_ordinal} for registry {registry_session_sha256} has no verified predecessor: {detail}"
    )]
    MissingPreviousTransition {
        /// Registry-session hash.
        registry_session_sha256: String,
        /// Attempted ordinal.
        transition_ordinal: u64,
        /// Bounded nested diagnostic.
        detail: String,
    },
    /// Transition ordinal or hash-chain semantics were inconsistent.
    #[error("invalid StationXML transition sequence: {reason}")]
    TransitionSequence {
        /// Stable reason.
        reason: &'static str,
    },
    /// Schema-2 retrieval-attempt evidence disagreed with its transition.
    #[error("invalid StationXML retrieval-attempt record: {reason}")]
    RetrievalAttempt {
        /// Claim-safe strict-validation diagnostic.
        reason: String,
    },
    /// Canonical JSON encoding failed at a trusted boundary.
    #[error("could not encode {kind}: {source}")]
    JsonEncode {
        /// Encoded object kind.
        kind: &'static str,
        /// Serializer error.
        #[source]
        source: serde_json::Error,
    },
    /// Strict JSON parsing failed.
    #[error("could not parse {kind}: {source}")]
    JsonParse {
        /// Parsed object kind.
        kind: &'static str,
        /// Parser error.
        #[source]
        source: serde_json::Error,
    },
    /// A reader does not support the observed schema.
    #[error("unsupported {kind} schema `{observed}`; supported schema is `{supported}`")]
    UnsupportedSchema {
        /// Object kind.
        kind: &'static str,
        /// Observed schema.
        observed: String,
        /// Supported schema.
        supported: &'static str,
    },
    /// Input JSON parsed but was not the canonical writer representation.
    #[error("{kind} JSON is not canonical")]
    NonCanonicalJson {
        /// Object kind.
        kind: &'static str,
    },
    /// A hash did not match exact bytes or identity.
    #[error("{object} hash mismatch: expected {expected}, observed {observed}")]
    HashMismatch {
        /// Object identity.
        object: &'static str,
        /// Expected SHA-256.
        expected: String,
        /// Observed SHA-256.
        observed: String,
    },
    /// Two authenticated fields disagreed.
    #[error("StationXML store field `{field}` mismatch: expected {expected}, observed {observed}")]
    FieldMismatch {
        /// Stable field name.
        field: &'static str,
        /// Expected representation.
        expected: String,
        /// Observed representation.
        observed: String,
    },
    /// Direct bounded filesystem operation failed.
    #[error("StationXML store operation `{operation}` failed for `{path}`: {source}")]
    Io {
        /// Stable operation name.
        operation: &'static str,
        /// Local path; never serialized into a receipt.
        path: PathBuf,
        /// Original I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Reused create-only capture-storage primitive failed.
    #[error(transparent)]
    Capture(#[from] CaptureError),
    /// Domain identity or time validation failed.
    #[error(transparent)]
    Domain(#[from] eew_domain::DomainError),
    /// Re-admitted StationXML failed its existing strict boundary.
    #[error(transparent)]
    StationXml(#[from] eew_ingest::StationXmlError),
}

#[derive(Default)]
struct StoreNames {
    snapshots: BTreeSet<String>,
    manifests: BTreeSet<String>,
    transitions: BTreeSet<String>,
}

fn scan_store_names(
    root: &Path,
    limits: StationXmlStoreLimits,
) -> Result<StoreNames, StationXmlStoreError> {
    let maximum_files = limits.maximum_files()?;
    let entries = fs::read_dir(root).map_err(|source| StationXmlStoreError::Io {
        operation: "list_stationxml_store",
        path: root.to_path_buf(),
        source,
    })?;
    let mut names = StoreNames::default();
    let mut observed_files = 0_usize;
    for entry in entries {
        let entry = entry.map_err(|source| StationXmlStoreError::Io {
            operation: "read_stationxml_store_entry",
            path: root.to_path_buf(),
            source,
        })?;
        observed_files = observed_files.saturating_add(1);
        if observed_files > maximum_files {
            return Err(StationXmlStoreError::DirectoryLimitExceeded {
                kind: "total entries",
                observed: observed_files,
                maximum: maximum_files,
            });
        }
        let file_name =
            entry
                .file_name()
                .into_string()
                .map_err(|_| StationXmlStoreError::UnexpectedEntry {
                    file_name: "<non-UTF-8>".to_owned(),
                })?;
        let file_type = entry
            .file_type()
            .map_err(|source| StationXmlStoreError::Io {
                operation: "inspect_stationxml_store_entry",
                path: entry.path(),
                source,
            })?;
        if !file_type.is_file() {
            return Err(StationXmlStoreError::UnexpectedEntry { file_name });
        }
        if file_name.ends_with(".tmp")
            || file_name.starts_with(".eew-capture-")
            || file_name.starts_with(".eew-object-")
        {
            return Err(StationXmlStoreError::IncompleteTemporaryWrite { file_name });
        }
        if file_name.ends_with(SNAPSHOT_MANIFEST_SUFFIX) {
            snapshot_hash_from_manifest_file(&file_name)?;
            names.manifests.insert(file_name);
        } else if file_name.ends_with(TRANSITION_SUFFIX) {
            parse_transition_file_name(&file_name)?;
            names.transitions.insert(file_name);
        } else if file_name.ends_with(SNAPSHOT_SUFFIX) {
            snapshot_hash_from_object_file(&file_name)?;
            names.snapshots.insert(file_name);
        } else {
            return Err(StationXmlStoreError::UnexpectedEntry { file_name });
        }
    }
    if names.manifests.len() > limits.maximum_snapshots
        || names.snapshots.len() > limits.maximum_snapshots
    {
        return Err(StationXmlStoreError::DirectoryLimitExceeded {
            kind: "snapshots",
            observed: names.manifests.len().max(names.snapshots.len()),
            maximum: limits.maximum_snapshots,
        });
    }
    if names.transitions.len() > limits.maximum_transitions {
        return Err(StationXmlStoreError::DirectoryLimitExceeded {
            kind: "transition records",
            observed: names.transitions.len(),
            maximum: limits.maximum_transitions,
        });
    }
    let snapshot_hashes = names
        .snapshots
        .iter()
        .map(|file| snapshot_hash_from_object_file(file))
        .collect::<Result<BTreeSet<_>, _>>()?;
    let manifest_hashes = names
        .manifests
        .iter()
        .map(|file| snapshot_hash_from_manifest_file(file))
        .collect::<Result<BTreeSet<_>, _>>()?;
    if snapshot_hashes != manifest_hashes {
        return Err(StationXmlStoreError::OrphanOrMissingSnapshot);
    }
    Ok(names)
}

fn read_bounded_file(
    root: &Path,
    file_name: &str,
    maximum: usize,
) -> Result<Vec<u8>, StationXmlStoreError> {
    validate_file_name(file_name)?;
    let path = root.join(file_name);
    let metadata = fs::symlink_metadata(&path).map_err(|source| StationXmlStoreError::Io {
        operation: "inspect_stationxml_store_object",
        path: path.clone(),
        source,
    })?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Err(StationXmlStoreError::UnexpectedEntry {
            file_name: file_name.to_owned(),
        });
    }
    let maximum_u64 = u64::try_from(maximum).unwrap_or(u64::MAX);
    if metadata.len() > maximum_u64 {
        return Err(StationXmlStoreError::ObjectTooLarge {
            file_name: file_name.to_owned(),
            observed: metadata.len(),
            maximum: maximum_u64,
        });
    }
    let capacity = usize::try_from(metadata.len())
        .unwrap_or(maximum)
        .min(maximum);
    let mut bytes = Vec::with_capacity(capacity);
    let mut file = File::open(&path).map_err(|source| StationXmlStoreError::Io {
        operation: "open_stationxml_store_object",
        path: path.clone(),
        source,
    })?;
    let read_limit = maximum_u64.saturating_add(1);
    file.by_ref()
        .take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|source| StationXmlStoreError::Io {
            operation: "read_stationxml_store_object",
            path,
            source,
        })?;
    if bytes.len() > maximum {
        return Err(StationXmlStoreError::ObjectTooLarge {
            file_name: file_name.to_owned(),
            observed: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            maximum: maximum_u64,
        });
    }
    Ok(bytes)
}

fn validate_transition_snapshot_reference(
    store: &FilesystemStationXmlStore,
    transition: &LiveStationXmlTransition,
) -> Result<(), StationXmlStoreError> {
    if transition.schema_version != LIVE_STATIONXML_TRANSITION_SCHEMA {
        return Err(StationXmlStoreError::UnsupportedSchema {
            kind: "live StationXML transition",
            observed: transition.schema_version.to_owned(),
            supported: LIVE_STATIONXML_TRANSITION_SCHEMA,
        });
    }
    if transition_requires_snapshot(&transition.transition) {
        let hash = transition
            .snapshot_sha256
            .as_deref()
            .ok_or(StationXmlStoreError::TransitionSequence {
                reason: "successful transition omitted its snapshot hash",
            })
            .and_then(|value| Ok(ContentHash::from_hex(value)?))?;
        let _verified = store.load_snapshot(hash)?;
    }
    Ok(())
}

fn validate_verified_transition_snapshot_reference(
    stored_snapshots: &BTreeSet<ContentHash>,
    record: &VerifiedStoredStationXmlTransition,
) -> Result<(), StationXmlStoreError> {
    if transition_requires_snapshot(&record.transition.transition) {
        let hash = record
            .transition
            .snapshot_sha256
            .as_deref()
            .ok_or(StationXmlStoreError::TransitionSequence {
                reason: "successful transition omitted its snapshot hash",
            })
            .and_then(|value| Ok(ContentHash::from_hex(value)?))?;
        if !stored_snapshots.contains(&hash) {
            return Err(StationXmlStoreError::TransitionSequence {
                reason: "successful transition references an absent snapshot",
            });
        }
    }
    if let Some(attempt) = record.retrieval_attempt()
        && attempt.adapter_outcome == LiveStationXmlRetrievalAdapterOutcome::RegistryProcessed
    {
        let hash = attempt
            .admitted_snapshot_sha256
            .as_deref()
            .ok_or(StationXmlStoreError::TransitionSequence {
                reason: "registry-processed retrieval attempt omitted its admitted snapshot hash",
            })
            .and_then(|value| Ok(ContentHash::from_hex(value)?))?;
        if !stored_snapshots.contains(&hash) {
            return Err(StationXmlStoreError::TransitionSequence {
                reason: "registry-processed retrieval attempt references an absent snapshot",
            });
        }
    }
    Ok(())
}

fn validate_retrieval_attempt_snapshot_reference(
    store: &FilesystemStationXmlStore,
    attempt: &LiveStationXmlRetrievalAttemptEvidence,
) -> Result<(), StationXmlStoreError> {
    if attempt.adapter_outcome != LiveStationXmlRetrievalAdapterOutcome::RegistryProcessed {
        return Ok(());
    }
    let hash = attempt
        .admitted_snapshot_sha256
        .as_deref()
        .ok_or(StationXmlStoreError::TransitionSequence {
            reason: "registry-processed retrieval attempt omitted its admitted snapshot hash",
        })
        .and_then(|value| Ok(ContentHash::from_hex(value)?))?;
    let _verified = store.load_snapshot(hash)?;
    Ok(())
}

fn transition_requires_snapshot(outcome: &LiveStationXmlTransitionOutcome) -> bool {
    matches!(
        outcome,
        LiveStationXmlTransitionOutcome::Activated { .. }
            | LiveStationXmlTransitionOutcome::ContentConfirmed
            | LiveStationXmlTransitionOutcome::RolledBack { .. }
    )
}

struct TransitionSessionVerifier {
    expected_ordinal: u64,
    expected_previous: Option<ContentHash>,
    active_version: Option<u64>,
    active_snapshot: Option<ContentHash>,
    registry_session: Option<TransportSessionId>,
}

impl TransitionSessionVerifier {
    fn new() -> Self {
        Self {
            expected_ordinal: 1,
            expected_previous: None,
            active_version: None,
            active_snapshot: None,
            registry_session: None,
        }
    }

    fn advance(
        &mut self,
        record: &VerifiedStoredStationXmlTransition,
    ) -> Result<(), StationXmlStoreError> {
        if self
            .registry_session
            .as_ref()
            .is_some_and(|session| session != record.registry_session())
        {
            return Err(StationXmlStoreError::TransitionSequence {
                reason: "one transition chain contains multiple registry sessions",
            });
        }
        self.registry_session
            .get_or_insert_with(|| record.registry_session().clone());
        let transition = record.transition();
        if transition.transition_ordinal != self.expected_ordinal
            || record.previous_record_sha256() != self.expected_previous
        {
            return Err(StationXmlStoreError::TransitionSequence {
                reason: "transition ordinals or previous-record hashes are not contiguous",
            });
        }
        if transition.active_version_before != self.active_version {
            return Err(StationXmlStoreError::TransitionSequence {
                reason: "transition active version does not continue the prior state",
            });
        }
        match transition.transition {
            LiveStationXmlTransitionOutcome::Activated { .. }
            | LiveStationXmlTransitionOutcome::RolledBack { .. } => {
                self.active_version = transition.active_version_after;
                self.active_snapshot = Some(transition_snapshot_hash(transition)?);
            }
            LiveStationXmlTransitionOutcome::ContentConfirmed => {
                if self.active_snapshot != Some(transition_snapshot_hash(transition)?) {
                    return Err(StationXmlStoreError::TransitionSequence {
                        reason: "confirmation content does not match the active snapshot",
                    });
                }
                self.active_version = transition.active_version_after;
            }
            LiveStationXmlTransitionOutcome::CandidateRejected { .. }
            | LiveStationXmlTransitionOutcome::RefreshFailed { .. } => {
                if transition.active_version_after != self.active_version {
                    return Err(StationXmlStoreError::TransitionSequence {
                        reason: "failed transition changed the active version",
                    });
                }
            }
        }
        self.expected_previous = Some(record.transition_record_sha256());
        self.expected_ordinal = self.expected_ordinal.checked_add(1).ok_or(
            StationXmlStoreError::TransitionSequence {
                reason: "transition ordinal overflowed",
            },
        )?;
        Ok(())
    }
}

fn transition_snapshot_hash(
    transition: &LiveStationXmlTransition,
) -> Result<ContentHash, StationXmlStoreError> {
    transition
        .snapshot_sha256
        .as_deref()
        .ok_or(StationXmlStoreError::TransitionSequence {
            reason: "successful transition omitted its snapshot hash",
        })
        .and_then(|value| Ok(ContentHash::from_hex(value)?))
}

fn require_canonical_json<T: Serialize>(
    kind: &'static str,
    observed: &[u8],
    value: &T,
) -> Result<(), StationXmlStoreError> {
    let canonical = serde_json::to_vec(value)
        .map_err(|source| StationXmlStoreError::JsonEncode { kind, source })?;
    if canonical != observed {
        return Err(StationXmlStoreError::NonCanonicalJson { kind });
    }
    Ok(())
}

fn snapshot_file_name(hash: ContentHash) -> String {
    format!("{}{SNAPSHOT_SUFFIX}", hash.to_hex())
}

fn snapshot_manifest_file_name(hash: ContentHash) -> String {
    format!("{}{SNAPSHOT_MANIFEST_SUFFIX}", hash.to_hex())
}

fn snapshot_hash_from_object_file(file_name: &str) -> Result<ContentHash, StationXmlStoreError> {
    validate_file_name(file_name)?;
    let hash = file_name.strip_suffix(SNAPSHOT_SUFFIX).ok_or_else(|| {
        StationXmlStoreError::InvalidFileName {
            file_name: file_name.to_owned(),
        }
    })?;
    Ok(ContentHash::from_hex(hash)?)
}

fn snapshot_hash_from_manifest_file(file_name: &str) -> Result<ContentHash, StationXmlStoreError> {
    validate_file_name(file_name)?;
    let hash = file_name
        .strip_suffix(SNAPSHOT_MANIFEST_SUFFIX)
        .ok_or_else(|| StationXmlStoreError::InvalidFileName {
            file_name: file_name.to_owned(),
        })?;
    Ok(ContentHash::from_hex(hash)?)
}

fn registry_session_hash(session: &TransportSessionId) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-stationxml-registry-session-v1\0");
    hasher.update(session.as_str().as_bytes());
    ContentHash::from_bytes(hasher.finalize().into())
}

fn transition_file_name(
    session_hash: ContentHash,
    ordinal: u64,
) -> Result<String, StationXmlStoreError> {
    if ordinal == 0 {
        return Err(StationXmlStoreError::TransitionSequence {
            reason: "transition ordinal must be nonzero",
        });
    }
    Ok(format!(
        "{}.{ordinal:0TRANSITION_ORDINAL_WIDTH$}{TRANSITION_SUFFIX}",
        session_hash.to_hex()
    ))
}

fn parse_transition_file_name(file_name: &str) -> Result<(ContentHash, u64), StationXmlStoreError> {
    validate_file_name(file_name)?;
    let stem = file_name.strip_suffix(TRANSITION_SUFFIX).ok_or_else(|| {
        StationXmlStoreError::InvalidFileName {
            file_name: file_name.to_owned(),
        }
    })?;
    let (session_hash, ordinal) =
        stem.rsplit_once('.')
            .ok_or_else(|| StationXmlStoreError::InvalidFileName {
                file_name: file_name.to_owned(),
            })?;
    if ordinal.len() != TRANSITION_ORDINAL_WIDTH
        || !ordinal.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(StationXmlStoreError::InvalidFileName {
            file_name: file_name.to_owned(),
        });
    }
    let ordinal = ordinal
        .parse::<u64>()
        .map_err(|_| StationXmlStoreError::InvalidFileName {
            file_name: file_name.to_owned(),
        })?;
    if ordinal == 0 {
        return Err(StationXmlStoreError::InvalidFileName {
            file_name: file_name.to_owned(),
        });
    }
    Ok((ContentHash::from_hex(session_hash)?, ordinal))
}

fn validate_file_name(file_name: &str) -> Result<(), StationXmlStoreError> {
    let path = Path::new(file_name);
    let mut components = path.components();
    let first = components.next();
    if file_name.is_empty()
        || components.next().is_some()
        || !matches!(first, Some(Component::Normal(_)))
    {
        return Err(StationXmlStoreError::InvalidFileName {
            file_name: file_name.to_owned(),
        });
    }
    Ok(())
}

fn compare_field(
    field: &'static str,
    expected: &str,
    observed: &str,
) -> Result<(), StationXmlStoreError> {
    if expected != observed {
        return Err(StationXmlStoreError::FieldMismatch {
            field,
            expected: expected.to_owned(),
            observed: observed.to_owned(),
        });
    }
    Ok(())
}

fn sha256(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

struct OrderedEntryHasher(Sha256);

impl OrderedEntryHasher {
    fn new(domain: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(domain);
        Self(hasher)
    }

    fn update(&mut self, entry: &str) {
        let length = u64::try_from(entry.len()).unwrap_or(u64::MAX);
        self.0.update(length.to_be_bytes());
        self.0.update(entry.as_bytes());
    }

    fn finish(self) -> String {
        ContentHash::from_bytes(self.0.finalize().into()).to_hex()
    }
}
