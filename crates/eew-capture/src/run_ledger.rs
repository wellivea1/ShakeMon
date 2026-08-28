use std::{collections::BTreeMap, sync::Arc};

use eew_domain::{
    ContentHash, EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;

use crate::{
    CaptureError, CaptureReceipt, CaptureStorage, VerifiedCapture, capture_record_identity_hash,
    encode_envelope, envelope::sha256, verify_capture_directory_bounded,
};

pub const CAPTURE_RUN_LEDGER_START_SCHEMA: &str = "eew.capture-run-ledger.start/1";
pub const CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA: &str = "eew.capture-run-ledger.admission/1";
pub const CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA: &str = "eew.capture-run-ledger.resolution/1";
pub const CAPTURE_RUN_LEDGER_FINAL_SCHEMA: &str = "eew.capture-run-ledger.final/1";
pub const CAPTURE_RUN_LEDGER_VERIFICATION_SCHEMA: &str = "eew.capture-run-ledger.verification/1";
pub const CAPTURE_RUN_LEDGER_CROSS_CHECK_SCHEMA: &str =
    "eew.capture-run-ledger.capture-cross-check/1";
pub const CAPTURE_RECORD_FINGERPRINT_ALGORITHM: &str = "capture-format-1-record-id-and-sha256-v1";

pub const MAX_CAPTURE_RUN_LEDGER_RECORDS: u64 = 1_000_000;
pub const MAX_CAPTURE_RUN_LEDGER_QUEUE_CAPACITY: u64 = 4_096;
pub const MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES: usize = 64 * 1024;
pub const MAX_CAPTURE_RUN_LEDGER_ADMISSION_TIMEOUT_MILLIS: u64 = 60_000;
pub const MAX_CAPTURE_RUN_LEDGER_SHUTDOWN_TIMEOUT_MILLIS: u64 = 10 * 60_000;

const START_SUFFIX: &str = ".capture-run-start.json";
const ADMISSION_SUFFIX: &str = ".capture-admission.json";
const RESOLUTION_SUFFIX: &str = ".capture-resolution.json";
const FINAL_SUFFIX: &str = ".capture-run-final.json";
const QUALIFICATION: &str =
    "non-scientific capture-tee component evidence only; not live or operational qualification";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureRecordFingerprint {
    pub record_id: String,
    pub payload_sha256: String,
    pub payload_size_bytes: u64,
}

pub fn fingerprint_capture_record(
    record: &RawTransportRecord,
) -> Result<CaptureRecordFingerprint, CaptureRunLedgerError> {
    let encoded = encode_envelope(record)?;
    let payload_size_bytes =
        u64::try_from(record.payload().len()).map_err(|_| CaptureRunLedgerError::InvalidField {
            field: "payload_size_bytes",
            reason: "payload length does not fit u64".to_owned(),
        })?;
    Ok(CaptureRecordFingerprint {
        record_id: encoded.record_id().to_hex(),
        payload_sha256: encoded.payload_hash().to_hex(),
        payload_size_bytes,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureRunLedgerBounds {
    max_records: u64,
    priority_queue_capacity: u64,
    persistence_queue_capacity: u64,
    maximum_in_flight: u64,
    admission_timeout_millis: u64,
    shutdown_drain_timeout_millis: u64,
}

impl CaptureRunLedgerBounds {
    pub fn new(
        max_records: u64,
        priority_queue_capacity: u64,
        persistence_queue_capacity: u64,
        maximum_in_flight: u64,
        admission_timeout_millis: u64,
        shutdown_drain_timeout_millis: u64,
    ) -> Result<Self, CaptureRunLedgerError> {
        validate_range("max_records", max_records, MAX_CAPTURE_RUN_LEDGER_RECORDS)?;
        validate_range(
            "priority_queue_capacity",
            priority_queue_capacity,
            MAX_CAPTURE_RUN_LEDGER_QUEUE_CAPACITY,
        )?;
        validate_range(
            "persistence_queue_capacity",
            persistence_queue_capacity,
            MAX_CAPTURE_RUN_LEDGER_QUEUE_CAPACITY,
        )?;
        validate_range("maximum_in_flight", maximum_in_flight, max_records)?;
        validate_range(
            "admission_timeout_millis",
            admission_timeout_millis,
            MAX_CAPTURE_RUN_LEDGER_ADMISSION_TIMEOUT_MILLIS,
        )?;
        validate_range(
            "shutdown_drain_timeout_millis",
            shutdown_drain_timeout_millis,
            MAX_CAPTURE_RUN_LEDGER_SHUTDOWN_TIMEOUT_MILLIS,
        )?;
        let _maximum_objects = max_records
            .checked_mul(2)
            .and_then(|value| value.checked_add(2))
            .ok_or_else(|| CaptureRunLedgerError::InvalidField {
                field: "max_records",
                reason: "ledger object-count budget overflowed u64".to_owned(),
            })?;
        Ok(Self {
            max_records,
            priority_queue_capacity,
            persistence_queue_capacity,
            maximum_in_flight,
            admission_timeout_millis,
            shutdown_drain_timeout_millis,
        })
    }

    #[must_use]
    pub const fn max_records(self) -> u64 {
        self.max_records
    }

    #[must_use]
    pub const fn priority_queue_capacity(self) -> u64 {
        self.priority_queue_capacity
    }

    #[must_use]
    pub const fn persistence_queue_capacity(self) -> u64 {
        self.persistence_queue_capacity
    }

    #[must_use]
    pub const fn maximum_in_flight(self) -> u64 {
        self.maximum_in_flight
    }

    #[must_use]
    pub const fn admission_timeout_millis(self) -> u64 {
        self.admission_timeout_millis
    }

    #[must_use]
    pub const fn shutdown_drain_timeout_millis(self) -> u64 {
        self.shutdown_drain_timeout_millis
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureRunLedgerRegistration {
    run_id: String,
    run_id_sha256: ContentHash,
    evidence_class: EvidenceClass,
    bounds: CaptureRunLedgerBounds,
}

impl CaptureRunLedgerRegistration {
    pub fn new(
        run_id: impl Into<String>,
        evidence_class: EvidenceClass,
        bounds: CaptureRunLedgerBounds,
    ) -> Result<Self, CaptureRunLedgerError> {
        let run_id = run_id.into();
        validate_run_id(&run_id)?;
        if !matches!(
            evidence_class,
            EvidenceClass::SyntheticFaultInjection | EvidenceClass::ComponentOnly
        ) {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "evidence_class",
                reason:
                    "version 1 is limited to synthetic fault-injection or component-only evidence"
                        .to_owned(),
            });
        }
        let run_id_sha256 = sha256(run_id.as_bytes());
        Ok(Self {
            run_id,
            run_id_sha256,
            evidence_class,
            bounds,
        })
    }

    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    #[must_use]
    pub const fn run_id_sha256(&self) -> ContentHash {
        self.run_id_sha256
    }

    #[must_use]
    pub const fn evidence_class(&self) -> EvidenceClass {
        self.evidence_class
    }

    #[must_use]
    pub const fn bounds(&self) -> CaptureRunLedgerBounds {
        self.bounds
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum PriorityCaptureDisposition {
    Verified {
        fingerprint: CaptureRecordFingerprint,
    },
    QueueFull,
    ChannelClosed,
    VerificationFailed {
        category: String,
    },
    ShutdownIncomplete,
}

impl PriorityCaptureDisposition {
    pub fn verification_failed(category: impl Into<String>) -> Result<Self, CaptureRunLedgerError> {
        let category = category.into();
        validate_category("priority.category", &category)?;
        Ok(Self::VerificationFailed { category })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureReceiptReference {
    pub result_schema_version: String,
    pub evidence_class: String,
    pub record_id: String,
    pub chunk_id: String,
    pub payload_sha256: String,
    pub manifest_sha256: String,
    pub chunk_file: String,
    pub manifest_file: String,
    pub payload_size_bytes: u64,
}

impl From<&CaptureReceipt> for CaptureReceiptReference {
    fn from(value: &CaptureReceipt) -> Self {
        Self {
            result_schema_version: value.result_schema_version.to_owned(),
            evidence_class: value.evidence_class.to_owned(),
            record_id: value.record_id.clone(),
            chunk_id: value.chunk_id.clone(),
            payload_sha256: value.payload_sha256.clone(),
            manifest_sha256: value.manifest_sha256.clone(),
            chunk_file: value.chunk_file.clone(),
            manifest_file: value.manifest_file.clone(),
            payload_size_bytes: value.payload_size_bytes,
        }
    }
}

impl CaptureReceiptReference {
    /// Reconstructs the released capture receipt after strict reference validation.
    ///
    /// Callers reading a run-ledger resolution must still validate that resolution
    /// against its registration and admission before using this conversion. This
    /// method independently rejects unknown schemas, evidence classes, hashes, and
    /// object names so the owned strings cannot bypass the released receipt shape.
    pub fn into_capture_receipt(self) -> Result<CaptureReceipt, CaptureRunLedgerError> {
        validate_capture_receipt_reference(&self)?;
        let evidence_class = match self.evidence_class.as_str() {
            "prospective" => "prospective",
            "captured_latency_replay" => "captured_latency_replay",
            "modeled_latency_replay" => "modeled_latency_replay",
            "historical_scientific_replay" => "historical_scientific_replay",
            "synthetic_fault_injection" => "synthetic_fault_injection",
            "component_only" => "component_only",
            observed => {
                return Err(CaptureRunLedgerError::InvalidField {
                    field: "capture.evidence_class",
                    reason: format!("unsupported evidence class `{observed}`"),
                });
            }
        };
        Ok(CaptureReceipt {
            result_schema_version: "eew.capture.receipt/1",
            evidence_class,
            record_id: self.record_id,
            chunk_id: self.chunk_id,
            payload_sha256: self.payload_sha256,
            manifest_sha256: self.manifest_sha256,
            chunk_file: self.chunk_file,
            manifest_file: self.manifest_file,
            payload_size_bytes: self.payload_size_bytes,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum PersistenceCaptureDisposition {
    Persisted { capture: CaptureReceiptReference },
    QueueFull,
    ChannelClosed,
    CaptureFailed { category: String },
    ShutdownIncomplete,
}

impl PersistenceCaptureDisposition {
    pub fn capture_failed(category: impl Into<String>) -> Result<Self, CaptureRunLedgerError> {
        let category = category.into();
        validate_category("persistence.category", &category)?;
        Ok(Self::CaptureFailed { category })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureRunLedgerAdmissionReceipt {
    pub ingress_ordinal: u64,
    pub admission_file: String,
    pub admission_sha256: String,
    pub fingerprint: CaptureRecordFingerprint,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureRunLedgerResolutionReceipt {
    pub ingress_ordinal: u64,
    pub resolution_file: String,
    pub resolution_sha256: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureRunLedgerTermination {
    NormalDrain,
    RecoveredShutdownIncomplete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureRunLedgerStatus {
    Open,
    FinalizedNormal,
    FinalizedRecovered,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureRunLedgerObjectKind {
    Start,
    Admission,
    Resolution,
    Final,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureRunLedgerVerificationSummary {
    pub schema_version: &'static str,
    pub run_id_sha256: String,
    pub status: CaptureRunLedgerStatus,
    pub admission_count: u64,
    pub resolution_count: u64,
    pub unresolved_count: u64,
    pub priority_verified_count: u64,
    pub persistence_persisted_count: u64,
    pub start_sha256: String,
    pub admission_head_sha256: Option<String>,
    pub resolution_head_sha256: Option<String>,
    pub final_sha256: Option<String>,
    pub complete_exposure: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureRunLedgerCrossCheckSummary {
    pub schema_version: &'static str,
    pub run_id_sha256: String,
    pub ledger_status: CaptureRunLedgerStatus,
    pub ledger_admissions: u64,
    pub persisted_resolutions: u64,
    pub verified_capture_records: u64,
    pub referenced_capture_records: u64,
    pub unreferenced_capture_records: u64,
    pub all_persisted_resolutions_verified: bool,
    pub complete_exposure: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredStart {
    schema_version: String,
    run_id: String,
    run_id_sha256: String,
    evidence_class: EvidenceClass,
    max_records: u64,
    priority_queue_capacity: u64,
    persistence_queue_capacity: u64,
    maximum_in_flight: u64,
    admission_timeout_millis: u64,
    shutdown_drain_timeout_millis: u64,
    fingerprint_algorithm: String,
    priority_branch: String,
    persistence_branch: String,
    branch_offer_order: [String; 2],
    complete_exposure_capable: bool,
    provider_contacted: bool,
    scientific_processing: bool,
    experimental: bool,
    warning_capability: bool,
    qualification: String,
}

impl StoredStart {
    fn from_registration(registration: &CaptureRunLedgerRegistration) -> Self {
        let bounds = registration.bounds();
        Self {
            schema_version: CAPTURE_RUN_LEDGER_START_SCHEMA.to_owned(),
            run_id: registration.run_id().to_owned(),
            run_id_sha256: registration.run_id_sha256().to_hex(),
            evidence_class: registration.evidence_class(),
            max_records: bounds.max_records(),
            priority_queue_capacity: bounds.priority_queue_capacity(),
            persistence_queue_capacity: bounds.persistence_queue_capacity(),
            maximum_in_flight: bounds.maximum_in_flight(),
            admission_timeout_millis: bounds.admission_timeout_millis(),
            shutdown_drain_timeout_millis: bounds.shutdown_drain_timeout_millis(),
            fingerprint_algorithm: CAPTURE_RECORD_FINGERPRINT_ALGORITHM.to_owned(),
            priority_branch: "non_scientific_exact_fingerprint_verifier_v1".to_owned(),
            persistence_branch: "capture_format_1_readback_v1".to_owned(),
            branch_offer_order: ["priority".to_owned(), "persistence".to_owned()],
            complete_exposure_capable: false,
            provider_contacted: false,
            scientific_processing: false,
            experimental: true,
            warning_capability: false,
            qualification: QUALIFICATION.to_owned(),
        }
    }

    fn validate(&self) -> Result<CaptureRunLedgerRegistration, CaptureRunLedgerError> {
        require_schema(
            "start",
            &self.schema_version,
            CAPTURE_RUN_LEDGER_START_SCHEMA,
        )?;
        require_exact(
            "fingerprint_algorithm",
            &self.fingerprint_algorithm,
            CAPTURE_RECORD_FINGERPRINT_ALGORITHM,
        )?;
        require_exact(
            "priority_branch",
            &self.priority_branch,
            "non_scientific_exact_fingerprint_verifier_v1",
        )?;
        require_exact(
            "persistence_branch",
            &self.persistence_branch,
            "capture_format_1_readback_v1",
        )?;
        if self.branch_offer_order != ["priority", "persistence"] {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "branch_offer_order",
                reason: "must be exactly priority then persistence".to_owned(),
            });
        }
        if self.complete_exposure_capable
            || self.provider_contacted
            || self.scientific_processing
            || !self.experimental
            || self.warning_capability
            || self.qualification != QUALIFICATION
        {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "start claim limits",
                reason: "version 1 claim limits were changed".to_owned(),
            });
        }
        let bounds = CaptureRunLedgerBounds::new(
            self.max_records,
            self.priority_queue_capacity,
            self.persistence_queue_capacity,
            self.maximum_in_flight,
            self.admission_timeout_millis,
            self.shutdown_drain_timeout_millis,
        )?;
        let registration =
            CaptureRunLedgerRegistration::new(&self.run_id, self.evidence_class, bounds)?;
        require_exact(
            "run_id_sha256",
            &self.run_id_sha256,
            &registration.run_id_sha256().to_hex(),
        )?;
        Ok(registration)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredAdmission {
    schema_version: String,
    run_id_sha256: String,
    ingress_ordinal: u64,
    previous_admission_sha256: Option<String>,
    provider: String,
    endpoint: String,
    session: String,
    source_original: String,
    source_canonical: String,
    sequence: u64,
    arrival_utc_unix_nanos: i64,
    arrival_monotonic_nanos: u64,
    evidence_class: EvidenceClass,
    fingerprint: CaptureRecordFingerprint,
}

impl StoredAdmission {
    fn from_record(
        registration: &CaptureRunLedgerRegistration,
        ingress_ordinal: u64,
        previous_admission_sha256: Option<String>,
        record: &RawTransportRecord,
        fingerprint: CaptureRecordFingerprint,
    ) -> Self {
        let identity = record.metadata().identity();
        Self {
            schema_version: CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA.to_owned(),
            run_id_sha256: registration.run_id_sha256().to_hex(),
            ingress_ordinal,
            previous_admission_sha256,
            provider: identity.provider().as_str().to_owned(),
            endpoint: identity.endpoint().as_str().to_owned(),
            session: identity.session().as_str().to_owned(),
            source_original: identity.source().original().to_owned(),
            source_canonical: identity.source().canonical().to_owned(),
            sequence: identity.sequence().get(),
            arrival_utc_unix_nanos: record.metadata().arrival_utc().utc().unix_nanos(),
            arrival_monotonic_nanos: record.metadata().arrival_monotonic().nanos(),
            evidence_class: record.metadata().evidence_class(),
            fingerprint,
        }
    }

    fn validate(
        &self,
        registration: &CaptureRunLedgerRegistration,
    ) -> Result<(), CaptureRunLedgerError> {
        require_schema(
            "admission",
            &self.schema_version,
            CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA,
        )?;
        require_exact(
            "run_id_sha256",
            &self.run_id_sha256,
            &registration.run_id_sha256().to_hex(),
        )?;
        if self.ingress_ordinal == 0 || self.ingress_ordinal > registration.bounds().max_records() {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "ingress_ordinal",
                reason: "ordinal is zero or exceeds the registered record bound".to_owned(),
            });
        }
        let metadata = self.to_record_metadata()?;
        let identity_hash = capture_record_identity_hash(metadata.identity())?;
        require_exact(
            "fingerprint.record_id",
            &self.fingerprint.record_id,
            &identity_hash.to_hex(),
        )?;
        if self.evidence_class != registration.evidence_class() {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "evidence_class",
                reason: "admission evidence class disagrees with the run registration".to_owned(),
            });
        }
        validate_fingerprint(&self.fingerprint)?;
        Ok(())
    }

    fn to_record_metadata(&self) -> Result<RawRecordMetadata, CaptureRunLedgerError> {
        Ok(RawRecordMetadata::new(
            RecordIdentity::new(
                ProviderId::new(self.provider.clone())?,
                EndpointId::new(self.endpoint.clone())?,
                TransportSessionId::new(self.session.clone())?,
                SourceIdentity::new(self.source_original.clone(), self.source_canonical.clone())?,
                RecordSequence::new(self.sequence)?,
            ),
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                self.arrival_utc_unix_nanos,
            )?),
            MonotonicTimestamp::from_nanos(self.arrival_monotonic_nanos),
            self.evidence_class,
        ))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredResolution {
    schema_version: String,
    run_id_sha256: String,
    ingress_ordinal: u64,
    admission_sha256: String,
    previous_resolution_sha256: Option<String>,
    priority: PriorityCaptureDisposition,
    persistence: PersistenceCaptureDisposition,
    complete_exposure: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredFinal {
    schema_version: String,
    run_id_sha256: String,
    start_sha256: String,
    admission_head_sha256: Option<String>,
    resolution_head_sha256: Option<String>,
    admission_count: u64,
    resolution_count: u64,
    unresolved_count: u64,
    priority_verified_count: u64,
    persistence_persisted_count: u64,
    termination: CaptureRunLedgerTermination,
    complete_exposure: bool,
    provider_contacted: bool,
    scientific_processing: bool,
    experimental: bool,
    warning_capability: bool,
    qualification: String,
}

#[derive(Deserialize)]
struct SchemaProbe {
    schema_version: String,
}

#[derive(Clone, Debug)]
struct VerifiedAdmission {
    record: StoredAdmission,
    sha256: ContentHash,
}

#[derive(Clone, Debug)]
struct VerifiedResolution {
    record: StoredResolution,
    sha256: ContentHash,
}

#[derive(Clone, Debug)]
pub struct VerifiedCaptureRunLedger {
    registration: CaptureRunLedgerRegistration,
    start_sha256: ContentHash,
    admissions: Vec<VerifiedAdmission>,
    resolutions: Vec<VerifiedResolution>,
    final_record: Option<(StoredFinal, ContentHash)>,
    summary: CaptureRunLedgerVerificationSummary,
}

impl VerifiedCaptureRunLedger {
    #[must_use]
    pub const fn registration(&self) -> &CaptureRunLedgerRegistration {
        &self.registration
    }

    #[must_use]
    pub const fn summary(&self) -> &CaptureRunLedgerVerificationSummary {
        &self.summary
    }
}

pub struct CaptureRunLedgerWriter {
    storage: Arc<dyn CaptureStorage>,
    registration: CaptureRunLedgerRegistration,
    start_sha256: ContentHash,
    admissions: Vec<VerifiedAdmission>,
    resolutions: Vec<VerifiedResolution>,
    finalized: bool,
}

impl CaptureRunLedgerWriter {
    pub fn start(
        storage: Arc<dyn CaptureStorage>,
        registration: CaptureRunLedgerRegistration,
    ) -> Result<Self, CaptureRunLedgerError> {
        let names = storage.list_file_names()?;
        if !names.is_empty() {
            return Err(CaptureRunLedgerError::NonEmptyRoot {
                object_count: names.len(),
            });
        }
        let record = StoredStart::from_registration(&registration);
        let bytes = canonical_bytes("capture run start", &record)?;
        let file_name = start_file_name(registration.run_id_sha256());
        write_and_verify_exact(storage.as_ref(), &file_name, &bytes)?;
        let start_sha256 = sha256(&bytes);
        Ok(Self {
            storage,
            registration,
            start_sha256,
            admissions: Vec::new(),
            resolutions: Vec::new(),
            finalized: false,
        })
    }

    #[must_use]
    pub const fn registration(&self) -> &CaptureRunLedgerRegistration {
        &self.registration
    }

    pub fn admit(
        &mut self,
        record: &RawTransportRecord,
    ) -> Result<CaptureRunLedgerAdmissionReceipt, CaptureRunLedgerError> {
        self.require_open()?;
        let ingress_ordinal = u64::try_from(self.admissions.len())
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(CaptureRunLedgerError::OrdinalOverflow)?;
        if ingress_ordinal > self.registration.bounds().max_records() {
            return Err(CaptureRunLedgerError::RecordLimitExceeded {
                maximum: self.registration.bounds().max_records(),
            });
        }
        let fingerprint = fingerprint_capture_record(record)?;
        let previous = self.admissions.last().map(|value| value.sha256.to_hex());
        let stored = StoredAdmission::from_record(
            &self.registration,
            ingress_ordinal,
            previous,
            record,
            fingerprint.clone(),
        );
        stored.validate(&self.registration)?;
        let bytes = canonical_bytes("capture run admission", &stored)?;
        let file_name = admission_file_name(self.registration.run_id_sha256(), ingress_ordinal)?;
        write_and_verify_exact(self.storage.as_ref(), &file_name, &bytes)?;
        let verified = verify_admission_bytes(
            &file_name,
            &bytes,
            &self.registration,
            self.admissions.last().map(|value| value.sha256),
            ingress_ordinal,
        )?;
        let receipt = CaptureRunLedgerAdmissionReceipt {
            ingress_ordinal,
            admission_file: file_name,
            admission_sha256: verified.sha256.to_hex(),
            fingerprint,
        };
        self.admissions.push(verified);
        Ok(receipt)
    }

    pub fn resolve(
        &mut self,
        ingress_ordinal: u64,
        priority: PriorityCaptureDisposition,
        persistence: PersistenceCaptureDisposition,
    ) -> Result<CaptureRunLedgerResolutionReceipt, CaptureRunLedgerError> {
        self.require_open()?;
        let expected = u64::try_from(self.resolutions.len())
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(CaptureRunLedgerError::OrdinalOverflow)?;
        if ingress_ordinal != expected {
            return Err(CaptureRunLedgerError::ResolutionOrder {
                expected,
                observed: ingress_ordinal,
            });
        }
        let admission_index = usize::try_from(ingress_ordinal - 1)
            .map_err(|_| CaptureRunLedgerError::OrdinalOverflow)?;
        let admission = self
            .admissions
            .get(admission_index)
            .ok_or(CaptureRunLedgerError::MissingAdmission { ingress_ordinal })?;
        validate_dispositions(
            ingress_ordinal,
            admission.record.evidence_class,
            &admission.record.fingerprint,
            &priority,
            &persistence,
        )?;
        let stored = StoredResolution {
            schema_version: CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA.to_owned(),
            run_id_sha256: self.registration.run_id_sha256().to_hex(),
            ingress_ordinal,
            admission_sha256: admission.sha256.to_hex(),
            previous_resolution_sha256: self.resolutions.last().map(|value| value.sha256.to_hex()),
            priority,
            persistence,
            complete_exposure: false,
        };
        let bytes = canonical_bytes("capture run resolution", &stored)?;
        let file_name = resolution_file_name(self.registration.run_id_sha256(), ingress_ordinal)?;
        write_and_verify_exact(self.storage.as_ref(), &file_name, &bytes)?;
        let verified = verify_resolution_bytes(
            &file_name,
            &bytes,
            &self.registration,
            admission,
            self.resolutions.last().map(|value| value.sha256),
            expected,
        )?;
        let receipt = CaptureRunLedgerResolutionReceipt {
            ingress_ordinal,
            resolution_file: file_name,
            resolution_sha256: verified.sha256.to_hex(),
        };
        self.resolutions.push(verified);
        Ok(receipt)
    }

    pub fn finalize(
        &mut self,
    ) -> Result<CaptureRunLedgerVerificationSummary, CaptureRunLedgerError> {
        self.finalize_with_termination(CaptureRunLedgerTermination::NormalDrain)
    }

    fn finalize_with_termination(
        &mut self,
        termination: CaptureRunLedgerTermination,
    ) -> Result<CaptureRunLedgerVerificationSummary, CaptureRunLedgerError> {
        self.require_open()?;
        if self.admissions.len() != self.resolutions.len() {
            return Err(CaptureRunLedgerError::UnresolvedAdmissions {
                admissions: self.admissions.len(),
                resolutions: self.resolutions.len(),
            });
        }
        let final_record = build_final(
            &self.registration,
            self.start_sha256,
            &self.admissions,
            &self.resolutions,
            termination,
        )?;
        let bytes = canonical_bytes("capture run final", &final_record)?;
        let file_name = final_file_name(self.registration.run_id_sha256());
        write_and_verify_exact(self.storage.as_ref(), &file_name, &bytes)?;
        self.finalized = true;
        Ok(verify_capture_run_ledger(
            self.storage.as_ref(),
            self.registration.bounds().max_records(),
        )?
        .summary)
    }

    fn require_open(&self) -> Result<(), CaptureRunLedgerError> {
        if self.finalized {
            Err(CaptureRunLedgerError::AlreadyFinalized)
        } else {
            Ok(())
        }
    }
}

pub fn verify_capture_run_ledger(
    storage: &dyn CaptureStorage,
    maximum_records: u64,
) -> Result<VerifiedCaptureRunLedger, CaptureRunLedgerError> {
    validate_range(
        "maximum_records",
        maximum_records,
        MAX_CAPTURE_RUN_LEDGER_RECORDS,
    )?;
    let maximum_objects =
        CaptureRunLedgerBounds::new(1, 1, 1, 1, 1, 1)?.maximum_objects_for(maximum_records)?;
    let names = storage.list_file_names()?;
    if names.len() > maximum_objects {
        return Err(CaptureRunLedgerError::ObjectLimitExceeded {
            observed: names.len(),
            maximum: maximum_objects,
        });
    }
    let start_names: Vec<&String> = names
        .iter()
        .filter(|name| name.ends_with(START_SUFFIX))
        .collect();
    if start_names.len() != 1 {
        return Err(CaptureRunLedgerError::StartObjectCount {
            observed: start_names.len(),
        });
    }
    let start_name = start_names[0];
    let start_bytes = read_bounded(storage, start_name)?;
    let start: StoredStart = parse_canonical(
        start_name,
        &start_bytes,
        CAPTURE_RUN_LEDGER_START_SCHEMA,
        "capture run start",
    )?;
    let registration = start.validate()?;
    if registration.bounds().max_records() > maximum_records {
        return Err(CaptureRunLedgerError::RecordLimitExceeded {
            maximum: maximum_records,
        });
    }
    require_exact(
        "start_file",
        start_name,
        &start_file_name(registration.run_id_sha256()),
    )?;
    let start_sha256 = sha256(&start_bytes);

    let mut admission_names: Vec<&String> = names
        .iter()
        .filter(|name| name.ends_with(ADMISSION_SUFFIX))
        .collect();
    let mut resolution_names: Vec<&String> = names
        .iter()
        .filter(|name| name.ends_with(RESOLUTION_SUFFIX))
        .collect();
    let final_names: Vec<&String> = names
        .iter()
        .filter(|name| name.ends_with(FINAL_SUFFIX))
        .collect();
    let classified = 1_usize
        .checked_add(admission_names.len())
        .and_then(|value| value.checked_add(resolution_names.len()))
        .and_then(|value| value.checked_add(final_names.len()))
        .ok_or(CaptureRunLedgerError::OrdinalOverflow)?;
    if classified != names.len() {
        let unexpected = names
            .iter()
            .find(|name| {
                !name.ends_with(START_SUFFIX)
                    && !name.ends_with(ADMISSION_SUFFIX)
                    && !name.ends_with(RESOLUTION_SUFFIX)
                    && !name.ends_with(FINAL_SUFFIX)
            })
            .cloned()
            .unwrap_or_else(|| "<unclassified>".to_owned());
        return Err(CaptureRunLedgerError::UnexpectedObject {
            file_name: unexpected,
        });
    }
    if final_names.len() > 1 {
        return Err(CaptureRunLedgerError::FinalObjectCount {
            observed: final_names.len(),
        });
    }
    if u64::try_from(admission_names.len()).unwrap_or(u64::MAX)
        > registration.bounds().max_records()
    {
        return Err(CaptureRunLedgerError::RecordLimitExceeded {
            maximum: registration.bounds().max_records(),
        });
    }
    admission_names.sort();
    resolution_names.sort();

    let mut admissions = Vec::with_capacity(admission_names.len());
    let mut previous = None;
    for (index, file_name) in admission_names.iter().enumerate() {
        let ordinal = u64::try_from(index)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(CaptureRunLedgerError::OrdinalOverflow)?;
        let bytes = read_bounded(storage, file_name)?;
        let verified = verify_admission_bytes(file_name, &bytes, &registration, previous, ordinal)?;
        previous = Some(verified.sha256);
        admissions.push(verified);
    }

    if resolution_names.len() > admissions.len() {
        return Err(CaptureRunLedgerError::UnresolvedAdmissions {
            admissions: admissions.len(),
            resolutions: resolution_names.len(),
        });
    }
    let mut resolutions = Vec::with_capacity(resolution_names.len());
    let mut previous_resolution = None;
    for (index, file_name) in resolution_names.iter().enumerate() {
        let ordinal = u64::try_from(index)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(CaptureRunLedgerError::OrdinalOverflow)?;
        let bytes = read_bounded(storage, file_name)?;
        let admission = admissions
            .get(index)
            .ok_or(CaptureRunLedgerError::MissingAdmission {
                ingress_ordinal: ordinal,
            })?;
        let verified = verify_resolution_bytes(
            file_name,
            &bytes,
            &registration,
            admission,
            previous_resolution,
            ordinal,
        )?;
        previous_resolution = Some(verified.sha256);
        resolutions.push(verified);
    }

    let final_record = if let Some(file_name) = final_names.first() {
        require_exact(
            "final_file",
            file_name,
            &final_file_name(registration.run_id_sha256()),
        )?;
        let bytes = read_bounded(storage, file_name)?;
        let record: StoredFinal = parse_canonical(
            file_name,
            &bytes,
            CAPTURE_RUN_LEDGER_FINAL_SCHEMA,
            "capture run final",
        )?;
        validate_final(
            &record,
            &registration,
            start_sha256,
            &admissions,
            &resolutions,
        )?;
        Some((record, sha256(&bytes)))
    } else {
        None
    };
    let summary = build_verification_summary(
        &registration,
        start_sha256,
        &admissions,
        &resolutions,
        final_record.as_ref(),
    )?;
    Ok(VerifiedCaptureRunLedger {
        registration,
        start_sha256,
        admissions,
        resolutions,
        final_record,
        summary,
    })
}

pub fn recover_capture_run_ledger(
    storage: Arc<dyn CaptureStorage>,
    maximum_records: u64,
) -> Result<CaptureRunLedgerVerificationSummary, CaptureRunLedgerError> {
    let verified = verify_capture_run_ledger(storage.as_ref(), maximum_records)?;
    if verified.final_record.is_some() {
        return Err(CaptureRunLedgerError::AlreadyFinalized);
    }
    let mut writer = CaptureRunLedgerWriter {
        storage,
        registration: verified.registration,
        start_sha256: verified.start_sha256,
        admissions: verified.admissions,
        resolutions: verified.resolutions,
        finalized: false,
    };
    while writer.resolutions.len() < writer.admissions.len() {
        let ordinal = u64::try_from(writer.resolutions.len())
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(CaptureRunLedgerError::OrdinalOverflow)?;
        writer.resolve(
            ordinal,
            PriorityCaptureDisposition::ShutdownIncomplete,
            PersistenceCaptureDisposition::ShutdownIncomplete,
        )?;
    }
    writer.finalize_with_termination(CaptureRunLedgerTermination::RecoveredShutdownIncomplete)
}

pub fn verify_capture_run_ledger_against_capture(
    ledger_storage: &dyn CaptureStorage,
    capture_storage: &dyn CaptureStorage,
    maximum_records: u64,
) -> Result<CaptureRunLedgerCrossCheckSummary, CaptureRunLedgerError> {
    let ledger = verify_capture_run_ledger(ledger_storage, maximum_records)?;
    if ledger.final_record.is_none() {
        return Err(CaptureRunLedgerError::LedgerOpen);
    }
    let maximum =
        usize::try_from(maximum_records).map_err(|_| CaptureRunLedgerError::InvalidField {
            field: "maximum_records",
            reason: "does not fit this platform".to_owned(),
        })?;
    let captures = verify_capture_directory_bounded(capture_storage, maximum)?;
    let mut by_record_id: BTreeMap<String, &VerifiedCapture> = captures
        .iter()
        .map(|capture| (capture.receipt().record_id.clone(), capture))
        .collect();
    let mut persisted = 0_u64;
    let mut referenced = 0_u64;
    for resolution in &ledger.resolutions {
        if let PersistenceCaptureDisposition::Persisted { capture } = &resolution.record.persistence
        {
            persisted = persisted
                .checked_add(1)
                .ok_or(CaptureRunLedgerError::OrdinalOverflow)?;
            let verified_capture = by_record_id.remove(&capture.record_id).ok_or_else(|| {
                CaptureRunLedgerError::MissingReferencedCapture {
                    record_id: capture.record_id.clone(),
                }
            })?;
            let exact = CaptureReceiptReference::from(verified_capture.receipt());
            if exact != *capture {
                return Err(CaptureRunLedgerError::CaptureReceiptMismatch {
                    record_id: capture.record_id.clone(),
                });
            }
            let admission =
                &ledger.admissions[usize::try_from(resolution.record.ingress_ordinal - 1)
                    .map_err(|_| CaptureRunLedgerError::OrdinalOverflow)?];
            if &admission.record.to_record_metadata()? != verified_capture.record().metadata() {
                return Err(CaptureRunLedgerError::CaptureMetadataMismatch {
                    ingress_ordinal: resolution.record.ingress_ordinal,
                });
            }
            let fingerprint = fingerprint_capture_record(verified_capture.record())?;
            if fingerprint != admission.record.fingerprint {
                return Err(CaptureRunLedgerError::FingerprintMismatch {
                    ingress_ordinal: resolution.record.ingress_ordinal,
                });
            }
            referenced = referenced
                .checked_add(1)
                .ok_or(CaptureRunLedgerError::OrdinalOverflow)?;
        }
    }
    Ok(CaptureRunLedgerCrossCheckSummary {
        schema_version: CAPTURE_RUN_LEDGER_CROSS_CHECK_SCHEMA,
        run_id_sha256: ledger.registration.run_id_sha256().to_hex(),
        ledger_status: ledger.summary.status,
        ledger_admissions: ledger.summary.admission_count,
        persisted_resolutions: persisted,
        verified_capture_records: u64::try_from(captures.len()).unwrap_or(u64::MAX),
        referenced_capture_records: referenced,
        unreferenced_capture_records: u64::try_from(by_record_id.len()).unwrap_or(u64::MAX),
        all_persisted_resolutions_verified: true,
        complete_exposure: false,
        provider_contacted: false,
        scientific_processing: false,
        qualification: QUALIFICATION,
    })
}

/// Strictly validates one untrusted ledger object without filesystem or chain
/// context. Full run and capture relationships require the storage verifiers.
pub fn verify_capture_run_ledger_object_bytes(
    file_name: &str,
    bytes: &[u8],
) -> Result<CaptureRunLedgerObjectKind, CaptureRunLedgerError> {
    validate_object_name("ledger_object_file", file_name)?;
    if bytes.len() > MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES {
        return Err(CaptureRunLedgerError::ObjectTooLarge {
            file_name: file_name.to_owned(),
            observed: bytes.len(),
            maximum: MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES,
        });
    }
    let probe: SchemaProbe =
        serde_json::from_slice(bytes).map_err(|source| CaptureRunLedgerError::JsonParse {
            kind: "capture run ledger schema",
            source,
        })?;
    match probe.schema_version.as_str() {
        CAPTURE_RUN_LEDGER_START_SCHEMA => {
            let start: StoredStart = parse_canonical(
                file_name,
                bytes,
                CAPTURE_RUN_LEDGER_START_SCHEMA,
                "capture run start",
            )?;
            let registration = start.validate()?;
            require_exact(
                "start_file",
                file_name,
                &start_file_name(registration.run_id_sha256()),
            )?;
            Ok(CaptureRunLedgerObjectKind::Start)
        }
        CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA => {
            let admission: StoredAdmission = parse_canonical(
                file_name,
                bytes,
                CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA,
                "capture run admission",
            )?;
            validate_standalone_admission(file_name, &admission)?;
            Ok(CaptureRunLedgerObjectKind::Admission)
        }
        CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA => {
            let resolution: StoredResolution = parse_canonical(
                file_name,
                bytes,
                CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA,
                "capture run resolution",
            )?;
            validate_standalone_resolution(file_name, &resolution)?;
            Ok(CaptureRunLedgerObjectKind::Resolution)
        }
        CAPTURE_RUN_LEDGER_FINAL_SCHEMA => {
            let final_record: StoredFinal = parse_canonical(
                file_name,
                bytes,
                CAPTURE_RUN_LEDGER_FINAL_SCHEMA,
                "capture run final",
            )?;
            validate_standalone_final(file_name, &final_record)?;
            Ok(CaptureRunLedgerObjectKind::Final)
        }
        _ => Err(CaptureRunLedgerError::UnsupportedSchema {
            kind: "capture run ledger object",
            observed: probe.schema_version,
            expected: "one of the four capture-run-ledger version-1 schemas",
        }),
    }
}

fn validate_standalone_admission(
    file_name: &str,
    admission: &StoredAdmission,
) -> Result<(), CaptureRunLedgerError> {
    require_nonzero_ordinal(admission.ingress_ordinal)?;
    if admission.ingress_ordinal > MAX_CAPTURE_RUN_LEDGER_RECORDS {
        return Err(CaptureRunLedgerError::RecordLimitExceeded {
            maximum: MAX_CAPTURE_RUN_LEDGER_RECORDS,
        });
    }
    let run_hash = ContentHash::from_hex(&admission.run_id_sha256)?;
    require_exact(
        "admission_file",
        file_name,
        &admission_file_name(run_hash, admission.ingress_ordinal)?,
    )?;
    validate_unbound_previous_hash(
        "previous_admission_sha256",
        admission.previous_admission_sha256.as_deref(),
        admission.ingress_ordinal,
    )?;
    let identity = RecordIdentity::new(
        ProviderId::new(admission.provider.clone())?,
        EndpointId::new(admission.endpoint.clone())?,
        TransportSessionId::new(admission.session.clone())?,
        SourceIdentity::new(
            admission.source_original.clone(),
            admission.source_canonical.clone(),
        )?,
        RecordSequence::new(admission.sequence)?,
    );
    let expected_record_id = capture_record_identity_hash(&identity)?;
    require_exact(
        "fingerprint.record_id",
        &admission.fingerprint.record_id,
        &expected_record_id.to_hex(),
    )?;
    let _utc = UtcTimestamp::from_unix_nanos(admission.arrival_utc_unix_nanos)?;
    let _monotonic = MonotonicTimestamp::from_nanos(admission.arrival_monotonic_nanos);
    validate_fingerprint(&admission.fingerprint)
}

fn validate_standalone_resolution(
    file_name: &str,
    resolution: &StoredResolution,
) -> Result<(), CaptureRunLedgerError> {
    require_nonzero_ordinal(resolution.ingress_ordinal)?;
    if resolution.ingress_ordinal > MAX_CAPTURE_RUN_LEDGER_RECORDS {
        return Err(CaptureRunLedgerError::RecordLimitExceeded {
            maximum: MAX_CAPTURE_RUN_LEDGER_RECORDS,
        });
    }
    let run_hash = ContentHash::from_hex(&resolution.run_id_sha256)?;
    require_exact(
        "resolution_file",
        file_name,
        &resolution_file_name(run_hash, resolution.ingress_ordinal)?,
    )?;
    ContentHash::from_hex(&resolution.admission_sha256)?;
    validate_unbound_previous_hash(
        "previous_resolution_sha256",
        resolution.previous_resolution_sha256.as_deref(),
        resolution.ingress_ordinal,
    )?;
    if resolution.complete_exposure {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "complete_exposure",
            reason: "ledger version 1 cannot claim complete exposure".to_owned(),
        });
    }
    validate_priority_shape(&resolution.priority)?;
    validate_persistence_shape(&resolution.persistence)
}

fn validate_standalone_final(
    file_name: &str,
    record: &StoredFinal,
) -> Result<(), CaptureRunLedgerError> {
    let run_hash = ContentHash::from_hex(&record.run_id_sha256)?;
    require_exact("final_file", file_name, &final_file_name(run_hash))?;
    ContentHash::from_hex(&record.start_sha256)?;
    validate_count_head(
        "admission_head_sha256",
        record.admission_head_sha256.as_deref(),
        record.admission_count,
    )?;
    validate_count_head(
        "resolution_head_sha256",
        record.resolution_head_sha256.as_deref(),
        record.resolution_count,
    )?;
    if record.admission_count > MAX_CAPTURE_RUN_LEDGER_RECORDS
        || record.resolution_count != record.admission_count
        || record.unresolved_count > record.resolution_count
        || record.priority_verified_count > record.resolution_count
        || record.persistence_persisted_count > record.resolution_count
        || (record.termination == CaptureRunLedgerTermination::NormalDrain
            && record.unresolved_count != 0)
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "final counts",
            reason: "counts exceed version-1 bounds or disagree".to_owned(),
        });
    }
    if record.complete_exposure
        || record.provider_contacted
        || record.scientific_processing
        || !record.experimental
        || record.warning_capability
        || record.qualification != QUALIFICATION
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "final claim limits",
            reason: "version 1 claim limits were changed".to_owned(),
        });
    }
    Ok(())
}

pub(crate) fn validate_unbound_previous_hash(
    field: &'static str,
    observed: Option<&str>,
    ordinal: u64,
) -> Result<(), CaptureRunLedgerError> {
    if (ordinal == 1) != observed.is_none() {
        return Err(CaptureRunLedgerError::InvalidField {
            field,
            reason: "only ordinal one may omit the previous hash".to_owned(),
        });
    }
    if let Some(value) = observed {
        ContentHash::from_hex(value)?;
    }
    Ok(())
}

pub(crate) fn validate_count_head(
    field: &'static str,
    head: Option<&str>,
    count: u64,
) -> Result<(), CaptureRunLedgerError> {
    if (count == 0) != head.is_none() {
        return Err(CaptureRunLedgerError::InvalidField {
            field,
            reason: "hash presence disagrees with its object count".to_owned(),
        });
    }
    if let Some(value) = head {
        ContentHash::from_hex(value)?;
    }
    Ok(())
}

pub(crate) fn validate_priority_shape(
    priority: &PriorityCaptureDisposition,
) -> Result<(), CaptureRunLedgerError> {
    match priority {
        PriorityCaptureDisposition::Verified { fingerprint } => validate_fingerprint(fingerprint),
        PriorityCaptureDisposition::VerificationFailed { category } => {
            validate_category("priority.category", category)
        }
        PriorityCaptureDisposition::QueueFull
        | PriorityCaptureDisposition::ChannelClosed
        | PriorityCaptureDisposition::ShutdownIncomplete => Ok(()),
    }
}

pub(crate) fn validate_persistence_shape(
    persistence: &PersistenceCaptureDisposition,
) -> Result<(), CaptureRunLedgerError> {
    match persistence {
        PersistenceCaptureDisposition::Persisted { capture } => {
            validate_capture_receipt_reference(capture)
        }
        PersistenceCaptureDisposition::CaptureFailed { category } => {
            validate_category("persistence.category", category)
        }
        PersistenceCaptureDisposition::QueueFull
        | PersistenceCaptureDisposition::ChannelClosed
        | PersistenceCaptureDisposition::ShutdownIncomplete => Ok(()),
    }
}

fn verify_admission_bytes(
    file_name: &str,
    bytes: &[u8],
    registration: &CaptureRunLedgerRegistration,
    previous: Option<ContentHash>,
    expected_ordinal: u64,
) -> Result<VerifiedAdmission, CaptureRunLedgerError> {
    let record: StoredAdmission = parse_canonical(
        file_name,
        bytes,
        CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA,
        "capture run admission",
    )?;
    record.validate(registration)?;
    if record.ingress_ordinal != expected_ordinal {
        return Err(CaptureRunLedgerError::AdmissionOrder {
            expected: expected_ordinal,
            observed: record.ingress_ordinal,
        });
    }
    require_exact(
        "admission_file",
        file_name,
        &admission_file_name(registration.run_id_sha256(), expected_ordinal)?,
    )?;
    validate_optional_hash(
        "previous_admission_sha256",
        record.previous_admission_sha256.as_deref(),
        previous,
        expected_ordinal,
    )?;
    Ok(VerifiedAdmission {
        record,
        sha256: sha256(bytes),
    })
}

fn verify_resolution_bytes(
    file_name: &str,
    bytes: &[u8],
    registration: &CaptureRunLedgerRegistration,
    admission: &VerifiedAdmission,
    previous: Option<ContentHash>,
    expected_ordinal: u64,
) -> Result<VerifiedResolution, CaptureRunLedgerError> {
    let record: StoredResolution = parse_canonical(
        file_name,
        bytes,
        CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA,
        "capture run resolution",
    )?;
    require_exact(
        "run_id_sha256",
        &record.run_id_sha256,
        &registration.run_id_sha256().to_hex(),
    )?;
    if record.ingress_ordinal != expected_ordinal {
        return Err(CaptureRunLedgerError::ResolutionOrder {
            expected: expected_ordinal,
            observed: record.ingress_ordinal,
        });
    }
    require_exact(
        "resolution_file",
        file_name,
        &resolution_file_name(registration.run_id_sha256(), expected_ordinal)?,
    )?;
    require_exact(
        "admission_sha256",
        &record.admission_sha256,
        &admission.sha256.to_hex(),
    )?;
    validate_optional_hash(
        "previous_resolution_sha256",
        record.previous_resolution_sha256.as_deref(),
        previous,
        expected_ordinal,
    )?;
    if record.complete_exposure {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "complete_exposure",
            reason: "ledger version 1 cannot claim complete exposure".to_owned(),
        });
    }
    validate_dispositions(
        expected_ordinal,
        admission.record.evidence_class,
        &admission.record.fingerprint,
        &record.priority,
        &record.persistence,
    )?;
    Ok(VerifiedResolution {
        record,
        sha256: sha256(bytes),
    })
}

pub(crate) fn validate_dispositions(
    ingress_ordinal: u64,
    evidence_class: EvidenceClass,
    admitted: &CaptureRecordFingerprint,
    priority: &PriorityCaptureDisposition,
    persistence: &PersistenceCaptureDisposition,
) -> Result<(), CaptureRunLedgerError> {
    match priority {
        PriorityCaptureDisposition::Verified { fingerprint } => {
            validate_fingerprint(fingerprint)?;
            if fingerprint != admitted {
                return Err(CaptureRunLedgerError::FingerprintMismatch { ingress_ordinal });
            }
        }
        PriorityCaptureDisposition::VerificationFailed { category } => {
            validate_category("priority.category", category)?;
        }
        PriorityCaptureDisposition::QueueFull
        | PriorityCaptureDisposition::ChannelClosed
        | PriorityCaptureDisposition::ShutdownIncomplete => {}
    }
    match persistence {
        PersistenceCaptureDisposition::Persisted { capture } => {
            validate_capture_receipt_reference(capture)?;
            if capture.record_id != admitted.record_id
                || capture.payload_sha256 != admitted.payload_sha256
                || capture.payload_size_bytes != admitted.payload_size_bytes
                || capture.evidence_class != evidence_class_name(evidence_class)
            {
                return Err(CaptureRunLedgerError::CaptureReceiptMismatch {
                    record_id: admitted.record_id.clone(),
                });
            }
        }
        PersistenceCaptureDisposition::CaptureFailed { category } => {
            validate_category("persistence.category", category)?;
        }
        PersistenceCaptureDisposition::QueueFull
        | PersistenceCaptureDisposition::ChannelClosed
        | PersistenceCaptureDisposition::ShutdownIncomplete => {}
    }
    Ok(())
}

pub(crate) fn validate_capture_receipt_reference(
    capture: &CaptureReceiptReference,
) -> Result<(), CaptureRunLedgerError> {
    require_exact(
        "capture.result_schema_version",
        &capture.result_schema_version,
        "eew.capture.receipt/1",
    )?;
    validate_category("capture.evidence_class", &capture.evidence_class)?;
    for (field, value) in [
        ("capture.record_id", capture.record_id.as_str()),
        ("capture.chunk_id", capture.chunk_id.as_str()),
        ("capture.payload_sha256", capture.payload_sha256.as_str()),
        ("capture.manifest_sha256", capture.manifest_sha256.as_str()),
    ] {
        ContentHash::from_hex(value).map_err(|error| CaptureRunLedgerError::InvalidField {
            field,
            reason: error.to_string(),
        })?;
    }
    if capture.payload_size_bytes == 0 {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "capture.payload_size_bytes",
            reason: "must be positive".to_owned(),
        });
    }
    validate_object_name("capture.chunk_file", &capture.chunk_file)?;
    validate_object_name("capture.manifest_file", &capture.manifest_file)?;
    require_exact(
        "capture.chunk_file",
        &capture.chunk_file,
        &format!("{}.eewc", capture.chunk_id),
    )?;
    require_exact(
        "capture.manifest_file",
        &capture.manifest_file,
        &format!("{}.manifest.json", capture.record_id),
    )?;
    Ok(())
}

pub(crate) const fn evidence_class_name(value: EvidenceClass) -> &'static str {
    match value {
        EvidenceClass::Prospective => "prospective",
        EvidenceClass::CapturedLatencyReplay => "captured_latency_replay",
        EvidenceClass::ModeledLatencyReplay => "modeled_latency_replay",
        EvidenceClass::HistoricalScientificReplay => "historical_scientific_replay",
        EvidenceClass::SyntheticFaultInjection => "synthetic_fault_injection",
        EvidenceClass::ComponentOnly => "component_only",
    }
}

pub(crate) fn validate_fingerprint(
    fingerprint: &CaptureRecordFingerprint,
) -> Result<(), CaptureRunLedgerError> {
    ContentHash::from_hex(&fingerprint.record_id).map_err(|error| {
        CaptureRunLedgerError::InvalidField {
            field: "fingerprint.record_id",
            reason: error.to_string(),
        }
    })?;
    ContentHash::from_hex(&fingerprint.payload_sha256).map_err(|error| {
        CaptureRunLedgerError::InvalidField {
            field: "fingerprint.payload_sha256",
            reason: error.to_string(),
        }
    })?;
    if fingerprint.payload_size_bytes == 0 {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "fingerprint.payload_size_bytes",
            reason: "must be positive".to_owned(),
        });
    }
    Ok(())
}

fn build_final(
    registration: &CaptureRunLedgerRegistration,
    start_sha256: ContentHash,
    admissions: &[VerifiedAdmission],
    resolutions: &[VerifiedResolution],
    termination: CaptureRunLedgerTermination,
) -> Result<StoredFinal, CaptureRunLedgerError> {
    let admission_count =
        u64::try_from(admissions.len()).map_err(|_| CaptureRunLedgerError::OrdinalOverflow)?;
    let resolution_count =
        u64::try_from(resolutions.len()).map_err(|_| CaptureRunLedgerError::OrdinalOverflow)?;
    let priority_verified_count = count_priority_verified(resolutions)?;
    let persistence_persisted_count = count_persistence_persisted(resolutions)?;
    let unresolved_count = count_shutdown_incomplete_records(resolutions)?;
    if termination == CaptureRunLedgerTermination::NormalDrain && unresolved_count != 0 {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "termination",
            reason: "normal drain cannot contain shutdown-incomplete outcomes".to_owned(),
        });
    }
    Ok(StoredFinal {
        schema_version: CAPTURE_RUN_LEDGER_FINAL_SCHEMA.to_owned(),
        run_id_sha256: registration.run_id_sha256().to_hex(),
        start_sha256: start_sha256.to_hex(),
        admission_head_sha256: admissions.last().map(|value| value.sha256.to_hex()),
        resolution_head_sha256: resolutions.last().map(|value| value.sha256.to_hex()),
        admission_count,
        resolution_count,
        unresolved_count,
        priority_verified_count,
        persistence_persisted_count,
        termination,
        complete_exposure: false,
        provider_contacted: false,
        scientific_processing: false,
        experimental: true,
        warning_capability: false,
        qualification: QUALIFICATION.to_owned(),
    })
}

