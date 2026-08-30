//! Bounded, redacted RT0 ordinary-log emission.
//!
//! The emitted record shape contains only the fields allowed by the frozen
//! RT0 logging contract. Identifiers come from validated control state, event
//! ordinals are owned by the emitter, and every other value is a closed enum or
//! a count/size checked against the activation. This module cannot construct a
//! provider transport, open a path, upload a record, or grant contact authority.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    ActivationLimits, Rt0StopReason, ValidatedRawCaptureActivation, ValidatedRt0ControlRegistration,
};

/// Exact maximum size of one canonical ordinary-log event, excluding a line
/// delimiter added by an application sink.
pub const MAX_RT0_ORDINARY_LOG_EVENT_BYTES: usize = 1_024;
/// Exact maximum aggregate canonical bytes plus line delimiters for one emitter.
pub const MAX_RT0_ORDINARY_LOG_TOTAL_BYTES: u64 = 4 * 1_024 * 1_024;
/// Hard event ceiling under the frozen 4,096-record RT0 policy, including start
/// and terminal events.
pub const MAX_RT0_ORDINARY_LOG_EVENTS: u64 = 4_098;
/// Frozen maximum local ordinary-log retention.
pub const MAX_RT0_ORDINARY_LOG_RETENTION_SECONDS: u64 = 86_400;

/// Exact field names permitted in an ordinary-log JSON object.
pub const RT0_ORDINARY_LOG_ALLOWED_FIELDS: [&str; 9] = [
    "bounded_count_or_size",
    "clock_health_enum",
    "continuity_generation",
    "event_ordinal",
    "failure_category_enum",
    "registration_id",
    "run_id",
    "schema_id",
    "stop_reason_enum",
];

/// Closed schema/event identities. A bounded measure's identity carries its
/// semantics so no free-form metric name or unit enters the record.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Rt0OrdinaryLogSchemaId {
    #[serde(rename = "eew.rt0-ordinary-log.run-started/1")]
    RunStarted,
    #[serde(rename = "eew.rt0-ordinary-log.records/1")]
    Records,
    #[serde(rename = "eew.rt0-ordinary-log.original-payload-bytes/1")]
    OriginalPayloadBytes,
    #[serde(rename = "eew.rt0-ordinary-log.finalized-bytes/1")]
    FinalizedBytes,
    #[serde(rename = "eew.rt0-ordinary-log.temporary-bytes/1")]
    TemporaryBytes,
    #[serde(rename = "eew.rt0-ordinary-log.finalized-files/1")]
    FinalizedFiles,
    #[serde(rename = "eew.rt0-ordinary-log.payload-bytes/1")]
    PayloadBytes,
    #[serde(rename = "eew.rt0-ordinary-log.in-flight-records/1")]
    InFlightRecords,
    #[serde(rename = "eew.rt0-ordinary-log.priority-queue-depth/1")]
    PriorityQueueDepth,
    #[serde(rename = "eew.rt0-ordinary-log.persistence-queue-depth/1")]
    PersistenceQueueDepth,
    #[serde(rename = "eew.rt0-ordinary-log.exposure-events/1")]
    ExposureEvents,
    #[serde(rename = "eew.rt0-ordinary-log.exposure-object-bytes/1")]
    ExposureObjectBytes,
    #[serde(rename = "eew.rt0-ordinary-log.reconnects/1")]
    Reconnects,
    #[serde(rename = "eew.rt0-ordinary-log.retries/1")]
    Retries,
    #[serde(rename = "eew.rt0-ordinary-log.staging-bytes/1")]
    StagingBytes,
    #[serde(rename = "eew.rt0-ordinary-log.requested-streams/1")]
    RequestedStreams,
    #[serde(rename = "eew.rt0-ordinary-log.clock-health/1")]
    ClockHealth,
    #[serde(rename = "eew.rt0-ordinary-log.continuity-generation/1")]
    ContinuityGeneration,
    #[serde(rename = "eew.rt0-ordinary-log.run-stopped/1")]
    RunStopped,
}

impl Rt0OrdinaryLogSchemaId {
    /// Stable string representation written to `schema_id`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RunStarted => "eew.rt0-ordinary-log.run-started/1",
            Self::Records => "eew.rt0-ordinary-log.records/1",
            Self::OriginalPayloadBytes => "eew.rt0-ordinary-log.original-payload-bytes/1",
            Self::FinalizedBytes => "eew.rt0-ordinary-log.finalized-bytes/1",
            Self::TemporaryBytes => "eew.rt0-ordinary-log.temporary-bytes/1",
            Self::FinalizedFiles => "eew.rt0-ordinary-log.finalized-files/1",
            Self::PayloadBytes => "eew.rt0-ordinary-log.payload-bytes/1",
            Self::InFlightRecords => "eew.rt0-ordinary-log.in-flight-records/1",
            Self::PriorityQueueDepth => "eew.rt0-ordinary-log.priority-queue-depth/1",
            Self::PersistenceQueueDepth => "eew.rt0-ordinary-log.persistence-queue-depth/1",
            Self::ExposureEvents => "eew.rt0-ordinary-log.exposure-events/1",
            Self::ExposureObjectBytes => "eew.rt0-ordinary-log.exposure-object-bytes/1",
            Self::Reconnects => "eew.rt0-ordinary-log.reconnects/1",
            Self::Retries => "eew.rt0-ordinary-log.retries/1",
            Self::StagingBytes => "eew.rt0-ordinary-log.staging-bytes/1",
            Self::RequestedStreams => "eew.rt0-ordinary-log.requested-streams/1",
            Self::ClockHealth => "eew.rt0-ordinary-log.clock-health/1",
            Self::ContinuityGeneration => "eew.rt0-ordinary-log.continuity-generation/1",
            Self::RunStopped => "eew.rt0-ordinary-log.run-stopped/1",
        }
    }
}

/// Fixed count/size observations that may be emitted. Each variant maps to an
/// exact activation ceiling and an exact schema identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rt0OrdinaryLogMeasure {
    Records,
    OriginalPayloadBytes,
    FinalizedBytes,
    TemporaryBytes,
    FinalizedFiles,
    PayloadBytes,
    InFlightRecords,
    PriorityQueueDepth,
    PersistenceQueueDepth,
    ExposureEvents,
    ExposureObjectBytes,
    Reconnects,
    Retries,
    StagingBytes,
    RequestedStreams,
}

impl Rt0OrdinaryLogMeasure {
    const fn schema_id(self) -> Rt0OrdinaryLogSchemaId {
        match self {
            Self::Records => Rt0OrdinaryLogSchemaId::Records,
            Self::OriginalPayloadBytes => Rt0OrdinaryLogSchemaId::OriginalPayloadBytes,
            Self::FinalizedBytes => Rt0OrdinaryLogSchemaId::FinalizedBytes,
            Self::TemporaryBytes => Rt0OrdinaryLogSchemaId::TemporaryBytes,
            Self::FinalizedFiles => Rt0OrdinaryLogSchemaId::FinalizedFiles,
            Self::PayloadBytes => Rt0OrdinaryLogSchemaId::PayloadBytes,
            Self::InFlightRecords => Rt0OrdinaryLogSchemaId::InFlightRecords,
            Self::PriorityQueueDepth => Rt0OrdinaryLogSchemaId::PriorityQueueDepth,
            Self::PersistenceQueueDepth => Rt0OrdinaryLogSchemaId::PersistenceQueueDepth,
            Self::ExposureEvents => Rt0OrdinaryLogSchemaId::ExposureEvents,
            Self::ExposureObjectBytes => Rt0OrdinaryLogSchemaId::ExposureObjectBytes,
            Self::Reconnects => Rt0OrdinaryLogSchemaId::Reconnects,
            Self::Retries => Rt0OrdinaryLogSchemaId::Retries,
            Self::StagingBytes => Rt0OrdinaryLogSchemaId::StagingBytes,
            Self::RequestedStreams => Rt0OrdinaryLogSchemaId::RequestedStreams,
        }
    }
}

/// Exact clock-health categories from the frozen metrics/logging contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0OrdinaryLogClockHealth {
    Valid,
    Degraded,
    InvalidStop,
    MonitorLostStop,
    SleepResumeStop,
}

