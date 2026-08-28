use std::{collections::BTreeMap, sync::Arc};

use eew_domain::{
    ContentHash, EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};
use serde::{Deserialize, Serialize};

use crate::{
    CaptureReceiptReference, CaptureRecordFingerprint, CaptureRunLedgerAdmissionReceipt,
    CaptureRunLedgerBounds, CaptureRunLedgerError, CaptureRunLedgerObjectKind,
    CaptureRunLedgerResolutionReceipt, CaptureRunLedgerStatus, CaptureRunLedgerTermination,
    CaptureStorage, PersistenceCaptureDisposition, PriorityCaptureDisposition, VerifiedCapture,
    VerifiedCaptureRunLedger, fingerprint_capture_record, verify_capture_directory_bounded,
    verify_capture_run_ledger, verify_capture_run_ledger_object_bytes,
};
use crate::{envelope::sha256, run_ledger};

/// Claim-aware successor start schema.
pub const CAPTURE_RUN_LEDGER_START_SCHEMA_V2: &str = "eew.capture-run-ledger.start/2";
/// Claim-aware successor admission schema.
pub const CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA_V2: &str = "eew.capture-run-ledger.admission/2";
/// Claim-aware successor resolution schema.
pub const CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA_V2: &str = "eew.capture-run-ledger.resolution/2";
/// Claim-aware successor final schema.
pub const CAPTURE_RUN_LEDGER_FINAL_SCHEMA_V2: &str = "eew.capture-run-ledger.final/2";
/// Claim-aware successor verification schema.
pub const CAPTURE_RUN_LEDGER_VERIFICATION_SCHEMA_V2: &str = "eew.capture-run-ledger.verification/2";
/// Claim-aware successor raw-capture cross-check schema.
pub const CAPTURE_RUN_LEDGER_CROSS_CHECK_SCHEMA_V2: &str =
    "eew.capture-run-ledger.capture-cross-check/2";

const START_SUFFIX: &str = ".capture-run-start.json";
const ADMISSION_SUFFIX: &str = ".capture-admission.json";
const RESOLUTION_SUFFIX: &str = ".capture-resolution.json";
const FINAL_SUFFIX: &str = ".capture-run-final.json";
const QUALIFICATION_V2: &str = "claim-aware non-scientific capture-tee evidence; requires a separate acquisition-exposure ledger and applicable activation gates; not warning or operational qualification";

/// Exact execution boundary whose facts are copied into every version-2 result.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureRunExecutionMode {
    /// Project-authored local fixture with no provider contact.
    InjectedLocalFixture,
    /// Externally contacting run bound to one immutable activation registration.
    RegisteredLive,
}

/// Validated, non-forgeable combination of execution mode, evidence, and activation identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureRunExecutionContext {
    mode: CaptureRunExecutionMode,
    evidence_class: EvidenceClass,
    activation_registration_id: Option<String>,
    activation_registration_sha256: Option<String>,
}

impl CaptureRunExecutionContext {
    /// Builds a local fixture context. Stronger evidence labels are rejected.
    pub fn injected_local_fixture(
        evidence_class: EvidenceClass,
    ) -> Result<Self, CaptureRunLedgerError> {
        if !matches!(
            evidence_class,
            EvidenceClass::SyntheticFaultInjection | EvidenceClass::ComponentOnly
        ) {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "execution_context.evidence_class",
                reason: "injected local fixtures require synthetic_fault_injection or component_only evidence"
                    .to_owned(),
            });
        }
        Ok(Self {
            mode: CaptureRunExecutionMode::InjectedLocalFixture,
            evidence_class,
            activation_registration_id: None,
            activation_registration_sha256: None,
        })
    }

    /// Builds a live context bound to one immutable activation registration.
    ///
    /// The constructor validates only structure and consistency. It does not
    /// establish provider rights or operational qualification.
    pub fn registered_live(
        evidence_class: EvidenceClass,
        activation_registration_id: impl Into<String>,
        activation_registration_sha256: impl Into<String>,
    ) -> Result<Self, CaptureRunLedgerError> {
        if evidence_class != EvidenceClass::Prospective {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "execution_context.evidence_class",
                reason: "registered live version-2 capture requires prospective evidence"
                    .to_owned(),
            });
        }
        let activation_registration_id = activation_registration_id.into();
        run_ledger::validate_run_id(&activation_registration_id).map_err(|error| match error {
            CaptureRunLedgerError::InvalidField { reason, .. } => {
                CaptureRunLedgerError::InvalidField {
                    field: "execution_context.activation_registration_id",
                    reason,
                }
            }
            other => other,
        })?;
        let activation_registration_sha256 = activation_registration_sha256.into();
        let canonical_hash = ContentHash::from_hex(&activation_registration_sha256)
            .map_err(|error| CaptureRunLedgerError::InvalidField {
                field: "execution_context.activation_registration_sha256",
                reason: error.to_string(),
            })?
            .to_hex();
        run_ledger::require_exact(
            "execution_context.activation_registration_sha256",
            &activation_registration_sha256,
            &canonical_hash,
        )?;
        Ok(Self {
            mode: CaptureRunExecutionMode::RegisteredLive,
            evidence_class,
            activation_registration_id: Some(activation_registration_id),
            activation_registration_sha256: Some(canonical_hash),
        })
    }

    #[must_use]
    pub const fn mode(&self) -> CaptureRunExecutionMode {
        self.mode
    }

    #[must_use]
    pub const fn evidence_class(&self) -> EvidenceClass {
        self.evidence_class
    }

    #[must_use]
    pub const fn provider_contacted(&self) -> bool {
        matches!(self.mode, CaptureRunExecutionMode::RegisteredLive)
    }

    #[must_use]
    pub fn activation_registration_id(&self) -> Option<&str> {
        self.activation_registration_id.as_deref()
    }

    #[must_use]
    pub fn activation_registration_sha256(&self) -> Option<&str> {
        self.activation_registration_sha256.as_deref()
    }

    pub(crate) fn from_stored(
        mode: CaptureRunExecutionMode,
        evidence_class: EvidenceClass,
        activation_registration_id: Option<String>,
        activation_registration_sha256: Option<String>,
        provider_contacted: bool,
    ) -> Result<Self, CaptureRunLedgerError> {
        let context = match mode {
            CaptureRunExecutionMode::InjectedLocalFixture => {
                if activation_registration_id.is_some() || activation_registration_sha256.is_some()
                {
                    return Err(CaptureRunLedgerError::InvalidField {
                        field: "execution_context.activation_registration",
                        reason: "injected local fixtures cannot carry an activation registration"
                            .to_owned(),
                    });
                }
                Self::injected_local_fixture(evidence_class)?
            }
            CaptureRunExecutionMode::RegisteredLive => {
                let id = activation_registration_id.ok_or_else(|| {
                    CaptureRunLedgerError::InvalidField {
                        field: "execution_context.activation_registration_id",
                        reason: "registered live execution requires an activation registration ID"
                            .to_owned(),
                    }
                })?;
                let hash = activation_registration_sha256.ok_or_else(|| {
                    CaptureRunLedgerError::InvalidField {
                        field: "execution_context.activation_registration_sha256",
                        reason:
                            "registered live execution requires an activation registration hash"
                                .to_owned(),
                    }
                })?;
                Self::registered_live(evidence_class, id, hash)?
            }
        };
        if context.provider_contacted() != provider_contacted {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "provider_contacted",
                reason: "provider-contacted fact disagrees with the execution mode".to_owned(),
            });
        }
        Ok(context)
    }
}

/// Version-2 run identity, execution context, and finite bounds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureRunLedgerRegistrationV2 {
    run_id: String,
    run_id_sha256: ContentHash,
    execution_context: CaptureRunExecutionContext,
    bounds: CaptureRunLedgerBounds,
}