fn validate_final(
    record: &StoredFinal,
    registration: &CaptureRunLedgerRegistration,
    start_sha256: ContentHash,
    admissions: &[VerifiedAdmission],
    resolutions: &[VerifiedResolution],
) -> Result<(), CaptureRunLedgerError> {
    require_schema(
        "final",
        &record.schema_version,
        CAPTURE_RUN_LEDGER_FINAL_SCHEMA,
    )?;
    require_exact(
        "run_id_sha256",
        &record.run_id_sha256,
        &registration.run_id_sha256().to_hex(),
    )?;
    require_exact("start_sha256", &record.start_sha256, &start_sha256.to_hex())?;
    require_optional_exact(
        "admission_head_sha256",
        record.admission_head_sha256.as_deref(),
        admissions.last().map(|value| value.sha256),
    )?;
    require_optional_exact(
        "resolution_head_sha256",
        record.resolution_head_sha256.as_deref(),
        resolutions.last().map(|value| value.sha256),
    )?;
    let admission_count = u64::try_from(admissions.len()).unwrap_or(u64::MAX);
    let resolution_count = u64::try_from(resolutions.len()).unwrap_or(u64::MAX);
    let unresolved_count = count_shutdown_incomplete_records(resolutions)?;
    if record.admission_count != admission_count
        || record.resolution_count != resolution_count
        || record.unresolved_count != unresolved_count
        || admission_count != resolution_count
        || record.priority_verified_count != count_priority_verified(resolutions)?
        || record.persistence_persisted_count != count_persistence_persisted(resolutions)?
        || (record.termination == CaptureRunLedgerTermination::NormalDrain && unresolved_count != 0)
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "final counts",
            reason: "final counts disagree with verified admission/resolution chains".to_owned(),
        });
    }
    if record.complete_exposure
        || record.provider_contacted
        || record.scientific_processing
        || !record.experimental
        || record.warning_capability
        || record.qualification != QUALIFICATION
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "final claim limits",
            reason: "version 1 claim limits were changed".to_owned(),
        });
    }
    Ok(())
}