/// Closed failure categories. Free-form provider, platform, or I/O error text
/// has no representation in the ordinary-log wire type.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0OrdinaryLogFailureCategory {
    TermsOrRightsChange,
    EndpointOrSelectorMismatch,
    ClockInvalid,
    RegisteredLimitReached,
    FramingOrIntegrityFailure,
    CredentialPayloadOrPathLeak,
    ProviderStopOrRateLimit,
    AccountingOrFinalizationFailure,
    PrecontactValidationFailure,
}

/// Only observations representable by the frozen ordinary-log contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rt0OrdinaryLogObservation {
    RunStarted,
    Bounded {
        measure: Rt0OrdinaryLogMeasure,
        value: u64,
    },
    ClockHealth {
        health: Rt0OrdinaryLogClockHealth,
        continuity_generation: u64,
    },
    ContinuityGeneration {
        continuity_generation: u64,
    },
    RunStopped {
        reason: Rt0StopReason,
    },
}

impl Rt0OrdinaryLogObservation {
    const fn is_terminal(self) -> bool {
        matches!(self, Self::RunStopped { .. })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Rt0OrdinaryLogEventRecord {
    schema_id: Rt0OrdinaryLogSchemaId,
    registration_id: String,
    run_id: String,
    event_ordinal: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    bounded_count_or_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    clock_health_enum: Option<Rt0OrdinaryLogClockHealth>,
    #[serde(skip_serializing_if = "Option::is_none")]
    continuity_generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_category_enum: Option<Rt0OrdinaryLogFailureCategory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_reason_enum: Option<Rt0StopReason>,
}

/// One canonical, validated ordinary-log record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRt0OrdinaryLogEvent {
    record: Rt0OrdinaryLogEventRecord,
    canonical_bytes: Vec<u8>,
}

impl ValidatedRt0OrdinaryLogEvent {
    #[must_use]
    pub const fn schema_id(&self) -> Rt0OrdinaryLogSchemaId {
        self.record.schema_id
    }

    #[must_use]
    pub fn registration_id(&self) -> &str {
        &self.record.registration_id
    }

    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.record.run_id
    }

    #[must_use]
    pub const fn event_ordinal(&self) -> u64 {
        self.record.event_ordinal
    }

    #[must_use]
    pub const fn bounded_count_or_size(&self) -> Option<u64> {
        self.record.bounded_count_or_size
    }

    #[must_use]
    pub const fn clock_health(&self) -> Option<Rt0OrdinaryLogClockHealth> {
        self.record.clock_health_enum
    }

    #[must_use]
    pub const fn continuity_generation(&self) -> Option<u64> {
        self.record.continuity_generation
    }

    #[must_use]
    pub const fn failure_category(&self) -> Option<Rt0OrdinaryLogFailureCategory> {
        self.record.failure_category_enum
    }

    #[must_use]
    pub const fn stop_reason(&self) -> Option<Rt0StopReason> {
        self.record.stop_reason_enum
    }

    #[must_use]
    pub fn canonical_bytes(&self) -> &[u8] {
        &self.canonical_bytes
    }
}

/// Activation/control-bound redaction context. It contains no endpoint,
/// payload, path, principal, credential, owner name, or provider authority.
#[derive(Clone, Eq, PartialEq)]
pub struct ValidatedRt0OrdinaryLogContext {
    registration_id: String,
    run_id: String,
    run_ordinal: u64,
    logging_contract_id: String,
    logging_contract_sha256: String,
    limits: ActivationLimits,
    maximum_sources: u64,
    maximum_continuity_generation: u64,
    maximum_local_retention_seconds: u64,
    maximum_event_count: u64,
}

impl ValidatedRt0OrdinaryLogContext {
    #[must_use]
    pub fn registration_id(&self) -> &str {
        &self.registration_id
    }

    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    #[must_use]
    pub const fn run_ordinal(&self) -> u64 {
        self.run_ordinal
    }

    #[must_use]
    pub const fn maximum_event_count(&self) -> u64 {
        self.maximum_event_count
    }

    #[must_use]
    pub const fn maximum_local_retention_seconds(&self) -> u64 {
        self.maximum_local_retention_seconds
    }

    /// This context never carries or constructs provider-contact authority.
    #[must_use]
    pub const fn provider_construction_enabled(&self) -> bool {
        false
    }

    /// Preparing or using this context performs no provider contact.
    #[must_use]
    pub const fn provider_contacted(&self) -> bool {
        false
    }

    /// Ordinary-log sink failures and terminal states cannot be retried through
    /// the same emitter.
    #[must_use]
    pub const fn automatic_retry_permitted(&self) -> bool {
        false
    }
}

/// Prepares the redaction-only context from one exact activation/control pair.
/// `run_ordinal` is converted to a fixed safe run ID; callers cannot inject a
/// free-form run identifier.
pub fn prepare_rt0_ordinary_log_context(
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    run_ordinal: u64,
) -> Result<ValidatedRt0OrdinaryLogContext, Rt0OrdinaryLogError> {
    if run_ordinal == 0 {
        return Err(Rt0OrdinaryLogError::InvalidRunOrdinal);
    }
    let activation_record = activation.record();
    let control_record = control.record();
    let activation_hash = activation.canonical_sha256().to_hex();
    if control_record.activation_registration_id != activation.registration_id()
        || control_record.activation_sha256 != activation_hash
        || control_record.logging_contract != activation_record.operations.logging_contract
        || control_record.provider_construction_enabled
        || control_record.automatic_retry_permitted
        || control_record.same_activation_reuse_permitted
        || control_record.in_place_scope_change_permitted
        || !activation_record.operations.redacted_logging_required
        || activation_record.operations.raw_payload_logging_permitted
        || activation_record.operations.credential_logging_permitted
        || activation_record
            .operations
            .restricted_metadata_logging_permitted
        || activation_record.operations.local_path_logging_permitted
        || activation_record
            .retention
            .unregistered_sync_or_upload_permitted
        || activation_record.retention.maximum_local_retention_seconds == 0
        || activation_record.retention.maximum_local_retention_seconds
            > MAX_RT0_ORDINARY_LOG_RETENTION_SECONDS
    {
        return Err(Rt0OrdinaryLogError::ContextMismatch);
    }
    let maximum_event_count = activation_record
        .limits
        .maximum_records
        .checked_add(2)
        .ok_or(Rt0OrdinaryLogError::ArithmeticOverflow)?;
    if maximum_event_count > MAX_RT0_ORDINARY_LOG_EVENTS {
        return Err(Rt0OrdinaryLogError::ContextMismatch);
    }
    let maximum_continuity_generation = activation_record
        .limits
        .maximum_exposure_events
        .checked_add(activation_record.limits.maximum_reconnects)
        .and_then(|value| value.checked_add(1))
        .ok_or(Rt0OrdinaryLogError::ArithmeticOverflow)?;
    Ok(ValidatedRt0OrdinaryLogContext {
        registration_id: control_record.control_registration_id.clone(),
        run_id: format!("rt0-run-{run_ordinal:020}"),
        run_ordinal,
        logging_contract_id: control_record.logging_contract.id.clone(),
        logging_contract_sha256: control_record.logging_contract.sha256.clone(),
        limits: activation_record.limits.clone(),
        maximum_sources: activation_record.feed.maximum_sources,
        maximum_continuity_generation,
        maximum_local_retention_seconds: activation_record
            .retention
            .maximum_local_retention_seconds,
        maximum_event_count,
    })
}

/// Opaque registration presented by an application sink. All policy booleans
/// are fixed by construction rather than caller supplied.
#[derive(Clone, Eq, PartialEq)]
pub struct ValidatedRt0OrdinaryLogSinkRegistration {
    registration_id: String,
    run_id: String,
    logging_contract_id: String,
    logging_contract_sha256: String,
    maximum_local_retention_seconds: u64,
}

impl ValidatedRt0OrdinaryLogSinkRegistration {
    #[must_use]
    pub fn registration_id(&self) -> &str {
        &self.registration_id
    }

    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    #[must_use]
    pub const fn structured_only(&self) -> bool {
        true
    }

    #[must_use]
    pub const fn redacted_logging_required(&self) -> bool {
        true
    }

    #[must_use]
    pub const fn local_only(&self) -> bool {
        true
    }

    #[must_use]
    pub const fn automatic_upload(&self) -> bool {
        false
    }

    #[must_use]
    pub const fn maximum_local_retention_seconds(&self) -> u64 {
        self.maximum_local_retention_seconds
    }

