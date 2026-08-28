//! Bounded immutable transport/acquisition exposure ledger.
//!
//! This ledger records stable transport and acquisition dispositions. It is
//! separate from raw capture, the capture-tee branch ledger, and any scientific
//! decision ledger. Events retain no payload bytes, credentials, local paths,
//! peer error strings, or free-form provider/retention text.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use eew_domain::{ContentHash, EvidenceClass, RawTransportRecord};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;

use crate::envelope::sha256;
use crate::{
    CaptureReceiptReference, CaptureRecordFingerprint, CaptureRunExecutionContext,
    CaptureRunExecutionMode, CaptureRunLedgerAdmissionReceipt, CaptureRunLedgerError,
    CaptureRunLedgerResolutionReceipt, CaptureStorage, fingerprint_capture_record, run_ledger,
};

/// Immutable exposure-ledger start schema.
pub const ACQUISITION_EXPOSURE_START_SCHEMA: &str = "eew.acquisition-exposure.start/1";
/// Immutable exposure-ledger event schema.
pub const ACQUISITION_EXPOSURE_EVENT_SCHEMA: &str = "eew.acquisition-exposure.event/1";
/// Immutable exposure-ledger final schema.
pub const ACQUISITION_EXPOSURE_FINAL_SCHEMA: &str = "eew.acquisition-exposure.final/1";
/// Strict verification result schema.
pub const ACQUISITION_EXPOSURE_VERIFICATION_SCHEMA: &str =
    "eew.acquisition-exposure.verification/1";

/// Maximum event objects retained by one version-1 exposure ledger.
pub const MAX_ACQUISITION_EXPOSURE_EVENTS: u64 = 65_536;
/// Maximum bytes in one exposure-ledger object.
pub const MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES: usize = 64 * 1024;
/// Smallest registered object bound that can hold the fixed start contract.
pub const MIN_ACQUISITION_EXPOSURE_OBJECT_BYTES: usize = 1_024;

const START_SUFFIX: &str = ".acquisition-exposure-start.json";
const EVENT_SUFFIX: &str = ".acquisition-exposure-event.json";
const FINAL_SUFFIX: &str = ".acquisition-exposure-final.json";
const QUALIFICATION: &str = "bounded experimental acquisition exposure evidence; not complete provider exposure, science, warning, or operational qualification";
const MAX_RECONNECT_DELAY_MILLIS: u64 = 24 * 60 * 60 * 1_000;

/// Strict registration for one dedicated exposure-ledger root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcquisitionExposureLedgerRegistration {
    run_id: String,
    run_id_sha256: ContentHash,
    execution_context: CaptureRunExecutionContext,
    maximum_events: u64,
    maximum_object_bytes: usize,
}

impl AcquisitionExposureLedgerRegistration {
    /// Validates one finite, claim-aware ledger registration.
    pub fn new(
        run_id: impl Into<String>,
        execution_context: CaptureRunExecutionContext,
        maximum_events: u64,
        maximum_object_bytes: usize,
    ) -> Result<Self, AcquisitionExposureError> {
        let run_id = run_id.into();
        run_ledger::validate_run_id(&run_id)?;
        run_ledger::validate_range(
            "maximum_events",
            maximum_events,
            MAX_ACQUISITION_EXPOSURE_EVENTS,
        )?;
        if !(MIN_ACQUISITION_EXPOSURE_OBJECT_BYTES..=MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES)
            .contains(&maximum_object_bytes)
        {
            return Err(AcquisitionExposureError::InvalidObjectByteBound {
                observed: maximum_object_bytes,
                minimum: MIN_ACQUISITION_EXPOSURE_OBJECT_BYTES,
                maximum: MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
            });
        }
        Ok(Self {
            run_id_sha256: sha256(run_id.as_bytes()),
            run_id,
            execution_context,
            maximum_events,
            maximum_object_bytes,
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
    pub const fn maximum_events(&self) -> u64 {
        self.maximum_events
    }

    #[must_use]
    pub const fn maximum_object_bytes(&self) -> usize {
        self.maximum_object_bytes
    }
}

/// Value-free identity, timing, sequence, and payload-hash reference for one
/// completely received record.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AcquisitionExposureRecordReference {
    pub record_id: String,
    pub payload_sha256: String,
    pub payload_size_bytes: u64,
    pub sequence: u64,
    pub session_id_sha256: String,
    pub arrival_utc_unix_nanos: i64,
    pub arrival_monotonic_nanos: u64,
    pub evidence_class: EvidenceClass,
}

impl AcquisitionExposureRecordReference {
    /// Derives the reference from a stamped record without retaining payload.
    pub fn from_record(record: &RawTransportRecord) -> Result<Self, AcquisitionExposureError> {
        let fingerprint = fingerprint_capture_record(record)?;
        let identity = record.metadata().identity();
        Ok(Self {
            record_id: fingerprint.record_id,
            payload_sha256: fingerprint.payload_sha256,
            payload_size_bytes: fingerprint.payload_size_bytes,
            sequence: identity.sequence().get(),
            session_id_sha256: sha256(identity.session().as_str().as_bytes()).to_hex(),
            arrival_utc_unix_nanos: record.metadata().arrival_utc().utc().unix_nanos(),
            arrival_monotonic_nanos: record.metadata().arrival_monotonic().nanos(),
            evidence_class: record.metadata().evidence_class(),
        })
    }

    fn fingerprint(&self) -> CaptureRecordFingerprint {
        CaptureRecordFingerprint {
            record_id: self.record_id.clone(),
            payload_sha256: self.payload_sha256.clone(),
            payload_size_bytes: self.payload_size_bytes,
        }
    }

    fn validate(
        &self,
        context: &CaptureRunExecutionContext,
    ) -> Result<(), AcquisitionExposureError> {
        validate_hash("record.record_id", &self.record_id)?;
        validate_hash("record.payload_sha256", &self.payload_sha256)?;
        validate_hash("record.session_id_sha256", &self.session_id_sha256)?;
        if self.payload_size_bytes == 0 {
            return Err(AcquisitionExposureError::InvalidEvent {
                event_ordinal: 0,
                reason: "received record payload size must be nonzero",
            });
        }
        if eew_domain::UtcTimestamp::from_unix_nanos(self.arrival_utc_unix_nanos).is_err() {
            return Err(AcquisitionExposureError::InvalidEvent {
                event_ordinal: 0,
                reason: "received record UTC observation is outside the supported domain",
            });
        }
        if self.evidence_class != context.evidence_class() {
            return Err(AcquisitionExposureError::ContextMismatch {
                field: "record.evidence_class",
            });
        }
        Ok(())
    }
}

/// Exact capture-tee admission object reference.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AcquisitionExposureTeeAdmissionReference {
    pub ingress_ordinal: u64,
    pub admission_file: String,
    pub admission_sha256: String,
    pub fingerprint: CaptureRecordFingerprint,
}

impl From<CaptureRunLedgerAdmissionReceipt> for AcquisitionExposureTeeAdmissionReference {
    fn from(value: CaptureRunLedgerAdmissionReceipt) -> Self {
        Self {
            ingress_ordinal: value.ingress_ordinal,
            admission_file: value.admission_file,
            admission_sha256: value.admission_sha256,
            fingerprint: value.fingerprint,
        }
    }
}

impl AcquisitionExposureTeeAdmissionReference {
    fn validate(&self) -> Result<(), AcquisitionExposureError> {
        require_nonzero("tee_admission.ingress_ordinal", self.ingress_ordinal)?;
        run_ledger::validate_object_name("tee_admission.admission_file", &self.admission_file)?;
        validate_hash("tee_admission.admission_sha256", &self.admission_sha256)?;
        validate_fingerprint(&self.fingerprint)?;
        Ok(())
    }
}

/// Exact capture-tee resolution object and optional raw-capture reference.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AcquisitionExposureTeeResolutionReference {
    pub ingress_ordinal: u64,
    pub resolution_file: String,
    pub resolution_sha256: String,
    pub capture: Option<CaptureReceiptReference>,
}

impl AcquisitionExposureTeeResolutionReference {
    /// Builds an exact reference from the durable ledger receipt and optional
    /// persisted capture receipt.
    #[must_use]
    pub fn new(
        receipt: CaptureRunLedgerResolutionReceipt,
        capture: Option<CaptureReceiptReference>,
    ) -> Self {
        Self {
            ingress_ordinal: receipt.ingress_ordinal,
            resolution_file: receipt.resolution_file,
            resolution_sha256: receipt.resolution_sha256,
            capture,
        }
    }