fn build_verification_summary(
    registration: &CaptureRunLedgerRegistration,
    start_sha256: ContentHash,
    admissions: &[VerifiedAdmission],
    resolutions: &[VerifiedResolution],
    final_record: Option<&(StoredFinal, ContentHash)>,
) -> Result<CaptureRunLedgerVerificationSummary, CaptureRunLedgerError> {
    let admission_count =
        u64::try_from(admissions.len()).map_err(|_| CaptureRunLedgerError::OrdinalOverflow)?;
    let resolution_count =
        u64::try_from(resolutions.len()).map_err(|_| CaptureRunLedgerError::OrdinalOverflow)?;
    let shutdown_incomplete_count = count_shutdown_incomplete_records(resolutions)?;
    let status = match final_record.map(|value| value.0.termination) {
        None => CaptureRunLedgerStatus::Open,
        Some(CaptureRunLedgerTermination::NormalDrain) => CaptureRunLedgerStatus::FinalizedNormal,
        Some(CaptureRunLedgerTermination::RecoveredShutdownIncomplete) => {
            CaptureRunLedgerStatus::FinalizedRecovered
        }
    };
    let unresolved_count = if let Some((record, _)) = final_record {
        record.unresolved_count
    } else {
        admission_count
            .checked_sub(resolution_count)
            .and_then(|missing| missing.checked_add(shutdown_incomplete_count))
            .ok_or(CaptureRunLedgerError::OrdinalOverflow)?
    };
    Ok(CaptureRunLedgerVerificationSummary {
        schema_version: CAPTURE_RUN_LEDGER_VERIFICATION_SCHEMA,
        run_id_sha256: registration.run_id_sha256().to_hex(),
        status,
        admission_count,
        resolution_count,
        unresolved_count,
        priority_verified_count: count_priority_verified(resolutions)?,
        persistence_persisted_count: count_persistence_persisted(resolutions)?,
        start_sha256: start_sha256.to_hex(),
        admission_head_sha256: admissions.last().map(|value| value.sha256.to_hex()),
        resolution_head_sha256: resolutions.last().map(|value| value.sha256.to_hex()),
        final_sha256: final_record.map(|value| value.1.to_hex()),
        complete_exposure: false,
        experimental: true,
        warning_capability: false,
        provider_contacted: false,
        scientific_processing: false,
        qualification: QUALIFICATION,
    })
}