    fn matches_context(&self, context: &ValidatedRt0OrdinaryLogContext) -> bool {
        self.registration_id == context.registration_id
            && self.run_id == context.run_id
            && self.logging_contract_id == context.logging_contract_id
            && self.logging_contract_sha256 == context.logging_contract_sha256
            && self.maximum_local_retention_seconds > 0
            && self.maximum_local_retention_seconds <= context.maximum_local_retention_seconds
            && self.maximum_local_retention_seconds <= MAX_RT0_ORDINARY_LOG_RETENTION_SECONDS
    }
}

/// Creates a local-only, structured, no-upload sink registration. The token is
/// a configuration boundary, not proof that an external host actually deletes
/// a log within the declared ceiling.
pub fn prepare_rt0_ordinary_log_sink_registration(
    context: &ValidatedRt0OrdinaryLogContext,
    maximum_local_retention_seconds: u64,
) -> Result<ValidatedRt0OrdinaryLogSinkRegistration, Rt0OrdinaryLogError> {
    if maximum_local_retention_seconds == 0
        || maximum_local_retention_seconds > context.maximum_local_retention_seconds
        || maximum_local_retention_seconds > MAX_RT0_ORDINARY_LOG_RETENTION_SECONDS
    {
        return Err(Rt0OrdinaryLogError::InvalidRetentionCeiling {
            observed: maximum_local_retention_seconds,
            maximum: context.maximum_local_retention_seconds,
        });
    }
    Ok(ValidatedRt0OrdinaryLogSinkRegistration {
        registration_id: context.registration_id.clone(),
        run_id: context.run_id.clone(),
        logging_contract_id: context.logging_contract_id.clone(),
        logging_contract_sha256: context.logging_contract_sha256.clone(),
        maximum_local_retention_seconds,
    })
}

/// Content-free application sink failure. Implementations must map platform
/// errors into one of these categories and must not attach source text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rt0OrdinaryLogSinkFailure {
    Unavailable,
    RegistrationMismatch,
    SequenceMismatch,
    CapacityExceeded,
    WriteFailed,
    FlushFailed,
    RetentionUnavailable,
}

/// Application boundary for canonical ordinary-log records.
pub trait Rt0OrdinaryLogSink {
    fn registration(&self) -> &ValidatedRt0OrdinaryLogSinkRegistration;

    fn emit(
        &mut self,
        event: &ValidatedRt0OrdinaryLogEvent,
    ) -> Result<(), Rt0OrdinaryLogSinkFailure>;
}

/// Emitter lifecycle. `StopRequired` still permits exactly one matching
/// terminal event; `SinkFailed` cannot safely emit anything further.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rt0OrdinaryLogState {
    AwaitingStart,
    Active,
    StopRequired,
    Terminal,
    SinkFailed,
}

/// Value-only emitter accounting suitable for final-result cross-checking.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rt0OrdinaryLogStatus {
    pub state: Rt0OrdinaryLogState,
    pub attempted_events: u64,
    pub emitted_events: u64,
    pub emitted_bytes_with_delimiters: u64,
    pub required_stop_reason: Option<Rt0StopReason>,
}

/// One no-retry ordinary-log emitter.
pub struct Rt0OrdinaryLogEmitter<S> {
    context: ValidatedRt0OrdinaryLogContext,
    sink: S,
    state: Rt0OrdinaryLogState,
    attempted_events: u64,
    emitted_events: u64,
    emitted_bytes_with_delimiters: u64,
    required_stop_reason: Option<Rt0StopReason>,
}

impl<S: Rt0OrdinaryLogSink> Rt0OrdinaryLogEmitter<S> {
    pub fn new(
        context: ValidatedRt0OrdinaryLogContext,
        sink: S,
    ) -> Result<Self, Rt0OrdinaryLogError> {
        if !sink.registration().matches_context(&context) {
            return Err(Rt0OrdinaryLogError::SinkRegistrationMismatch);
        }
        Ok(Self {
            context,
            sink,
            state: Rt0OrdinaryLogState::AwaitingStart,
            attempted_events: 0,
            emitted_events: 0,
            emitted_bytes_with_delimiters: 0,
            required_stop_reason: None,
        })
    }

    /// Emits one validated event. A failed sink attempt consumes its ordinal,
    /// enters `SinkFailed`, and can never be retried through this emitter.
    pub fn emit(
        &mut self,
        observation: Rt0OrdinaryLogObservation,
    ) -> Result<ValidatedRt0OrdinaryLogEvent, Rt0OrdinaryLogError> {
        self.validate_transition(observation)?;
        if !self.sink.registration().matches_context(&self.context) {
            self.state = Rt0OrdinaryLogState::SinkFailed;
            return Err(Rt0OrdinaryLogError::SinkRegistrationMismatch);
        }
        if let Err(error) = validate_observation(observation, &self.context) {
            self.require_stop(Rt0StopReason::RegisteredLimitReached);
            return Err(error);
        }
        let event_ordinal = self
            .attempted_events
            .checked_add(1)
            .ok_or(Rt0OrdinaryLogError::ArithmeticOverflow)?;
        if event_ordinal > self.context.maximum_event_count {
            self.require_stop(Rt0StopReason::RegisteredLimitReached);
            return Err(Rt0OrdinaryLogError::EventBudgetExhausted);
        }
        if !observation.is_terminal() && event_ordinal >= self.context.maximum_event_count {
            self.require_stop(Rt0StopReason::RegisteredLimitReached);
            return Err(Rt0OrdinaryLogError::EventBudgetExhausted);
        }
        let event = match build_event(&self.context, event_ordinal, observation) {
            Ok(event) => event,
            Err(error) => {
                self.require_stop(Rt0StopReason::PrecontactValidationFailure);
                return Err(error);
            }
        };
        let event_bytes_with_delimiter = u64::try_from(event.canonical_bytes.len())
            .map_err(|_| Rt0OrdinaryLogError::ArithmeticOverflow)?
            .checked_add(1)
            .ok_or(Rt0OrdinaryLogError::ArithmeticOverflow)?;
        let next_total = self
            .emitted_bytes_with_delimiters
            .checked_add(event_bytes_with_delimiter)
            .ok_or(Rt0OrdinaryLogError::ArithmeticOverflow)?;
        let reserved_total = if observation.is_terminal() {
            next_total
        } else {
            next_total
                .checked_add(
                    u64::try_from(MAX_RT0_ORDINARY_LOG_EVENT_BYTES)
                        .map_err(|_| Rt0OrdinaryLogError::ArithmeticOverflow)?
                        .saturating_add(1),
                )
                .ok_or(Rt0OrdinaryLogError::ArithmeticOverflow)?
        };
        if reserved_total > MAX_RT0_ORDINARY_LOG_TOTAL_BYTES {
            self.require_stop(Rt0StopReason::RegisteredLimitReached);
            return Err(Rt0OrdinaryLogError::ByteBudgetExhausted);
        }

        self.attempted_events = event_ordinal;
        if let Err(category) = self.sink.emit(&event) {
            self.state = Rt0OrdinaryLogState::SinkFailed;
            return Err(Rt0OrdinaryLogError::SinkFailure {
                category,
                event_ordinal,
            });
        }
        self.emitted_events = self
            .emitted_events
            .checked_add(1)
            .ok_or(Rt0OrdinaryLogError::ArithmeticOverflow)?;
        self.emitted_bytes_with_delimiters = next_total;
        self.state = match observation {
            Rt0OrdinaryLogObservation::RunStarted => Rt0OrdinaryLogState::Active,
            Rt0OrdinaryLogObservation::RunStopped { .. } => Rt0OrdinaryLogState::Terminal,
            _ => self.state,
        };
        if self.state == Rt0OrdinaryLogState::Terminal {
            self.required_stop_reason = None;
        }
        Ok(event)
    }

    #[must_use]
    pub const fn context(&self) -> &ValidatedRt0OrdinaryLogContext {
        &self.context
    }

    #[must_use]
    pub const fn status(&self) -> Rt0OrdinaryLogStatus {
        Rt0OrdinaryLogStatus {
            state: self.state,
            attempted_events: self.attempted_events,
            emitted_events: self.emitted_events,
            emitted_bytes_with_delimiters: self.emitted_bytes_with_delimiters,
            required_stop_reason: self.required_stop_reason,
        }
    }

    #[must_use]
    pub const fn provider_contacted(&self) -> bool {
        false
    }

    #[must_use]
    pub fn into_sink(self) -> S {
        self.sink
    }