    fn validate(&self) -> Result<(), AcquisitionExposureError> {
        require_nonzero("tee_resolution.ingress_ordinal", self.ingress_ordinal)?;
        run_ledger::validate_object_name("tee_resolution.resolution_file", &self.resolution_file)?;
        validate_hash("tee_resolution.resolution_sha256", &self.resolution_sha256)?;
        if let Some(capture) = &self.capture {
            capture.clone().into_capture_receipt()?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureTransportPhase {
    Dns,
    Connect,
    Tls,
    Handshake,
    Read,
    Close,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureTransportFailure {
    Refused,
    Timeout,
    Closed,
    Protocol,
    PeerIdentity,
    Storage,
    Resource,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureSequenceDisposition {
    First,
    Contiguous,
    Discontinuity,
    Reset,
    LegacyWrap,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureFrameDisposition {
    FramingRejected,
    VersionRejected,
    LengthRejected,
    IdentityRejected,
    BoundRejected,
    DuplicateIdentical,
    DuplicateConflicting,
    ReorderedOverlap,
    ExcludedAfterCapacityStop,
    ExcludedAfterReservationStop,
    ExcludedAfterShutdown,
}

impl AcquisitionExposureFrameDisposition {
    const fn requires_related_event(self) -> bool {
        matches!(
            self,
            Self::DuplicateIdentical | Self::DuplicateConflicting | Self::ReorderedOverlap
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureAuthorization {
    AcquisitionCommitted,
    BranchLoss,
    WithheldAfterPriorLoss,
    WithheldAfterStorageViolation,
    CallerCancelled,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureStopReason {
    RecordLimit,
    CapacityThreshold,
    OriginalPayloadByteLimit,
    FinalizedByteLimit,
    FileCountLimit,
    QueuedPayloadLimit,
    AvailableSpaceReservation,
    StorageInventoryViolation,
    BranchLoss,
    AdmissionFailure,
    CompletionFailure,
    DuplicateConflict,
    TransportFailure,
    Shutdown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureReconnectDisposition {
    Scheduled,
    Exhausted,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureResumeDisposition {
    Advanced,
    Unavailable,
    Reset,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureShutdownDisposition {
    Requested,
    Drained,
    Final,
    RecoveryRequired,
}

/// Stable bounded exposure event. Variant fields intentionally exclude raw
/// bytes, paths, credentials, and free-form error text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "event_type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AcquisitionExposureEvent {
    ConnectionAttempt {
        attempt_ordinal: u32,
        resume_cursor_sha256: Option<String>,
    },
    NegotiatedSession {
        session_id_sha256: String,
    },
    TransportFailure {
        phase: AcquisitionExposureTransportPhase,
        category: AcquisitionExposureTransportFailure,
    },
    FrameReceived {
        record: AcquisitionExposureRecordReference,
    },
    SequenceClassified {
        received_event_ordinal: u64,
        disposition: AcquisitionExposureSequenceDisposition,
    },
    FrameTerminal {
        received_event_ordinal: u64,
        disposition: AcquisitionExposureFrameDisposition,
        related_event_ordinal: Option<u64>,
    },
    TeeAdmission {
        received_event_ordinal: u64,
        admission: AcquisitionExposureTeeAdmissionReference,
    },
    TeeResolution {
        admission_event_ordinal: u64,
        authorization: AcquisitionExposureAuthorization,
        resolution: AcquisitionExposureTeeResolutionReference,
    },
    IntakeStopped {
        reason: AcquisitionExposureStopReason,
        received_event_ordinal: Option<u64>,
    },
    Reconnect {
        disposition: AcquisitionExposureReconnectDisposition,
        attempt_ordinal: u32,
        delay_millis: Option<u64>,
        resume_cursor_sha256: Option<String>,
    },
    Resume {
        disposition: AcquisitionExposureResumeDisposition,
        cursor_sha256: Option<String>,
        related_event_ordinal: Option<u64>,
    },
    ContinuityInvalidated {
        triggering_event_ordinal: u64,
        previous_generation: u64,
        next_generation: u64,
        last_durable_record_id: Option<String>,
    },
    Shutdown {
        disposition: AcquisitionExposureShutdownDisposition,
    },
}

/// Receipt acknowledged only after immutable write and exact read-back.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AcquisitionExposureEventReceipt {
    pub event_ordinal: u64,
    pub event_file: String,
    pub event_sha256: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureLedgerTermination {
    NormalDrain,
    RecoveredIncomplete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureLedgerStatus {
    Open,
    FinalizedNormal,
    FinalizedRecovered,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionExposureObjectKind {
    Start,
    Event,
    Final,
}

/// One strictly verified event and its immutable identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcquisitionExposureVerifiedEvent {
    event_ordinal: u64,
    event: AcquisitionExposureEvent,
    file_name: String,
    sha256: ContentHash,
}

impl AcquisitionExposureVerifiedEvent {
    #[must_use]
    pub const fn event_ordinal(&self) -> u64 {
        self.event_ordinal
    }

    #[must_use]
    pub const fn event(&self) -> &AcquisitionExposureEvent {
        &self.event
    }

    #[must_use]
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    #[must_use]
    pub fn sha256(&self) -> String {
        self.sha256.to_hex()
    }
}

/// Strict value-free summary of one verified exposure ledger.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AcquisitionExposureLedgerVerificationSummary {
    pub schema_version: &'static str,
    pub run_id_sha256: String,
    pub status: AcquisitionExposureLedgerStatus,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub activation_registration_id: Option<String>,
    pub activation_registration_sha256: Option<String>,
    pub event_count: u64,
    pub received_frame_count: u64,
    pub terminal_pre_admission_count: u64,
    pub tee_admission_count: u64,
    pub tee_resolution_count: u64,
    pub acquisition_committed_count: u64,
    pub branch_loss_count: u64,
    pub withheld_count: u64,
    pub caller_cancelled_count: u64,
    pub unresolved_received_frames: u64,
    pub unresolved_tee_admissions: u64,
    pub continuity_generation: u64,
    pub start_sha256: String,
    pub event_head_sha256: Option<String>,
    pub final_sha256: Option<String>,
    pub all_observed_boundaries_accounted: bool,
    pub complete_exposure: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug)]
pub struct VerifiedAcquisitionExposureLedger {
    registration: AcquisitionExposureLedgerRegistration,
    start_sha256: ContentHash,
    events: Vec<AcquisitionExposureVerifiedEvent>,
    state: ExposureState,
    final_record: Option<(StoredFinal, ContentHash)>,
    summary: AcquisitionExposureLedgerVerificationSummary,
}

impl VerifiedAcquisitionExposureLedger {
    #[must_use]
    pub const fn registration(&self) -> &AcquisitionExposureLedgerRegistration {
        &self.registration
    }

    #[must_use]
    pub fn events(&self) -> &[AcquisitionExposureVerifiedEvent] {
        &self.events
    }

    #[must_use]
    pub const fn summary(&self) -> &AcquisitionExposureLedgerVerificationSummary {
        &self.summary
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredStart {
    schema_version: String,
    run_id: String,
    run_id_sha256: String,
    execution_mode: CaptureRunExecutionMode,
    evidence_class: EvidenceClass,
    activation_registration_id: Option<String>,
    activation_registration_sha256: Option<String>,
    maximum_events: u64,
    maximum_object_bytes: u64,
    provider_contacted: bool,
    all_observed_boundaries_accounted_capable: bool,
    complete_exposure_capable: bool,
    experimental: bool,
    warning_capability: bool,
    scientific_processing: bool,
    qualification: String,
}

impl StoredStart {
    fn from_registration(registration: &AcquisitionExposureLedgerRegistration) -> Self {
        let context = registration.execution_context();
        Self {
            schema_version: ACQUISITION_EXPOSURE_START_SCHEMA.to_owned(),
            run_id: registration.run_id().to_owned(),
            run_id_sha256: registration.run_id_sha256().to_hex(),
            execution_mode: context.mode(),
            evidence_class: context.evidence_class(),
            activation_registration_id: context.activation_registration_id().map(str::to_owned),
            activation_registration_sha256: context
                .activation_registration_sha256()
                .map(str::to_owned),
            maximum_events: registration.maximum_events(),
            maximum_object_bytes: u64::try_from(registration.maximum_object_bytes())
                .unwrap_or(u64::MAX),
            provider_contacted: context.provider_contacted(),
            all_observed_boundaries_accounted_capable: true,
            complete_exposure_capable: false,
            experimental: true,
            warning_capability: false,
            scientific_processing: false,
            qualification: QUALIFICATION.to_owned(),
        }
    }

    fn validate(&self) -> Result<AcquisitionExposureLedgerRegistration, AcquisitionExposureError> {
        run_ledger::require_schema(
            "acquisition exposure start",
            &self.schema_version,
            ACQUISITION_EXPOSURE_START_SCHEMA,
        )?;
        let context = CaptureRunExecutionContext::from_stored(
            self.execution_mode,
            self.evidence_class,
            self.activation_registration_id.clone(),
            self.activation_registration_sha256.clone(),
            self.provider_contacted,
        )?;
        let maximum_object_bytes = usize::try_from(self.maximum_object_bytes).map_err(|_| {
            AcquisitionExposureError::InvalidObjectByteBound {
                observed: usize::MAX,
                minimum: MIN_ACQUISITION_EXPOSURE_OBJECT_BYTES,
                maximum: MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
            }
        })?;
        let registration = AcquisitionExposureLedgerRegistration::new(
            self.run_id.clone(),
            context,
            self.maximum_events,
            maximum_object_bytes,
        )?;
        run_ledger::require_exact(
            "run_id_sha256",
            &self.run_id_sha256,
            &registration.run_id_sha256().to_hex(),
        )?;
        if !self.all_observed_boundaries_accounted_capable
            || self.complete_exposure_capable
            || !self.experimental
            || self.warning_capability
            || self.scientific_processing
            || self.qualification != QUALIFICATION
        {
            return Err(AcquisitionExposureError::ClaimLimitChanged);
        }
        Ok(registration)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredEvent {
    schema_version: String,
    run_id_sha256: String,
    start_sha256: String,
    event_ordinal: u64,
    previous_event_sha256: Option<String>,
    event: AcquisitionExposureEvent,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredFinal {
    schema_version: String,
    run_id_sha256: String,
    start_sha256: String,
    event_count: u64,
    event_head_sha256: Option<String>,
    termination: AcquisitionExposureLedgerTermination,
    execution_mode: CaptureRunExecutionMode,
    evidence_class: EvidenceClass,
    activation_registration_id: Option<String>,
    activation_registration_sha256: Option<String>,
    received_frame_count: u64,
    terminal_pre_admission_count: u64,
    tee_admission_count: u64,
    tee_resolution_count: u64,
    acquisition_committed_count: u64,
    branch_loss_count: u64,
    withheld_count: u64,
    caller_cancelled_count: u64,
    unresolved_received_frames: u64,
    unresolved_tee_admissions: u64,
    continuity_generation: u64,
    all_observed_boundaries_accounted: bool,
    complete_exposure: bool,
    experimental: bool,
    warning_capability: bool,
    provider_contacted: bool,
    scientific_processing: bool,
    qualification: String,
}

/// Immutable exposure-ledger writer.
pub struct AcquisitionExposureLedgerWriter {
    storage: Arc<dyn CaptureStorage>,
    registration: AcquisitionExposureLedgerRegistration,
    start_sha256: ContentHash,
    events: Vec<AcquisitionExposureVerifiedEvent>,
    state: ExposureState,
    finalized: bool,
}

impl AcquisitionExposureLedgerWriter {
    /// Starts one new ledger in an empty dedicated root.
    pub fn start(
        storage: Arc<dyn CaptureStorage>,
        registration: AcquisitionExposureLedgerRegistration,
    ) -> Result<Self, AcquisitionExposureError> {
        let names = storage.list_file_names()?;
        if !names.is_empty() {
            return Err(AcquisitionExposureError::NonEmptyRoot {
                object_count: names.len(),
            });
        }
        let start = StoredStart::from_registration(&registration);
        let bytes = canonical_bytes(
            "acquisition exposure start",
            &start,
            registration.maximum_object_bytes(),
        )?;
        let file_name = start_file_name(registration.run_id_sha256());
        run_ledger::write_and_verify_exact(storage.as_ref(), &file_name, &bytes)?;
        Ok(Self {
            storage,
            registration,
            start_sha256: sha256(&bytes),
            events: Vec::new(),
            state: ExposureState::default(),
            finalized: false,
        })
    }

    #[must_use]
    pub const fn registration(&self) -> &AcquisitionExposureLedgerRegistration {
        &self.registration
    }

    /// Reports the events that can still be appended under the immutable
    /// registration. A finalized writer has no remaining writable capacity.
    #[must_use]
    pub fn remaining_event_capacity(&self) -> u64 {
        if self.finalized {
            return 0;
        }
        let observed = u64::try_from(self.events.len()).unwrap_or(u64::MAX);
        self.registration.maximum_events().saturating_sub(observed)
    }

    /// Appends one bounded event after validating its state transition.
    pub fn append(
        &mut self,
        event: AcquisitionExposureEvent,
    ) -> Result<AcquisitionExposureEventReceipt, AcquisitionExposureError> {
        if self.finalized {
            return Err(AcquisitionExposureError::AlreadyFinalized);
        }
        let event_ordinal = u64::try_from(self.events.len())
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(AcquisitionExposureError::OrdinalOverflow)?;
        if event_ordinal > self.registration.maximum_events() {
            return Err(AcquisitionExposureError::EventLimitExceeded {
                maximum: self.registration.maximum_events(),
            });
        }
        let mut next_state = self.state.clone();
        next_state.apply(event_ordinal, &event, self.registration.execution_context())?;
        let previous_event_sha256 = self.events.last().map(|value| value.sha256.to_hex());
        let record = StoredEvent {
            schema_version: ACQUISITION_EXPOSURE_EVENT_SCHEMA.to_owned(),
            run_id_sha256: self.registration.run_id_sha256().to_hex(),
            start_sha256: self.start_sha256.to_hex(),
            event_ordinal,
            previous_event_sha256,
            event: event.clone(),
        };
        let bytes = canonical_bytes(
            "acquisition exposure event",
            &record,
            self.registration.maximum_object_bytes(),
        )?;
        let file_name = event_file_name(self.registration.run_id_sha256(), event_ordinal)?;
        run_ledger::write_and_verify_exact(self.storage.as_ref(), &file_name, &bytes)?;
        let object_sha256 = sha256(&bytes);
        self.state = next_state;
        self.events.push(AcquisitionExposureVerifiedEvent {
            event_ordinal,
            event,
            file_name: file_name.clone(),
            sha256: object_sha256,
        });
        Ok(AcquisitionExposureEventReceipt {
            event_ordinal,
            event_file: file_name,
            event_sha256: object_sha256.to_hex(),
        })
    }

    /// Writes a normal final only after requested, drained, and final shutdown
    /// events and exact frame/admission accounting.
    pub fn finalize_normal(
        &mut self,
    ) -> Result<AcquisitionExposureLedgerVerificationSummary, AcquisitionExposureError> {
        if !self.state.normal_final_ready() {
            return Err(AcquisitionExposureError::NormalFinalNotReady);
        }
        self.finalize(AcquisitionExposureLedgerTermination::NormalDrain)
    }

    /// Durably marks a non-guessing recovery boundary and writes a recovered
    /// final. Outstanding frames or admissions remain explicit in the result.
    pub fn finalize_recovery_required(
        &mut self,
    ) -> Result<AcquisitionExposureLedgerVerificationSummary, AcquisitionExposureError> {
        if self.state.shutdown != Some(AcquisitionExposureShutdownDisposition::RecoveryRequired) {
            self.append(AcquisitionExposureEvent::Shutdown {
                disposition: AcquisitionExposureShutdownDisposition::RecoveryRequired,
            })?;
        }
        self.finalize(AcquisitionExposureLedgerTermination::RecoveredIncomplete)
    }

    fn finalize(
        &mut self,
        termination: AcquisitionExposureLedgerTermination,
    ) -> Result<AcquisitionExposureLedgerVerificationSummary, AcquisitionExposureError> {
        if self.finalized {
            return Err(AcquisitionExposureError::AlreadyFinalized);
        }
        if termination == AcquisitionExposureLedgerTermination::RecoveredIncomplete
            && self.state.shutdown != Some(AcquisitionExposureShutdownDisposition::RecoveryRequired)
        {
            return Err(AcquisitionExposureError::RecoveryFinalNotReady);
        }
        let record = build_final(
            &self.registration,
            self.start_sha256,
            &self.events,
            &self.state,
            termination,
        )?;
        let bytes = canonical_bytes(
            "acquisition exposure final",
            &record,
            self.registration.maximum_object_bytes(),
        )?;
        let file_name = final_file_name(self.registration.run_id_sha256());
        run_ledger::write_and_verify_exact(self.storage.as_ref(), &file_name, &bytes)?;
        self.finalized = true;
        summary(
            &self.registration,
            self.start_sha256,
            &self.events,
            &self.state,
            Some((&record, sha256(&bytes))),
        )
    }
}

/// Strictly verifies one dedicated exposure-ledger root.
pub fn verify_acquisition_exposure_ledger(
    storage: &dyn CaptureStorage,
    maximum_events: u64,
    maximum_object_bytes: usize,
) -> Result<VerifiedAcquisitionExposureLedger, AcquisitionExposureError> {
    run_ledger::validate_range(
        "maximum_events",
        maximum_events,
        MAX_ACQUISITION_EXPOSURE_EVENTS,
    )?;
    if !(MIN_ACQUISITION_EXPOSURE_OBJECT_BYTES..=MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES)
        .contains(&maximum_object_bytes)
    {
        return Err(AcquisitionExposureError::InvalidObjectByteBound {
            observed: maximum_object_bytes,
            minimum: MIN_ACQUISITION_EXPOSURE_OBJECT_BYTES,
            maximum: MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
        });
    }
    let maximum_objects = usize::try_from(
        maximum_events
            .checked_add(2)
            .ok_or(AcquisitionExposureError::OrdinalOverflow)?,
    )
    .map_err(|_| AcquisitionExposureError::OrdinalOverflow)?;
    let names = storage.list_file_names()?;
    if names.len() > maximum_objects {
        return Err(AcquisitionExposureError::ObjectLimitExceeded {
            observed: names.len(),
            maximum: maximum_objects,
        });
    }
    let start_names: Vec<&String> = names
        .iter()
        .filter(|name| name.ends_with(START_SUFFIX))
        .collect();
    if start_names.len() != 1 {
        return Err(AcquisitionExposureError::StartObjectCount {
            observed: start_names.len(),
        });
    }
    let start_name = start_names[0];
    let start_bytes = read_bounded(storage, start_name, maximum_object_bytes)?;
    let start: StoredStart = parse_canonical(
        start_name,
        &start_bytes,
        ACQUISITION_EXPOSURE_START_SCHEMA,
        "acquisition exposure start",
        maximum_object_bytes,
    )?;
    let registration = start.validate()?;
    if registration.maximum_events() > maximum_events {
        return Err(AcquisitionExposureError::EventLimitExceeded {
            maximum: maximum_events,
        });
    }
    if registration.maximum_object_bytes() > maximum_object_bytes {
        return Err(AcquisitionExposureError::ObjectTooLarge {
            file_name: start_name.clone(),
            observed: registration.maximum_object_bytes(),
            maximum: maximum_object_bytes,
        });
    }
    run_ledger::require_exact(
        "start_file",
        start_name,
        &start_file_name(registration.run_id_sha256()),
    )?;
    let start_sha256 = sha256(&start_bytes);
    let mut event_names: Vec<&String> = names
        .iter()
        .filter(|name| name.ends_with(EVENT_SUFFIX))
        .collect();
    let final_names: Vec<&String> = names
        .iter()
        .filter(|name| name.ends_with(FINAL_SUFFIX))
        .collect();
    let classified = 1_usize
        .checked_add(event_names.len())
        .and_then(|value| value.checked_add(final_names.len()))
        .ok_or(AcquisitionExposureError::OrdinalOverflow)?;
    if classified != names.len() {
        let unexpected = names
            .iter()
            .find(|name| {
                !name.ends_with(START_SUFFIX)
                    && !name.ends_with(EVENT_SUFFIX)
                    && !name.ends_with(FINAL_SUFFIX)
            })
            .cloned()
            .unwrap_or_else(|| "<unclassified>".to_owned());
        return Err(AcquisitionExposureError::UnexpectedObject {
            file_name: unexpected,
        });
    }
    if final_names.len() > 1 {
        return Err(AcquisitionExposureError::FinalObjectCount {
            observed: final_names.len(),
        });
    }
    event_names.sort();
    let mut events = Vec::with_capacity(event_names.len());
    let mut state = ExposureState::default();
    let mut previous_hash = None;
    for (index, file_name) in event_names.into_iter().enumerate() {
        let event_ordinal = u64::try_from(index)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(AcquisitionExposureError::OrdinalOverflow)?;
        if event_ordinal > registration.maximum_events() {
            return Err(AcquisitionExposureError::EventLimitExceeded {
                maximum: registration.maximum_events(),
            });
        }
        run_ledger::require_exact(
            "event_file",
            file_name,
            &event_file_name(registration.run_id_sha256(), event_ordinal)?,
        )?;
        let bytes = read_bounded(storage, file_name, registration.maximum_object_bytes())?;
        let record: StoredEvent = parse_canonical(
            file_name,
            &bytes,
            ACQUISITION_EXPOSURE_EVENT_SCHEMA,
            "acquisition exposure event",
            registration.maximum_object_bytes(),
        )?;
        run_ledger::require_exact(
            "event.run_id_sha256",
            &record.run_id_sha256,
            &registration.run_id_sha256().to_hex(),
        )?;
        run_ledger::require_exact(
            "event.start_sha256",
            &record.start_sha256,
            &start_sha256.to_hex(),
        )?;
        if record.event_ordinal != event_ordinal {
            return Err(AcquisitionExposureError::EventOrder {
                expected: event_ordinal,
                observed: record.event_ordinal,
            });
        }
        run_ledger::validate_optional_hash(
            "event.previous_event_sha256",
            record.previous_event_sha256.as_deref(),
            previous_hash,
            event_ordinal,
        )?;
        state.apply(
            event_ordinal,
            &record.event,
            registration.execution_context(),
        )?;
        let object_hash = sha256(&bytes);
        previous_hash = Some(object_hash);
        events.push(AcquisitionExposureVerifiedEvent {
            event_ordinal,
            event: record.event,
            file_name: file_name.clone(),
            sha256: object_hash,
        });
    }
    let final_record = match final_names.first() {
        None => None,
        Some(file_name) => {
            run_ledger::require_exact(
                "final_file",
                file_name,
                &final_file_name(registration.run_id_sha256()),
            )?;
            let bytes = read_bounded(storage, file_name, registration.maximum_object_bytes())?;
            let record: StoredFinal = parse_canonical(
                file_name,
                &bytes,
                ACQUISITION_EXPOSURE_FINAL_SCHEMA,
                "acquisition exposure final",
                registration.maximum_object_bytes(),
            )?;
            validate_final(&record, &registration, start_sha256, &events, &state)?;
            Some((record, sha256(&bytes)))
        }
    };
    let summary = summary(
        &registration,
        start_sha256,
        &events,
        &state,
        final_record.as_ref().map(|(record, hash)| (record, *hash)),
    )?;
    Ok(VerifiedAcquisitionExposureLedger {
        registration,
        start_sha256,
        events,
        state,
        final_record,
        summary,
    })
}

/// Recovers an open ledger without guessing missing transport, admission, or
/// branch outcomes.
pub fn recover_acquisition_exposure_ledger(
    storage: Arc<dyn CaptureStorage>,
    maximum_events: u64,
    maximum_object_bytes: usize,
) -> Result<AcquisitionExposureLedgerVerificationSummary, AcquisitionExposureError> {
    let verified =
        verify_acquisition_exposure_ledger(storage.as_ref(), maximum_events, maximum_object_bytes)?;
    if verified.final_record.is_some() {
        return Err(AcquisitionExposureError::AlreadyFinalized);
    }
    let mut writer = AcquisitionExposureLedgerWriter {
        storage,
        registration: verified.registration,
        start_sha256: verified.start_sha256,
        events: verified.events,
        state: verified.state,
        finalized: false,
    };
    writer.finalize_recovery_required()
}

/// Validates one standalone exposure object without chain context.
pub fn verify_acquisition_exposure_object_bytes(
    file_name: &str,
    bytes: &[u8],
) -> Result<AcquisitionExposureObjectKind, AcquisitionExposureError> {
    run_ledger::validate_object_name("exposure_object_file", file_name)?;
    if bytes.len() > MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES {
        return Err(AcquisitionExposureError::ObjectTooLarge {
            file_name: file_name.to_owned(),
            observed: bytes.len(),
            maximum: MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
        });
    }
    let probe: SchemaProbe =
        serde_json::from_slice(bytes).map_err(|source| AcquisitionExposureError::JsonParse {
            kind: "acquisition exposure schema",
            source,
        })?;
    match probe.schema_version.as_str() {
        ACQUISITION_EXPOSURE_START_SCHEMA => {
            let start: StoredStart = parse_canonical(
                file_name,
                bytes,
                ACQUISITION_EXPOSURE_START_SCHEMA,
                "acquisition exposure start",
                MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
            )?;
            start.validate()?;
            Ok(AcquisitionExposureObjectKind::Start)
        }
        ACQUISITION_EXPOSURE_EVENT_SCHEMA => {
            let event: StoredEvent = parse_canonical(
                file_name,
                bytes,
                ACQUISITION_EXPOSURE_EVENT_SCHEMA,
                "acquisition exposure event",
                MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
            )?;
            require_nonzero("event.event_ordinal", event.event_ordinal)?;
            validate_hash("event.run_id_sha256", &event.run_id_sha256)?;
            validate_hash("event.start_sha256", &event.start_sha256)?;
            if let Some(previous) = &event.previous_event_sha256 {
                validate_hash("event.previous_event_sha256", previous)?;
            }
            validate_event_static(event.event_ordinal, &event.event)?;
            Ok(AcquisitionExposureObjectKind::Event)
        }
        ACQUISITION_EXPOSURE_FINAL_SCHEMA => {
            let final_record: StoredFinal = parse_canonical(
                file_name,
                bytes,
                ACQUISITION_EXPOSURE_FINAL_SCHEMA,
                "acquisition exposure final",
                MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
            )?;
            validate_hash("final.run_id_sha256", &final_record.run_id_sha256)?;
            validate_hash("final.start_sha256", &final_record.start_sha256)?;
            if let Some(head) = &final_record.event_head_sha256 {
                validate_hash("final.event_head_sha256", head)?;
            }
            let _context = CaptureRunExecutionContext::from_stored(
                final_record.execution_mode,
                final_record.evidence_class,
                final_record.activation_registration_id.clone(),
                final_record.activation_registration_sha256.clone(),
                final_record.provider_contacted,
            )?;
            if (final_record.event_count == 0) != final_record.event_head_sha256.is_none()
                || final_record.tee_resolution_count > final_record.tee_admission_count
                || final_record
                    .acquisition_committed_count
                    .checked_add(final_record.branch_loss_count)
                    .and_then(|value| value.checked_add(final_record.withheld_count))
                    .and_then(|value| value.checked_add(final_record.caller_cancelled_count))
                    != Some(final_record.tee_resolution_count)
            {
                return Err(AcquisitionExposureError::FinalMismatch);
            }
            let terminal_frames = final_record
                .terminal_pre_admission_count
                .checked_add(final_record.tee_admission_count)
                .ok_or(AcquisitionExposureError::OrdinalOverflow)?;
            if terminal_frames > final_record.received_frame_count
                || (final_record.all_observed_boundaries_accounted
                    && (final_record.termination
                        != AcquisitionExposureLedgerTermination::NormalDrain
                        || final_record.unresolved_received_frames != 0
                        || final_record.unresolved_tee_admissions != 0
                        || terminal_frames != final_record.received_frame_count))
            {
                return Err(AcquisitionExposureError::FinalMismatch);
            }
            if final_record.complete_exposure
                || !final_record.experimental
                || final_record.warning_capability
                || final_record.scientific_processing
                || final_record.qualification != QUALIFICATION
            {
                return Err(AcquisitionExposureError::ClaimLimitChanged);
            }
            Ok(AcquisitionExposureObjectKind::Final)
        }
        observed => Err(AcquisitionExposureError::UnsupportedSchema {
            observed: observed.to_owned(),
        }),
    }
}

#[derive(Clone, Debug, Default)]
struct ExposureState {
    received: BTreeMap<u64, AcquisitionExposureRecordReference>,
    received_history: BTreeMap<u64, AcquisitionExposureRecordReference>,
    sequence_classified: BTreeSet<u64>,
    admissions: BTreeMap<u64, AcquisitionExposureTeeAdmissionReference>,
    resolved_admissions: BTreeSet<u64>,
    received_frame_count: u64,
    terminal_pre_admission_count: u64,
    tee_admission_count: u64,
    tee_resolution_count: u64,
    acquisition_committed_count: u64,
    branch_loss_count: u64,
    withheld_count: u64,
    caller_cancelled_count: u64,
    first_branch_loss_ordinal: Option<u64>,
    storage_withholding_seen: bool,
    intake_stopped: bool,
    continuity_generation: u64,
    shutdown: Option<AcquisitionExposureShutdownDisposition>,
}

impl ExposureState {
    fn apply(
        &mut self,
        event_ordinal: u64,
        event: &AcquisitionExposureEvent,
        context: &CaptureRunExecutionContext,
    ) -> Result<(), AcquisitionExposureError> {
        validate_event_static(event_ordinal, event)?;
        if self.shutdown == Some(AcquisitionExposureShutdownDisposition::RecoveryRequired) {
            return Err(invalid(
                event_ordinal,
                "no event may follow terminal shutdown",
            ));
        }
        if self.shutdown == Some(AcquisitionExposureShutdownDisposition::Final)
            && !matches!(
                event,
                AcquisitionExposureEvent::Shutdown {
                    disposition: AcquisitionExposureShutdownDisposition::RecoveryRequired
                }
            )
        {
            return Err(invalid(
                event_ordinal,
                "only recovery-required may follow a final event whose final object is absent",
            ));
        }
        if let Some(shutdown) = self.shutdown {
            let permitted_during_drain = shutdown
                == AcquisitionExposureShutdownDisposition::Requested
                && matches!(
                    event,
                    AcquisitionExposureEvent::TeeResolution { .. }
                        | AcquisitionExposureEvent::IntakeStopped { .. }
                        | AcquisitionExposureEvent::ContinuityInvalidated { .. }
                );
            if !permitted_during_drain
                && !matches!(event, AcquisitionExposureEvent::Shutdown { .. })
            {
                return Err(invalid(
                    event_ordinal,
                    "only ordered drain or shutdown events may follow shutdown request",
                ));
            }
        }
        match event {
            AcquisitionExposureEvent::ConnectionAttempt { .. }
            | AcquisitionExposureEvent::NegotiatedSession { .. }
            | AcquisitionExposureEvent::TransportFailure { .. }
            | AcquisitionExposureEvent::Reconnect { .. }
            | AcquisitionExposureEvent::Resume { .. } => {}
            AcquisitionExposureEvent::FrameReceived { record } => {
                if self.intake_stopped {
                    return Err(invalid(
                        event_ordinal,
                        "received frame followed a durable intake stop",
                    ));
                }
                record
                    .validate(context)
                    .map_err(|error| error.at_event(event_ordinal))?;
                self.received.insert(event_ordinal, record.clone());
                self.received_history.insert(event_ordinal, record.clone());
                self.received_frame_count = checked_add(self.received_frame_count, 1)?;
            }
            AcquisitionExposureEvent::SequenceClassified {
                received_event_ordinal,
                ..
            } => {
                require_prior(event_ordinal, *received_event_ordinal)?;
                if !self.received.contains_key(received_event_ordinal) {
                    return Err(invalid(
                        event_ordinal,
                        "sequence event references no open received frame",
                    ));
                }
                if !self.sequence_classified.insert(*received_event_ordinal) {
                    return Err(invalid(
                        event_ordinal,
                        "received frame was classified more than once",
                    ));
                }
            }
            AcquisitionExposureEvent::FrameTerminal {
                received_event_ordinal,
                disposition,
                related_event_ordinal,
            } => {
                require_prior(event_ordinal, *received_event_ordinal)?;
                if !self.sequence_classified.contains(received_event_ordinal) {
                    return Err(invalid(
                        event_ordinal,
                        "terminal disposition requires a prior sequence classification",
                    ));
                }
                let received = self
                    .received
                    .remove(received_event_ordinal)
                    .ok_or_else(|| {
                        invalid(
                            event_ordinal,
                            "terminal disposition references no open received frame",
                        )
                    })?;
                if let Some(related_event_ordinal) = related_event_ordinal {
                    let related = self
                        .received_history
                        .get(related_event_ordinal)
                        .ok_or_else(|| {
                            invalid(
                                event_ordinal,
                                "terminal relation does not reference a received frame",
                            )
                        })?;
                    validate_terminal_relation(event_ordinal, *disposition, &received, related)?;
                }
                self.sequence_classified.remove(received_event_ordinal);
                self.terminal_pre_admission_count =
                    checked_add(self.terminal_pre_admission_count, 1)?;
            }
            AcquisitionExposureEvent::TeeAdmission {
                received_event_ordinal,
                admission,
            } => {
                require_prior(event_ordinal, *received_event_ordinal)?;
                admission
                    .validate()
                    .map_err(|error| error.at_event(event_ordinal))?;
                if !self.sequence_classified.contains(received_event_ordinal) {
                    return Err(invalid(
                        event_ordinal,
                        "tee admission requires a prior sequence classification",
                    ));
                }
                let received = self
                    .received
                    .remove(received_event_ordinal)
                    .ok_or_else(|| {
                        invalid(
                            event_ordinal,
                            "tee admission references no open received frame",
                        )
                    })?;
                self.sequence_classified.remove(received_event_ordinal);
                if admission.fingerprint != received.fingerprint() {
                    return Err(invalid(
                        event_ordinal,
                        "tee admission fingerprint disagrees with received frame",
                    ));
                }
                let expected_ingress = self
                    .tee_admission_count
                    .checked_add(1)
                    .ok_or(AcquisitionExposureError::OrdinalOverflow)?;
                if admission.ingress_ordinal != expected_ingress {
                    return Err(invalid(
                        event_ordinal,
                        "tee admission ingress ordinal is not contiguous",
                    ));
                }
                self.admissions.insert(event_ordinal, admission.clone());
                self.tee_admission_count = expected_ingress;
            }
            AcquisitionExposureEvent::TeeResolution {
                admission_event_ordinal,
                authorization,
                resolution,
            } => {
                require_prior(event_ordinal, *admission_event_ordinal)?;
                resolution
                    .validate()
                    .map_err(|error| error.at_event(event_ordinal))?;
                let admission = self
                    .admissions
                    .get(admission_event_ordinal)
                    .ok_or_else(|| {
                        invalid(
                            event_ordinal,
                            "tee resolution references no verified admission event",
                        )
                    })?;
                if !self.resolved_admissions.insert(*admission_event_ordinal) {
                    return Err(invalid(
                        event_ordinal,
                        "tee admission was resolved more than once",
                    ));
                }
                let expected_ingress = self
                    .tee_resolution_count
                    .checked_add(1)
                    .ok_or(AcquisitionExposureError::OrdinalOverflow)?;
                if resolution.ingress_ordinal != expected_ingress
                    || resolution.ingress_ordinal != admission.ingress_ordinal
                {
                    return Err(invalid(
                        event_ordinal,
                        "tee resolution ingress ordinal is not contiguous and exact",
                    ));
                }
                validate_resolution_capture(event_ordinal, *authorization, resolution, admission)?;
                match authorization {
                    AcquisitionExposureAuthorization::AcquisitionCommitted => {
                        if self.first_branch_loss_ordinal.is_some() || self.storage_withholding_seen
                        {
                            return Err(invalid(
                                event_ordinal,
                                "acquisition commit crossed an earlier loss or storage withholding",
                            ));
                        }
                        self.acquisition_committed_count =
                            checked_add(self.acquisition_committed_count, 1)?;
                    }
                    AcquisitionExposureAuthorization::BranchLoss => {
                        self.first_branch_loss_ordinal
                            .get_or_insert(resolution.ingress_ordinal);
                        self.branch_loss_count = checked_add(self.branch_loss_count, 1)?;
                        self.intake_stopped = true;
                    }
                    AcquisitionExposureAuthorization::WithheldAfterPriorLoss => {
                        if self.first_branch_loss_ordinal.is_none() {
                            return Err(invalid(
                                event_ordinal,
                                "prior-loss withholding has no earlier branch loss",
                            ));
                        }
                        self.withheld_count = checked_add(self.withheld_count, 1)?;
                    }
                    AcquisitionExposureAuthorization::WithheldAfterStorageViolation => {
                        if self.first_branch_loss_ordinal.is_some() {
                            return Err(invalid(
                                event_ordinal,
                                "storage withholding followed an earlier branch loss",
                            ));
                        }
                        self.storage_withholding_seen = true;
                        self.withheld_count = checked_add(self.withheld_count, 1)?;
                        self.intake_stopped = true;
                    }
                    AcquisitionExposureAuthorization::CallerCancelled => {
                        if self.first_branch_loss_ordinal.is_some() || self.storage_withholding_seen
                        {
                            return Err(invalid(
                                event_ordinal,
                                "caller cancellation crossed an earlier loss or storage withholding",
                            ));
                        }
                        self.caller_cancelled_count = checked_add(self.caller_cancelled_count, 1)?;
                    }
                }
                self.tee_resolution_count = expected_ingress;
            }
            AcquisitionExposureEvent::IntakeStopped {
                received_event_ordinal,
                ..
            } => {
                if let Some(received_event_ordinal) = received_event_ordinal {
                    require_prior(event_ordinal, *received_event_ordinal)?;
                    if !self.received.contains_key(received_event_ordinal) {
                        return Err(invalid(
                            event_ordinal,
                            "intake stop references no open received frame",
                        ));
                    }
                }
                self.intake_stopped = true;
            }
            AcquisitionExposureEvent::ContinuityInvalidated {
                triggering_event_ordinal,
                previous_generation,
                next_generation,
                ..
            } => {
                require_prior(event_ordinal, *triggering_event_ordinal)?;
                if *previous_generation != self.continuity_generation
                    || next_generation.checked_sub(1) != Some(*previous_generation)
                {
                    return Err(invalid(
                        event_ordinal,
                        "continuity generation is not an exact increment",
                    ));
                }
                self.continuity_generation = *next_generation;
            }
            AcquisitionExposureEvent::Shutdown { disposition } => match disposition {
                AcquisitionExposureShutdownDisposition::Requested => {
                    if self.shutdown.is_some() {
                        return Err(invalid(
                            event_ordinal,
                            "shutdown was requested more than once",
                        ));
                    }
                    self.shutdown = Some(*disposition);
                    self.intake_stopped = true;
                }
                AcquisitionExposureShutdownDisposition::Drained => {
                    if self.shutdown != Some(AcquisitionExposureShutdownDisposition::Requested)
                        || !self.received.is_empty()
                        || self.unresolved_admissions() != 0
                    {
                        return Err(invalid(
                            event_ordinal,
                            "drained shutdown requires requested stop and no open frame/admission",
                        ));
                    }
                    self.shutdown = Some(*disposition);
                }
                AcquisitionExposureShutdownDisposition::Final => {
                    if self.shutdown != Some(AcquisitionExposureShutdownDisposition::Drained) {
                        return Err(invalid(
                            event_ordinal,
                            "final shutdown event requires drained state",
                        ));
                    }
                    self.shutdown = Some(*disposition);
                }
                AcquisitionExposureShutdownDisposition::RecoveryRequired => {
                    self.shutdown = Some(*disposition);
                    self.intake_stopped = true;
                }
            },
        }
        Ok(())
    }

    fn unresolved_admissions(&self) -> usize {
        self.admissions
            .len()
            .saturating_sub(self.resolved_admissions.len())
    }

    fn normal_final_ready(&self) -> bool {
        self.shutdown == Some(AcquisitionExposureShutdownDisposition::Final)
            && self.received.is_empty()
            && self.unresolved_admissions() == 0
    }
}

fn validate_event_static(
    event_ordinal: u64,
    event: &AcquisitionExposureEvent,
) -> Result<(), AcquisitionExposureError> {
    require_nonzero("event_ordinal", event_ordinal)?;
    match event {
        AcquisitionExposureEvent::ConnectionAttempt {
            attempt_ordinal,
            resume_cursor_sha256,
        } => {
            if *attempt_ordinal == 0 {
                return Err(invalid(
                    event_ordinal,
                    "connection attempt ordinal must be nonzero",
                ));
            }
            validate_optional_hash(
                "connection.resume_cursor_sha256",
                resume_cursor_sha256.as_deref(),
            )?;
        }
        AcquisitionExposureEvent::NegotiatedSession { session_id_sha256 } => {
            validate_hash("session_id_sha256", session_id_sha256)?;
        }
        AcquisitionExposureEvent::TransportFailure { .. } => {}
        AcquisitionExposureEvent::FrameReceived { record } => {
            validate_hash("record.record_id", &record.record_id)?;
            validate_hash("record.payload_sha256", &record.payload_sha256)?;
            validate_hash("record.session_id_sha256", &record.session_id_sha256)?;
        }
        AcquisitionExposureEvent::SequenceClassified {
            received_event_ordinal,
            ..
        } => require_nonzero("received_event_ordinal", *received_event_ordinal)?,
        AcquisitionExposureEvent::FrameTerminal {
            received_event_ordinal,
            disposition,
            related_event_ordinal,
        } => {
            require_nonzero("received_event_ordinal", *received_event_ordinal)?;
            if disposition.requires_related_event() != related_event_ordinal.is_some() {
                return Err(invalid(
                    event_ordinal,
                    "frame terminal related-event presence disagrees with disposition",
                ));
            }
            if let Some(related) = related_event_ordinal {
                require_prior(event_ordinal, *related)?;
            }
        }
        AcquisitionExposureEvent::TeeAdmission {
            received_event_ordinal,
            admission,
        } => {
            require_nonzero("received_event_ordinal", *received_event_ordinal)?;
            admission
                .validate()
                .map_err(|error| error.at_event(event_ordinal))?;
        }
        AcquisitionExposureEvent::TeeResolution {
            admission_event_ordinal,
            resolution,
            ..
        } => {
            require_nonzero("admission_event_ordinal", *admission_event_ordinal)?;
            resolution
                .validate()
                .map_err(|error| error.at_event(event_ordinal))?;
        }
        AcquisitionExposureEvent::IntakeStopped {
            received_event_ordinal,
            ..
        } => {
            if let Some(received) = received_event_ordinal {
                require_nonzero("received_event_ordinal", *received)?;
            }
        }
        AcquisitionExposureEvent::Reconnect {
            disposition,
            attempt_ordinal,
            delay_millis,
            resume_cursor_sha256,
        } => {
            if *attempt_ordinal == 0 {
                return Err(invalid(
                    event_ordinal,
                    "reconnect attempt ordinal must be nonzero",
                ));
            }
            match disposition {
                AcquisitionExposureReconnectDisposition::Scheduled => {
                    let delay = delay_millis.ok_or_else(|| {
                        invalid(event_ordinal, "scheduled reconnect requires bounded delay")
                    })?;
                    if delay > MAX_RECONNECT_DELAY_MILLIS {
                        return Err(invalid(
                            event_ordinal,
                            "scheduled reconnect delay exceeds implementation bound",
                        ));
                    }
                }
                AcquisitionExposureReconnectDisposition::Exhausted => {
                    if delay_millis.is_some() {
                        return Err(invalid(
                            event_ordinal,
                            "exhausted reconnect cannot carry a delay",
                        ));
                    }
                }
            }
            validate_optional_hash(
                "reconnect.resume_cursor_sha256",
                resume_cursor_sha256.as_deref(),
            )?;
        }
        AcquisitionExposureEvent::Resume {
            disposition,
            cursor_sha256,
            related_event_ordinal,
        } => {
            let cursor_required = *disposition == AcquisitionExposureResumeDisposition::Advanced;
            if cursor_required != cursor_sha256.is_some() {
                return Err(invalid(
                    event_ordinal,
                    "resume cursor presence disagrees with disposition",
                ));
            }
            validate_optional_hash("resume.cursor_sha256", cursor_sha256.as_deref())?;
            if let Some(related) = related_event_ordinal {
                require_prior(event_ordinal, *related)?;
            }
        }
        AcquisitionExposureEvent::ContinuityInvalidated {
            triggering_event_ordinal,
            last_durable_record_id,
            ..
        } => {
            require_nonzero("triggering_event_ordinal", *triggering_event_ordinal)?;
            validate_optional_hash(
                "continuity.last_durable_record_id",
                last_durable_record_id.as_deref(),
            )?;
        }
        AcquisitionExposureEvent::Shutdown { .. } => {}
    }
    Ok(())
}

fn validate_terminal_relation(
    event_ordinal: u64,
    disposition: AcquisitionExposureFrameDisposition,
    received: &AcquisitionExposureRecordReference,
    related: &AcquisitionExposureRecordReference,
) -> Result<(), AcquisitionExposureError> {
    match disposition {
        AcquisitionExposureFrameDisposition::DuplicateIdentical => {
            if received.record_id != related.record_id
                || received.payload_sha256 != related.payload_sha256
                || received.payload_size_bytes != related.payload_size_bytes
            {
                return Err(invalid(
                    event_ordinal,
                    "duplicate-identical relation disagrees with identity or payload",
                ));
            }
        }
        AcquisitionExposureFrameDisposition::DuplicateConflicting => {
            if received.record_id != related.record_id
                || (received.payload_sha256 == related.payload_sha256
                    && received.payload_size_bytes == related.payload_size_bytes)
            {
                return Err(invalid(
                    event_ordinal,
                    "duplicate-conflicting relation lacks same identity and different payload",
                ));
            }
        }
        AcquisitionExposureFrameDisposition::ReorderedOverlap => {}
        AcquisitionExposureFrameDisposition::FramingRejected
        | AcquisitionExposureFrameDisposition::VersionRejected
        | AcquisitionExposureFrameDisposition::LengthRejected
        | AcquisitionExposureFrameDisposition::IdentityRejected
        | AcquisitionExposureFrameDisposition::BoundRejected
        | AcquisitionExposureFrameDisposition::ExcludedAfterCapacityStop
        | AcquisitionExposureFrameDisposition::ExcludedAfterReservationStop
        | AcquisitionExposureFrameDisposition::ExcludedAfterShutdown => {
            return Err(invalid(
                event_ordinal,
                "terminal disposition cannot carry a related frame",
            ));
        }
    }
    Ok(())
}

fn validate_resolution_capture(
    event_ordinal: u64,
    authorization: AcquisitionExposureAuthorization,
    resolution: &AcquisitionExposureTeeResolutionReference,
    admission: &AcquisitionExposureTeeAdmissionReference,
) -> Result<(), AcquisitionExposureError> {
    let requires_capture = !matches!(authorization, AcquisitionExposureAuthorization::BranchLoss);
    if requires_capture && resolution.capture.is_none() {
        return Err(invalid(
            event_ordinal,
            "successful or withheld resolution requires a persisted capture reference",
        ));
    }
    if let Some(capture) = &resolution.capture
        && (capture.record_id != admission.fingerprint.record_id
            || capture.payload_sha256 != admission.fingerprint.payload_sha256
            || capture.payload_size_bytes != admission.fingerprint.payload_size_bytes)
    {
        return Err(invalid(
            event_ordinal,
            "capture reference disagrees with admitted fingerprint",
        ));
    }
    Ok(())
}

fn build_final(
    registration: &AcquisitionExposureLedgerRegistration,
    start_sha256: ContentHash,
    events: &[AcquisitionExposureVerifiedEvent],
    state: &ExposureState,
    termination: AcquisitionExposureLedgerTermination,
) -> Result<StoredFinal, AcquisitionExposureError> {
    let context = registration.execution_context();
    let unresolved_received_frames = u64::try_from(state.received.len())
        .map_err(|_| AcquisitionExposureError::OrdinalOverflow)?;
    let unresolved_tee_admissions = u64::try_from(state.unresolved_admissions())
        .map_err(|_| AcquisitionExposureError::OrdinalOverflow)?;
    let all_accounted = termination == AcquisitionExposureLedgerTermination::NormalDrain
        && state.normal_final_ready();
    Ok(StoredFinal {
        schema_version: ACQUISITION_EXPOSURE_FINAL_SCHEMA.to_owned(),
        run_id_sha256: registration.run_id_sha256().to_hex(),
        start_sha256: start_sha256.to_hex(),
        event_count: u64::try_from(events.len())
            .map_err(|_| AcquisitionExposureError::OrdinalOverflow)?,
        event_head_sha256: events.last().map(|event| event.sha256.to_hex()),
        termination,
        execution_mode: context.mode(),
        evidence_class: context.evidence_class(),
        activation_registration_id: context.activation_registration_id().map(str::to_owned),
        activation_registration_sha256: context.activation_registration_sha256().map(str::to_owned),
        received_frame_count: state.received_frame_count,
        terminal_pre_admission_count: state.terminal_pre_admission_count,
        tee_admission_count: state.tee_admission_count,
        tee_resolution_count: state.tee_resolution_count,
        acquisition_committed_count: state.acquisition_committed_count,
        branch_loss_count: state.branch_loss_count,
        withheld_count: state.withheld_count,
        caller_cancelled_count: state.caller_cancelled_count,
        unresolved_received_frames,
        unresolved_tee_admissions,
        continuity_generation: state.continuity_generation,
        all_observed_boundaries_accounted: all_accounted,
        complete_exposure: false,
        experimental: true,
        warning_capability: false,
        provider_contacted: context.provider_contacted(),
        scientific_processing: false,
        qualification: QUALIFICATION.to_owned(),
    })
}

fn validate_final(
    observed: &StoredFinal,
    registration: &AcquisitionExposureLedgerRegistration,
    start_sha256: ContentHash,
    events: &[AcquisitionExposureVerifiedEvent],
    state: &ExposureState,
) -> Result<(), AcquisitionExposureError> {
    run_ledger::require_schema(
        "acquisition exposure final",
        &observed.schema_version,
        ACQUISITION_EXPOSURE_FINAL_SCHEMA,
    )?;
    let expected = build_final(
        registration,
        start_sha256,
        events,
        state,
        observed.termination,
    )?;
    if observed != &expected {
        return Err(AcquisitionExposureError::FinalMismatch);
    }
    match observed.termination {
        AcquisitionExposureLedgerTermination::NormalDrain if !state.normal_final_ready() => {
            Err(AcquisitionExposureError::NormalFinalNotReady)
        }
        AcquisitionExposureLedgerTermination::RecoveredIncomplete
            if state.shutdown != Some(AcquisitionExposureShutdownDisposition::RecoveryRequired) =>
        {
            Err(AcquisitionExposureError::RecoveryFinalNotReady)
        }
        _ => Ok(()),
    }
}

fn summary(
    registration: &AcquisitionExposureLedgerRegistration,
    start_sha256: ContentHash,
    events: &[AcquisitionExposureVerifiedEvent],
    state: &ExposureState,
    final_record: Option<(&StoredFinal, ContentHash)>,
) -> Result<AcquisitionExposureLedgerVerificationSummary, AcquisitionExposureError> {
    let context = registration.execution_context();
    let (status, final_sha256, all_accounted) = match final_record {
        None => (AcquisitionExposureLedgerStatus::Open, None, false),
        Some((record, hash)) => (
            match record.termination {
                AcquisitionExposureLedgerTermination::NormalDrain => {
                    AcquisitionExposureLedgerStatus::FinalizedNormal
                }
                AcquisitionExposureLedgerTermination::RecoveredIncomplete => {
                    AcquisitionExposureLedgerStatus::FinalizedRecovered
                }
            },
            Some(hash.to_hex()),
            record.all_observed_boundaries_accounted,
        ),
    };
    Ok(AcquisitionExposureLedgerVerificationSummary {
        schema_version: ACQUISITION_EXPOSURE_VERIFICATION_SCHEMA,
        run_id_sha256: registration.run_id_sha256().to_hex(),
        status,
        execution_mode: context.mode(),
        evidence_class: context.evidence_class(),
        activation_registration_id: context.activation_registration_id().map(str::to_owned),
        activation_registration_sha256: context.activation_registration_sha256().map(str::to_owned),
        event_count: u64::try_from(events.len())
            .map_err(|_| AcquisitionExposureError::OrdinalOverflow)?,
        received_frame_count: state.received_frame_count,
        terminal_pre_admission_count: state.terminal_pre_admission_count,
        tee_admission_count: state.tee_admission_count,
        tee_resolution_count: state.tee_resolution_count,
        acquisition_committed_count: state.acquisition_committed_count,
        branch_loss_count: state.branch_loss_count,
        withheld_count: state.withheld_count,
        caller_cancelled_count: state.caller_cancelled_count,
        unresolved_received_frames: u64::try_from(state.received.len())
            .map_err(|_| AcquisitionExposureError::OrdinalOverflow)?,
        unresolved_tee_admissions: u64::try_from(state.unresolved_admissions())
            .map_err(|_| AcquisitionExposureError::OrdinalOverflow)?,
        continuity_generation: state.continuity_generation,
        start_sha256: start_sha256.to_hex(),
        event_head_sha256: events.last().map(|event| event.sha256.to_hex()),
        final_sha256,
        all_observed_boundaries_accounted: all_accounted,
        complete_exposure: false,
        experimental: true,
        warning_capability: false,
        provider_contacted: context.provider_contacted(),
        scientific_processing: false,
        qualification: QUALIFICATION,
    })
}

fn start_file_name(run_hash: ContentHash) -> String {
    format!("{}{START_SUFFIX}", run_hash.to_hex())
}

fn event_file_name(
    run_hash: ContentHash,
    event_ordinal: u64,
) -> Result<String, AcquisitionExposureError> {
    require_nonzero("event_ordinal", event_ordinal)?;
    Ok(format!(
        "{}-{event_ordinal:020}{EVENT_SUFFIX}",
        run_hash.to_hex()
    ))
}

fn final_file_name(run_hash: ContentHash) -> String {
    format!("{}{FINAL_SUFFIX}", run_hash.to_hex())
}

fn checked_add(value: u64, increment: u64) -> Result<u64, AcquisitionExposureError> {
    value
        .checked_add(increment)
        .ok_or(AcquisitionExposureError::OrdinalOverflow)
}

fn require_nonzero(field: &'static str, value: u64) -> Result<(), AcquisitionExposureError> {
    if value == 0 {
        Err(AcquisitionExposureError::InvalidField {
            field,
            reason: "must be nonzero",
        })
    } else {
        Ok(())
    }
}

fn require_prior(current: u64, referenced: u64) -> Result<(), AcquisitionExposureError> {
    if referenced == 0 || referenced >= current {
        Err(invalid(
            current,
            "event reference must identify an earlier nonzero event",
        ))
    } else {
        Ok(())
    }
}

fn validate_hash(field: &'static str, value: &str) -> Result<(), AcquisitionExposureError> {
    let canonical = ContentHash::from_hex(value)
        .map_err(|_| AcquisitionExposureError::InvalidField {
            field,
            reason: "must be one lowercase SHA-256",
        })?
        .to_hex();
    if canonical != value {
        return Err(AcquisitionExposureError::InvalidField {
            field,
            reason: "must use canonical lowercase SHA-256",
        });
    }
    Ok(())
}

fn validate_optional_hash(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), AcquisitionExposureError> {
    if let Some(value) = value {
        validate_hash(field, value)?;
    }
    Ok(())
}

fn validate_fingerprint(
    fingerprint: &CaptureRecordFingerprint,
) -> Result<(), AcquisitionExposureError> {
    validate_hash("fingerprint.record_id", &fingerprint.record_id)?;
    validate_hash("fingerprint.payload_sha256", &fingerprint.payload_sha256)?;
    if fingerprint.payload_size_bytes == 0 {
        return Err(AcquisitionExposureError::InvalidField {
            field: "fingerprint.payload_size_bytes",
            reason: "must be nonzero",
        });
    }
    Ok(())
}

fn invalid(event_ordinal: u64, reason: &'static str) -> AcquisitionExposureError {
    AcquisitionExposureError::InvalidEvent {
        event_ordinal,
        reason,
    }
}

fn read_bounded(
    storage: &dyn CaptureStorage,
    file_name: &str,
    maximum: usize,
) -> Result<Vec<u8>, AcquisitionExposureError> {
    let bytes = storage.read(file_name)?;
    if bytes.len() > maximum {
        return Err(AcquisitionExposureError::ObjectTooLarge {
            file_name: file_name.to_owned(),
            observed: bytes.len(),
            maximum,
        });
    }
    Ok(bytes)
}

fn canonical_bytes(
    kind: &'static str,
    value: &impl Serialize,
    maximum: usize,
) -> Result<Vec<u8>, AcquisitionExposureError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|source| AcquisitionExposureError::JsonEncode { kind, source })?;
    if bytes.len() > maximum {
        return Err(AcquisitionExposureError::ObjectTooLarge {
            file_name: kind.to_owned(),
            observed: bytes.len(),
            maximum,
        });
    }
    Ok(bytes)
}

fn parse_canonical<T>(
    file_name: &str,
    bytes: &[u8],
    expected_schema: &'static str,
    kind: &'static str,
    maximum: usize,
) -> Result<T, AcquisitionExposureError>
where
    T: DeserializeOwned + Serialize,
{
    if bytes.len() > maximum {
        return Err(AcquisitionExposureError::ObjectTooLarge {
            file_name: file_name.to_owned(),
            observed: bytes.len(),
            maximum,
        });
    }
    let probe: SchemaProbe = serde_json::from_slice(bytes)
        .map_err(|source| AcquisitionExposureError::JsonParse { kind, source })?;
    if probe.schema_version != expected_schema {
        return Err(AcquisitionExposureError::UnsupportedSchema {
            observed: probe.schema_version,
        });
    }
    let value: T = serde_json::from_slice(bytes)
        .map_err(|source| AcquisitionExposureError::JsonParse { kind, source })?;
    if canonical_bytes(kind, &value, maximum)? != bytes {
        return Err(AcquisitionExposureError::NonCanonical {
            file_name: file_name.to_owned(),
        });
    }
    Ok(value)
}

#[derive(Deserialize)]
struct SchemaProbe {
    schema_version: String,
}

#[derive(Debug, Error)]
pub enum AcquisitionExposureError {
    #[error(transparent)]
    CaptureLedger(#[from] CaptureRunLedgerError),
    #[error(transparent)]
    Capture(#[from] crate::CaptureError),
    #[error("exposure-ledger object bound {observed} is outside {minimum}..={maximum}")]
    InvalidObjectByteBound {
        observed: usize,
        minimum: usize,
        maximum: usize,
    },
    #[error("exposure-ledger root is not empty ({object_count} object(s))")]
    NonEmptyRoot { object_count: usize },
    #[error("exposure-ledger reached its {maximum}-event bound")]
    EventLimitExceeded { maximum: u64 },
    #[error("exposure-ledger object count {observed} exceeds {maximum}")]
    ObjectLimitExceeded { observed: usize, maximum: usize },
    #[error("exposure-ledger expected one start object, observed {observed}")]
    StartObjectCount { observed: usize },
    #[error("exposure-ledger permits at most one final object, observed {observed}")]
    FinalObjectCount { observed: usize },
    #[error("unexpected exposure-ledger object `{file_name}`")]
    UnexpectedObject { file_name: String },
    #[error("exposure-ledger object `{file_name}` has {observed} bytes, maximum {maximum}")]
    ObjectTooLarge {
        file_name: String,
        observed: usize,
        maximum: usize,
    },
    #[error("exposure-ledger JSON parse failed for {kind}: {source}")]
    JsonParse {
        kind: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("exposure-ledger JSON encode failed for {kind}: {source}")]
    JsonEncode {
        kind: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported acquisition-exposure schema `{observed}`")]
    UnsupportedSchema { observed: String },
    #[error("exposure-ledger object `{file_name}` is not canonical JSON")]
    NonCanonical { file_name: String },
    #[error("exposure event ordinal {observed} disagrees with expected {expected}")]
    EventOrder { expected: u64, observed: u64 },
    #[error("invalid exposure field `{field}`: {reason}")]
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    #[error("exposure event {event_ordinal} is invalid: {reason}")]
    InvalidEvent {
        event_ordinal: u64,
        reason: &'static str,
    },
    #[error("exposure context disagrees at `{field}`")]
    ContextMismatch { field: &'static str },
    #[error("exposure-ledger claim limits changed")]
    ClaimLimitChanged,
    #[error("normal exposure final requires requested, drained, final, and fully accounted state")]
    NormalFinalNotReady,
    #[error("recovered exposure final requires a durable recovery-required event")]
    RecoveryFinalNotReady,
    #[error("exposure final disagrees with the verified chain and accounting")]
    FinalMismatch,
    #[error("exposure ledger is already finalized")]
    AlreadyFinalized,
    #[error("exposure-ledger accounting overflowed")]
    OrdinalOverflow,
}

impl AcquisitionExposureError {
    fn at_event(self, event_ordinal: u64) -> Self {
        match self {
            Self::InvalidEvent { reason, .. } => Self::InvalidEvent {
                event_ordinal,
                reason,
            },
            Self::InvalidField { reason, .. } => Self::InvalidEvent {
                event_ordinal,
                reason,
            },
            Self::ContextMismatch { .. } => Self::InvalidEvent {
                event_ordinal,
                reason: "event execution context disagrees with ledger registration",
            },
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        error::Error,
        fs,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
        TransportSessionId, UtcTimestamp,
    };
    use tempfile::TempDir;

    use crate::{
        CaptureReceiptReference, CaptureRunExecutionContext, CaptureRunLedgerAdmissionReceipt,
        CaptureRunLedgerResolutionReceipt, CaptureStorage, CaptureWriter, FilesystemCaptureStorage,
    };

    use super::*;

    const HASH_A: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const HASH_B: &str = "2222222222222222222222222222222222222222222222222222222222222222";

    struct FailFinalOnceStorage {
        inner: FilesystemCaptureStorage,
        failed: AtomicBool,
    }

    struct FailFinalReadbackOnceStorage {
        inner: FilesystemCaptureStorage,
        failed: AtomicBool,
        fail_next_read: AtomicBool,
    }

    impl CaptureStorage for FailFinalOnceStorage {
        fn storage_identity(&self) -> Option<crate::CaptureStorageIdentity> {
            self.inner.storage_identity()
        }

        fn write_immutable(
            &self,
            file_name: &str,
            bytes: &[u8],
        ) -> Result<(), crate::CaptureError> {
            if file_name.ends_with(FINAL_SUFFIX) && !self.failed.swap(true, Ordering::SeqCst) {
                return Err(crate::CaptureError::StorageFailure {
                    operation: "registered_exposure_final_failure",
                    message: "injected final write refusal".to_owned(),
                });
            }
            self.inner.write_immutable(file_name, bytes)
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, crate::CaptureError> {
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, crate::CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, crate::CaptureError> {
            self.inner.list_file_names()
        }
    }

    impl CaptureStorage for FailFinalReadbackOnceStorage {
        fn storage_identity(&self) -> Option<crate::CaptureStorageIdentity> {
            self.inner.storage_identity()
        }

        fn write_immutable(
            &self,
            file_name: &str,
            bytes: &[u8],
        ) -> Result<(), crate::CaptureError> {
            self.inner.write_immutable(file_name, bytes)?;
            if file_name.ends_with(FINAL_SUFFIX) && !self.failed.swap(true, Ordering::SeqCst) {
                self.fail_next_read.store(true, Ordering::SeqCst);
            }
            Ok(())
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, crate::CaptureError> {
            if file_name.ends_with(FINAL_SUFFIX)
                && self.fail_next_read.swap(false, Ordering::SeqCst)
            {
                return Err(crate::CaptureError::StorageFailure {
                    operation: "registered_exposure_final_readback_failure",
                    message: "injected final read-back refusal".to_owned(),
                });
            }
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, crate::CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, crate::CaptureError> {
            self.inner.list_file_names()
        }
    }

    fn registration(
        run_id: &str,
        evidence_class: EvidenceClass,
        maximum_events: u64,
    ) -> Result<AcquisitionExposureLedgerRegistration, AcquisitionExposureError> {
        AcquisitionExposureLedgerRegistration::new(
            run_id,
            CaptureRunExecutionContext::injected_local_fixture(evidence_class)?,
            maximum_events,
            MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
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
                    EndpointId::new("fixture://exposure")?,
                    TransportSessionId::new("fixture-session")?,
                    SourceIdentity::new("XX.TEST.00.BHZ", "FDSN:XX_TEST_00_BHZ")?,
                    RecordSequence::new(sequence)?,
                ),
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    1_800_000_000_000_000_000_i64 + i64::try_from(sequence)?,
                )?),
                MonotonicTimestamp::from_nanos(100 + sequence),
                evidence_class,
            ),
            payload.to_vec(),
        )?)
    }

    fn admission_reference(
        record: &RawTransportRecord,
        ingress_ordinal: u64,
    ) -> Result<AcquisitionExposureTeeAdmissionReference, AcquisitionExposureError> {
        Ok(CaptureRunLedgerAdmissionReceipt {
            ingress_ordinal,
            admission_file: format!("admission-{ingress_ordinal}.json"),
            admission_sha256: HASH_A.to_owned(),
            fingerprint: fingerprint_capture_record(record)?,
        }
        .into())
    }

    fn resolution_reference(
        ingress_ordinal: u64,
        capture: Option<CaptureReceiptReference>,
    ) -> AcquisitionExposureTeeResolutionReference {
        AcquisitionExposureTeeResolutionReference::new(
            CaptureRunLedgerResolutionReceipt {
                ingress_ordinal,
                resolution_file: format!("resolution-{ingress_ordinal}.json"),
                resolution_sha256: HASH_B.to_owned(),
            },
            capture,
        )
    }

    fn append_shutdown(
        writer: &mut AcquisitionExposureLedgerWriter,
    ) -> Result<(), AcquisitionExposureError> {
        for disposition in [
            AcquisitionExposureShutdownDisposition::Requested,
            AcquisitionExposureShutdownDisposition::Drained,
            AcquisitionExposureShutdownDisposition::Final,
        ] {
            writer.append(AcquisitionExposureEvent::Shutdown { disposition })?;
        }
        Ok(())
    }

    #[test]
    fn normal_chain_accounts_received_admitted_resolved_and_loss_boundaries()
    -> Result<(), Box<dyn Error>> {
        let exposure_directory = TempDir::new()?;
        let capture_directory = TempDir::new()?;
        let exposure_storage = Arc::new(FilesystemCaptureStorage::new(exposure_directory.path())?);
        let capture_storage = Arc::new(FilesystemCaptureStorage::new(capture_directory.path())?);
        let capture_writer = CaptureWriter::new(capture_storage);
        let first = record(
            EvidenceClass::SyntheticFaultInjection,
            1,
            b"FIRST_EXPOSURE_PAYLOAD",
        )?;
        let second = record(
            EvidenceClass::SyntheticFaultInjection,
            2,
            b"SECOND_EXPOSURE_PAYLOAD",
        )?;
        let mut writer = AcquisitionExposureLedgerWriter::start(
            exposure_storage.clone(),
            registration(
                "exposure-normal",
                EvidenceClass::SyntheticFaultInjection,
                32,
            )?,
        )?;

        let first_received = writer.append(AcquisitionExposureEvent::FrameReceived {
            record: AcquisitionExposureRecordReference::from_record(&first)?,
        })?;
        writer.append(AcquisitionExposureEvent::SequenceClassified {
            received_event_ordinal: first_received.event_ordinal,
            disposition: AcquisitionExposureSequenceDisposition::First,
        })?;
        let first_admission = admission_reference(&first, 1)?;
        let first_admission_event = writer.append(AcquisitionExposureEvent::TeeAdmission {
            received_event_ordinal: first_received.event_ordinal,
            admission: first_admission,
        })?;
        let capture = capture_writer.capture(&first)?;
        writer.append(AcquisitionExposureEvent::TeeResolution {
            admission_event_ordinal: first_admission_event.event_ordinal,
            authorization: AcquisitionExposureAuthorization::AcquisitionCommitted,
            resolution: resolution_reference(1, Some(CaptureReceiptReference::from(&capture))),
        })?;

        let second_received = writer.append(AcquisitionExposureEvent::FrameReceived {
            record: AcquisitionExposureRecordReference::from_record(&second)?,
        })?;
        writer.append(AcquisitionExposureEvent::SequenceClassified {
            received_event_ordinal: second_received.event_ordinal,
            disposition: AcquisitionExposureSequenceDisposition::Contiguous,
        })?;
        let second_admission_event = writer.append(AcquisitionExposureEvent::TeeAdmission {
            received_event_ordinal: second_received.event_ordinal,
            admission: admission_reference(&second, 2)?,
        })?;
        let loss = writer.append(AcquisitionExposureEvent::TeeResolution {
            admission_event_ordinal: second_admission_event.event_ordinal,
            authorization: AcquisitionExposureAuthorization::BranchLoss,
            resolution: resolution_reference(2, None),
        })?;
        writer.append(AcquisitionExposureEvent::ContinuityInvalidated {
            triggering_event_ordinal: loss.event_ordinal,
            previous_generation: 0,
            next_generation: 1,
            last_durable_record_id: Some(capture.record_id.clone()),
        })?;
        append_shutdown(&mut writer)?;
        let summary = writer.finalize_normal()?;
        assert_eq!(
            summary.status,
            AcquisitionExposureLedgerStatus::FinalizedNormal
        );
        assert_eq!(summary.received_frame_count, 2);
        assert_eq!(summary.tee_admission_count, 2);
        assert_eq!(summary.tee_resolution_count, 2);
        assert_eq!(summary.acquisition_committed_count, 1);
        assert_eq!(summary.branch_loss_count, 1);
        assert_eq!(summary.continuity_generation, 1);
        assert!(summary.all_observed_boundaries_accounted);
        assert!(!summary.complete_exposure);
        assert!(!summary.provider_contacted);

        let verified = verify_acquisition_exposure_ledger(
            exposure_storage.as_ref(),
            32,
            MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
        )?;
        assert_eq!(verified.summary(), &summary);
        assert_eq!(verified.events().len(), 12);
        for name in exposure_storage.list_file_names()? {
            let bytes = exposure_storage.read(&name)?;
            assert!(
                !bytes
                    .windows(first.payload().len())
                    .any(|window| window == first.payload())
            );
            assert!(
                !bytes
                    .windows(second.payload().len())
                    .any(|window| window == second.payload())
            );
        }
        Ok(())
    }

    #[test]
    fn terminal_pre_admission_frame_can_finalize_as_accounted() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = AcquisitionExposureLedgerWriter::start(
            storage.clone(),
            registration("exposure-rejected", EvidenceClass::ComponentOnly, 12)?,
        )?;
        let frame = record(EvidenceClass::ComponentOnly, 7, b"REJECTED_FRAME")?;
        let received = writer.append(AcquisitionExposureEvent::FrameReceived {
            record: AcquisitionExposureRecordReference::from_record(&frame)?,
        })?;
        writer.append(AcquisitionExposureEvent::SequenceClassified {
            received_event_ordinal: received.event_ordinal,
            disposition: AcquisitionExposureSequenceDisposition::Discontinuity,
        })?;
        writer.append(AcquisitionExposureEvent::FrameTerminal {
            received_event_ordinal: received.event_ordinal,
            disposition: AcquisitionExposureFrameDisposition::BoundRejected,
            related_event_ordinal: None,
        })?;
        append_shutdown(&mut writer)?;
        let summary = writer.finalize_normal()?;
        assert_eq!(summary.terminal_pre_admission_count, 1);
        assert_eq!(summary.tee_admission_count, 0);
        assert!(summary.all_observed_boundaries_accounted);
        Ok(())
    }

    #[test]
    fn context_order_and_authorization_faults_fail_before_write() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = AcquisitionExposureLedgerWriter::start(
            storage.clone(),
            registration("exposure-faults", EvidenceClass::ComponentOnly, 16)?,
        )?;
        let wrong = record(EvidenceClass::SyntheticFaultInjection, 1, b"WRONG_CONTEXT")?;
        assert!(matches!(
            writer.append(AcquisitionExposureEvent::FrameReceived {
                record: AcquisitionExposureRecordReference::from_record(&wrong)?,
            }),
            Err(AcquisitionExposureError::InvalidEvent { .. })
        ));
        assert_eq!(storage.list_file_names()?.len(), 1);

        let first = record(EvidenceClass::ComponentOnly, 1, b"FIRST")?;
        let received = writer.append(AcquisitionExposureEvent::FrameReceived {
            record: AcquisitionExposureRecordReference::from_record(&first)?,
        })?;
        assert!(matches!(
            writer.append(AcquisitionExposureEvent::FrameTerminal {
                received_event_ordinal: received.event_ordinal,
                disposition: AcquisitionExposureFrameDisposition::BoundRejected,
                related_event_ordinal: None,
            }),
            Err(AcquisitionExposureError::InvalidEvent { .. })
        ));
        assert!(matches!(
            writer.append(AcquisitionExposureEvent::TeeAdmission {
                received_event_ordinal: received.event_ordinal,
                admission: admission_reference(&first, 1)?,
            }),
            Err(AcquisitionExposureError::InvalidEvent { .. })
        ));
        assert!(matches!(
            writer.append(AcquisitionExposureEvent::FrameTerminal {
                received_event_ordinal: received.event_ordinal,
                disposition: AcquisitionExposureFrameDisposition::DuplicateIdentical,
                related_event_ordinal: None,
            }),
            Err(AcquisitionExposureError::InvalidEvent { .. })
        ));
        let sequence = writer.append(AcquisitionExposureEvent::SequenceClassified {
            received_event_ordinal: received.event_ordinal,
            disposition: AcquisitionExposureSequenceDisposition::First,
        })?;
        assert!(matches!(
            writer.append(AcquisitionExposureEvent::FrameTerminal {
                received_event_ordinal: received.event_ordinal,
                disposition: AcquisitionExposureFrameDisposition::DuplicateIdentical,
                related_event_ordinal: Some(sequence.event_ordinal),
            }),
            Err(AcquisitionExposureError::InvalidEvent { .. })
        ));
        writer.append(AcquisitionExposureEvent::FrameTerminal {
            received_event_ordinal: received.event_ordinal,
            disposition: AcquisitionExposureFrameDisposition::BoundRejected,
            related_event_ordinal: None,
        })?;
        assert!(matches!(
            writer.finalize_normal(),
            Err(AcquisitionExposureError::NormalFinalNotReady)
        ));
        Ok(())
    }

    #[test]
    fn open_ledger_recovery_never_invents_a_terminal_frame_or_branch_result()
    -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = AcquisitionExposureLedgerWriter::start(
            storage.clone(),
            registration(
                "exposure-recovery",
                EvidenceClass::SyntheticFaultInjection,
                8,
            )?,
        )?;
        let frame = record(EvidenceClass::SyntheticFaultInjection, 1, b"UNRESOLVED")?;
        writer.append(AcquisitionExposureEvent::FrameReceived {
            record: AcquisitionExposureRecordReference::from_record(&frame)?,
        })?;
        drop(writer);
        let summary = recover_acquisition_exposure_ledger(
            storage.clone(),
            8,
            MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
        )?;
        assert_eq!(
            summary.status,
            AcquisitionExposureLedgerStatus::FinalizedRecovered
        );
        assert_eq!(summary.received_frame_count, 1);
        assert_eq!(summary.unresolved_received_frames, 1);
        assert_eq!(summary.tee_admission_count, 0);
        assert_eq!(summary.tee_resolution_count, 0);
        assert!(!summary.all_observed_boundaries_accounted);
        assert!(matches!(
            recover_acquisition_exposure_ledger(storage, 8, MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,),
            Err(AcquisitionExposureError::AlreadyFinalized)
        ));
        Ok(())
    }

    #[test]
    fn failed_final_write_recovers_after_the_durable_final_event_without_guessing()
    -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FailFinalOnceStorage {
            inner: FilesystemCaptureStorage::new(directory.path())?,
            failed: AtomicBool::new(false),
        });
        let mut writer = AcquisitionExposureLedgerWriter::start(
            storage.clone(),
            registration("exposure-final-failure", EvidenceClass::ComponentOnly, 8)?,
        )?;
        append_shutdown(&mut writer)?;
        assert!(matches!(
            writer.finalize_normal(),
            Err(AcquisitionExposureError::Capture { .. })
                | Err(AcquisitionExposureError::CaptureLedger(_))
        ));
        drop(writer);
        let summary =
            recover_acquisition_exposure_ledger(storage, 8, MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES)?;
        assert_eq!(
            summary.status,
            AcquisitionExposureLedgerStatus::FinalizedRecovered
        );
        assert_eq!(summary.unresolved_received_frames, 0);
        assert_eq!(summary.unresolved_tee_admissions, 0);
        assert!(!summary.all_observed_boundaries_accounted);
        Ok(())
    }

    #[test]
    fn failed_final_readback_preserves_the_already_durable_normal_final()
    -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FailFinalReadbackOnceStorage {
            inner: FilesystemCaptureStorage::new(directory.path())?,
            failed: AtomicBool::new(false),
            fail_next_read: AtomicBool::new(false),
        });
        let mut writer = AcquisitionExposureLedgerWriter::start(
            storage.clone(),
            registration(
                "exposure-final-readback-failure",
                EvidenceClass::ComponentOnly,
                8,
            )?,
        )?;
        append_shutdown(&mut writer)?;
        assert!(matches!(
            writer.finalize_normal(),
            Err(AcquisitionExposureError::Capture { .. })
                | Err(AcquisitionExposureError::CaptureLedger(_))
        ));
        drop(writer);

        let verified = verify_acquisition_exposure_ledger(
            storage.as_ref(),
            8,
            MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
        )?;
        assert_eq!(
            verified.summary().status,
            AcquisitionExposureLedgerStatus::FinalizedNormal
        );
        assert!(verified.summary().all_observed_boundaries_accounted);
        assert!(matches!(
            recover_acquisition_exposure_ledger(storage, 8, MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,),
            Err(AcquisitionExposureError::AlreadyFinalized)
        ));
        Ok(())
    }

    #[test]
    fn event_bound_and_noncanonical_tamper_fail_closed() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let mut writer = AcquisitionExposureLedgerWriter::start(
            storage.clone(),
            registration("exposure-bound", EvidenceClass::ComponentOnly, 1)?,
        )?;
        writer.append(AcquisitionExposureEvent::ConnectionAttempt {
            attempt_ordinal: 1,
            resume_cursor_sha256: None,
        })?;
        assert!(matches!(
            writer.append(AcquisitionExposureEvent::TransportFailure {
                phase: AcquisitionExposureTransportPhase::Connect,
                category: AcquisitionExposureTransportFailure::Refused,
            }),
            Err(AcquisitionExposureError::EventLimitExceeded { maximum: 1 })
        ));
        let event_name = storage
            .list_file_names()?
            .into_iter()
            .find(|name| name.ends_with(EVENT_SUFFIX))
            .ok_or("event object missing")?;
        let mut bytes = storage.read(&event_name)?;
        bytes.push(b' ');
        fs::write(directory.path().join(&event_name), bytes)?;
        assert!(matches!(
            verify_acquisition_exposure_ledger(
                storage.as_ref(),
                1,
                MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
            ),
            Err(AcquisitionExposureError::NonCanonical { .. })
        ));
        Ok(())
    }

    #[test]
    fn registered_live_shape_remains_experimental_and_incomplete() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let context = CaptureRunExecutionContext::registered_live(
            EvidenceClass::Prospective,
            "activation-fixture",
            HASH_A,
        )?;
        let mut writer = AcquisitionExposureLedgerWriter::start(
            storage.clone(),
            AcquisitionExposureLedgerRegistration::new(
                "exposure-live-shape",
                context,
                8,
                MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
            )?,
        )?;
        append_shutdown(&mut writer)?;
        let summary = writer.finalize_normal()?;
        assert_eq!(
            summary.execution_mode,
            CaptureRunExecutionMode::RegisteredLive
        );
        assert_eq!(summary.evidence_class, EvidenceClass::Prospective);
        assert!(summary.provider_contacted);
        assert!(summary.experimental);
        assert!(!summary.complete_exposure);
        assert!(!summary.warning_capability);
        assert!(!summary.scientific_processing);
        Ok(())
    }

    #[test]
    fn standalone_reader_reaches_all_object_kinds_and_bytes_are_deterministic()
    -> Result<(), Box<dyn Error>> {
        let first = TempDir::new()?;
        let second = TempDir::new()?;
        for directory in [&first, &second] {
            let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
            let mut writer = AcquisitionExposureLedgerWriter::start(
                storage,
                registration("exposure-repeat", EvidenceClass::ComponentOnly, 8)?,
            )?;
            writer.append(AcquisitionExposureEvent::ConnectionAttempt {
                attempt_ordinal: 1,
                resume_cursor_sha256: None,
            })?;
            append_shutdown(&mut writer)?;
            writer.finalize_normal()?;
        }
        let first_storage = FilesystemCaptureStorage::new(first.path())?;
        let second_storage = FilesystemCaptureStorage::new(second.path())?;
        let names = first_storage.list_file_names()?;
        assert_eq!(names, second_storage.list_file_names()?);
        let mut kinds = Vec::new();
        for name in names {
            let bytes = first_storage.read(&name)?;
            assert_eq!(bytes, second_storage.read(&name)?);
            kinds.push(verify_acquisition_exposure_object_bytes(&name, &bytes)?);
        }
        kinds.sort_by_key(|kind| match kind {
            AcquisitionExposureObjectKind::Start => 0,
            AcquisitionExposureObjectKind::Event => 1,
            AcquisitionExposureObjectKind::Final => 2,
        });
        assert_eq!(
            kinds,
            vec![
                AcquisitionExposureObjectKind::Start,
                AcquisitionExposureObjectKind::Event,
                AcquisitionExposureObjectKind::Event,
                AcquisitionExposureObjectKind::Event,
                AcquisitionExposureObjectKind::Event,
                AcquisitionExposureObjectKind::Final,
            ]
        );
        Ok(())
    }
}