fn count_priority_verified(
    resolutions: &[VerifiedResolution],
) -> Result<u64, CaptureRunLedgerError> {
    resolutions
        .iter()
        .filter(|value| {
            matches!(
                value.record.priority,
                PriorityCaptureDisposition::Verified { .. }
            )
        })
        .try_fold(0_u64, |count, _| {
            count
                .checked_add(1)
                .ok_or(CaptureRunLedgerError::OrdinalOverflow)
        })
}

fn count_persistence_persisted(
    resolutions: &[VerifiedResolution],
) -> Result<u64, CaptureRunLedgerError> {
    resolutions
        .iter()
        .filter(|value| {
            matches!(
                value.record.persistence,
                PersistenceCaptureDisposition::Persisted { .. }
            )
        })
        .try_fold(0_u64, |count, _| {
            count
                .checked_add(1)
                .ok_or(CaptureRunLedgerError::OrdinalOverflow)
        })
}

fn count_shutdown_incomplete_records(
    resolutions: &[VerifiedResolution],
) -> Result<u64, CaptureRunLedgerError> {
    resolutions
        .iter()
        .filter(|value| {
            matches!(
                value.record.priority,
                PriorityCaptureDisposition::ShutdownIncomplete
            ) || matches!(
                value.record.persistence,
                PersistenceCaptureDisposition::ShutdownIncomplete
            )
        })
        .try_fold(0_u64, |count, _| {
            count
                .checked_add(1)
                .ok_or(CaptureRunLedgerError::OrdinalOverflow)
        })
}