    fn validate_transition(
        &mut self,
        observation: Rt0OrdinaryLogObservation,
    ) -> Result<(), Rt0OrdinaryLogError> {
        match self.state {
            Rt0OrdinaryLogState::AwaitingStart
                if matches!(observation, Rt0OrdinaryLogObservation::RunStarted) =>
            {
                Ok(())
            }
            Rt0OrdinaryLogState::Active
                if !matches!(observation, Rt0OrdinaryLogObservation::RunStarted) =>
            {
                Ok(())
            }
            Rt0OrdinaryLogState::StopRequired => match observation {
                Rt0OrdinaryLogObservation::RunStopped { reason }
                    if Some(reason) == self.required_stop_reason =>
                {
                    Ok(())
                }
                Rt0OrdinaryLogObservation::RunStopped { .. } => {
                    Err(Rt0OrdinaryLogError::StopReasonMismatch)
                }
                _ => Err(Rt0OrdinaryLogError::StopRequired),
            },
            Rt0OrdinaryLogState::Terminal | Rt0OrdinaryLogState::SinkFailed => {
                Err(Rt0OrdinaryLogError::EmitterTerminal)
            }
            _ => {
                self.require_stop(Rt0StopReason::PrecontactValidationFailure);
                Err(Rt0OrdinaryLogError::SequenceViolation)
            }
        }
    }

    fn require_stop(&mut self, reason: Rt0StopReason) {
        if matches!(
            self.state,
            Rt0OrdinaryLogState::AwaitingStart | Rt0OrdinaryLogState::Active
        ) {
            self.state = Rt0OrdinaryLogState::StopRequired;
            self.required_stop_reason = Some(reason);
        }
    }
}

/// Verifies one untrusted canonical record against an exact prepared context.
/// Line delimiters are transport framing and must be removed by the caller.
pub fn verify_rt0_ordinary_log_event_bytes(
    bytes: &[u8],
    context: &ValidatedRt0OrdinaryLogContext,
) -> Result<ValidatedRt0OrdinaryLogEvent, Rt0OrdinaryLogError> {
    if bytes.is_empty() {
        return Err(Rt0OrdinaryLogError::Empty);
    }
    if bytes.len() > MAX_RT0_ORDINARY_LOG_EVENT_BYTES {
        return Err(Rt0OrdinaryLogError::TooLarge {
            observed: bytes.len(),
            maximum: MAX_RT0_ORDINARY_LOG_EVENT_BYTES,
        });
    }
    let record: Rt0OrdinaryLogEventRecord =
        serde_json::from_slice(bytes).map_err(|_| Rt0OrdinaryLogError::Malformed)?;
    validate_event_record(&record, context)?;
    let canonical_bytes =
        serde_json::to_vec(&record).map_err(|_| Rt0OrdinaryLogError::SerializationFailure)?;
    if canonical_bytes != bytes {
        return Err(Rt0OrdinaryLogError::NonCanonical);
    }
    Ok(ValidatedRt0OrdinaryLogEvent {
        record,
        canonical_bytes,
    })
}

fn build_event(
    context: &ValidatedRt0OrdinaryLogContext,
    event_ordinal: u64,
    observation: Rt0OrdinaryLogObservation,
) -> Result<ValidatedRt0OrdinaryLogEvent, Rt0OrdinaryLogError> {
    let (
        schema_id,
        bounded_count_or_size,
        clock_health_enum,
        continuity_generation,
        failure_category_enum,
        stop_reason_enum,
    ) = match observation {
        Rt0OrdinaryLogObservation::RunStarted => (
            Rt0OrdinaryLogSchemaId::RunStarted,
            None,
            None,
            None,
            None,
            None,
        ),
        Rt0OrdinaryLogObservation::Bounded { measure, value } => {
            (measure.schema_id(), Some(value), None, None, None, None)
        }
        Rt0OrdinaryLogObservation::ClockHealth {
            health,
            continuity_generation,
        } => (
            Rt0OrdinaryLogSchemaId::ClockHealth,
            None,
            Some(health),
            Some(continuity_generation),
            None,
            None,
        ),
        Rt0OrdinaryLogObservation::ContinuityGeneration {
            continuity_generation,
        } => (
            Rt0OrdinaryLogSchemaId::ContinuityGeneration,
            None,
            None,
            Some(continuity_generation),
            None,
            None,
        ),
        Rt0OrdinaryLogObservation::RunStopped { reason } => (
            Rt0OrdinaryLogSchemaId::RunStopped,
            None,
            None,
            None,
            failure_category(reason),
            Some(reason),
        ),
    };
    let record = Rt0OrdinaryLogEventRecord {
        schema_id,
        registration_id: context.registration_id.clone(),
        run_id: context.run_id.clone(),
        event_ordinal,
        bounded_count_or_size,
        clock_health_enum,
        continuity_generation,
        failure_category_enum,
        stop_reason_enum,
    };
    validate_event_record(&record, context)?;
    let canonical_bytes =
        serde_json::to_vec(&record).map_err(|_| Rt0OrdinaryLogError::SerializationFailure)?;
    if canonical_bytes.len() > MAX_RT0_ORDINARY_LOG_EVENT_BYTES {
        return Err(Rt0OrdinaryLogError::TooLarge {
            observed: canonical_bytes.len(),
            maximum: MAX_RT0_ORDINARY_LOG_EVENT_BYTES,
        });
    }
    Ok(ValidatedRt0OrdinaryLogEvent {
        record,
        canonical_bytes,
    })
}

fn validate_event_record(
    record: &Rt0OrdinaryLogEventRecord,
    context: &ValidatedRt0OrdinaryLogContext,
) -> Result<(), Rt0OrdinaryLogError> {
    if record.registration_id != context.registration_id || record.run_id != context.run_id {
        return Err(Rt0OrdinaryLogError::IdentifierMismatch);
    }
    if record.event_ordinal == 0 || record.event_ordinal > context.maximum_event_count {
        return Err(Rt0OrdinaryLogError::OrdinalOutOfRange);
    }
    let shape_is_valid = match record.schema_id {
        Rt0OrdinaryLogSchemaId::RunStarted => {
            record.bounded_count_or_size.is_none()
                && record.clock_health_enum.is_none()
                && record.continuity_generation.is_none()
                && record.failure_category_enum.is_none()
                && record.stop_reason_enum.is_none()
        }
        Rt0OrdinaryLogSchemaId::ClockHealth => {
            record.bounded_count_or_size.is_none()
                && record.clock_health_enum.is_some()
                && record.continuity_generation.is_some()
                && record.failure_category_enum.is_none()
                && record.stop_reason_enum.is_none()
        }
        Rt0OrdinaryLogSchemaId::ContinuityGeneration => {
            record.bounded_count_or_size.is_none()
                && record.clock_health_enum.is_none()
                && record.continuity_generation.is_some()
                && record.failure_category_enum.is_none()
                && record.stop_reason_enum.is_none()
        }
        Rt0OrdinaryLogSchemaId::RunStopped => {
            record.bounded_count_or_size.is_none()
                && record.clock_health_enum.is_none()
                && record.continuity_generation.is_none()
                && record.stop_reason_enum.is_some()
                && record
                    .stop_reason_enum
                    .is_some_and(|reason| record.failure_category_enum == failure_category(reason))
        }
        schema_id => {
            record.bounded_count_or_size.is_some()
                && record.clock_health_enum.is_none()
                && record.continuity_generation.is_none()
                && record.failure_category_enum.is_none()
                && record.stop_reason_enum.is_none()
                && bounded_measure(schema_id).is_some()
        }
    };
    if !shape_is_valid {
        return Err(Rt0OrdinaryLogError::InvalidShape);
    }
    if let (Some(measure), Some(value)) = (
        bounded_measure(record.schema_id),
        record.bounded_count_or_size,
    ) {
        validate_bounded_value(measure, value, context)?;
    }
    if let Some(generation) = record.continuity_generation {
        validate_continuity_generation(generation, context)?;
    }
    Ok(())
}

fn validate_observation(
    observation: Rt0OrdinaryLogObservation,
    context: &ValidatedRt0OrdinaryLogContext,
) -> Result<(), Rt0OrdinaryLogError> {
    match observation {
        Rt0OrdinaryLogObservation::Bounded { measure, value } => {
            validate_bounded_value(measure, value, context)
        }
        Rt0OrdinaryLogObservation::ClockHealth {
            continuity_generation,
            ..
        }
        | Rt0OrdinaryLogObservation::ContinuityGeneration {
            continuity_generation,
        } => validate_continuity_generation(continuity_generation, context),
        Rt0OrdinaryLogObservation::RunStarted | Rt0OrdinaryLogObservation::RunStopped { .. } => {
            Ok(())
        }
    }
}