impl CaptureRunLedgerRegistrationV2 {
    pub fn new(
        run_id: impl Into<String>,
        execution_context: CaptureRunExecutionContext,
        bounds: CaptureRunLedgerBounds,
    ) -> Result<Self, CaptureRunLedgerError> {
        let run_id = run_id.into();
        run_ledger::validate_run_id(&run_id)?;
        let run_id_sha256 = sha256(run_id.as_bytes());
        Ok(Self {
            run_id,
            run_id_sha256,
            execution_context,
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
    pub const fn execution_context(&self) -> &CaptureRunExecutionContext {
        &self.execution_context
    }

    #[must_use]
    pub const fn bounds(&self) -> CaptureRunLedgerBounds {
        self.bounds
    }
}

/// Strict version-2 verification summary that preserves the execution context.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureRunLedgerVerificationSummaryV2 {
    pub schema_version: &'static str,
    pub run_id_sha256: String,
    pub status: CaptureRunLedgerStatus,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub activation_registration_id: Option<String>,
    pub activation_registration_sha256: Option<String>,
    pub admission_count: u64,
    pub resolution_count: u64,
    pub unresolved_count: u64,
    pub priority_verified_count: u64,
    pub persistence_persisted_count: u64,
    pub start_sha256: String,
    pub admission_head_sha256: Option<String>,
    pub resolution_head_sha256: Option<String>,
    pub final_sha256: Option<String>,
    pub all_observed_boundaries_accounted: bool,
    pub complete_exposure: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub qualification: &'static str,
}

/// Strict version-2 raw-capture cross-check with unchanged claim limits.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureRunLedgerCrossCheckSummaryV2 {
    pub schema_version: &'static str,
    pub run_id_sha256: String,
    pub ledger_status: CaptureRunLedgerStatus,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub activation_registration_id: Option<String>,
    pub activation_registration_sha256: Option<String>,
    pub ledger_admissions: u64,
    pub persisted_resolutions: u64,
    pub verified_capture_records: u64,
    pub referenced_capture_records: u64,
    pub unreferenced_capture_records: u64,
    pub all_persisted_resolutions_verified: bool,
    pub all_observed_boundaries_accounted: bool,
    pub complete_exposure: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredStartV2 {
    schema_version: String,
    run_id: String,
    run_id_sha256: String,
    execution_mode: CaptureRunExecutionMode,
    evidence_class: EvidenceClass,
    activation_registration_id: Option<String>,
    activation_registration_sha256: Option<String>,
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
    all_observed_boundaries_accounted_capable: bool,
    complete_exposure_capable: bool,
    provider_contacted: bool,
    scientific_processing: bool,
    experimental: bool,
    warning_capability: bool,
    qualification: String,
}

impl StoredStartV2 {
    fn from_registration(registration: &CaptureRunLedgerRegistrationV2) -> Self {
        let bounds = registration.bounds();
        let context = registration.execution_context();
        Self {
            schema_version: CAPTURE_RUN_LEDGER_START_SCHEMA_V2.to_owned(),
            run_id: registration.run_id().to_owned(),
            run_id_sha256: registration.run_id_sha256().to_hex(),
            execution_mode: context.mode(),
            evidence_class: context.evidence_class(),
            activation_registration_id: context.activation_registration_id().map(str::to_owned),
            activation_registration_sha256: context
                .activation_registration_sha256()
                .map(str::to_owned),
            max_records: bounds.max_records(),
            priority_queue_capacity: bounds.priority_queue_capacity(),
            persistence_queue_capacity: bounds.persistence_queue_capacity(),
            maximum_in_flight: bounds.maximum_in_flight(),
            admission_timeout_millis: bounds.admission_timeout_millis(),
            shutdown_drain_timeout_millis: bounds.shutdown_drain_timeout_millis(),
            fingerprint_algorithm: crate::CAPTURE_RECORD_FINGERPRINT_ALGORITHM.to_owned(),
            priority_branch: "non_scientific_exact_fingerprint_verifier_v1".to_owned(),
            persistence_branch: "capture_format_1_readback_v1".to_owned(),
            branch_offer_order: ["priority".to_owned(), "persistence".to_owned()],
            all_observed_boundaries_accounted_capable: false,
            complete_exposure_capable: false,
            provider_contacted: context.provider_contacted(),
            scientific_processing: false,
            experimental: true,
            warning_capability: false,
            qualification: QUALIFICATION_V2.to_owned(),
        }
    }

    fn validate(&self) -> Result<CaptureRunLedgerRegistrationV2, CaptureRunLedgerError> {
        run_ledger::require_schema(
            "start",
            &self.schema_version,
            CAPTURE_RUN_LEDGER_START_SCHEMA_V2,
        )?;
        run_ledger::require_exact(
            "fingerprint_algorithm",
            &self.fingerprint_algorithm,
            crate::CAPTURE_RECORD_FINGERPRINT_ALGORITHM,
        )?;
        run_ledger::require_exact(
            "priority_branch",
            &self.priority_branch,
            "non_scientific_exact_fingerprint_verifier_v1",
        )?;
        run_ledger::require_exact(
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
        if self.all_observed_boundaries_accounted_capable
            || self.complete_exposure_capable
            || self.scientific_processing
            || !self.experimental
            || self.warning_capability
            || self.qualification != QUALIFICATION_V2
        {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "start claim limits",
                reason: "version 2 claim limits were changed".to_owned(),
            });
        }
        let context = CaptureRunExecutionContext::from_stored(
            self.execution_mode,
            self.evidence_class,
            self.activation_registration_id.clone(),
            self.activation_registration_sha256.clone(),
            self.provider_contacted,
        )?;
        let bounds = CaptureRunLedgerBounds::new(
            self.max_records,
            self.priority_queue_capacity,
            self.persistence_queue_capacity,
            self.maximum_in_flight,
            self.admission_timeout_millis,
            self.shutdown_drain_timeout_millis,
        )?;
        let registration = CaptureRunLedgerRegistrationV2::new(&self.run_id, context, bounds)?;
        run_ledger::require_exact(
            "run_id_sha256",
            &self.run_id_sha256,
            &registration.run_id_sha256().to_hex(),
        )?;
        Ok(registration)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredAdmissionV2 {
    schema_version: String,
    run_id_sha256: String,
    start_sha256: String,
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

impl StoredAdmissionV2 {
    fn from_record(
        registration: &CaptureRunLedgerRegistrationV2,
        start_sha256: ContentHash,
        ingress_ordinal: u64,
        previous_admission_sha256: Option<String>,
        record: &RawTransportRecord,
        fingerprint: CaptureRecordFingerprint,
    ) -> Self {
        let identity = record.metadata().identity();
        Self {
            schema_version: CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA_V2.to_owned(),
            run_id_sha256: registration.run_id_sha256().to_hex(),
            start_sha256: start_sha256.to_hex(),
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
        registration: &CaptureRunLedgerRegistrationV2,
        start_sha256: ContentHash,
    ) -> Result<(), CaptureRunLedgerError> {
        run_ledger::require_schema(
            "admission",
            &self.schema_version,
            CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA_V2,
        )?;
        run_ledger::require_exact(
            "run_id_sha256",
            &self.run_id_sha256,
            &registration.run_id_sha256().to_hex(),
        )?;
        run_ledger::require_exact("start_sha256", &self.start_sha256, &start_sha256.to_hex())?;
        if self.ingress_ordinal == 0 || self.ingress_ordinal > registration.bounds().max_records() {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "ingress_ordinal",
                reason: "ordinal is zero or exceeds the registered record bound".to_owned(),
            });
        }
        let metadata = self.to_record_metadata()?;
        let identity_hash = crate::capture_record_identity_hash(metadata.identity())?;
        run_ledger::require_exact(
            "fingerprint.record_id",
            &self.fingerprint.record_id,
            &identity_hash.to_hex(),
        )?;
        if self.evidence_class != registration.execution_context().evidence_class() {
            return Err(CaptureRunLedgerError::InvalidField {
                field: "evidence_class",
                reason: "admission evidence class disagrees with the execution context".to_owned(),
            });
        }
        run_ledger::validate_fingerprint(&self.fingerprint)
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
struct StoredResolutionV2 {
    schema_version: String,
    run_id_sha256: String,
    start_sha256: String,
    ingress_ordinal: u64,
    admission_sha256: String,
    previous_resolution_sha256: Option<String>,
    priority: PriorityCaptureDisposition,
    persistence: PersistenceCaptureDisposition,
    all_observed_boundaries_accounted: bool,
    complete_exposure: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredFinalV2 {
    schema_version: String,
    run_id_sha256: String,
    start_sha256: String,
    execution_mode: CaptureRunExecutionMode,
    evidence_class: EvidenceClass,
    activation_registration_id: Option<String>,
    activation_registration_sha256: Option<String>,
    admission_head_sha256: Option<String>,
    resolution_head_sha256: Option<String>,
    admission_count: u64,
    resolution_count: u64,
    unresolved_count: u64,
    priority_verified_count: u64,
    persistence_persisted_count: u64,
    termination: CaptureRunLedgerTermination,
    all_observed_boundaries_accounted: bool,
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
struct VerifiedAdmissionV2 {
    record: StoredAdmissionV2,
    sha256: ContentHash,
}

#[derive(Clone, Debug)]
struct VerifiedResolutionV2 {
    record: StoredResolutionV2,
    sha256: ContentHash,
}

/// Strictly verified version-2 run with private chain members and public summary.
#[derive(Clone, Debug)]
pub struct VerifiedCaptureRunLedgerV2 {
    registration: CaptureRunLedgerRegistrationV2,
    start_sha256: ContentHash,
    admissions: Vec<VerifiedAdmissionV2>,
    resolutions: Vec<VerifiedResolutionV2>,
    final_record: Option<(StoredFinalV2, ContentHash)>,
    summary: CaptureRunLedgerVerificationSummaryV2,
}

impl VerifiedCaptureRunLedgerV2 {
    #[must_use]
    pub const fn registration(&self) -> &CaptureRunLedgerRegistrationV2 {
        &self.registration
    }

    #[must_use]
    pub const fn summary(&self) -> &CaptureRunLedgerVerificationSummaryV2 {
        &self.summary
    }

    /// Returns the exact verified admission receipt for one ordinal.
    #[must_use]
    pub fn admission_receipt(
        &self,
        ingress_ordinal: u64,
    ) -> Option<CaptureRunLedgerAdmissionReceipt> {
        let index = usize::try_from(ingress_ordinal.checked_sub(1)?).ok()?;
        let admission = self.admissions.get(index)?;
        if admission.record.ingress_ordinal != ingress_ordinal {
            return None;
        }
        Some(CaptureRunLedgerAdmissionReceipt {
            ingress_ordinal,
            admission_file: admission_file_name(self.registration.run_id_sha256(), ingress_ordinal)
                .ok()?,
            admission_sha256: admission.sha256.to_hex(),
            fingerprint: admission.record.fingerprint.clone(),
        })
    }

    /// Returns the exact verified resolution receipt for one ordinal.
    #[must_use]
    pub fn resolution_receipt(
        &self,
        ingress_ordinal: u64,
    ) -> Option<CaptureRunLedgerResolutionReceipt> {
        let index = usize::try_from(ingress_ordinal.checked_sub(1)?).ok()?;
        let resolution = self.resolutions.get(index)?;
        if resolution.record.ingress_ordinal != ingress_ordinal {
            return None;
        }
        Some(CaptureRunLedgerResolutionReceipt {
            ingress_ordinal,
            resolution_file: resolution_file_name(
                self.registration.run_id_sha256(),
                ingress_ordinal,
            )
            .ok()?,
            resolution_sha256: resolution.sha256.to_hex(),
        })
    }

    /// Returns the exact verified branch dispositions for one resolution.
    #[must_use]
    pub fn resolution_dispositions(
        &self,
        ingress_ordinal: u64,
    ) -> Option<(&PriorityCaptureDisposition, &PersistenceCaptureDisposition)> {
        let index = usize::try_from(ingress_ordinal.checked_sub(1)?).ok()?;
        let resolution = self.resolutions.get(index)?;
        if resolution.record.ingress_ordinal != ingress_ordinal {
            return None;
        }
        Some((&resolution.record.priority, &resolution.record.persistence))
    }
}

/// Version-dispatching reader result. Version-1 claims remain in their original type.
#[derive(Clone, Debug)]
pub enum VerifiedCaptureRunLedgerVersioned {
    V1(VerifiedCaptureRunLedger),
    V2(VerifiedCaptureRunLedgerV2),
}

/// Stable schema family selected by the version-dispatching reader.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureRunLedgerVersion {
    V1,
    V2,
}

/// Standalone object classification without upgrading its schema version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureRunLedgerVersionedObject {
    pub version: CaptureRunLedgerVersion,
    pub kind: CaptureRunLedgerObjectKind,
}

/// Claim-aware version-2 immutable ledger writer.
pub struct CaptureRunLedgerWriterV2 {
    storage: Arc<dyn CaptureStorage>,
    registration: CaptureRunLedgerRegistrationV2,
    start_sha256: ContentHash,
    admissions: Vec<VerifiedAdmissionV2>,
    resolutions: Vec<VerifiedResolutionV2>,
    finalized: bool,
}

impl CaptureRunLedgerWriterV2 {
    pub fn start(
        storage: Arc<dyn CaptureStorage>,
        registration: CaptureRunLedgerRegistrationV2,
    ) -> Result<Self, CaptureRunLedgerError> {
        let names = storage.list_file_names()?;
        if !names.is_empty() {
            return Err(CaptureRunLedgerError::NonEmptyRoot {
                object_count: names.len(),
            });
        }
        let record = StoredStartV2::from_registration(&registration);
        let bytes = run_ledger::canonical_bytes("capture run start v2", &record)?;
        let file_name = start_file_name(registration.run_id_sha256());
        run_ledger::write_and_verify_exact(storage.as_ref(), &file_name, &bytes)?;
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
    pub const fn registration(&self) -> &CaptureRunLedgerRegistrationV2 {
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
        let stored = StoredAdmissionV2::from_record(
            &self.registration,
            self.start_sha256,
            ingress_ordinal,
            previous,
            record,
            fingerprint.clone(),
        );
        stored.validate(&self.registration, self.start_sha256)?;
        let bytes = run_ledger::canonical_bytes("capture run admission v2", &stored)?;
        let file_name = admission_file_name(self.registration.run_id_sha256(), ingress_ordinal)?;
        run_ledger::write_and_verify_exact(self.storage.as_ref(), &file_name, &bytes)?;
        let verified = verify_admission_bytes_v2(
            &file_name,
            &bytes,
            &self.registration,
            self.start_sha256,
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
        run_ledger::validate_dispositions(
            ingress_ordinal,
            admission.record.evidence_class,
            &admission.record.fingerprint,
            &priority,
            &persistence,
        )?;
        let stored = StoredResolutionV2 {
            schema_version: CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA_V2.to_owned(),
            run_id_sha256: self.registration.run_id_sha256().to_hex(),
            start_sha256: self.start_sha256.to_hex(),
            ingress_ordinal,
            admission_sha256: admission.sha256.to_hex(),
            previous_resolution_sha256: self.resolutions.last().map(|value| value.sha256.to_hex()),
            priority,
            persistence,
            all_observed_boundaries_accounted: false,
            complete_exposure: false,
        };
        let bytes = run_ledger::canonical_bytes("capture run resolution v2", &stored)?;
        let file_name = resolution_file_name(self.registration.run_id_sha256(), ingress_ordinal)?;
        run_ledger::write_and_verify_exact(self.storage.as_ref(), &file_name, &bytes)?;
        let verified = verify_resolution_bytes_v2(
            &file_name,
            &bytes,
            &self.registration,
            self.start_sha256,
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
    ) -> Result<CaptureRunLedgerVerificationSummaryV2, CaptureRunLedgerError> {
        self.finalize_with_termination(CaptureRunLedgerTermination::NormalDrain)
    }

    fn finalize_with_termination(
        &mut self,
        termination: CaptureRunLedgerTermination,
    ) -> Result<CaptureRunLedgerVerificationSummaryV2, CaptureRunLedgerError> {
        self.require_open()?;
        if self.admissions.len() != self.resolutions.len() {
            return Err(CaptureRunLedgerError::UnresolvedAdmissions {
                admissions: self.admissions.len(),
                resolutions: self.resolutions.len(),
            });
        }
        let final_record = build_final_v2(
            &self.registration,
            self.start_sha256,
            &self.admissions,
            &self.resolutions,
            termination,
        )?;
        let bytes = run_ledger::canonical_bytes("capture run final v2", &final_record)?;
        let file_name = final_file_name(self.registration.run_id_sha256());
        run_ledger::write_and_verify_exact(self.storage.as_ref(), &file_name, &bytes)?;
        self.finalized = true;
        Ok(verify_capture_run_ledger_v2(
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

/// Verifies one dedicated version-2 ledger root without upgrading its claims.
pub fn verify_capture_run_ledger_v2(
    storage: &dyn CaptureStorage,
    maximum_records: u64,
) -> Result<VerifiedCaptureRunLedgerV2, CaptureRunLedgerError> {
    run_ledger::validate_range(
        "maximum_records",
        maximum_records,
        run_ledger::MAX_CAPTURE_RUN_LEDGER_RECORDS,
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
    let start_bytes = run_ledger::read_bounded(storage, start_name)?;
    let start: StoredStartV2 = run_ledger::parse_canonical(
        start_name,
        &start_bytes,
        CAPTURE_RUN_LEDGER_START_SCHEMA_V2,
        "capture run start v2",
    )?;
    let registration = start.validate()?;
    if registration.bounds().max_records() > maximum_records {
        return Err(CaptureRunLedgerError::RecordLimitExceeded {
            maximum: maximum_records,
        });
    }
    run_ledger::require_exact(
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
    let mut previous_admission = None;
    for (index, file_name) in admission_names.iter().enumerate() {
        let ordinal = u64::try_from(index)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(CaptureRunLedgerError::OrdinalOverflow)?;
        let bytes = run_ledger::read_bounded(storage, file_name)?;
        let verified = verify_admission_bytes_v2(
            file_name,
            &bytes,
            &registration,
            start_sha256,
            previous_admission,
            ordinal,
        )?;
        previous_admission = Some(verified.sha256);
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
        let bytes = run_ledger::read_bounded(storage, file_name)?;
        let admission = admissions
            .get(index)
            .ok_or(CaptureRunLedgerError::MissingAdmission {
                ingress_ordinal: ordinal,
            })?;
        let verified = verify_resolution_bytes_v2(
            file_name,
            &bytes,
            &registration,
            start_sha256,
            admission,
            previous_resolution,
            ordinal,
        )?;
        previous_resolution = Some(verified.sha256);
        resolutions.push(verified);
    }

    let final_record = if let Some(file_name) = final_names.first() {
        run_ledger::require_exact(
            "final_file",
            file_name,
            &final_file_name(registration.run_id_sha256()),
        )?;
        let bytes = run_ledger::read_bounded(storage, file_name)?;
        let record: StoredFinalV2 = run_ledger::parse_canonical(
            file_name,
            &bytes,
            CAPTURE_RUN_LEDGER_FINAL_SCHEMA_V2,
            "capture run final v2",
        )?;
        validate_final_v2(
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
    let summary = build_verification_summary_v2(
        &registration,
        start_sha256,
        &admissions,
        &resolutions,
        final_record.as_ref(),
    )?;
    Ok(VerifiedCaptureRunLedgerV2 {
        registration,
        start_sha256,
        admissions,
        resolutions,
        final_record,
        summary,
    })
}

/// Dispatches to the released version-1 reader or the claim-aware version-2 reader.
pub fn verify_capture_run_ledger_versioned(
    storage: &dyn CaptureStorage,
    maximum_records: u64,
) -> Result<VerifiedCaptureRunLedgerVersioned, CaptureRunLedgerError> {
    run_ledger::validate_range(
        "maximum_records",
        maximum_records,
        run_ledger::MAX_CAPTURE_RUN_LEDGER_RECORDS,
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
    let bytes = run_ledger::read_bounded(storage, start_names[0])?;
    let probe: SchemaProbe =
        serde_json::from_slice(&bytes).map_err(|source| CaptureRunLedgerError::JsonParse {
            kind: "capture run ledger schema",
            source,
        })?;
    match probe.schema_version.as_str() {
        crate::CAPTURE_RUN_LEDGER_START_SCHEMA => Ok(VerifiedCaptureRunLedgerVersioned::V1(
            verify_capture_run_ledger(storage, maximum_records)?,
        )),
        CAPTURE_RUN_LEDGER_START_SCHEMA_V2 => Ok(VerifiedCaptureRunLedgerVersioned::V2(
            verify_capture_run_ledger_v2(storage, maximum_records)?,
        )),
        _ => Err(CaptureRunLedgerError::UnsupportedSchema {
            kind: "capture run ledger start",
            observed: probe.schema_version,
            expected: "eew.capture-run-ledger.start/1 or eew.capture-run-ledger.start/2",
        }),
    }
}

/// Recovers an open version-2 ledger without inferring branch success.
pub fn recover_capture_run_ledger_v2(
    storage: Arc<dyn CaptureStorage>,
    maximum_records: u64,
) -> Result<CaptureRunLedgerVerificationSummaryV2, CaptureRunLedgerError> {
    let verified = verify_capture_run_ledger_v2(storage.as_ref(), maximum_records)?;
    if verified.final_record.is_some() {
        return Err(CaptureRunLedgerError::AlreadyFinalized);
    }
    let mut writer = CaptureRunLedgerWriterV2 {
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

/// Cross-checks every version-2 persisted disposition against exact format-1 capture.
pub fn verify_capture_run_ledger_against_capture_v2(
    ledger_storage: &dyn CaptureStorage,
    capture_storage: &dyn CaptureStorage,
    maximum_records: u64,
) -> Result<CaptureRunLedgerCrossCheckSummaryV2, CaptureRunLedgerError> {
    cross_check_capture_run_ledger_against_capture_v2(
        ledger_storage,
        capture_storage,
        maximum_records,
        true,
    )
}

/// Read-only restart inspection of every currently resolved version-2
/// persistence disposition against exact format-1 capture.
///
/// Unlike normal-final verification, an otherwise strict open ledger is
/// accepted and reported as `Open`; no recovery object is appended.
pub fn inspect_capture_run_ledger_against_capture_v2(
    ledger_storage: &dyn CaptureStorage,
    capture_storage: &dyn CaptureStorage,
    maximum_records: u64,
) -> Result<CaptureRunLedgerCrossCheckSummaryV2, CaptureRunLedgerError> {
    cross_check_capture_run_ledger_against_capture_v2(
        ledger_storage,
        capture_storage,
        maximum_records,
        false,
    )
}

fn cross_check_capture_run_ledger_against_capture_v2(
    ledger_storage: &dyn CaptureStorage,
    capture_storage: &dyn CaptureStorage,
    maximum_records: u64,
    require_final: bool,
) -> Result<CaptureRunLedgerCrossCheckSummaryV2, CaptureRunLedgerError> {
    let ledger = verify_capture_run_ledger_v2(ledger_storage, maximum_records)?;
    if require_final && ledger.final_record.is_none() {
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
    let context = ledger.registration.execution_context();
    Ok(CaptureRunLedgerCrossCheckSummaryV2 {
        schema_version: CAPTURE_RUN_LEDGER_CROSS_CHECK_SCHEMA_V2,
        run_id_sha256: ledger.registration.run_id_sha256().to_hex(),
        ledger_status: ledger.summary.status,
        execution_mode: context.mode(),
        evidence_class: context.evidence_class(),
        activation_registration_id: context.activation_registration_id().map(str::to_owned),
        activation_registration_sha256: context.activation_registration_sha256().map(str::to_owned),
        ledger_admissions: ledger.summary.admission_count,
        persisted_resolutions: persisted,
        verified_capture_records: u64::try_from(captures.len()).unwrap_or(u64::MAX),
        referenced_capture_records: referenced,
        unreferenced_capture_records: u64::try_from(by_record_id.len()).unwrap_or(u64::MAX),
        all_persisted_resolutions_verified: true,
        all_observed_boundaries_accounted: false,
        complete_exposure: false,
        experimental: true,
        warning_capability: false,
        provider_contacted: context.provider_contacted(),
        scientific_processing: false,
        qualification: QUALIFICATION_V2,
    })
}

/// Strictly validates one version-2 object without filesystem or chain context.
pub fn verify_capture_run_ledger_object_bytes_v2(
    file_name: &str,
    bytes: &[u8],
) -> Result<CaptureRunLedgerObjectKind, CaptureRunLedgerError> {
    run_ledger::validate_object_name("ledger_object_file", file_name)?;
    if bytes.len() > crate::MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES {
        return Err(CaptureRunLedgerError::ObjectTooLarge {
            file_name: file_name.to_owned(),
            observed: bytes.len(),
            maximum: crate::MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES,
        });
    }
    let probe: SchemaProbe =
        serde_json::from_slice(bytes).map_err(|source| CaptureRunLedgerError::JsonParse {
            kind: "capture run ledger schema",
            source,
        })?;
    match probe.schema_version.as_str() {
        CAPTURE_RUN_LEDGER_START_SCHEMA_V2 => {
            let start: StoredStartV2 = run_ledger::parse_canonical(
                file_name,
                bytes,
                CAPTURE_RUN_LEDGER_START_SCHEMA_V2,
                "capture run start v2",
            )?;
            let registration = start.validate()?;
            run_ledger::require_exact(
                "start_file",
                file_name,
                &start_file_name(registration.run_id_sha256()),
            )?;
            Ok(CaptureRunLedgerObjectKind::Start)
        }
        CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA_V2 => {
            let admission: StoredAdmissionV2 = run_ledger::parse_canonical(
                file_name,
                bytes,
                CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA_V2,
                "capture run admission v2",
            )?;
            validate_standalone_admission_v2(file_name, &admission)?;
            Ok(CaptureRunLedgerObjectKind::Admission)
        }
        CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA_V2 => {
            let resolution: StoredResolutionV2 = run_ledger::parse_canonical(
                file_name,
                bytes,
                CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA_V2,
                "capture run resolution v2",
            )?;
            validate_standalone_resolution_v2(file_name, &resolution)?;
            Ok(CaptureRunLedgerObjectKind::Resolution)
        }
        CAPTURE_RUN_LEDGER_FINAL_SCHEMA_V2 => {
            let final_record: StoredFinalV2 = run_ledger::parse_canonical(
                file_name,
                bytes,
                CAPTURE_RUN_LEDGER_FINAL_SCHEMA_V2,
                "capture run final v2",
            )?;
            validate_standalone_final_v2(file_name, &final_record)?;
            Ok(CaptureRunLedgerObjectKind::Final)
        }
        _ => Err(CaptureRunLedgerError::UnsupportedSchema {
            kind: "capture run ledger object",
            observed: probe.schema_version,
            expected: "one of the four capture-run-ledger version-2 schemas",
        }),
    }
}

/// Version-dispatches a standalone object while preserving its source schema.
pub fn verify_capture_run_ledger_object_bytes_versioned(
    file_name: &str,
    bytes: &[u8],
) -> Result<CaptureRunLedgerVersionedObject, CaptureRunLedgerError> {
    run_ledger::validate_object_name("ledger_object_file", file_name)?;
    if bytes.len() > crate::MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES {
        return Err(CaptureRunLedgerError::ObjectTooLarge {
            file_name: file_name.to_owned(),
            observed: bytes.len(),
            maximum: crate::MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES,
        });
    }
    let probe: SchemaProbe =
        serde_json::from_slice(bytes).map_err(|source| CaptureRunLedgerError::JsonParse {
            kind: "capture run ledger schema",
            source,
        })?;
    let (version, kind) = match probe.schema_version.as_str() {
        crate::CAPTURE_RUN_LEDGER_START_SCHEMA
        | crate::CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA
        | crate::CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA
        | crate::CAPTURE_RUN_LEDGER_FINAL_SCHEMA => (
            CaptureRunLedgerVersion::V1,
            verify_capture_run_ledger_object_bytes(file_name, bytes)?,
        ),
        CAPTURE_RUN_LEDGER_START_SCHEMA_V2
        | CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA_V2
        | CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA_V2
        | CAPTURE_RUN_LEDGER_FINAL_SCHEMA_V2 => (
            CaptureRunLedgerVersion::V2,
            verify_capture_run_ledger_object_bytes_v2(file_name, bytes)?,
        ),
        _ => {
            return Err(CaptureRunLedgerError::UnsupportedSchema {
                kind: "capture run ledger object",
                observed: probe.schema_version,
                expected: "one of the capture-run-ledger version-1 or version-2 schemas",
            });
        }
    };
    Ok(CaptureRunLedgerVersionedObject { version, kind })
}

fn validate_standalone_admission_v2(
    file_name: &str,
    admission: &StoredAdmissionV2,
) -> Result<(), CaptureRunLedgerError> {
    run_ledger::require_nonzero_ordinal(admission.ingress_ordinal)?;
    if admission.ingress_ordinal > run_ledger::MAX_CAPTURE_RUN_LEDGER_RECORDS {
        return Err(CaptureRunLedgerError::RecordLimitExceeded {
            maximum: run_ledger::MAX_CAPTURE_RUN_LEDGER_RECORDS,
        });
    }
    let run_hash = ContentHash::from_hex(&admission.run_id_sha256)?;
    ContentHash::from_hex(&admission.start_sha256)?;
    run_ledger::require_exact(
        "admission_file",
        file_name,
        &admission_file_name(run_hash, admission.ingress_ordinal)?,
    )?;
    run_ledger::validate_unbound_previous_hash(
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
    let expected_record_id = crate::capture_record_identity_hash(&identity)?;
    run_ledger::require_exact(
        "fingerprint.record_id",
        &admission.fingerprint.record_id,
        &expected_record_id.to_hex(),
    )?;
    let _utc = UtcTimestamp::from_unix_nanos(admission.arrival_utc_unix_nanos)?;
    let _monotonic = MonotonicTimestamp::from_nanos(admission.arrival_monotonic_nanos);
    run_ledger::validate_fingerprint(&admission.fingerprint)
}

fn validate_standalone_resolution_v2(
    file_name: &str,
    resolution: &StoredResolutionV2,
) -> Result<(), CaptureRunLedgerError> {
    run_ledger::require_nonzero_ordinal(resolution.ingress_ordinal)?;
    if resolution.ingress_ordinal > run_ledger::MAX_CAPTURE_RUN_LEDGER_RECORDS {
        return Err(CaptureRunLedgerError::RecordLimitExceeded {
            maximum: run_ledger::MAX_CAPTURE_RUN_LEDGER_RECORDS,
        });
    }
    let run_hash = ContentHash::from_hex(&resolution.run_id_sha256)?;
    ContentHash::from_hex(&resolution.start_sha256)?;
    run_ledger::require_exact(
        "resolution_file",
        file_name,
        &resolution_file_name(run_hash, resolution.ingress_ordinal)?,
    )?;
    ContentHash::from_hex(&resolution.admission_sha256)?;
    run_ledger::validate_unbound_previous_hash(
        "previous_resolution_sha256",
        resolution.previous_resolution_sha256.as_deref(),
        resolution.ingress_ordinal,
    )?;
    if resolution.all_observed_boundaries_accounted || resolution.complete_exposure {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "resolution claim limits",
            reason: "capture-tee ledger version 2 cannot claim complete acquisition exposure"
                .to_owned(),
        });
    }
    run_ledger::validate_priority_shape(&resolution.priority)?;
    run_ledger::validate_persistence_shape(&resolution.persistence)
}

fn validate_standalone_final_v2(
    file_name: &str,
    record: &StoredFinalV2,
) -> Result<(), CaptureRunLedgerError> {
    let run_hash = ContentHash::from_hex(&record.run_id_sha256)?;
    run_ledger::require_exact("final_file", file_name, &final_file_name(run_hash))?;
    ContentHash::from_hex(&record.start_sha256)?;
    run_ledger::validate_count_head(
        "admission_head_sha256",
        record.admission_head_sha256.as_deref(),
        record.admission_count,
    )?;
    run_ledger::validate_count_head(
        "resolution_head_sha256",
        record.resolution_head_sha256.as_deref(),
        record.resolution_count,
    )?;
    if record.admission_count > run_ledger::MAX_CAPTURE_RUN_LEDGER_RECORDS
        || record.resolution_count != record.admission_count
        || record.unresolved_count > record.resolution_count
        || record.priority_verified_count > record.resolution_count
        || record.persistence_persisted_count > record.resolution_count
        || (record.termination == CaptureRunLedgerTermination::NormalDrain
            && record.unresolved_count != 0)
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "final counts",
            reason: "counts exceed version-2 bounds or disagree".to_owned(),
        });
    }
    let _context = CaptureRunExecutionContext::from_stored(
        record.execution_mode,
        record.evidence_class,
        record.activation_registration_id.clone(),
        record.activation_registration_sha256.clone(),
        record.provider_contacted,
    )?;
    if record.all_observed_boundaries_accounted
        || record.complete_exposure
        || record.scientific_processing
        || !record.experimental
        || record.warning_capability
        || record.qualification != QUALIFICATION_V2
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "final claim limits",
            reason: "version 2 claim limits were changed".to_owned(),
        });
    }
    Ok(())
}

fn verify_admission_bytes_v2(
    file_name: &str,
    bytes: &[u8],
    registration: &CaptureRunLedgerRegistrationV2,
    start_sha256: ContentHash,
    previous: Option<ContentHash>,
    expected_ordinal: u64,
) -> Result<VerifiedAdmissionV2, CaptureRunLedgerError> {
    let record: StoredAdmissionV2 = run_ledger::parse_canonical(
        file_name,
        bytes,
        CAPTURE_RUN_LEDGER_ADMISSION_SCHEMA_V2,
        "capture run admission v2",
    )?;
    record.validate(registration, start_sha256)?;
    if record.ingress_ordinal != expected_ordinal {
        return Err(CaptureRunLedgerError::AdmissionOrder {
            expected: expected_ordinal,
            observed: record.ingress_ordinal,
        });
    }
    run_ledger::require_exact(
        "admission_file",
        file_name,
        &admission_file_name(registration.run_id_sha256(), expected_ordinal)?,
    )?;
    run_ledger::validate_optional_hash(
        "previous_admission_sha256",
        record.previous_admission_sha256.as_deref(),
        previous,
        expected_ordinal,
    )?;
    Ok(VerifiedAdmissionV2 {
        record,
        sha256: sha256(bytes),
    })
}

#[allow(clippy::too_many_arguments)]
fn verify_resolution_bytes_v2(
    file_name: &str,
    bytes: &[u8],
    registration: &CaptureRunLedgerRegistrationV2,
    start_sha256: ContentHash,
    admission: &VerifiedAdmissionV2,
    previous: Option<ContentHash>,
    expected_ordinal: u64,
) -> Result<VerifiedResolutionV2, CaptureRunLedgerError> {
    let record: StoredResolutionV2 = run_ledger::parse_canonical(
        file_name,
        bytes,
        CAPTURE_RUN_LEDGER_RESOLUTION_SCHEMA_V2,
        "capture run resolution v2",
    )?;
    run_ledger::require_exact(
        "run_id_sha256",
        &record.run_id_sha256,
        &registration.run_id_sha256().to_hex(),
    )?;
    run_ledger::require_exact("start_sha256", &record.start_sha256, &start_sha256.to_hex())?;
    if record.ingress_ordinal != expected_ordinal {
        return Err(CaptureRunLedgerError::ResolutionOrder {
            expected: expected_ordinal,
            observed: record.ingress_ordinal,
        });
    }
    run_ledger::require_exact(
        "resolution_file",
        file_name,
        &resolution_file_name(registration.run_id_sha256(), expected_ordinal)?,
    )?;
    run_ledger::require_exact(
        "admission_sha256",
        &record.admission_sha256,
        &admission.sha256.to_hex(),
    )?;
    run_ledger::validate_optional_hash(
        "previous_resolution_sha256",
        record.previous_resolution_sha256.as_deref(),
        previous,
        expected_ordinal,
    )?;
    if record.all_observed_boundaries_accounted || record.complete_exposure {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "resolution claim limits",
            reason: "capture-tee ledger version 2 cannot claim complete acquisition exposure"
                .to_owned(),
        });
    }
    run_ledger::validate_dispositions(
        expected_ordinal,
        admission.record.evidence_class,
        &admission.record.fingerprint,
        &record.priority,
        &record.persistence,
    )?;
    Ok(VerifiedResolutionV2 {
        record,
        sha256: sha256(bytes),
    })
}

fn build_final_v2(
    registration: &CaptureRunLedgerRegistrationV2,
    start_sha256: ContentHash,
    admissions: &[VerifiedAdmissionV2],
    resolutions: &[VerifiedResolutionV2],
    termination: CaptureRunLedgerTermination,
) -> Result<StoredFinalV2, CaptureRunLedgerError> {
    let admission_count =
        u64::try_from(admissions.len()).map_err(|_| CaptureRunLedgerError::OrdinalOverflow)?;
    let resolution_count =
        u64::try_from(resolutions.len()).map_err(|_| CaptureRunLedgerError::OrdinalOverflow)?;
    let priority_verified_count = count_priority_verified_v2(resolutions)?;
    let persistence_persisted_count = count_persistence_persisted_v2(resolutions)?;
    let unresolved_count = count_shutdown_incomplete_records_v2(resolutions)?;
    if termination == CaptureRunLedgerTermination::NormalDrain && unresolved_count != 0 {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "termination",
            reason: "normal drain cannot contain shutdown-incomplete outcomes".to_owned(),
        });
    }
    let context = registration.execution_context();
    Ok(StoredFinalV2 {
        schema_version: CAPTURE_RUN_LEDGER_FINAL_SCHEMA_V2.to_owned(),
        run_id_sha256: registration.run_id_sha256().to_hex(),
        start_sha256: start_sha256.to_hex(),
        execution_mode: context.mode(),
        evidence_class: context.evidence_class(),
        activation_registration_id: context.activation_registration_id().map(str::to_owned),
        activation_registration_sha256: context.activation_registration_sha256().map(str::to_owned),
        admission_head_sha256: admissions.last().map(|value| value.sha256.to_hex()),
        resolution_head_sha256: resolutions.last().map(|value| value.sha256.to_hex()),
        admission_count,
        resolution_count,
        unresolved_count,
        priority_verified_count,
        persistence_persisted_count,
        termination,
        all_observed_boundaries_accounted: false,
        complete_exposure: false,
        provider_contacted: context.provider_contacted(),
        scientific_processing: false,
        experimental: true,
        warning_capability: false,
        qualification: QUALIFICATION_V2.to_owned(),
    })
}

fn validate_final_v2(
    record: &StoredFinalV2,
    registration: &CaptureRunLedgerRegistrationV2,
    start_sha256: ContentHash,
    admissions: &[VerifiedAdmissionV2],
    resolutions: &[VerifiedResolutionV2],
) -> Result<(), CaptureRunLedgerError> {
    run_ledger::require_schema(
        "final",
        &record.schema_version,
        CAPTURE_RUN_LEDGER_FINAL_SCHEMA_V2,
    )?;
    run_ledger::require_exact(
        "run_id_sha256",
        &record.run_id_sha256,
        &registration.run_id_sha256().to_hex(),
    )?;
    run_ledger::require_exact("start_sha256", &record.start_sha256, &start_sha256.to_hex())?;
    run_ledger::require_optional_exact(
        "admission_head_sha256",
        record.admission_head_sha256.as_deref(),
        admissions.last().map(|value| value.sha256),
    )?;
    run_ledger::require_optional_exact(
        "resolution_head_sha256",
        record.resolution_head_sha256.as_deref(),
        resolutions.last().map(|value| value.sha256),
    )?;
    let admission_count = u64::try_from(admissions.len()).unwrap_or(u64::MAX);
    let resolution_count = u64::try_from(resolutions.len()).unwrap_or(u64::MAX);
    let unresolved_count = count_shutdown_incomplete_records_v2(resolutions)?;
    if record.admission_count != admission_count
        || record.resolution_count != resolution_count
        || record.unresolved_count != unresolved_count
        || admission_count != resolution_count
        || record.priority_verified_count != count_priority_verified_v2(resolutions)?
        || record.persistence_persisted_count != count_persistence_persisted_v2(resolutions)?
        || (record.termination == CaptureRunLedgerTermination::NormalDrain && unresolved_count != 0)
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "final counts",
            reason: "final counts disagree with verified admission/resolution chains".to_owned(),
        });
    }
    let observed_context = CaptureRunExecutionContext::from_stored(
        record.execution_mode,
        record.evidence_class,
        record.activation_registration_id.clone(),
        record.activation_registration_sha256.clone(),
        record.provider_contacted,
    )?;
    if &observed_context != registration.execution_context() {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "final execution context",
            reason: "final execution context disagrees with the verified start".to_owned(),
        });
    }
    if record.all_observed_boundaries_accounted
        || record.complete_exposure
        || record.scientific_processing
        || !record.experimental
        || record.warning_capability
        || record.qualification != QUALIFICATION_V2
    {
        return Err(CaptureRunLedgerError::InvalidField {
            field: "final claim limits",
            reason: "version 2 claim limits were changed".to_owned(),
        });
    }
    Ok(())
}

fn build_verification_summary_v2(
    registration: &CaptureRunLedgerRegistrationV2,
    start_sha256: ContentHash,
    admissions: &[VerifiedAdmissionV2],
    resolutions: &[VerifiedResolutionV2],
    final_record: Option<&(StoredFinalV2, ContentHash)>,
) -> Result<CaptureRunLedgerVerificationSummaryV2, CaptureRunLedgerError> {
    let admission_count =
        u64::try_from(admissions.len()).map_err(|_| CaptureRunLedgerError::OrdinalOverflow)?;
    let resolution_count =
        u64::try_from(resolutions.len()).map_err(|_| CaptureRunLedgerError::OrdinalOverflow)?;
    let shutdown_incomplete_count = count_shutdown_incomplete_records_v2(resolutions)?;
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
    let context = registration.execution_context();
    Ok(CaptureRunLedgerVerificationSummaryV2 {
        schema_version: CAPTURE_RUN_LEDGER_VERIFICATION_SCHEMA_V2,
        run_id_sha256: registration.run_id_sha256().to_hex(),
        status,
        execution_mode: context.mode(),
        evidence_class: context.evidence_class(),
        activation_registration_id: context.activation_registration_id().map(str::to_owned),
        activation_registration_sha256: context.activation_registration_sha256().map(str::to_owned),
        admission_count,
        resolution_count,
        unresolved_count,
        priority_verified_count: count_priority_verified_v2(resolutions)?,
        persistence_persisted_count: count_persistence_persisted_v2(resolutions)?,
        start_sha256: start_sha256.to_hex(),
        admission_head_sha256: admissions.last().map(|value| value.sha256.to_hex()),
        resolution_head_sha256: resolutions.last().map(|value| value.sha256.to_hex()),
        final_sha256: final_record.map(|value| value.1.to_hex()),
        all_observed_boundaries_accounted: false,
        complete_exposure: false,
        experimental: true,
        warning_capability: false,
        provider_contacted: context.provider_contacted(),
        scientific_processing: false,
        qualification: QUALIFICATION_V2,
    })
}

fn count_priority_verified_v2(
    resolutions: &[VerifiedResolutionV2],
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

fn count_persistence_persisted_v2(
    resolutions: &[VerifiedResolutionV2],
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

fn count_shutdown_incomplete_records_v2(
    resolutions: &[VerifiedResolutionV2],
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
    run_ledger::require_nonzero_ordinal(ordinal)?;
    Ok(format!(
        "{}-{ordinal:020}{ADMISSION_SUFFIX}",
        run_hash.to_hex()
    ))
}

fn resolution_file_name(
    run_hash: ContentHash,
    ordinal: u64,
) -> Result<String, CaptureRunLedgerError> {
    run_ledger::require_nonzero_ordinal(ordinal)?;
    Ok(format!(
        "{}-{ordinal:020}{RESOLUTION_SUFFIX}",
        run_hash.to_hex()
    ))
}

#[cfg(test)]
mod tests {
    use std::{error::Error, fs};

    use eew_domain::{
        EndpointId, MonotonicTimestamp, ProviderId, RawRecordMetadata, RecordSequence,
        SourceIdentity, TransportSessionId,
    };
    use tempfile::TempDir;

    use crate::{
        CaptureRunLedgerRegistration, CaptureRunLedgerWriter, CaptureWriter,
        FilesystemCaptureStorage,
    };

    use super::*;

    const ACTIVATION_HASH: &str =
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn bounds() -> Result<CaptureRunLedgerBounds, CaptureRunLedgerError> {
        CaptureRunLedgerBounds::new(8, 2, 2, 4, 1_000, 2_000)
    }

    fn local_registration() -> Result<CaptureRunLedgerRegistrationV2, CaptureRunLedgerError> {
        CaptureRunLedgerRegistrationV2::new(
            "fixture-run-v2",
            CaptureRunExecutionContext::injected_local_fixture(
                EvidenceClass::SyntheticFaultInjection,
            )?,
            bounds()?,
        )
    }

    fn live_registration() -> Result<CaptureRunLedgerRegistrationV2, CaptureRunLedgerError> {
        CaptureRunLedgerRegistrationV2::new(
            "registered-live-v2",
            CaptureRunExecutionContext::registered_live(
                EvidenceClass::Prospective,
                "activation-fixture-1",
                ACTIVATION_HASH,
            )?,
            bounds()?,
        )
    }

    fn record(
        evidence_class: EvidenceClass,
        sequence: u64,
        payload: &[u8],
    ) -> Result<RawTransportRecord, Box<dyn Error>> {
        Ok(RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    ProviderId::new("fixture-provider")?,
                    EndpointId::new("fixture://capture-tee-v2")?,
                    TransportSessionId::new("fixture-session-v2")?,
                    SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
                    RecordSequence::new(sequence)?,
                ),
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    1_800_000_000_000_000_000_i64 + i64::try_from(sequence)?,
                )?),
                MonotonicTimestamp::from_nanos(sequence),
                evidence_class,
            ),
            payload.to_vec(),
        )?)
    }

    fn resolve_persisted(
        writer: &mut CaptureRunLedgerWriterV2,
        capture_writer: &CaptureWriter,
        record: &RawTransportRecord,
    ) -> Result<(), CaptureRunLedgerError> {
        let admission = writer.admit(record)?;
        let capture = capture_writer.capture(record)?;
        writer.resolve(
            admission.ingress_ordinal,
            PriorityCaptureDisposition::Verified {
                fingerprint: admission.fingerprint,
            },
            PersistenceCaptureDisposition::Persisted {
                capture: CaptureReceiptReference::from(&capture),
            },
        )?;
        Ok(())
    }

    #[test]
    fn execution_context_refuses_false_mode_evidence_and_activation_shapes()
    -> Result<(), Box<dyn Error>> {
        for evidence_class in [
            EvidenceClass::Prospective,
            EvidenceClass::CapturedLatencyReplay,
            EvidenceClass::ModeledLatencyReplay,
            EvidenceClass::HistoricalScientificReplay,
        ] {
            assert!(matches!(
                CaptureRunExecutionContext::injected_local_fixture(evidence_class),
                Err(CaptureRunLedgerError::InvalidField {
                    field: "execution_context.evidence_class",
                    ..
                })
            ));
        }
        assert!(matches!(
            CaptureRunExecutionContext::registered_live(
                EvidenceClass::ComponentOnly,
                "activation",
                ACTIVATION_HASH,
            ),
            Err(CaptureRunLedgerError::InvalidField {
                field: "execution_context.evidence_class",
                ..
            })
        ));
        assert!(matches!(
            CaptureRunExecutionContext::registered_live(
                EvidenceClass::Prospective,
                "activation",
                ACTIVATION_HASH.to_uppercase(),
            ),
            Err(CaptureRunLedgerError::InvalidField {
                field: "execution_context.activation_registration_sha256",
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn local_v2_round_trips_cross_checks_and_remains_non_exposure_evidence()
    -> Result<(), Box<dyn Error>> {
        let ledger_dir = TempDir::new()?;
        let capture_dir = TempDir::new()?;
        let ledger_storage = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let capture_storage = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let capture_writer = CaptureWriter::new(capture_storage.clone());
        let mut writer =
            CaptureRunLedgerWriterV2::start(ledger_storage.clone(), local_registration()?)?;
        for sequence in 1..=2 {
            let record = record(
                EvidenceClass::SyntheticFaultInjection,
                sequence,
                &[0, 1, u8::try_from(sequence)?, 255],
            )?;
            resolve_persisted(&mut writer, &capture_writer, &record)?;
        }
        let summary = writer.finalize()?;
        assert_eq!(summary.status, CaptureRunLedgerStatus::FinalizedNormal);
        assert_eq!(
            summary.execution_mode,
            CaptureRunExecutionMode::InjectedLocalFixture
        );
        assert_eq!(
            summary.evidence_class,
            EvidenceClass::SyntheticFaultInjection
        );
        assert_eq!(summary.admission_count, 2);
        assert_eq!(summary.priority_verified_count, 2);
        assert_eq!(summary.persistence_persisted_count, 2);
        assert!(!summary.provider_contacted);
        assert!(!summary.all_observed_boundaries_accounted);
        assert!(!summary.complete_exposure);
        assert!(summary.activation_registration_id.is_none());
        let cross = verify_capture_run_ledger_against_capture_v2(
            ledger_storage.as_ref(),
            capture_storage.as_ref(),
            8,
        )?;
        assert_eq!(cross.referenced_capture_records, 2);
        assert_eq!(cross.unreferenced_capture_records, 0);
        assert!(cross.all_persisted_resolutions_verified);
        assert!(!cross.provider_contacted);
        assert!(!cross.all_observed_boundaries_accounted);
        assert!(matches!(
            verify_capture_run_ledger_versioned(ledger_storage.as_ref(), 8)?,
            VerifiedCaptureRunLedgerVersioned::V2(_)
        ));
        assert!(matches!(
            verify_capture_run_ledger(ledger_storage.as_ref(), 8),
            Err(CaptureRunLedgerError::UnsupportedSchema { .. })
        ));
        Ok(())
    }

    #[test]
    fn registered_live_context_is_copied_without_enabling_scientific_claims()
    -> Result<(), Box<dyn Error>> {
        let ledger_dir = TempDir::new()?;
        let capture_dir = TempDir::new()?;
        let ledger_storage = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let capture_storage = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let capture_writer = CaptureWriter::new(capture_storage.clone());
        let mut writer =
            CaptureRunLedgerWriterV2::start(ledger_storage.clone(), live_registration()?)?;
        let record = record(EvidenceClass::Prospective, 1, &[1, 2, 3])?;
        resolve_persisted(&mut writer, &capture_writer, &record)?;
        let summary = writer.finalize()?;
        assert_eq!(
            summary.execution_mode,
            CaptureRunExecutionMode::RegisteredLive
        );
        assert_eq!(summary.evidence_class, EvidenceClass::Prospective);
        assert!(summary.provider_contacted);
        assert_eq!(
            summary.activation_registration_id.as_deref(),
            Some("activation-fixture-1")
        );
        assert_eq!(
            summary.activation_registration_sha256.as_deref(),
            Some(ACTIVATION_HASH)
        );
        assert!(!summary.scientific_processing);
        assert!(!summary.warning_capability);
        assert!(!summary.complete_exposure);
        let cross = verify_capture_run_ledger_against_capture_v2(
            ledger_storage.as_ref(),
            capture_storage.as_ref(),
            8,
        )?;
        assert!(cross.provider_contacted);
        assert_eq!(cross.evidence_class, EvidenceClass::Prospective);
        assert!(cross.experimental);
        assert!(!cross.warning_capability);
        assert!(!cross.complete_exposure);
        Ok(())
    }

    #[test]
    fn admission_evidence_mismatch_writes_no_admission_object() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = CaptureRunLedgerWriterV2::start(storage.clone(), live_registration()?)?;
        assert!(matches!(
            writer.admit(&record(EvidenceClass::ComponentOnly, 1, &[1, 2, 3])?),
            Err(CaptureRunLedgerError::InvalidField {
                field: "evidence_class",
                ..
            })
        ));
        assert_eq!(storage.list_file_names()?.len(), 1);
        Ok(())
    }

    #[test]
    fn versioned_reader_retains_version_one_claims_and_bytes() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let registration = CaptureRunLedgerRegistration::new(
            "fixture-run-v1-compat",
            EvidenceClass::SyntheticFaultInjection,
            bounds()?,
        )?;
        let mut writer = CaptureRunLedgerWriter::start(storage.clone(), registration)?;
        let admission = writer.admit(&record(
            EvidenceClass::SyntheticFaultInjection,
            1,
            &[1, 2, 3],
        )?)?;
        writer.resolve(
            1,
            PriorityCaptureDisposition::Verified {
                fingerprint: admission.fingerprint,
            },
            PersistenceCaptureDisposition::QueueFull,
        )?;
        let original = writer.finalize()?;
        let versioned = verify_capture_run_ledger_versioned(storage.as_ref(), 8)?;
        let VerifiedCaptureRunLedgerVersioned::V1(verified) = versioned else {
            return Err("versioned reader upgraded a version-1 ledger".into());
        };
        assert_eq!(verified.summary(), &original);
        assert!(!verified.summary().provider_contacted);
        assert!(!verified.summary().complete_exposure);
        Ok(())
    }

    #[test]
    fn context_tamper_and_new_claims_fail_closed() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let writer = CaptureRunLedgerWriterV2::start(storage.clone(), local_registration()?)?;
        drop(writer);
        let start_name = storage
            .list_file_names()?
            .into_iter()
            .find(|name| name.ends_with(START_SUFFIX))
            .ok_or("start object missing")?;
        let mut start: StoredStartV2 = serde_json::from_slice(&storage.read(&start_name)?)?;
        start.provider_contacted = true;
        fs::write(
            directory.path().join(&start_name),
            serde_json::to_vec(&start)?,
        )?;
        assert!(matches!(
            verify_capture_run_ledger_v2(storage.as_ref(), 8),
            Err(CaptureRunLedgerError::InvalidField {
                field: "provider_contacted",
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn open_v2_recovers_without_guessing_and_preserves_context() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = CaptureRunLedgerWriterV2::start(storage.clone(), local_registration()?)?;
        writer.admit(&record(
            EvidenceClass::SyntheticFaultInjection,
            1,
            &[1, 2, 3],
        )?)?;
        writer.admit(&record(
            EvidenceClass::SyntheticFaultInjection,
            2,
            &[4, 5, 6],
        )?)?;
        drop(writer);
        let open = verify_capture_run_ledger_v2(storage.as_ref(), 8)?;
        assert_eq!(open.summary().status, CaptureRunLedgerStatus::Open);
        assert_eq!(open.summary().unresolved_count, 2);
        let recovered = recover_capture_run_ledger_v2(storage.clone(), 8)?;
        assert_eq!(recovered.status, CaptureRunLedgerStatus::FinalizedRecovered);
        assert_eq!(recovered.unresolved_count, 2);
        assert_eq!(
            recovered.execution_mode,
            CaptureRunExecutionMode::InjectedLocalFixture
        );
        assert!(!recovered.provider_contacted);
        assert!(matches!(
            recover_capture_run_ledger_v2(storage, 8),
            Err(CaptureRunLedgerError::AlreadyFinalized)
        ));
        Ok(())
    }

    #[test]
    fn repeated_v2_runs_are_byte_identical_and_contain_no_payload() -> Result<(), Box<dyn Error>> {
        let first = TempDir::new()?;
        let second = TempDir::new()?;
        let sentinel = b"RAW_PAYLOAD_SENTINEL_V2_DO_NOT_PERSIST_IN_LEDGER";
        for directory in [&first, &second] {
            let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
            let mut writer = CaptureRunLedgerWriterV2::start(storage, local_registration()?)?;
            let admission = writer.admit(&record(
                EvidenceClass::SyntheticFaultInjection,
                1,
                sentinel,
            )?)?;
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
        let names = first_storage.list_file_names()?;
        assert_eq!(names, second_storage.list_file_names()?);
        for name in names {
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
    fn standalone_versioned_reader_reaches_all_v2_object_kinds() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = CaptureRunLedgerWriterV2::start(storage.clone(), local_registration()?)?;
        let admission = writer.admit(&record(
            EvidenceClass::SyntheticFaultInjection,
            1,
            &[1, 2, 3],
        )?)?;
        writer.resolve(
            1,
            PriorityCaptureDisposition::Verified {
                fingerprint: admission.fingerprint,
            },
            PersistenceCaptureDisposition::QueueFull,
        )?;
        writer.finalize()?;
        let mut kinds = Vec::new();
        for name in storage.list_file_names()? {
            let object =
                verify_capture_run_ledger_object_bytes_versioned(&name, &storage.read(&name)?)?;
            assert_eq!(object.version, CaptureRunLedgerVersion::V2);
            kinds.push(object.kind);
        }
        kinds.sort_by_key(|kind| match kind {
            CaptureRunLedgerObjectKind::Start => 0,
            CaptureRunLedgerObjectKind::Admission => 1,
            CaptureRunLedgerObjectKind::Resolution => 2,
            CaptureRunLedgerObjectKind::Final => 3,
        });
        assert_eq!(
            kinds,
            vec![
                CaptureRunLedgerObjectKind::Start,
                CaptureRunLedgerObjectKind::Admission,
                CaptureRunLedgerObjectKind::Resolution,
                CaptureRunLedgerObjectKind::Final,
            ]
        );
        Ok(())
    }
}