pub(crate) fn parse_canonical<T>(
    file_name: &str,
    bytes: &[u8],
    expected_schema: &'static str,
    kind: &'static str,
) -> Result<T, CaptureRunLedgerError>
where
    T: DeserializeOwned + Serialize,
{
    if bytes.len() > MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES {
        return Err(CaptureRunLedgerError::ObjectTooLarge {
            file_name: file_name.to_owned(),
            observed: bytes.len(),
            maximum: MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES,
        });
    }
    let probe: SchemaProbe =
        serde_json::from_slice(bytes).map_err(|source| CaptureRunLedgerError::JsonParse {
            kind: "capture run ledger schema",
            source,
        })?;
    require_schema(kind, &probe.schema_version, expected_schema)?;
    let value: T = serde_json::from_slice(bytes)
        .map_err(|source| CaptureRunLedgerError::JsonParse { kind, source })?;
    let canonical = canonical_bytes(kind, &value)?;
    if canonical != bytes {
        return Err(CaptureRunLedgerError::NonCanonical {
            file_name: file_name.to_owned(),
        });
    }
    Ok(value)
}

pub(crate) fn canonical_bytes(
    kind: &'static str,
    value: &impl Serialize,
) -> Result<Vec<u8>, CaptureRunLedgerError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|source| CaptureRunLedgerError::JsonEncode { kind, source })?;
    if bytes.len() > MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES {
        return Err(CaptureRunLedgerError::ObjectTooLarge {
            file_name: kind.to_owned(),
            observed: bytes.len(),
            maximum: MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES,
        });
    }
    Ok(bytes)
}