fn validate_bounded_value(
    measure: Rt0OrdinaryLogMeasure,
    value: u64,
    context: &ValidatedRt0OrdinaryLogContext,
) -> Result<(), Rt0OrdinaryLogError> {
    let limits = &context.limits;
    let maximum = match measure {
        Rt0OrdinaryLogMeasure::Records => limits.maximum_records,
        Rt0OrdinaryLogMeasure::OriginalPayloadBytes => limits.maximum_original_payload_bytes,
        Rt0OrdinaryLogMeasure::FinalizedBytes => limits.maximum_finalized_bytes,
        Rt0OrdinaryLogMeasure::TemporaryBytes => limits.maximum_temporary_bytes,
        Rt0OrdinaryLogMeasure::FinalizedFiles => limits.maximum_file_count,
        Rt0OrdinaryLogMeasure::PayloadBytes => limits.maximum_payload_bytes,
        Rt0OrdinaryLogMeasure::InFlightRecords => limits.maximum_in_flight_records,
        Rt0OrdinaryLogMeasure::PriorityQueueDepth => limits.priority_queue_capacity,
        Rt0OrdinaryLogMeasure::PersistenceQueueDepth => limits.persistence_queue_capacity,
        Rt0OrdinaryLogMeasure::ExposureEvents => limits.maximum_exposure_events,
        Rt0OrdinaryLogMeasure::ExposureObjectBytes => limits.maximum_exposure_object_bytes,
        Rt0OrdinaryLogMeasure::Reconnects => limits.maximum_reconnects,
        Rt0OrdinaryLogMeasure::Retries => limits.maximum_retries,
        Rt0OrdinaryLogMeasure::StagingBytes => limits.maximum_staging_bytes,
        Rt0OrdinaryLogMeasure::RequestedStreams => context.maximum_sources,
    };
    if value > maximum {
        return Err(Rt0OrdinaryLogError::BoundedValueExceeded {
            measure,
            observed: value,
            maximum,
        });
    }
    Ok(())
}

fn validate_continuity_generation(
    generation: u64,
    context: &ValidatedRt0OrdinaryLogContext,
) -> Result<(), Rt0OrdinaryLogError> {
    if generation > context.maximum_continuity_generation {
        return Err(Rt0OrdinaryLogError::ContinuityGenerationExceeded {
            observed: generation,
            maximum: context.maximum_continuity_generation,
        });
    }
    Ok(())
}

const fn bounded_measure(schema_id: Rt0OrdinaryLogSchemaId) -> Option<Rt0OrdinaryLogMeasure> {
    match schema_id {
        Rt0OrdinaryLogSchemaId::Records => Some(Rt0OrdinaryLogMeasure::Records),
        Rt0OrdinaryLogSchemaId::OriginalPayloadBytes => {
            Some(Rt0OrdinaryLogMeasure::OriginalPayloadBytes)
        }
        Rt0OrdinaryLogSchemaId::FinalizedBytes => Some(Rt0OrdinaryLogMeasure::FinalizedBytes),
        Rt0OrdinaryLogSchemaId::TemporaryBytes => Some(Rt0OrdinaryLogMeasure::TemporaryBytes),
        Rt0OrdinaryLogSchemaId::FinalizedFiles => Some(Rt0OrdinaryLogMeasure::FinalizedFiles),
        Rt0OrdinaryLogSchemaId::PayloadBytes => Some(Rt0OrdinaryLogMeasure::PayloadBytes),
        Rt0OrdinaryLogSchemaId::InFlightRecords => Some(Rt0OrdinaryLogMeasure::InFlightRecords),
        Rt0OrdinaryLogSchemaId::PriorityQueueDepth => {
            Some(Rt0OrdinaryLogMeasure::PriorityQueueDepth)
        }
        Rt0OrdinaryLogSchemaId::PersistenceQueueDepth => {
            Some(Rt0OrdinaryLogMeasure::PersistenceQueueDepth)
        }
        Rt0OrdinaryLogSchemaId::ExposureEvents => Some(Rt0OrdinaryLogMeasure::ExposureEvents),
        Rt0OrdinaryLogSchemaId::ExposureObjectBytes => {
            Some(Rt0OrdinaryLogMeasure::ExposureObjectBytes)
        }
        Rt0OrdinaryLogSchemaId::Reconnects => Some(Rt0OrdinaryLogMeasure::Reconnects),
        Rt0OrdinaryLogSchemaId::Retries => Some(Rt0OrdinaryLogMeasure::Retries),
        Rt0OrdinaryLogSchemaId::StagingBytes => Some(Rt0OrdinaryLogMeasure::StagingBytes),
        Rt0OrdinaryLogSchemaId::RequestedStreams => Some(Rt0OrdinaryLogMeasure::RequestedStreams),
        Rt0OrdinaryLogSchemaId::RunStarted
        | Rt0OrdinaryLogSchemaId::ClockHealth
        | Rt0OrdinaryLogSchemaId::ContinuityGeneration
        | Rt0OrdinaryLogSchemaId::RunStopped => None,
    }
}

const fn failure_category(reason: Rt0StopReason) -> Option<Rt0OrdinaryLogFailureCategory> {
    match reason {
        Rt0StopReason::CompletedSingleRun => None,
        Rt0StopReason::TermsOrRightsChange => {
            Some(Rt0OrdinaryLogFailureCategory::TermsOrRightsChange)
        }
        Rt0StopReason::EndpointOrSelectorMismatch => {
            Some(Rt0OrdinaryLogFailureCategory::EndpointOrSelectorMismatch)
        }
        Rt0StopReason::ClockInvalid => Some(Rt0OrdinaryLogFailureCategory::ClockInvalid),
        Rt0StopReason::RegisteredLimitReached => {
            Some(Rt0OrdinaryLogFailureCategory::RegisteredLimitReached)
        }
        Rt0StopReason::FramingOrIntegrityFailure => {
            Some(Rt0OrdinaryLogFailureCategory::FramingOrIntegrityFailure)
        }
        Rt0StopReason::CredentialPayloadOrPathLeak => {
            Some(Rt0OrdinaryLogFailureCategory::CredentialPayloadOrPathLeak)
        }
        Rt0StopReason::ProviderStopOrRateLimit => {
            Some(Rt0OrdinaryLogFailureCategory::ProviderStopOrRateLimit)
        }
        Rt0StopReason::AccountingOrFinalizationFailure => {
            Some(Rt0OrdinaryLogFailureCategory::AccountingOrFinalizationFailure)
        }
        Rt0StopReason::PrecontactValidationFailure => {
            Some(Rt0OrdinaryLogFailureCategory::PrecontactValidationFailure)
        }
    }
}

/// Redacted construction, parser, sequencing, or sink failure.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum Rt0OrdinaryLogError {
    #[error("RT0 ordinary-log activation/control context does not match")]
    ContextMismatch,
    #[error("RT0 ordinary-log run ordinal must be nonzero")]
    InvalidRunOrdinal,
    #[error("RT0 ordinary-log retention ceiling {observed} exceeds {maximum} seconds")]
    InvalidRetentionCeiling { observed: u64, maximum: u64 },
    #[error("RT0 ordinary-log sink registration does not match the prepared context")]
    SinkRegistrationMismatch,
    #[error("RT0 ordinary-log event is empty")]
    Empty,
    #[error("RT0 ordinary-log event has {observed} bytes, exceeding {maximum}")]
    TooLarge { observed: usize, maximum: usize },
    #[error("RT0 ordinary-log event is malformed")]
    Malformed,
    #[error("RT0 ordinary-log event is not canonical JSON")]
    NonCanonical,
    #[error("RT0 ordinary-log event identifier binding does not match")]
    IdentifierMismatch,
    #[error("RT0 ordinary-log event has an invalid allow-listed field shape")]
    InvalidShape,
    #[error("RT0 ordinary-log event ordinal is outside the registered range")]
    OrdinalOutOfRange,
    #[error("RT0 ordinary-log bounded value exceeds its registered ceiling")]
    BoundedValueExceeded {
        measure: Rt0OrdinaryLogMeasure,
        observed: u64,
        maximum: u64,
    },
    #[error("RT0 ordinary-log continuity generation {observed} exceeds {maximum}")]
    ContinuityGenerationExceeded { observed: u64, maximum: u64 },
    #[error("RT0 ordinary-log serialization failed")]
    SerializationFailure,
    #[error("RT0 ordinary-log event violates emitter sequence")]
    SequenceViolation,
    #[error("RT0 ordinary-log emitter requires its registered terminal stop")]
    StopRequired,
    #[error("RT0 ordinary-log terminal reason does not match the required stop")]
    StopReasonMismatch,
    #[error("RT0 ordinary-log event budget is exhausted")]
    EventBudgetExhausted,
    #[error("RT0 ordinary-log byte budget is exhausted")]
    ByteBudgetExhausted,
    #[error("RT0 ordinary-log sink failed at event ordinal {event_ordinal}")]
    SinkFailure {
        category: Rt0OrdinaryLogSinkFailure,
        event_ordinal: u64,
    },
    #[error("RT0 ordinary-log emitter is terminal and cannot retry")]
    EmitterTerminal,
    #[error("RT0 ordinary-log accounting overflowed")]
    ArithmeticOverflow,
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, error::Error};

    use eew_capture::CAPTURE_COMPRESSION_PROFILE_V2;

    use super::*;
    use crate::{
        ActivationEvidenceReference, ActivationGate, MAX_RT0_CONTROL_ARTIFACT_BYTES,
        RT0_CONTROL_READER_SCHEMA, RT0_CONTROL_REGISTRATION_SCHEMA,
        RT0_DELETION_INTENT_FILE_SUFFIX, RT0_DELETION_INTENT_SCHEMA,
        RT0_DELETION_REGISTRATION_FILE_SUFFIX, RT0_DELETION_REGISTRATION_SCHEMA,
        RT0_METRICS_SCHEMA, RT0_RESULT_REVISION_FILE_SUFFIX, RT0_RESULT_SCHEMA,
        RT0_RETENTION_TOMBSTONE_FILE_SUFFIX, RT0_RETENTION_TOMBSTONE_SCHEMA, RT0_REVOCATION_SCHEMA,
        RawCaptureActivation, Rt0ClaimLimits, Rt0ControlRegistration,
        prepare_rt0_control_registration, verify_raw_capture_activation_bytes,
    };

    const ATTRIBUTION: &str =
        "Data source: EPOS-France FR network, DOI 10.15778/RESIF.FR, licensed CC BY 4.0.";

    struct RecordingSink {
        registration: ValidatedRt0OrdinaryLogSinkRegistration,
        events: Vec<Vec<u8>>,
        fail_at: Option<u64>,
    }

    impl Rt0OrdinaryLogSink for RecordingSink {
        fn registration(&self) -> &ValidatedRt0OrdinaryLogSinkRegistration {
            &self.registration
        }

        fn emit(
            &mut self,
            event: &ValidatedRt0OrdinaryLogEvent,
        ) -> Result<(), Rt0OrdinaryLogSinkFailure> {
            let ordinal = u64::try_from(self.events.len())
                .map_err(|_| Rt0OrdinaryLogSinkFailure::CapacityExceeded)?
                .saturating_add(1);
            if self.fail_at == Some(ordinal) {
                return Err(Rt0OrdinaryLogSinkFailure::WriteFailed);
            }
            self.events.push(event.canonical_bytes().to_vec());
            Ok(())
        }
    }

    fn repeated_hash(byte: char) -> String {
        std::iter::repeat_n(byte, 64).collect()
    }

    fn activation_and_control() -> Result<
        (
            ValidatedRawCaptureActivation,
            ValidatedRt0ControlRegistration,
        ),
        Box<dyn Error>,
    > {
        let mut activation_record: RawCaptureActivation = serde_json::from_slice(include_bytes!(
            "../../../fuzz/corpus/raw_capture_activation/valid-activation"
        ))?;
        activation_record.rights.attribution_text = ATTRIBUTION.to_owned();
        activation_record.formats.compression = CAPTURE_COMPRESSION_PROFILE_V2.to_owned();
        activation_record.limits.maximum_file_count = 64;
        activation_record.limits.available_bytes = 192 * 1_024 * 1_024;
        activation_record.host.available_bytes = 192 * 1_024 * 1_024;
        activation_record
            .gate_decisions
            .iter_mut()
            .find(|decision| decision.gate == ActivationGate::G01)
            .ok_or("missing G01")?
            .evidence
            .insert(
                0,
                ActivationEvidenceReference {
                    id: "adr0065-rights-retention-policy".to_owned(),
                    sha256: repeated_hash('9'),
                },
            );
        let activation =
            verify_raw_capture_activation_bytes(&serde_json::to_vec(&activation_record)?)?;
        let record = activation.record();
        let control = prepare_rt0_control_registration(
            Rt0ControlRegistration {
                schema_version: RT0_CONTROL_REGISTRATION_SCHEMA.to_owned(),
                control_registration_id: "rt0-fr-0001-control".to_owned(),
                activation_registration_id: activation.registration_id().to_owned(),
                activation_sha256: activation.canonical_sha256().to_hex(),
                frozen_utc_unix_nanos: record.identity.frozen_utc_unix_nanos + 1,
                rights_retention_policy: record.gate_decisions[0].evidence[0].clone(),
                metrics_contract: record.operations.metrics_contract.clone(),
                logging_contract: record.operations.logging_contract.clone(),
                incident_procedure: record.operations.incident_procedure.clone(),
                revocation_procedure: record.operations.revocation_procedure.clone(),
                deletion_procedure: record.retention.deletion_procedure.clone(),
                output_root_identity_sha256: record.operations.output_root_identity_sha256.clone(),
                retention_root_identity_sha256: repeated_hash('8'),
                result_schema: RT0_RESULT_SCHEMA.to_owned(),
                metrics_schema: RT0_METRICS_SCHEMA.to_owned(),
                revocation_schema: RT0_REVOCATION_SCHEMA.to_owned(),
                deletion_registration_schema: RT0_DELETION_REGISTRATION_SCHEMA.to_owned(),
                deletion_intent_schema: RT0_DELETION_INTENT_SCHEMA.to_owned(),
                tombstone_schema: RT0_RETENTION_TOMBSTONE_SCHEMA.to_owned(),
                reader_schema: RT0_CONTROL_READER_SCHEMA.to_owned(),
                machine_result_file_name: record.operations.machine_report_file_name.clone(),
                human_result_file_name: record.operations.human_report_file_name.clone(),
                revocation_file_name: "rt0-revocation.json".to_owned(),
                result_revision_file_suffix: RT0_RESULT_REVISION_FILE_SUFFIX.to_owned(),
                deletion_registration_file_suffix: RT0_DELETION_REGISTRATION_FILE_SUFFIX.to_owned(),
                deletion_intent_file_suffix: RT0_DELETION_INTENT_FILE_SUFFIX.to_owned(),
                tombstone_file_suffix: RT0_RETENTION_TOMBSTONE_FILE_SUFFIX.to_owned(),
                maximum_artifact_bytes: u64::try_from(MAX_RT0_CONTROL_ARTIFACT_BYTES)?,
                manual_deletion_required: true,
                automatic_retry_permitted: false,
                same_activation_reuse_permitted: false,
                in_place_scope_change_permitted: false,
                provider_construction_enabled: false,
                claims: Rt0ClaimLimits::conservative(),
            },
            &activation,
        )?;
        Ok((activation, control))
    }

    fn context_and_registration() -> Result<
        (
            ValidatedRt0OrdinaryLogContext,
            ValidatedRt0OrdinaryLogSinkRegistration,
        ),
        Box<dyn Error>,
    > {
        let (activation, control) = activation_and_control()?;
        let context = prepare_rt0_ordinary_log_context(&activation, &control, 7)?;
        let registration = prepare_rt0_ordinary_log_sink_registration(
            &context,
            context.maximum_local_retention_seconds(),
        )?;
        Ok((context, registration))
    }

    fn recording_sink(registration: ValidatedRt0OrdinaryLogSinkRegistration) -> RecordingSink {
        RecordingSink {
            registration,
            events: Vec::new(),
            fail_at: None,
        }
    }

    #[test]
    fn context_and_sink_registration_are_narrow_and_authority_free() -> Result<(), Box<dyn Error>> {
        let (activation, control) = activation_and_control()?;
        assert!(matches!(
            prepare_rt0_ordinary_log_context(&activation, &control, 0),
            Err(Rt0OrdinaryLogError::InvalidRunOrdinal)
        ));
        let context = prepare_rt0_ordinary_log_context(&activation, &control, 7)?;
        assert_eq!(context.registration_id(), "rt0-fr-0001-control");
        assert_eq!(context.run_id(), "rt0-run-00000000000000000007");
        assert_eq!(context.run_ordinal(), 7);
        assert!(!context.provider_construction_enabled());
        assert!(!context.provider_contacted());
        assert!(!context.automatic_retry_permitted());
        assert!(context.maximum_event_count() <= MAX_RT0_ORDINARY_LOG_EVENTS);

        let registration = prepare_rt0_ordinary_log_sink_registration(
            &context,
            context.maximum_local_retention_seconds(),
        )?;
        assert_eq!(registration.registration_id(), context.registration_id());
        assert!(registration.structured_only());
        assert!(registration.redacted_logging_required());
        assert!(registration.local_only());
        assert!(!registration.automatic_upload());
        assert!(matches!(
            prepare_rt0_ordinary_log_sink_registration(&context, 0),
            Err(Rt0OrdinaryLogError::InvalidRetentionCeiling { .. })
        ));
        assert!(matches!(
            prepare_rt0_ordinary_log_sink_registration(
                &context,
                context.maximum_local_retention_seconds() + 1
            ),
            Err(Rt0OrdinaryLogError::InvalidRetentionCeiling { .. })
        ));
        Ok(())
    }

    #[test]
    fn emitter_writes_only_allowlisted_canonical_fields() -> Result<(), Box<dyn Error>> {
        let (context, registration) = context_and_registration()?;
        let mut emitter =
            Rt0OrdinaryLogEmitter::new(context.clone(), recording_sink(registration))?;
        let events = [
            emitter.emit(Rt0OrdinaryLogObservation::RunStarted)?,
            emitter.emit(Rt0OrdinaryLogObservation::Bounded {
                measure: Rt0OrdinaryLogMeasure::Records,
                value: 7,
            })?,
            emitter.emit(Rt0OrdinaryLogObservation::ClockHealth {
                health: Rt0OrdinaryLogClockHealth::Valid,
                continuity_generation: 1,
            })?,
            emitter.emit(Rt0OrdinaryLogObservation::ContinuityGeneration {
                continuity_generation: 2,
            })?,
            emitter.emit(Rt0OrdinaryLogObservation::RunStopped {
                reason: Rt0StopReason::ClockInvalid,
            })?,
        ];
        let allowed: BTreeSet<&str> = RT0_ORDINARY_LOG_ALLOWED_FIELDS.into_iter().collect();
        for (index, event) in events.iter().enumerate() {
            assert_eq!(event.event_ordinal(), u64::try_from(index)? + 1);
            assert!(event.canonical_bytes().len() <= MAX_RT0_ORDINARY_LOG_EVENT_BYTES);
            assert_eq!(
                verify_rt0_ordinary_log_event_bytes(event.canonical_bytes(), &context)?,
                *event
            );
            let value: serde_json::Value = serde_json::from_slice(event.canonical_bytes())?;
            let object = value.as_object().ok_or("ordinary log was not an object")?;
            assert!(object.keys().all(|key| allowed.contains(key.as_str())));
            assert!(!object.contains_key("payload"));
            assert!(!object.contains_key("path"));
            assert!(!object.contains_key("sha256"));
            assert!(!object.contains_key("error"));
            assert!(!object.contains_key("endpoint"));
        }
        assert_eq!(
            events[4].failure_category(),
            Some(Rt0OrdinaryLogFailureCategory::ClockInvalid)
        );
        assert_eq!(events[4].stop_reason(), Some(Rt0StopReason::ClockInvalid));
        assert_eq!(emitter.status().state, Rt0OrdinaryLogState::Terminal);
        assert!(!emitter.provider_contacted());
        assert!(matches!(
            emitter.emit(Rt0OrdinaryLogObservation::RunStarted),
            Err(Rt0OrdinaryLogError::EmitterTerminal)
        ));
        let sink = emitter.into_sink();
        assert_eq!(sink.events.len(), events.len());
        for (recorded, event) in sink.events.iter().zip(events) {
            assert_eq!(recorded, event.canonical_bytes());
        }
        Ok(())
    }

    #[test]
    fn every_measure_is_activation_bounded_and_requires_matching_stop() -> Result<(), Box<dyn Error>>
    {
        let (activation, control) = activation_and_control()?;
        let limits = &activation.record().limits;
        let measures = [
            (Rt0OrdinaryLogMeasure::Records, limits.maximum_records),
            (
                Rt0OrdinaryLogMeasure::OriginalPayloadBytes,
                limits.maximum_original_payload_bytes,
            ),
            (
                Rt0OrdinaryLogMeasure::FinalizedBytes,
                limits.maximum_finalized_bytes,
            ),
            (
                Rt0OrdinaryLogMeasure::TemporaryBytes,
                limits.maximum_temporary_bytes,
            ),
            (
                Rt0OrdinaryLogMeasure::FinalizedFiles,
                limits.maximum_file_count,
            ),
            (
                Rt0OrdinaryLogMeasure::PayloadBytes,
                limits.maximum_payload_bytes,
            ),
            (
                Rt0OrdinaryLogMeasure::InFlightRecords,
                limits.maximum_in_flight_records,
            ),
            (
                Rt0OrdinaryLogMeasure::PriorityQueueDepth,
                limits.priority_queue_capacity,
            ),
            (
                Rt0OrdinaryLogMeasure::PersistenceQueueDepth,
                limits.persistence_queue_capacity,
            ),
            (
                Rt0OrdinaryLogMeasure::ExposureEvents,
                limits.maximum_exposure_events,
            ),
            (
                Rt0OrdinaryLogMeasure::ExposureObjectBytes,
                limits.maximum_exposure_object_bytes,
            ),
            (Rt0OrdinaryLogMeasure::Reconnects, limits.maximum_reconnects),
            (Rt0OrdinaryLogMeasure::Retries, limits.maximum_retries),
            (
                Rt0OrdinaryLogMeasure::StagingBytes,
                limits.maximum_staging_bytes,
            ),
            (
                Rt0OrdinaryLogMeasure::RequestedStreams,
                activation.record().feed.maximum_sources,
            ),
        ];
        for (index, (measure, maximum)) in measures.into_iter().enumerate() {
            let context =
                prepare_rt0_ordinary_log_context(&activation, &control, u64::try_from(index)? + 1)?;
            let registration = prepare_rt0_ordinary_log_sink_registration(
                &context,
                context.maximum_local_retention_seconds(),
            )?;
            let mut emitter = Rt0OrdinaryLogEmitter::new(context, recording_sink(registration))?;
            let _started = emitter.emit(Rt0OrdinaryLogObservation::RunStarted)?;
            let _at_limit = emitter.emit(Rt0OrdinaryLogObservation::Bounded {
                measure,
                value: maximum,
            })?;
            assert!(matches!(
                emitter.emit(Rt0OrdinaryLogObservation::Bounded {
                    measure,
                    value: maximum + 1,
                }),
                Err(Rt0OrdinaryLogError::BoundedValueExceeded { .. })
            ));
            assert_eq!(
                emitter.status().required_stop_reason,
                Some(Rt0StopReason::RegisteredLimitReached)
            );
            assert!(matches!(
                emitter.emit(Rt0OrdinaryLogObservation::RunStopped {
                    reason: Rt0StopReason::AccountingOrFinalizationFailure,
                }),
                Err(Rt0OrdinaryLogError::StopReasonMismatch)
            ));
            let _stopped = emitter.emit(Rt0OrdinaryLogObservation::RunStopped {
                reason: Rt0StopReason::RegisteredLimitReached,
            })?;
            assert_eq!(emitter.status().state, Rt0OrdinaryLogState::Terminal);
        }
        Ok(())
    }

    #[test]
    fn sink_failure_consumes_ordinal_and_forbids_retry() -> Result<(), Box<dyn Error>> {
        let (context, registration) = context_and_registration()?;
        let sink = RecordingSink {
            registration,
            events: Vec::new(),
            fail_at: Some(2),
        };
        let mut emitter = Rt0OrdinaryLogEmitter::new(context, sink)?;
        let _started = emitter.emit(Rt0OrdinaryLogObservation::RunStarted)?;
        assert!(matches!(
            emitter.emit(Rt0OrdinaryLogObservation::Bounded {
                measure: Rt0OrdinaryLogMeasure::Records,
                value: 1,
            }),
            Err(Rt0OrdinaryLogError::SinkFailure {
                category: Rt0OrdinaryLogSinkFailure::WriteFailed,
                event_ordinal: 2,
            })
        ));
        assert_eq!(
            emitter.status(),
            Rt0OrdinaryLogStatus {
                state: Rt0OrdinaryLogState::SinkFailed,
                attempted_events: 2,
                emitted_events: 1,
                emitted_bytes_with_delimiters: emitter.status().emitted_bytes_with_delimiters,
                required_stop_reason: None,
            }
        );
        assert!(matches!(
            emitter.emit(Rt0OrdinaryLogObservation::RunStopped {
                reason: Rt0StopReason::AccountingOrFinalizationFailure,
            }),
            Err(Rt0OrdinaryLogError::EmitterTerminal)
        ));
        Ok(())
    }

    #[test]
    fn event_budget_reserves_one_terminal_record() -> Result<(), Box<dyn Error>> {
        let (context, registration) = context_and_registration()?;
        let maximum_events = context.maximum_event_count();
        let mut emitter = Rt0OrdinaryLogEmitter::new(context, recording_sink(registration))?;
        let _started = emitter.emit(Rt0OrdinaryLogObservation::RunStarted)?;
        for _ in 0..maximum_events.saturating_sub(2) {
            let _event = emitter.emit(Rt0OrdinaryLogObservation::ContinuityGeneration {
                continuity_generation: 0,
            })?;
        }
        assert!(matches!(
            emitter.emit(Rt0OrdinaryLogObservation::ContinuityGeneration {
                continuity_generation: 0,
            }),
            Err(Rt0OrdinaryLogError::EventBudgetExhausted)
        ));
        let stopped = emitter.emit(Rt0OrdinaryLogObservation::RunStopped {
            reason: Rt0StopReason::RegisteredLimitReached,
        })?;
        assert_eq!(stopped.event_ordinal(), maximum_events);
        assert_eq!(emitter.status().emitted_events, maximum_events);
        assert!(emitter.status().emitted_bytes_with_delimiters <= MAX_RT0_ORDINARY_LOG_TOTAL_BYTES);
        Ok(())
    }

    #[test]
    fn reader_rejects_noncanonical_unknown_mismatched_and_invalid_shapes()
    -> Result<(), Box<dyn Error>> {
        let (context, registration) = context_and_registration()?;
        let mut emitter =
            Rt0OrdinaryLogEmitter::new(context.clone(), recording_sink(registration))?;
        let start = emitter.emit(Rt0OrdinaryLogObservation::RunStarted)?;

        let mut noncanonical = b" ".to_vec();
        noncanonical.extend_from_slice(start.canonical_bytes());
        assert!(matches!(
            verify_rt0_ordinary_log_event_bytes(&noncanonical, &context),
            Err(Rt0OrdinaryLogError::NonCanonical)
        ));

        let mut value: serde_json::Value = serde_json::from_slice(start.canonical_bytes())?;
        value["registration_id"] = serde_json::Value::String("different-control".to_owned());
        assert!(matches!(
            verify_rt0_ordinary_log_event_bytes(&serde_json::to_vec(&value)?, &context),
            Err(Rt0OrdinaryLogError::IdentifierMismatch)
        ));

        value = serde_json::from_slice(start.canonical_bytes())?;
        value["unexpected"] = serde_json::Value::Bool(true);
        assert!(matches!(
            verify_rt0_ordinary_log_event_bytes(&serde_json::to_vec(&value)?, &context),
            Err(Rt0OrdinaryLogError::Malformed)
        ));

        value = serde_json::from_slice(start.canonical_bytes())?;
        value["bounded_count_or_size"] = serde_json::Value::from(1_u64);
        assert!(matches!(
            verify_rt0_ordinary_log_event_bytes(&serde_json::to_vec(&value)?, &context),
            Err(Rt0OrdinaryLogError::InvalidShape)
        ));

        value = serde_json::from_slice(start.canonical_bytes())?;
        value["event_ordinal"] = serde_json::Value::from(0_u64);
        assert!(matches!(
            verify_rt0_ordinary_log_event_bytes(&serde_json::to_vec(&value)?, &context),
            Err(Rt0OrdinaryLogError::OrdinalOutOfRange)
        ));

        let oversized = vec![b'x'; MAX_RT0_ORDINARY_LOG_EVENT_BYTES + 1];
        assert!(matches!(
            verify_rt0_ordinary_log_event_bytes(&oversized, &context),
            Err(Rt0OrdinaryLogError::TooLarge { .. })
        ));
        Ok(())
    }

    #[test]
    fn every_terminal_reason_has_an_exact_failure_category() -> Result<(), Box<dyn Error>> {
        let cases = [
            (Rt0StopReason::CompletedSingleRun, None),
            (
                Rt0StopReason::TermsOrRightsChange,
                Some(Rt0OrdinaryLogFailureCategory::TermsOrRightsChange),
            ),
            (
                Rt0StopReason::EndpointOrSelectorMismatch,
                Some(Rt0OrdinaryLogFailureCategory::EndpointOrSelectorMismatch),
            ),
            (
                Rt0StopReason::ClockInvalid,
                Some(Rt0OrdinaryLogFailureCategory::ClockInvalid),
            ),
            (
                Rt0StopReason::RegisteredLimitReached,
                Some(Rt0OrdinaryLogFailureCategory::RegisteredLimitReached),
            ),
            (
                Rt0StopReason::FramingOrIntegrityFailure,
                Some(Rt0OrdinaryLogFailureCategory::FramingOrIntegrityFailure),
            ),
            (
                Rt0StopReason::CredentialPayloadOrPathLeak,
                Some(Rt0OrdinaryLogFailureCategory::CredentialPayloadOrPathLeak),
            ),
            (
                Rt0StopReason::ProviderStopOrRateLimit,
                Some(Rt0OrdinaryLogFailureCategory::ProviderStopOrRateLimit),
            ),
            (
                Rt0StopReason::AccountingOrFinalizationFailure,
                Some(Rt0OrdinaryLogFailureCategory::AccountingOrFinalizationFailure),
            ),
            (
                Rt0StopReason::PrecontactValidationFailure,
                Some(Rt0OrdinaryLogFailureCategory::PrecontactValidationFailure),
            ),
        ];
        let (activation, control) = activation_and_control()?;
        for (index, (reason, expected_category)) in cases.into_iter().enumerate() {
            let context =
                prepare_rt0_ordinary_log_context(&activation, &control, u64::try_from(index)? + 1)?;
            let registration = prepare_rt0_ordinary_log_sink_registration(
                &context,
                context.maximum_local_retention_seconds(),
            )?;
            let mut emitter =
                Rt0OrdinaryLogEmitter::new(context.clone(), recording_sink(registration))?;
            let _started = emitter.emit(Rt0OrdinaryLogObservation::RunStarted)?;
            let terminal = emitter.emit(Rt0OrdinaryLogObservation::RunStopped { reason })?;
            assert_eq!(terminal.failure_category(), expected_category);
            assert_eq!(terminal.stop_reason(), Some(reason));
            verify_rt0_ordinary_log_event_bytes(terminal.canonical_bytes(), &context)?;
        }
        Ok(())
    }

    #[test]
    fn prestart_sequence_error_can_only_emit_registered_failure_stop() -> Result<(), Box<dyn Error>>
    {
        let (context, registration) = context_and_registration()?;
        let mut emitter = Rt0OrdinaryLogEmitter::new(context, recording_sink(registration))?;
        assert!(matches!(
            emitter.emit(Rt0OrdinaryLogObservation::Bounded {
                measure: Rt0OrdinaryLogMeasure::Records,
                value: 0,
            }),
            Err(Rt0OrdinaryLogError::SequenceViolation)
        ));
        assert_eq!(
            emitter.status().required_stop_reason,
            Some(Rt0StopReason::PrecontactValidationFailure)
        );
        let terminal = emitter.emit(Rt0OrdinaryLogObservation::RunStopped {
            reason: Rt0StopReason::PrecontactValidationFailure,
        })?;
        assert_eq!(terminal.event_ordinal(), 1);
        assert_eq!(emitter.status().state, Rt0OrdinaryLogState::Terminal);
        Ok(())
    }
}