pub(crate) fn read_bounded(
    storage: &dyn CaptureStorage,
    file_name: &str,
) -> Result<Vec<u8>, CaptureRunLedgerError> {
    let bytes = storage.read(file_name)?;
    if bytes.len() > MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES {
        return Err(CaptureRunLedgerError::ObjectTooLarge {
            file_name: file_name.to_owned(),
            observed: bytes.len(),
            maximum: MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES,
        });
    }
    Ok(bytes)
}

pub(crate) fn write_and_verify_exact(
    storage: &dyn CaptureStorage,
    file_name: &str,
    bytes: &[u8],
) -> Result<(), CaptureRunLedgerError> {
    storage.write_immutable(file_name, bytes)?;
    let observed = storage.read(file_name)?;
    if observed != bytes {
        return Err(CaptureRunLedgerError::ReadbackMismatch {
            file_name: file_name.to_owned(),
        });
    }
    Ok(())
}

fn start_file_name(run_hash: ContentHash) -> String {
    format!("{}{START_SUFFIX}", run_hash.to_hex())
}

fn final_file_name(run_hash: ContentHash) -> String {
    format!("{}{FINAL_SUFFIX}", run_hash.to_hex())
}

fn admission_file_name(
    run_hash: ContentHash,
    ordinal: u64,
) -> Result<String, CaptureRunLedgerError> {
    require_nonzero_ordinal(ordinal)?;
    Ok(format!(
        "{}-{ordinal:020}{ADMISSION_SUFFIX}",
        run_hash.to_hex()
    ))
}

fn resolution_file_name(
    run_hash: ContentHash,
    ordinal: u64,
) -> Result<String, CaptureRunLedgerError> {
    require_nonzero_ordinal(ordinal)?;
    Ok(format!(
        "{}-{ordinal:020}{RESOLUTION_SUFFIX}",
        run_hash.to_hex()
    ))
}

pub(crate) fn validate_optional_hash(
    field: &'static str,
    observed: Option<&str>,
    expected: Option<ContentHash>,
    ordinal: u64,
) -> Result<(), CaptureRunLedgerError> {
    if (ordinal == 1) != observed.is_none() {
        return Err(CaptureRunLedgerError::InvalidField {
            field,
            reason: "only ordinal one may omit the previous hash".to_owned(),
        });
    }
    require_optional_exact(field, observed, expected)
}

pub(crate) fn require_optional_exact(
    field: &'static str,
    observed: Option<&str>,
    expected: Option<ContentHash>,
) -> Result<(), CaptureRunLedgerError> {
    match (observed, expected) {
        (None, None) => Ok(()),
        (Some(observed), Some(expected)) => require_exact(field, observed, &expected.to_hex()),
        _ => Err(CaptureRunLedgerError::InvalidField {
            field,
            reason: "optional hash presence disagrees with the verified chain".to_owned(),
        }),
    }
}

pub(crate) fn require_schema(
    kind: &'static str,
    observed: &str,
    expected: &'static str,
) -> Result<(), CaptureRunLedgerError> {
    if observed == expected {
        Ok(())
    } else {
        Err(CaptureRunLedgerError::UnsupportedSchema {
            kind,
            observed: observed.to_owned(),
            expected,
        })
    }
}

pub(crate) fn require_exact(
    field: &'static str,
    observed: &str,
    expected: &str,
) -> Result<(), CaptureRunLedgerError> {
    if observed == expected {
        Ok(())
    } else {
        Err(CaptureRunLedgerError::InvalidField {
            field,
            reason: format!("expected `{expected}`, observed `{observed}`"),
        })
    }
}

pub(crate) fn validate_range(
    field: &'static str,
    value: u64,
    maximum: u64,
) -> Result<(), CaptureRunLedgerError> {
    if (1..=maximum).contains(&value) {
        Ok(())
    } else {
        Err(CaptureRunLedgerError::InvalidField {
            field,
            reason: format!("must be between 1 and {maximum}, not {value}"),
        })
    }
}

pub(crate) fn validate_run_id(run_id: &str) -> Result<(), CaptureRunLedgerError> {
    if run_id.is_empty()
        || run_id.len() > 128
        || !run_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "run_id",
            reason: "must contain 1 to 128 ASCII letters, digits, hyphens, underscores, or dots"
                .to_owned(),
        });
    }
    Ok(())
}

pub(crate) fn validate_category(
    field: &'static str,
    category: &str,
) -> Result<(), CaptureRunLedgerError> {
    if category.is_empty()
        || category.len() > 64
        || !category
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field,
            reason: "must contain 1 to 64 lowercase ASCII letters, digits, or underscores"
                .to_owned(),
        });
    }
    Ok(())
}

pub(crate) fn validate_object_name(
    field: &'static str,
    value: &str,
) -> Result<(), CaptureRunLedgerError> {
    if value.is_empty()
        || value.len() > 255
        || value.contains('/')
        || value.contains('\\')
        || value == "."
        || value == ".."
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field,
            reason: "must be one bounded file name without path components".to_owned(),
        });
    }
    Ok(())
}

pub(crate) fn require_nonzero_ordinal(ordinal: u64) -> Result<(), CaptureRunLedgerError> {
    if ordinal == 0 {
        Err(CaptureRunLedgerError::InvalidField {
            field: "ingress_ordinal",
            reason: "must be nonzero".to_owned(),
        })
    } else {
        Ok(())
    }
}

impl CaptureRunLedgerBounds {
    pub(crate) fn maximum_objects_for(
        self,
        maximum_records: u64,
    ) -> Result<usize, CaptureRunLedgerError> {
        let count = maximum_records
            .checked_mul(2)
            .and_then(|value| value.checked_add(2))
            .ok_or(CaptureRunLedgerError::OrdinalOverflow)?;
        usize::try_from(count).map_err(|_| CaptureRunLedgerError::OrdinalOverflow)
    }
}

#[derive(Debug, Error)]
pub enum CaptureRunLedgerError {
    #[error(transparent)]
    Capture(#[from] CaptureError),
    #[error(transparent)]
    Domain(#[from] eew_domain::DomainError),
    #[error("invalid capture-run ledger field `{field}`: {reason}")]
    InvalidField { field: &'static str, reason: String },
    #[error("unsupported {kind} schema `{observed}`; expected `{expected}`")]
    UnsupportedSchema {
        kind: &'static str,
        observed: String,
        expected: &'static str,
    },
    #[error("capture-run ledger root must be empty; found {object_count} object(s)")]
    NonEmptyRoot { object_count: usize },
    #[error("capture-run ledger start-object count must be exactly one, not {observed}")]
    StartObjectCount { observed: usize },
    #[error("capture-run ledger final-object count must be zero or one, not {observed}")]
    FinalObjectCount { observed: usize },
    #[error("unexpected capture-run ledger object `{file_name}`")]
    UnexpectedObject { file_name: String },
    #[error("capture-run ledger object `{file_name}` has {observed} bytes; maximum is {maximum}")]
    ObjectTooLarge {
        file_name: String,
        observed: usize,
        maximum: usize,
    },
    #[error("capture-run ledger has {observed} objects; maximum is {maximum}")]
    ObjectLimitExceeded { observed: usize, maximum: usize },
    #[error("capture-run ledger object `{file_name}` is not canonical compact JSON")]
    NonCanonical { file_name: String },
    #[error("capture-run ledger object `{file_name}` failed exact read-back")]
    ReadbackMismatch { file_name: String },
    #[error("capture-run ledger admission order expected {expected}, observed {observed}")]
    AdmissionOrder { expected: u64, observed: u64 },
    #[error("capture-run ledger resolution order expected {expected}, observed {observed}")]
    ResolutionOrder { expected: u64, observed: u64 },
    #[error("capture-run ledger is missing admission {ingress_ordinal}")]
    MissingAdmission { ingress_ordinal: u64 },
    #[error("capture-run ledger has {admissions} admission(s) and {resolutions} resolution(s)")]
    UnresolvedAdmissions {
        admissions: usize,
        resolutions: usize,
    },
    #[error("capture-run ledger record bound {maximum} was exceeded")]
    RecordLimitExceeded { maximum: u64 },
    #[error("capture-run ledger ordinal or count overflowed")]
    OrdinalOverflow,
    #[error("capture-run ledger is already finalized")]
    AlreadyFinalized,
    #[error("capture-run ledger is still open")]
    LedgerOpen,
    #[error("capture-run ledger fingerprint disagrees at ingress ordinal {ingress_ordinal}")]
    FingerprintMismatch { ingress_ordinal: u64 },
    #[error("capture receipt disagrees with admission/capture `{record_id}`")]
    CaptureReceiptMismatch { record_id: String },
    #[error("captured transport metadata disagrees at ingress ordinal {ingress_ordinal}")]
    CaptureMetadataMismatch { ingress_ordinal: u64 },
    #[error("persisted resolution references absent capture `{record_id}`")]
    MissingReferencedCapture { record_id: String },
    #[error("capture-run ledger JSON encoding failed for {kind}: {source}")]
    JsonEncode {
        kind: &'static str,
        source: serde_json::Error,
    },
    #[error("capture-run ledger JSON parsing failed for {kind}: {source}")]
    JsonParse {
        kind: &'static str,
        source: serde_json::Error,
    },
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use eew_domain::{
        EndpointId, MonotonicTimestamp, ProviderId, RawRecordMetadata, RecordSequence,
        SourceIdentity, TransportSessionId,
    };

    use crate::{CaptureWriter, FilesystemCaptureStorage};

    use super::*;

    fn registration() -> Result<CaptureRunLedgerRegistration, Box<dyn std::error::Error>> {
        Ok(CaptureRunLedgerRegistration::new(
            "fixture-run-1",
            EvidenceClass::SyntheticFaultInjection,
            CaptureRunLedgerBounds::new(8, 2, 2, 4, 1_000, 2_000)?,
        )?)
    }

    fn record(
        sequence: u64,
        payload: &[u8],
    ) -> Result<RawTransportRecord, Box<dyn std::error::Error>> {
        Ok(RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    ProviderId::new("fixture-provider")?,
                    EndpointId::new("fixture://capture-tee")?,
                    TransportSessionId::new("fixture-session")?,
                    SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
                    RecordSequence::new(sequence)?,
                ),
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    1_800_000_000_000_000_000_i64 + i64::try_from(sequence)?,
                )?),
                MonotonicTimestamp::from_nanos(sequence),
                EvidenceClass::SyntheticFaultInjection,
            ),
            payload.to_vec(),
        )?)
    }

    #[test]
    fn version_one_registration_rejects_stronger_evidence_classes()
    -> Result<(), Box<dyn std::error::Error>> {
        let bounds = CaptureRunLedgerBounds::new(8, 2, 2, 4, 1_000, 2_000)?;
        for evidence_class in [
            EvidenceClass::Prospective,
            EvidenceClass::CapturedLatencyReplay,
            EvidenceClass::ModeledLatencyReplay,
            EvidenceClass::HistoricalScientificReplay,
        ] {
            assert!(matches!(
                CaptureRunLedgerRegistration::new("invalid-evidence", evidence_class, bounds),
                Err(CaptureRunLedgerError::InvalidField {
                    field: "evidence_class",
                    ..
                })
            ));
        }
        assert!(
            CaptureRunLedgerRegistration::new(
                "component-evidence",
                EvidenceClass::ComponentOnly,
                bounds,
            )
            .is_ok()
        );
        Ok(())
    }

    #[test]
    fn receipt_reference_strictly_reconstructs_released_receipt()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let receipt = CaptureWriter::new(storage).capture(&record(1, &[1, 2, 3])?)?;
        let reference = CaptureReceiptReference::from(&receipt);
        assert_eq!(reference.clone().into_capture_receipt()?, receipt);

        let mut unknown_evidence = reference;
        unknown_evidence.evidence_class = "unregistered_component_claim".to_owned();
        assert!(matches!(
            unknown_evidence.into_capture_receipt(),
            Err(CaptureRunLedgerError::InvalidField {
                field: "capture.evidence_class",
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn normal_ledger_round_trips_and_cross_checks_exact_capture()
    -> Result<(), Box<dyn std::error::Error>> {
        let ledger_dir = TempDir::new()?;
        let capture_dir = TempDir::new()?;
        let ledger_storage = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let capture_storage = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let capture_writer = CaptureWriter::new(capture_storage.clone());
        let mut writer = CaptureRunLedgerWriter::start(ledger_storage.clone(), registration()?)?;
        for sequence in 1..=2 {
            let record = record(sequence, &[0, 1, u8::try_from(sequence)?, 255])?;
            let admission = writer.admit(&record)?;
            let capture = capture_writer.capture(&record)?;
            writer.resolve(
                admission.ingress_ordinal,
                PriorityCaptureDisposition::Verified {
                    fingerprint: admission.fingerprint,
                },
                PersistenceCaptureDisposition::Persisted {
                    capture: CaptureReceiptReference::from(&capture),
                },
            )?;
        }
        let summary = writer.finalize()?;
        assert_eq!(summary.status, CaptureRunLedgerStatus::FinalizedNormal);
        assert_eq!(summary.admission_count, 2);
        assert_eq!(summary.priority_verified_count, 2);
        assert_eq!(summary.persistence_persisted_count, 2);
        assert!(!summary.complete_exposure);
        let cross = verify_capture_run_ledger_against_capture(
            ledger_storage.as_ref(),
            capture_storage.as_ref(),
            8,
        )?;
        assert_eq!(cross.referenced_capture_records, 2);
        assert_eq!(cross.unreferenced_capture_records, 0);
        assert!(cross.all_persisted_resolutions_verified);
        assert!(!cross.complete_exposure);
        Ok(())
    }

    #[test]
    fn capture_cross_check_rejects_receipt_time_metadata_mismatch()
    -> Result<(), Box<dyn std::error::Error>> {
        let ledger_dir = TempDir::new()?;
        let capture_dir = TempDir::new()?;
        let ledger_storage = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let capture_storage = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut writer = CaptureRunLedgerWriter::start(ledger_storage.clone(), registration()?)?;
        let admitted_record = record(1, &[1, 2, 3])?;
        let admission = writer.admit(&admitted_record)?;
        let captured_record = RawTransportRecord::new(
            RawRecordMetadata::new(
                admitted_record.metadata().identity().clone(),
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    admitted_record.metadata().arrival_utc().utc().unix_nanos() + 1,
                )?),
                MonotonicTimestamp::from_nanos(
                    admitted_record.metadata().arrival_monotonic().nanos() + 1,
                ),
                admitted_record.metadata().evidence_class(),
            ),
            admitted_record.payload().to_vec(),
        )?;
        let capture = CaptureWriter::new(capture_storage.clone()).capture(&captured_record)?;
        writer.resolve(
            admission.ingress_ordinal,
            PriorityCaptureDisposition::Verified {
                fingerprint: admission.fingerprint,
            },
            PersistenceCaptureDisposition::Persisted {
                capture: CaptureReceiptReference::from(&capture),
            },
        )?;
        writer.finalize()?;
        assert!(matches!(
            verify_capture_run_ledger_against_capture(
                ledger_storage.as_ref(),
                capture_storage.as_ref(),
                8,
            ),
            Err(CaptureRunLedgerError::CaptureMetadataMismatch { ingress_ordinal: 1 })
        ));
        Ok(())
    }

    #[test]
    fn ledger_contains_no_raw_payload_and_repeated_runs_are_byte_identical()
    -> Result<(), Box<dyn std::error::Error>> {
        let first = TempDir::new()?;
        let second = TempDir::new()?;
        let sentinel = b"RAW_PAYLOAD_SENTINEL_DO_NOT_PERSIST_IN_LEDGER";
        for directory in [&first, &second] {
            let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
            let mut writer = CaptureRunLedgerWriter::start(storage, registration()?)?;
            let admission = writer.admit(&record(1, sentinel)?)?;
            writer.resolve(
                1,
                PriorityCaptureDisposition::Verified {
                    fingerprint: admission.fingerprint,
                },
                PersistenceCaptureDisposition::QueueFull,
            )?;
            writer.finalize()?;
        }
        let first_storage = FilesystemCaptureStorage::new(first.path())?;
        let second_storage = FilesystemCaptureStorage::new(second.path())?;
        let first_names = first_storage.list_file_names()?;
        assert_eq!(first_names, second_storage.list_file_names()?);
        for name in first_names {
            let first_bytes = first_storage.read(&name)?;
            assert_eq!(first_bytes, second_storage.read(&name)?);
            assert!(
                !first_bytes
                    .windows(sentinel.len())
                    .any(|window| window == sentinel)
            );
        }
        Ok(())
    }

    #[test]
    fn open_ledger_recovers_without_guessing_branch_success()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = CaptureRunLedgerWriter::start(storage.clone(), registration()?)?;
        writer.admit(&record(1, &[1, 2, 3])?)?;
        writer.admit(&record(2, &[4, 5, 6])?)?;
        drop(writer);
        let open = verify_capture_run_ledger(storage.as_ref(), 8)?;
        assert_eq!(open.summary().status, CaptureRunLedgerStatus::Open);
        assert_eq!(open.summary().unresolved_count, 2);
        let recovered = recover_capture_run_ledger(storage.clone(), 8)?;
        assert_eq!(recovered.status, CaptureRunLedgerStatus::FinalizedRecovered);
        assert_eq!(recovered.resolution_count, 2);
        assert_eq!(recovered.priority_verified_count, 0);
        assert_eq!(recovered.persistence_persisted_count, 0);
        assert_eq!(recovered.unresolved_count, 2);
        assert!(matches!(
            recover_capture_run_ledger(storage, 8),
            Err(CaptureRunLedgerError::AlreadyFinalized)
        ));
        Ok(())
    }

    #[test]
    fn normal_finalization_refuses_shutdown_incomplete_outcomes()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = CaptureRunLedgerWriter::start(storage.clone(), registration()?)?;
        writer.admit(&record(1, &[1, 2, 3])?)?;
        writer.resolve(
            1,
            PriorityCaptureDisposition::ShutdownIncomplete,
            PersistenceCaptureDisposition::ShutdownIncomplete,
        )?;
        assert!(matches!(
            writer.finalize(),
            Err(CaptureRunLedgerError::InvalidField {
                field: "termination",
                ..
            })
        ));
        drop(writer);
        let recovered = recover_capture_run_ledger(storage, 8)?;
        assert_eq!(recovered.status, CaptureRunLedgerStatus::FinalizedRecovered);
        assert_eq!(recovered.unresolved_count, 1);
        Ok(())
    }

    #[test]
    fn corruption_and_unexpected_objects_fail_closed() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = CaptureRunLedgerWriter::start(storage.clone(), registration()?)?;
        writer.admit(&record(1, &[1, 2, 3])?)?;
        drop(writer);
        fs::write(directory.path().join("unexpected.txt"), b"unexpected")?;
        assert!(matches!(
            verify_capture_run_ledger(storage.as_ref(), 8),
            Err(CaptureRunLedgerError::UnexpectedObject { .. })
        ));
        fs::remove_file(directory.path().join("unexpected.txt"))?;
        let admission_name = storage
            .list_file_names()?
            .into_iter()
            .find(|name| name.ends_with(ADMISSION_SUFFIX))
            .ok_or("admission missing")?;
        let mut bytes = storage.read(&admission_name)?;
        bytes.push(b' ');
        fs::write(directory.path().join(&admission_name), bytes)?;
        assert!(matches!(
            verify_capture_run_ledger(storage.as_ref(), 8),
            Err(CaptureRunLedgerError::NonCanonical { .. })
        ));
        Ok(())
    }

    #[test]
    fn reader_rejects_missing_chain_members_size_overflow_and_object_overflow()
    -> Result<(), Box<dyn std::error::Error>> {
        let missing_dir = TempDir::new()?;
        let missing_storage = Arc::new(FilesystemCaptureStorage::new(missing_dir.path())?);
        let mut writer = CaptureRunLedgerWriter::start(missing_storage.clone(), registration()?)?;
        writer.admit(&record(1, &[1])?)?;
        writer.admit(&record(2, &[2])?)?;
        drop(writer);
        let first_admission = missing_storage
            .list_file_names()?
            .into_iter()
            .find(|name| name.contains("-00000000000000000001"))
            .ok_or("first admission missing")?;
        fs::remove_file(missing_dir.path().join(first_admission))?;
        assert!(matches!(
            verify_capture_run_ledger(missing_storage.as_ref(), 8),
            Err(CaptureRunLedgerError::AdmissionOrder {
                expected: 1,
                observed: 2
            })
        ));

        let oversized_dir = TempDir::new()?;
        let oversized_storage = Arc::new(FilesystemCaptureStorage::new(oversized_dir.path())?);
        let writer = CaptureRunLedgerWriter::start(oversized_storage.clone(), registration()?)?;
        drop(writer);
        let start_name = oversized_storage
            .list_file_names()?
            .into_iter()
            .find(|name| name.ends_with(START_SUFFIX))
            .ok_or("start object missing")?;
        fs::write(
            oversized_dir.path().join(start_name),
            vec![b' '; MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES + 1],
        )?;
        assert!(matches!(
            verify_capture_run_ledger(oversized_storage.as_ref(), 8),
            Err(CaptureRunLedgerError::ObjectTooLarge { .. })
        ));

        let overflow_dir = TempDir::new()?;
        let overflow_storage = FilesystemCaptureStorage::new(overflow_dir.path())?;
        for index in 0..5 {
            fs::write(overflow_dir.path().join(format!("object-{index}")), b"x")?;
        }
        assert!(matches!(
            verify_capture_run_ledger(&overflow_storage, 1),
            Err(CaptureRunLedgerError::ObjectLimitExceeded {
                observed: 5,
                maximum: 4
            })
        ));
        Ok(())
    }

    #[test]
    fn canonical_identity_tamper_cannot_reuse_the_admitted_record_hash()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = CaptureRunLedgerWriter::start(storage.clone(), registration()?)?;
        writer.admit(&record(1, &[1, 2, 3])?)?;
        drop(writer);
        let admission_name = storage
            .list_file_names()?
            .into_iter()
            .find(|name| name.ends_with(ADMISSION_SUFFIX))
            .ok_or("admission missing")?;
        let mut admission: StoredAdmission =
            serde_json::from_slice(&storage.read(&admission_name)?)?;
        admission.provider = "different-provider".to_owned();
        fs::write(
            directory.path().join(&admission_name),
            serde_json::to_vec(&admission)?,
        )?;
        assert!(matches!(
            verify_capture_run_ledger(storage.as_ref(), 8),
            Err(CaptureRunLedgerError::InvalidField {
                field: "fingerprint.record_id",
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn resolution_order_and_receipt_identity_are_strict() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = CaptureRunLedgerWriter::start(storage, registration()?)?;
        let admission = writer.admit(&record(1, &[1, 2, 3])?)?;
        assert!(matches!(
            writer.resolve(
                2,
                PriorityCaptureDisposition::QueueFull,
                PersistenceCaptureDisposition::QueueFull
            ),
            Err(CaptureRunLedgerError::ResolutionOrder { .. })
        ));
        let wrong = CaptureRecordFingerprint {
            record_id: admission.fingerprint.record_id.clone(),
            payload_sha256: admission.fingerprint.payload_sha256.clone(),
            payload_size_bytes: admission.fingerprint.payload_size_bytes + 1,
        };
        assert!(matches!(
            writer.resolve(
                1,
                PriorityCaptureDisposition::Verified { fingerprint: wrong },
                PersistenceCaptureDisposition::QueueFull
            ),
            Err(CaptureRunLedgerError::FingerprintMismatch { .. })
        ));
        Ok(())
    }
}
