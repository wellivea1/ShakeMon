mod buffered;

use std::{collections::BTreeMap, future::Future, process, sync::Arc, time::Duration};

use eew_capture::{CaptureReceipt, CaptureStorageMonitor};
use eew_domain::{
    DomainError, EvidenceClass, RawRecordMetadata, RawTransportRecord, RecordIdentity,
    RecordSequence, TransportSessionId,
};
use eew_ingest::{
    ExactSeedLinkFrame, FrameReadError, MiniSeedLimits, ReconnectDecision, ReconnectSchedule,
    ResumeState, SeedLinkSession, SeedLinkTransportError, SequenceDisposition, SequenceError,
    SequenceTracker, TransportSecurityState, admit_seedlink_waveform, connect_seedlink,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::watch,
    time::{Instant, Interval, MissedTickBehavior},
};

use crate::{
    CaptureCapacityState, CaptureRunPreflight, CaptureRunSafetyError, CaptureRunStopReason,
    CaptureStorageObservation, Clock, ClockError, PipelineClient, PipelineError,
    SingleUnresolvedCaptureTeeIngress, SingleUnresolvedCaptureTeeIngressError,
    ValidatedCaptureRunPolicy, ValidatedSeedLinkProvider,
    capture_run::{CaptureRunGuard, CaptureStorageCheck},
    pipeline::StorageObservationError,
};

const MAX_CAPTURE_COMMAND_FRAMES: u64 = 4_096;
const MAX_SUMMARY_STREAMS: usize = 256;

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

fn zero_u64(value: &u64) -> bool {
    *value == 0
}

/// Validated finite policy and read-only storage monitor for one acquisition run.
pub struct SeedLinkCaptureRunSafety {
    policy: ValidatedCaptureRunPolicy,
    storage_monitor: Arc<dyn CaptureStorageMonitor>,
}

impl SeedLinkCaptureRunSafety {
    /// Binds an already validated policy to the exact storage root used by persistence.
    #[must_use]
    pub fn new(
        policy: ValidatedCaptureRunPolicy,
        storage_monitor: Arc<dyn CaptureStorageMonitor>,
    ) -> Self {
        Self {
            policy,
            storage_monitor,
        }
    }

    /// Registered finite run policy.
    #[must_use]
    pub const fn policy(&self) -> ValidatedCaptureRunPolicy {
        self.policy
    }
}

/// A validated continuous or bounded acquisition request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SeedLinkCaptureLimit(Option<u64>);

impl SeedLinkCaptureLimit {
    /// Uses no narrower command-frame limit. The mandatory run policy remains finite.
    #[must_use]
    pub const fn continuous() -> Self {
        Self(None)
    }

    /// Runs until exactly this many non-overlap frames are durably captured.
    pub fn frames(maximum: u64) -> Result<Self, AcquisitionError> {
        if !(1..=MAX_CAPTURE_COMMAND_FRAMES).contains(&maximum) {
            return Err(AcquisitionError::InvalidFrameLimit {
                actual: maximum,
                maximum: MAX_CAPTURE_COMMAND_FRAMES,
            });
        }
        Ok(Self(Some(maximum)))
    }

    const fn reached(self, captured: u64) -> bool {
        match self.0 {
            Some(maximum) => captured >= maximum,
            None => false,
        }
    }
}

/// Why a successful acquisition run returned control to its caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedLinkCaptureTermination {
    /// Development's total receive budget (including overlaps) was exhausted.
    IngressLimit,
    /// The configured durable-frame limit was reached.
    FrameLimit,
    /// The registered maximum durable-record count was reached.
    RegisteredRecordLimit,
    /// The registered process-monotonic duration elapsed.
    DurationLimit,
    /// The registered total reconnect count was exhausted.
    ReconnectLimit,
    /// A registered storage, byte, or file safety stop ended intake.
    RunSafety,
    /// The caller requested bounded shutdown.
    Shutdown,
}

/// Post-capture waveform admission and age status for one exact raw frame.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WaveformObservation {
    /// Decoding succeeded, but an unqualified host clock cannot establish data age.
    AdmittedUnqualifiedClock {
        stream: String,
        sample_start_utc: eew_domain::UtcTimestamp,
        sample_end_exclusive_utc: eew_domain::UtcTimestamp,
        timing_quality_percent: Option<u8>,
    },
    /// The raw frame was durably captured before strict waveform admission.
    Admitted {
        /// Full decoded FDSN stream identity.
        stream: String,
        /// Age at transport receipt using UTC only.
        data_age_nanos: u64,
        /// Optional miniSEED timing-quality percentage.
        timing_quality_percent: Option<u8>,
    },
    /// Raw capture succeeded, but semantic admission or age computation did not.
    Unavailable {
        /// Stream identity when decoding reached that boundary.
        stream: Option<String>,
        /// Bounded non-payload diagnostic.
        reason: String,
    },
}

/// Bounded observable events from the shared SeedLink-to-capture path.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SeedLinkCaptureEvent {
    ConnectionAttempted {
        connection_attempt: u64,
    },
    /// Complete framing boundary, before storage probes or semantic decoding.
    FrameReceived {
        session_id: String,
        wire_sequence: u64,
        original_payload_bytes: usize,
    },
    /// Intake stopped reading while accepted raw inputs occupy the finite
    /// pending window or its conservative byte/file reservation.
    ShadowIntakeWaiting {
        session_id: String,
        reason: &'static str,
        pending_inputs: usize,
        pending_payload_bytes: u64,
        oldest_pending_nanos: u64,
    },
    /// Read-ahead pressure with no provisional scientific consumer.
    VerifiedIntakeWaiting {
        session_id: String,
        reason: &'static str,
        pending_inputs: usize,
        pending_payload_bytes: u64,
        oldest_pending_nanos: u64,
    },
    /// One preflight, periodic, pre-write, or post-write capacity observation.
    StorageHealth {
        phase: &'static str,
        storage: CaptureStorageObservation,
        state_changed: bool,
        stop_reason: Option<CaptureRunStopReason>,
    },
    /// A capacity probe failed and continuation became unauthorized.
    StorageProbeFailure {
        phase: &'static str,
        category: &'static str,
    },
    /// A complete transport frame was received but deliberately not persisted.
    ExposureExcluded {
        session_id: String,
        wire_sequence: u64,
        original_payload_bytes: u64,
        reason: CaptureRunStopReason,
    },
    /// A configured connection completed security establishment and negotiation.
    Connected {
        connection_attempt: u64,
        session_id: String,
        security: TransportSecurityState,
        peer_address: Option<String>,
        server_software: String,
        server_version: String,
        server_organization: String,
    },
    /// An exact frame was persisted and read back before waveform admission.
    Captured {
        provider_id: String,
        endpoint_id: String,
        session_id: String,
        configured_subscription: String,
        wire_station_id: Option<String>,
        wire_sequence: u64,
        sequence: SequenceDisposition,
        capture: Box<CaptureReceipt>,
        waveform: WaveformObservation,
    },
    /// A complete frame outside the configured wire-station contexts was still
    /// durably retained. No station sequence or physical identity is inferred.
    CapturedUnrouted {
        provider_id: String,
        endpoint_id: String,
        session_id: String,
        wire_station_id: Option<String>,
        wire_sequence: u64,
        capture: Box<CaptureReceipt>,
    },
    /// A duplicate or reordered overlap was deliberately not submitted again.
    OverlapSkipped {
        session_id: String,
        wire_sequence: u64,
        sequence: SequenceDisposition,
    },
    /// Connection or frame transport failed with a stable category.
    TransportFailure {
        connection_attempt: u64,
        session_id: Option<String>,
        category: &'static str,
        message: String,
    },
    /// The finite reconnect state machine authorized one retry.
    ReconnectScheduled {
        attempt: u32,
        delay_millis: u64,
    },
}

/// Exact registered finite-run values copied into every capture summary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureRunPolicySummary {
    pub max_duration_millis: u64,
    pub capacity_check_interval_millis: u64,
    pub max_records: u64,
    pub max_original_payload_bytes: u64,
    pub max_finalized_bytes: u64,
    pub max_temporary_bytes: u64,
    pub max_file_count: u64,
    pub max_staging_bytes: u64,
    pub warning_free_bytes: u64,
    pub stop_free_bytes: u64,
    pub reserved_operator_bytes: u64,
    pub required_start_available_bytes: u64,
    pub max_reconnects: u32,
}

impl CaptureRunPolicySummary {
    pub(crate) fn new(policy: ValidatedCaptureRunPolicy, max_reconnects: u32) -> Self {
        Self {
            max_duration_millis: duration_millis(policy.max_duration()),
            capacity_check_interval_millis: duration_millis(policy.capacity_check_interval()),
            max_records: policy.max_records(),
            max_original_payload_bytes: policy.max_original_payload_bytes(),
            max_finalized_bytes: policy.max_finalized_bytes(),
            max_temporary_bytes: policy.max_temporary_bytes(),
            max_file_count: policy.max_file_count(),
            max_staging_bytes: policy.max_staging_bytes(),
            warning_free_bytes: policy.warning_free_bytes(),
            stop_free_bytes: policy.stop_free_bytes(),
            reserved_operator_bytes: policy.reserved_operator_bytes(),
            required_start_available_bytes: policy.required_start_available_bytes(),
            max_reconnects,
        }
    }
}

/// Versioned aggregate from one bounded or cancelled capture run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SeedLinkCaptureSummary {
    pub schema_version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub development: Option<DevelopmentCaptureContext>,
    pub evidence_class: &'static str,
    pub termination: SeedLinkCaptureTermination,
    pub stop_reason: Option<CaptureRunStopReason>,
    pub registered_run_policy: CaptureRunPolicySummary,
    pub elapsed_millis: u64,
    pub received_frames: u64,
    pub captured_frames: u64,
    pub captured_original_payload_bytes: u64,
    pub excluded_frames: u64,
    pub excluded_original_payload_bytes: u64,
    pub unresolved_transport_boundaries: u64,
    pub capacity_checks: u64,
    pub capacity_probe_failures: u64,
    pub minimum_available_bytes: u64,
    pub storage_warning_observed: bool,
    pub finalized_bytes: u64,
    pub temporary_bytes: u64,
    pub finalized_file_count: u64,
    pub temporary_file_count: u64,
    pub skipped_overlaps: u64,
    pub sequence_discontinuities: u64,
    pub sequence_resets: u64,
    pub legacy_v3_wraps: u64,
    pub transport_failures: u64,
    pub reconnects_scheduled: u64,
    pub durable_resume_sequence: Option<u64>,
    /// Selected bounded shadow intake. The head includes the active disk operation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_pending_limit: Option<usize>,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub maximum_shadow_pending: usize,
    /// Local monotonic duration from admission to observed persistence outcome.
    #[serde(skip_serializing_if = "zero_u64")]
    pub maximum_shadow_ack_wait_nanos: u64,
    /// Selected verified intake. The bound includes the active persistence operation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_intake: Option<VerifiedIntakeSummary>,
    /// True when this run resumed directly on a healthy SeedLink session handed
    /// off by the immediately preceding in-process rolling run.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reused_transport_session: bool,
    /// True when this run ended cleanly at its finite bound and handed its live
    /// SeedLink session to the caller for the next rolling run.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub handed_off_transport_session: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub durable_resume_sequences: BTreeMap<String, u64>,
    #[serde(skip_serializing_if = "zero_u64")]
    pub unrouted_captured_frames: u64,
    #[serde(skip_serializing_if = "zero_u64")]
    pub retained_unproved_overlap_frames: u64,
    pub latest_data_age_nanos_by_stream: BTreeMap<String, u64>,
    pub summary_stream_capacity_exceeded: u64,
    pub complete_exposure: bool,
    pub exposure_qualification: &'static str,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

/// Real development transport is explicitly distinct from fixture execution.
/// Its isolated protocol evidence does not qualify scientific or latency results.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DevelopmentCaptureContext {
    pub execution_mode: &'static str,
    pub provider_contact_attempted: bool,
    pub receipt_clock_quality: &'static str,
    pub clock_offset_nanos: Option<i64>,
    pub clock_uncertainty_nanos: Option<u64>,
    pub data_age_qualified: bool,
    pub maximum_received_frames: u64,
    pub maximum_received_bytes: u64,
    pub received_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct VerifiedIntakeSummary {
    pub pending_limit: usize,
    pub maximum_pending: usize,
    /// Time from read-ahead admission to the observed persistence outcome.
    pub maximum_ack_wait_nanos: u64,
}

impl SeedLinkCaptureSummary {
    fn new(
        policy: ValidatedCaptureRunPolicy,
        max_reconnects: u32,
        preflight: CaptureRunPreflight,
    ) -> Self {
        Self {
            schema_version: "eew.seedlink.capture.summary/2",
            development: None,
            evidence_class: "component_only",
            termination: SeedLinkCaptureTermination::Shutdown,
            stop_reason: None,
            registered_run_policy: CaptureRunPolicySummary::new(policy, max_reconnects),
            elapsed_millis: 0,
            received_frames: 0,
            captured_frames: 0,
            captured_original_payload_bytes: 0,
            excluded_frames: 0,
            excluded_original_payload_bytes: 0,
            unresolved_transport_boundaries: 0,
            capacity_checks: 1,
            capacity_probe_failures: 0,
            minimum_available_bytes: preflight.storage.available_bytes,
            storage_warning_observed: preflight.storage.capacity_state
                != CaptureCapacityState::Healthy,
            finalized_bytes: preflight.storage.finalized_bytes,
            temporary_bytes: preflight.storage.temporary_bytes,
            finalized_file_count: preflight.storage.finalized_file_count,
            temporary_file_count: preflight.storage.temporary_file_count,
            skipped_overlaps: 0,
            sequence_discontinuities: 0,
            sequence_resets: 0,
            legacy_v3_wraps: 0,
            transport_failures: 0,
            reconnects_scheduled: 0,
            durable_resume_sequence: None,
            shadow_pending_limit: None,
            maximum_shadow_pending: 0,
            maximum_shadow_ack_wait_nanos: 0,
            verified_intake: None,
            reused_transport_session: false,
            handed_off_transport_session: false,
            durable_resume_sequences: BTreeMap::new(),
            unrouted_captured_frames: 0,
            retained_unproved_overlap_frames: 0,
            latest_data_age_nanos_by_stream: BTreeMap::new(),
            summary_stream_capacity_exceeded: 0,
            complete_exposure: false,
            exposure_qualification: "not claimed: format 1 has no durable ordered loss ledger or priority tee",
            experimental: true,
            warning_capability: false,
            qualification: "raw transport capture evidence only; not scientific or operational qualification",
        }
    }

    fn record_storage(&mut self, guard: &CaptureRunGuard, check: CaptureStorageCheck) {
        self.capacity_checks = guard.capacity_checks();
        self.minimum_available_bytes = guard.minimum_available_bytes();
        self.storage_warning_observed = guard.warning_observed();
        self.finalized_bytes = check.observation.finalized_bytes;
        self.temporary_bytes = check.observation.temporary_bytes;
        self.finalized_file_count = check.observation.finalized_file_count;
        self.temporary_file_count = check.observation.temporary_file_count;
    }
}

/// Shared acquisition, clock, identity, sequence, and persistence failures.
#[derive(Debug, Error)]
pub enum AcquisitionError {
    #[error(
        "development persistence did not finish before its deadline; durable outcome needs shutdown/read-back reconciliation"
    )]
    PersistenceDeadline,
    #[error("provider execution requires an enabled schema-4 development profile")]
    DevelopmentConfigurationRequired,
    #[error("verified regional capture read-ahead requires at least two configured capture slots")]
    VerifiedIntakeCapacity,
    #[error(transparent)]
    RegionalConfiguration(#[from] crate::ConfigError),
    #[error("bounded capture frame limit must be between 1 and {maximum}, not {actual}")]
    InvalidFrameLimit { actual: u64, maximum: u64 },
    #[error("capture-run accounting overflowed field `{field}`")]
    RunAccountingOverflow { field: &'static str },
    #[error(transparent)]
    RunSafety(#[from] CaptureRunSafetyError),
    #[error(transparent)]
    Clock(#[from] ClockError),
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error(transparent)]
    Sequence(#[from] SequenceError),
    #[error(transparent)]
    Transport(#[from] SeedLinkTransportError),
    #[error(transparent)]
    Pipeline(#[from] PipelineError),
    #[error(transparent)]
    CaptureTeeIngress(#[from] SingleUnresolvedCaptureTeeIngressError),
}

struct CaptureContext<'a> {
    station: Option<&'a eew_ingest::SeedLinkStationKey>,
    sequence: Option<&'a SequenceDisposition>,
    deadline: Option<Instant>,
}

async fn capture_by_deadline(
    capture: impl Future<Output = Result<CaptureReceipt, AcquisitionError>>,
    deadline: Option<Instant>,
) -> Result<CaptureReceipt, AcquisitionError> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, capture)
            .await
            .map_err(|_| AcquisitionError::PersistenceDeadline)?,
        None => capture.await,
    }
}

trait AcquisitionCaptureSink {
    async fn capture_record(
        &mut self,
        record: RawTransportRecord,
        context: CaptureContext<'_>,
    ) -> Result<CaptureReceipt, AcquisitionError>;
}

impl AcquisitionCaptureSink for PipelineClient {
    async fn capture_record(
        &mut self,
        record: RawTransportRecord,
        context: CaptureContext<'_>,
    ) -> Result<CaptureReceipt, AcquisitionError> {
        capture_by_deadline(async { Ok(self.submit(record).await?) }, context.deadline).await
    }
}

impl AcquisitionCaptureSink for SingleUnresolvedCaptureTeeIngress {
    async fn capture_record(
        &mut self,
        record: RawTransportRecord,
        context: CaptureContext<'_>,
    ) -> Result<CaptureReceipt, AcquisitionError> {
        capture_by_deadline(
            async { Ok(self.capture_receipt(record).await?) },
            context.deadline,
        )
        .await
    }
}

type NoShadow = fn(
    Option<&eew_ingest::SeedLinkStationKey>,
    Option<&SequenceDisposition>,
    &crate::PreparedRawInput,
    &crate::InputPersistence,
);

enum RegionalIntake<H> {
    Serial,
    Verified,
    Shadow(H),
}

struct CaptureWindow<H> {
    limit: usize,
    provisional: Option<H>,
}

struct RegionalShadowSink<'a, H> {
    capture: &'a PipelineClient,
    observe: H,
}

impl<H> AcquisitionCaptureSink for RegionalShadowSink<'_, H>
where
    H: FnMut(
        Option<&eew_ingest::SeedLinkStationKey>,
        Option<&SequenceDisposition>,
        &crate::PreparedRawInput,
        &crate::InputPersistence,
    ),
{
    async fn capture_record(
        &mut self,
        record: RawTransportRecord,
        context: CaptureContext<'_>,
    ) -> Result<CaptureReceipt, AcquisitionError> {
        let deadline = context
            .deadline
            .ok_or(AcquisitionError::DevelopmentConfigurationRequired)?;
        let input = crate::PreparedRawInput::new(Arc::new(record)).map_err(PipelineError::from)?;
        let mut attempt = self.capture.offer_prepared(&input);
        if matches!(attempt.status(), crate::InputPersistence::Pending) {
            (self.observe)(context.station, context.sequence, &input, attempt.status());
        }
        let resolved = attempt.resolve_by(deadline).await;
        (self.observe)(context.station, context.sequence, &input, resolved);
        match attempt.into_outcome() {
            crate::InputPersistence::Committed(receipt) => Ok(*receipt),
            crate::InputPersistence::OutcomeUnknown(PipelineError::AcknowledgementDeadline) => {
                Err(AcquisitionError::PersistenceDeadline)
            }
            crate::InputPersistence::Failed(error)
            | crate::InputPersistence::OutcomeUnknown(error) => Err(error.into()),
            crate::InputPersistence::Pending => Err(PipelineError::ResponseClosed.into()),
        }
    }
}

enum SessionEnd {
    IngressLimit,
    FrameLimit,
    RegisteredRecordLimit,
    DurationLimit,
    ReconnectLimit,
    RunSafety(CaptureRunStopReason),
    Shutdown,
    Transport(SeedLinkTransportError),
}

impl SessionEnd {
    fn unwritten_frame_reason(&self) -> CaptureRunStopReason {
        match self {
            Self::RunSafety(reason) => *reason,
            _ => CaptureRunStopReason::CaptureIntakeStopped,
        }
    }
}

struct CaptureRunTimers {
    started: Instant,
    deadline: Instant,
    capacity_interval: Interval,
}

impl CaptureRunTimers {
    fn new(policy: ValidatedCaptureRunPolicy) -> Self {
        let started = Instant::now();
        let deadline = started + policy.max_duration();
        let mut capacity_interval = tokio::time::interval_at(
            started + policy.capacity_check_interval(),
            policy.capacity_check_interval(),
        );
        capacity_interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            started,
            deadline,
            capacity_interval,
        }
    }
}

enum GuardedAwait<T> {
    Completed(T),
    Shutdown,
    DurationLimit,
    RunSafety(CaptureRunStopReason),
}

async fn await_guarded<T, FutureT, Observe>(
    future: FutureT,
    timers: &mut CaptureRunTimers,
    guard: &mut CaptureRunGuard,
    summary: &mut SeedLinkCaptureSummary,
    shutdown: &mut watch::Receiver<bool>,
    observe: &mut Observe,
) -> GuardedAwait<T>
where
    FutureT: Future<Output = T>,
    Observe: FnMut(&SeedLinkCaptureEvent),
{
    tokio::pin!(future);
    loop {
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || shutdown_requested(shutdown) {
                    return GuardedAwait::Shutdown;
                }
            }
            () = tokio::time::sleep_until(timers.deadline) => {
                return GuardedAwait::DurationLimit;
            }
            _ = timers.capacity_interval.tick() => {
                match guard.check_storage(summary.captured_frames, timers.deadline).await {
                    Ok(check) => {
                        if let Some(reason) = record_storage_check(
                            summary,
                            guard,
                            check,
                            "periodic",
                            observe,
                        ) {
                            return GuardedAwait::RunSafety(reason);
                        }
                    }
                    Err(StorageObservationError::Deadline) => return GuardedAwait::DurationLimit,
                    Err(StorageObservationError::Capture(error)) => {
                        let reason = record_probe_failure(summary, &error, "periodic", observe);
                        return GuardedAwait::RunSafety(reason);
                    }
                }
            }
            output = &mut future => return GuardedAwait::Completed(output),
        }
    }
}

fn record_storage_check<Observe>(
    summary: &mut SeedLinkCaptureSummary,
    guard: &CaptureRunGuard,
    check: CaptureStorageCheck,
    phase: &'static str,
    observe: &mut Observe,
) -> Option<CaptureRunStopReason>
where
    Observe: FnMut(&SeedLinkCaptureEvent),
{
    summary.record_storage(guard, check);
    if check.state_changed || check.stop_reason.is_some() {
        observe(&SeedLinkCaptureEvent::StorageHealth {
            phase,
            storage: check.observation,
            state_changed: check.state_changed,
            stop_reason: check.stop_reason,
        });
    }
    check.stop_reason
}

fn record_probe_failure<Observe>(
    summary: &mut SeedLinkCaptureSummary,
    error: &eew_capture::CaptureError,
    phase: &'static str,
    observe: &mut Observe,
) -> CaptureRunStopReason
where
    Observe: FnMut(&SeedLinkCaptureEvent),
{
    summary.capacity_checks = summary.capacity_checks.saturating_add(1);
    summary.capacity_probe_failures = summary.capacity_probe_failures.saturating_add(1);
    observe(&SeedLinkCaptureEvent::StorageProbeFailure {
        phase,
        category: error.category().as_str(),
    });
    CaptureRunStopReason::CapacityProbeFailure
}

fn record_excluded_frame<Observe>(
    summary: &mut SeedLinkCaptureSummary,
    session_id: &TransportSessionId,
    wire_sequence: u64,
    original_payload_bytes: u64,
    reason: CaptureRunStopReason,
    observe: &mut Observe,
) -> Result<(), AcquisitionError>
where
    Observe: FnMut(&SeedLinkCaptureEvent),
{
    summary.excluded_frames =
        summary
            .excluded_frames
            .checked_add(1)
            .ok_or(AcquisitionError::RunAccountingOverflow {
                field: "excluded_frames",
            })?;
    summary.excluded_original_payload_bytes = summary
        .excluded_original_payload_bytes
        .checked_add(original_payload_bytes)
        .ok_or(AcquisitionError::RunAccountingOverflow {
            field: "excluded_original_payload_bytes",
        })?;
    observe(&SeedLinkCaptureEvent::ExposureExcluded {
        session_id: session_id.as_str().to_owned(),
        wire_sequence,
        original_payload_bytes,
        reason,
    });
    Ok(())
}

fn finish_summary(
    mut summary: SeedLinkCaptureSummary,
    termination: SeedLinkCaptureTermination,
    stop_reason: Option<CaptureRunStopReason>,
    timers: &CaptureRunTimers,
    guard: &CaptureRunGuard,
) -> SeedLinkCaptureSummary {
    summary.termination = termination;
    summary.stop_reason = stop_reason;
    summary.elapsed_millis = duration_millis(timers.started.elapsed());
    summary.capacity_checks = guard.capacity_checks().max(summary.capacity_checks);
    summary.minimum_available_bytes = guard.minimum_available_bytes();
    summary.storage_warning_observed = guard.warning_observed();
    summary
}

/// A healthy, negotiated SeedLink session carried across adjacent finite
/// rolling runs with identical session configuration.
///
/// Reusing the already-established TCP/TLS stream avoids reconnect refusals and
/// re-subscription latency at rolling run boundaries while keeping every run's
/// capture directory, policy bounds, and durable journal separate.
pub struct SeedLinkCarryover {
    config: eew_ingest::SeedLinkSessionConfig,
    session: SeedLinkSession<eew_ingest::BoxedSeedLinkIo>,
    session_id: TransportSessionId,
    resume: ResumeState,
    sequences: SequenceTracker,
    latest_payload: BTreeMap<String, [u8; 32]>,
}

impl SeedLinkCarryover {
    /// Returns true when the carried session matches `config` identically.
    #[must_use]
    pub fn matches(&self, config: &eew_ingest::SeedLinkSessionConfig) -> bool {
        self.config == *config
    }

    /// Transport session identity preserved across the handover.
    #[must_use]
    pub fn session_id(&self) -> &str {
        self.session_id.as_str()
    }
}

/// Connects the configured provider and persists exact frames through the shared
/// bounded pipeline. The callback must remain non-blocking in continuous mode.
pub async fn run_seedlink_capture<F>(
    profile: &ValidatedSeedLinkProvider,
    pipeline: &PipelineClient,
    clock: &dyn Clock,
    safety: SeedLinkCaptureRunSafety,
    limit: SeedLinkCaptureLimit,
    shutdown: watch::Receiver<bool>,
    observe: F,
) -> Result<SeedLinkCaptureSummary, AcquisitionError>
where
    F: FnMut(&SeedLinkCaptureEvent),
{
    run_seedlink_capture_inner(
        profile,
        pipeline,
        None::<CaptureWindow<NoShadow>>,
        clock,
        safety,
        limit,
        shutdown,
        observe,
        false,
        None,
    )
    .await
}

/// Executes only the explicitly enabled development configuration through the
/// same finite transport/storage loop. Receipt UTC is retained as unqualified.
pub async fn run_development_seedlink_capture<F>(
    config: &crate::ValidatedConfig,
    pipeline: &PipelineClient,
    clock: &dyn Clock,
    storage_monitor: Arc<dyn CaptureStorageMonitor>,
    shutdown: watch::Receiver<bool>,
    observe: F,
) -> Result<SeedLinkCaptureSummary, AcquisitionError>
where
    F: FnMut(&SeedLinkCaptureEvent),
{
    if !config.provider_execution_ready() {
        return Err(AcquisitionError::DevelopmentConfigurationRequired);
    }
    let profile = config
        .provider()
        .seedlink()
        .ok_or(AcquisitionError::DevelopmentConfigurationRequired)?;
    let policy = *config
        .capture_run_policy()
        .ok_or(AcquisitionError::DevelopmentConfigurationRequired)?;
    run_seedlink_capture_inner(
        profile,
        pipeline,
        None::<CaptureWindow<NoShadow>>,
        clock,
        SeedLinkCaptureRunSafety::new(policy, storage_monitor),
        SeedLinkCaptureLimit::continuous(),
        shutdown,
        observe,
        true,
        None,
    )
    .await
}

/// The regional daemon pools only already enabled finite development profiles.
/// It retains the existing policy, storage checks, shutdown and real-provider
/// execution class while selecting an explicit conforming v4 wire format.
#[allow(clippy::too_many_arguments)]
pub async fn run_development_regional_seedlink_capture<F>(
    configs: &[crate::ValidatedConfig],
    format: crate::DevelopmentSeedLinkFormat,
    pipeline: &PipelineClient,
    clock: &dyn Clock,
    storage_monitor: Arc<dyn CaptureStorageMonitor>,
    shutdown: watch::Receiver<bool>,
    observe: F,
) -> Result<SeedLinkCaptureSummary, AcquisitionError>
where
    F: FnMut(&SeedLinkCaptureEvent),
{
    run_regional_capture(
        configs,
        format,
        pipeline,
        RegionalIntake::<NoShadow>::Serial,
        clock,
        storage_monitor,
        shutdown,
        observe,
        None,
    )
    .await
}

/// Bound finite regional read-ahead by the configured capture slots and policy
/// reservations. Publish station inputs and advance resume only on a verified
/// receipt. This executes the existing development provider checks and does
/// not call a provisional scientific observer.
#[allow(clippy::too_many_arguments)]
pub async fn run_development_regional_seedlink_capture_buffered(
    configs: &[crate::ValidatedConfig],
    format: crate::DevelopmentSeedLinkFormat,
    pipeline: &PipelineClient,
    clock: &dyn Clock,
    storage_monitor: Arc<dyn CaptureStorageMonitor>,
    shutdown: watch::Receiver<bool>,
    observe: impl FnMut(&SeedLinkCaptureEvent),
) -> Result<SeedLinkCaptureSummary, AcquisitionError> {
    run_regional_capture(
        configs,
        format,
        pipeline,
        RegionalIntake::<NoShadow>::Verified,
        clock,
        storage_monitor,
        shutdown,
        observe,
        None,
    )
    .await
}

/// Like [`run_development_regional_seedlink_capture_buffered`], while optionally
/// reusing an established [`SeedLinkCarryover`] session from the preceding
/// rolling run and storing the healthy session back on a clean finite stop.
#[allow(clippy::too_many_arguments)]
pub async fn run_development_regional_seedlink_capture_buffered_with_carryover(
    configs: &[crate::ValidatedConfig],
    format: crate::DevelopmentSeedLinkFormat,
    pipeline: &PipelineClient,
    clock: &dyn Clock,
    storage_monitor: Arc<dyn CaptureStorageMonitor>,
    shutdown: watch::Receiver<bool>,
    carryover: Option<&mut Option<SeedLinkCarryover>>,
    observe: impl FnMut(&SeedLinkCaptureEvent),
) -> Result<SeedLinkCaptureSummary, AcquisitionError> {
    run_regional_capture(
        configs,
        format,
        pipeline,
        RegionalIntake::<NoShadow>::Verified,
        clock,
        storage_monitor,
        shutdown,
        observe,
        carryover,
    )
    .await
}

/// Offers each policy-admitted, once-stamped frame to the finite capture worker.
/// For multi-slot profiles, pending means accepted by the bounded raw intake.
/// It may receive further packets while the FIFO head awaits storage. Each
/// write still needs its own storage checks. A refused staged packet is
/// explicitly known unwritten. Only an acknowledged head advances resume.
/// A one-slot profile keeps the original serial capture-worker offer contract.
/// A station observer must validate the decoded exact subscription before DSP.
#[allow(clippy::too_many_arguments)]
pub async fn run_development_regional_seedlink_capture_with_shadow<F, H>(
    configs: &[crate::ValidatedConfig],
    format: crate::DevelopmentSeedLinkFormat,
    pipeline: &PipelineClient,
    clock: &dyn Clock,
    storage_monitor: Arc<dyn CaptureStorageMonitor>,
    shutdown: watch::Receiver<bool>,
    observe: F,
    shadow: H,
) -> Result<SeedLinkCaptureSummary, AcquisitionError>
where
    F: FnMut(&SeedLinkCaptureEvent),
    H: FnMut(
        Option<&eew_ingest::SeedLinkStationKey>,
        Option<&SequenceDisposition>,
        &crate::PreparedRawInput,
        &crate::InputPersistence,
    ),
{
    run_regional_capture(
        configs,
        format,
        pipeline,
        RegionalIntake::Shadow(shadow),
        clock,
        storage_monitor,
        shutdown,
        observe,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_regional_capture<H>(
    configs: &[crate::ValidatedConfig],
    format: crate::DevelopmentSeedLinkFormat,
    pipeline: &PipelineClient,
    intake: RegionalIntake<H>,
    clock: &dyn Clock,
    storage_monitor: Arc<dyn CaptureStorageMonitor>,
    shutdown: watch::Receiver<bool>,
    observe: impl FnMut(&SeedLinkCaptureEvent),
    carryover: Option<&mut Option<SeedLinkCarryover>>,
) -> Result<SeedLinkCaptureSummary, AcquisitionError>
where
    H: FnMut(
        Option<&eew_ingest::SeedLinkStationKey>,
        Option<&SequenceDisposition>,
        &crate::PreparedRawInput,
        &crate::InputPersistence,
    ),
{
    let profile = ValidatedSeedLinkProvider::multiplexed_development(configs, format)?;
    let policy = *configs[0]
        .capture_run_policy()
        .ok_or(AcquisitionError::DevelopmentConfigurationRequired)?;
    let slots = configs[0].channel_capacity();
    let window = match intake {
        RegionalIntake::Serial => None,
        RegionalIntake::Verified => {
            if slots < 2 {
                return Err(AcquisitionError::VerifiedIntakeCapacity);
            }
            Some(CaptureWindow {
                limit: slots,
                provisional: None,
            })
        }
        RegionalIntake::Shadow(observer) => Some(CaptureWindow {
            limit: slots,
            provisional: Some(observer),
        }),
    };
    run_seedlink_capture_inner(
        &profile,
        pipeline,
        window,
        clock,
        SeedLinkCaptureRunSafety::new(policy, storage_monitor),
        SeedLinkCaptureLimit::continuous(),
        shutdown,
        observe,
        true,
        carryover,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_seedlink_capture_inner<F, H>(
    profile: &ValidatedSeedLinkProvider,
    pipeline: &PipelineClient,
    mut window: Option<CaptureWindow<H>>,
    clock: &dyn Clock,
    safety: SeedLinkCaptureRunSafety,
    limit: SeedLinkCaptureLimit,
    mut shutdown: watch::Receiver<bool>,
    mut observe: F,
    development: bool,
    mut carryover: Option<&mut Option<SeedLinkCarryover>>,
) -> Result<SeedLinkCaptureSummary, AcquisitionError>
where
    F: FnMut(&SeedLinkCaptureEvent),
    H: FnMut(
        Option<&eew_ingest::SeedLinkStationKey>,
        Option<&SequenceDisposition>,
        &crate::PreparedRawInput,
        &crate::InputPersistence,
    ),
{
    if profile.is_multiplexed_development() && !development {
        return Err(AcquisitionError::DevelopmentConfigurationRequired);
    }
    let policy = safety.policy;
    let observation_limit = if development {
        policy
            .max_duration()
            .min(crate::DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT)
    } else {
        policy.max_duration()
    };
    let (mut guard, preflight) =
        CaptureRunGuard::start_queued(policy, safety.storage_monitor, pipeline, observation_limit)
            .await?;
    let mut summary =
        SeedLinkCaptureSummary::new(policy, profile.reconnect().maximum_attempts(), preflight);
    if development {
        summary.schema_version = if profile.is_multiplexed_development() {
            "eew.seedlink.capture.summary/4"
        } else {
            "eew.seedlink.capture.summary/3"
        };
        summary.development = Some(DevelopmentCaptureContext {
            execution_mode: if profile.is_multiplexed_development() {
                "development_regional_provider"
            } else {
                "development_provider"
            },
            provider_contact_attempted: false,
            receipt_clock_quality: "unqualified_host_utc",
            clock_offset_nanos: None,
            clock_uncertainty_nanos: None,
            data_age_qualified: false,
            maximum_received_frames: policy.max_records().saturating_mul(4),
            maximum_received_bytes: policy.max_original_payload_bytes(),
            received_bytes: 0,
        });
    }
    if let Some(window) = &window
        && window.provisional.is_none()
    {
        summary.schema_version = "eew.seedlink.capture.summary/6";
        summary.verified_intake = Some(VerifiedIntakeSummary {
            pending_limit: window.limit,
            maximum_pending: 0,
            maximum_ack_wait_nanos: 0,
        });
    }
    observe(&SeedLinkCaptureEvent::StorageHealth {
        phase: "preflight",
        storage: preflight.storage,
        state_changed: true,
        stop_reason: None,
    });
    let mut timers = CaptureRunTimers::new(policy);
    let mut inherited = carryover
        .as_mut()
        .and_then(|slot| slot.take())
        .filter(|saved| saved.matches(profile.session()));
    let (mut resume, mut sequences, mut latest_payload) = if let Some(saved) = inherited.as_mut() {
        (
            saved.resume.clone(),
            saved.sequences.clone(),
            saved.latest_payload.clone(),
        )
    } else {
        (
            ResumeState::new(profile.session()),
            SequenceTracker::new(
                profile.session().protocol(),
                profile.session().subscriptions().len(),
            )?,
            BTreeMap::new(),
        )
    };
    let mut reconnect = ReconnectSchedule::new(profile.reconnect());
    let mut connection_attempt = 0_u64;

    loop {
        if shutdown_requested(&shutdown) {
            return Ok(finish_summary(
                summary,
                SeedLinkCaptureTermination::Shutdown,
                None,
                &timers,
                &guard,
            ));
        }
        connection_attempt = connection_attempt.saturating_add(1);
        if let Some(context) = &mut summary.development {
            context.provider_contact_attempted = true;
        }
        observe(&SeedLinkCaptureEvent::ConnectionAttempted { connection_attempt });
        let (session_id, mut session) = if let Some(saved) = inherited.take() {
            summary.reused_transport_session = true;
            observe(&SeedLinkCaptureEvent::Connected {
                connection_attempt,
                session_id: saved.session_id.as_str().to_owned(),
                security: saved.session.security_state(),
                peer_address: saved
                    .session
                    .peer_address()
                    .map(|address| address.to_string()),
                server_software: saved.session.greeting().software().to_owned(),
                server_version: saved.session.greeting().version().to_owned(),
                server_organization: saved.session.greeting().organization().to_owned(),
            });
            (saved.session_id, saved.session)
        } else {
            let session_id = new_session_id(clock, connection_attempt)?;
            let connection = match await_guarded(
                connect_seedlink(profile.session(), &resume),
                &mut timers,
                &mut guard,
                &mut summary,
                &mut shutdown,
                &mut observe,
            )
            .await
            {
                GuardedAwait::Completed(result) => result,
                GuardedAwait::Shutdown => {
                    return Ok(finish_summary(
                        summary,
                        SeedLinkCaptureTermination::Shutdown,
                        None,
                        &timers,
                        &guard,
                    ));
                }
                GuardedAwait::DurationLimit => {
                    return Ok(finish_summary(
                        summary,
                        SeedLinkCaptureTermination::DurationLimit,
                        None,
                        &timers,
                        &guard,
                    ));
                }
                GuardedAwait::RunSafety(reason) => {
                    return Ok(finish_summary(
                        summary,
                        SeedLinkCaptureTermination::RunSafety,
                        Some(reason),
                        &timers,
                        &guard,
                    ));
                }
            };

            match connection {
                Ok(session) => {
                    observe(&SeedLinkCaptureEvent::Connected {
                        connection_attempt,
                        session_id: session_id.as_str().to_owned(),
                        security: session.security_state(),
                        peer_address: session.peer_address().map(|address| address.to_string()),
                        server_software: session.greeting().software().to_owned(),
                        server_version: session.greeting().version().to_owned(),
                        server_organization: session.greeting().organization().to_owned(),
                    });
                    (session_id, session)
                }
                Err(error) => {
                    record_transport_failure(
                        &mut summary,
                        &mut observe,
                        connection_attempt,
                        None,
                        error,
                    );
                    if let Some(end) = schedule_reconnect(
                        &mut reconnect,
                        &mut summary,
                        &mut observe,
                        &mut shutdown,
                        &mut timers,
                        &mut guard,
                        profile.reconnect().maximum_attempts(),
                    )
                    .await?
                    {
                        return finish_from_session_end(summary, end, &timers, &guard);
                    }
                    continue;
                }
            }
        };

        let captured_before = summary.captured_frames;
        let args = SessionArgs {
            profile,
            clock,
            limit,
            session_id: &session_id,
            session: &mut session,
            resume: &mut resume,
            sequences: &mut sequences,
            latest_payload: &mut latest_payload,
            summary: &mut summary,
            shutdown: &mut shutdown,
            timers: &mut timers,
            guard: &mut guard,
            observe: &mut observe,
        };
        let end = match &mut window {
            Some(window) if window.limit > 1 => buffered::run(args, pipeline, window).await?,
            one => match one.as_mut().and_then(|window| window.provisional.as_mut()) {
                Some(observe) => {
                    args.serial(&mut RegionalShadowSink {
                        capture: pipeline,
                        observe,
                    })
                    .await?
                }
                None => args.serial(&mut pipeline.clone()).await?,
            },
        };
        match end {
            SessionEnd::FrameLimit
            | SessionEnd::IngressLimit
            | SessionEnd::RegisteredRecordLimit
            | SessionEnd::DurationLimit => {
                if let Some(slot) = carryover.as_mut()
                    && !shutdown_requested(&shutdown)
                    && summary.excluded_frames == 0
                {
                    **slot = Some(SeedLinkCarryover {
                        config: profile.session().clone(),
                        session,
                        session_id,
                        resume,
                        sequences,
                        latest_payload,
                    });
                    summary.handed_off_transport_session = true;
                }
                return finish_from_session_end(summary, end, &timers, &guard);
            }
            SessionEnd::ReconnectLimit | SessionEnd::RunSafety(_) | SessionEnd::Shutdown => {
                return finish_from_session_end(summary, end, &timers, &guard);
            }
            SessionEnd::Transport(error) => {
                if summary.captured_frames > captured_before {
                    reconnect.record_success();
                }
                record_transport_failure(
                    &mut summary,
                    &mut observe,
                    connection_attempt,
                    Some(session_id.as_str()),
                    error,
                );
                if let Some(end) = schedule_reconnect(
                    &mut reconnect,
                    &mut summary,
                    &mut observe,
                    &mut shutdown,
                    &mut timers,
                    &mut guard,
                    profile.reconnect().maximum_attempts(),
                )
                .await?
                {
                    return finish_from_session_end(summary, end, &timers, &guard);
                }
            }
        }
    }
}

fn finish_from_session_end(
    summary: SeedLinkCaptureSummary,
    end: SessionEnd,
    timers: &CaptureRunTimers,
    guard: &CaptureRunGuard,
) -> Result<SeedLinkCaptureSummary, AcquisitionError> {
    match end {
        SessionEnd::IngressLimit => Ok(finish_summary(
            summary,
            SeedLinkCaptureTermination::IngressLimit,
            None,
            timers,
            guard,
        )),
        SessionEnd::FrameLimit => Ok(finish_summary(
            summary,
            SeedLinkCaptureTermination::FrameLimit,
            None,
            timers,
            guard,
        )),
        SessionEnd::RegisteredRecordLimit => Ok(finish_summary(
            summary,
            SeedLinkCaptureTermination::RegisteredRecordLimit,
            None,
            timers,
            guard,
        )),
        SessionEnd::DurationLimit => Ok(finish_summary(
            summary,
            SeedLinkCaptureTermination::DurationLimit,
            None,
            timers,
            guard,
        )),
        SessionEnd::ReconnectLimit => Ok(finish_summary(
            summary,
            SeedLinkCaptureTermination::ReconnectLimit,
            None,
            timers,
            guard,
        )),
        SessionEnd::RunSafety(reason) => Ok(finish_summary(
            summary,
            SeedLinkCaptureTermination::RunSafety,
            Some(reason),
            timers,
            guard,
        )),
        SessionEnd::Shutdown => Ok(finish_summary(
            summary,
            SeedLinkCaptureTermination::Shutdown,
            None,
            timers,
            guard,
        )),
        SessionEnd::Transport(error) => Err(error.into()),
    }
}

struct SessionArgs<'a, S, F> {
    profile: &'a ValidatedSeedLinkProvider,
    clock: &'a dyn Clock,
    limit: SeedLinkCaptureLimit,
    session_id: &'a TransportSessionId,
    session: &'a mut SeedLinkSession<S>,
    resume: &'a mut ResumeState,
    sequences: &'a mut SequenceTracker,
    latest_payload: &'a mut BTreeMap<String, [u8; 32]>,
    summary: &'a mut SeedLinkCaptureSummary,
    shutdown: &'a mut watch::Receiver<bool>,
    timers: &'a mut CaptureRunTimers,
    guard: &'a mut CaptureRunGuard,
    observe: &'a mut F,
}

impl<S: AsyncRead + AsyncWrite + Unpin, F: FnMut(&SeedLinkCaptureEvent)> SessionArgs<'_, S, F> {
    async fn serial(
        self,
        sink: &mut impl AcquisitionCaptureSink,
    ) -> Result<SessionEnd, AcquisitionError> {
        capture_session(
            self.profile,
            sink,
            self.clock,
            self.limit,
            self.session_id,
            self.session,
            self.resume,
            self.sequences,
            self.latest_payload,
            self.summary,
            self.shutdown,
            self.timers,
            self.guard,
            self.observe,
        )
        .await
    }
}

#[allow(clippy::too_many_arguments)]
async fn capture_session<S, F, C>(
    profile: &ValidatedSeedLinkProvider,
    capture_sink: &mut C,
    clock: &dyn Clock,
    limit: SeedLinkCaptureLimit,
    session_id: &TransportSessionId,
    session: &mut SeedLinkSession<S>,
    resume: &mut ResumeState,
    sequences: &mut SequenceTracker,
    latest_payload: &mut BTreeMap<String, [u8; 32]>,
    summary: &mut SeedLinkCaptureSummary,
    shutdown: &mut watch::Receiver<bool>,
    timers: &mut CaptureRunTimers,
    guard: &mut CaptureRunGuard,
    observe: &mut F,
) -> Result<SessionEnd, AcquisitionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(&SeedLinkCaptureEvent),
    C: AcquisitionCaptureSink,
{
    loop {
        if let Some(context) = &summary.development
            && (summary.received_frames >= context.maximum_received_frames
                || context.received_bytes.saturating_add(
                    u64::try_from(profile.session().frame_limits().max_frame_bytes())
                        .unwrap_or(u64::MAX),
                ) > context.maximum_received_bytes)
        {
            return Ok(SessionEnd::IngressLimit);
        }
        if limit.reached(summary.captured_frames) {
            return Ok(SessionEnd::FrameLimit);
        }
        if summary.captured_frames >= guard.policy().max_records() {
            return Ok(SessionEnd::RegisteredRecordLimit);
        }
        let frame = match await_guarded(
            session.next_frame(),
            timers,
            guard,
            summary,
            shutdown,
            observe,
        )
        .await
        {
            GuardedAwait::Completed(result) => match result {
                Ok(frame) => frame,
                Err(error) => return Ok(SessionEnd::Transport(error)),
            },
            GuardedAwait::Shutdown => {
                summary.unresolved_transport_boundaries =
                    summary.unresolved_transport_boundaries.saturating_add(1);
                return Ok(SessionEnd::Shutdown);
            }
            GuardedAwait::DurationLimit => {
                summary.unresolved_transport_boundaries =
                    summary.unresolved_transport_boundaries.saturating_add(1);
                return Ok(SessionEnd::DurationLimit);
            }
            GuardedAwait::RunSafety(reason) => {
                summary.unresolved_transport_boundaries =
                    summary.unresolved_transport_boundaries.saturating_add(1);
                return Ok(SessionEnd::RunSafety(reason));
            }
        };
        summary.received_frames = summary.received_frames.checked_add(1).ok_or(
            AcquisitionError::RunAccountingOverflow {
                field: "received_frames",
            },
        )?;
        // Take the receipt reading before even the bounded observation callback.
        let reading = clock.now();
        observe(&SeedLinkCaptureEvent::FrameReceived {
            session_id: session_id.as_str().to_owned(),
            wire_sequence: frame.sequence(),
            original_payload_bytes: frame.raw_bytes().len(),
        });
        // Stamp the complete-frame boundary before storage probing/queuing.
        let reading = reading?;
        if let Some(context) = &mut summary.development {
            context.received_bytes = context
                .received_bytes
                .saturating_add(u64::try_from(frame.raw_bytes().len()).unwrap_or(u64::MAX));
        }
        // Keep the confirmed tracker intact across every refusal, including
        // a storage stop or cancelled wait before the capture was attempted.
        let order = FrameOrder::classify(profile, &frame, sequences, latest_payload)?;
        if let Some(sequence) = order.skip {
            record_skipped(summary, session_id, frame.sequence(), sequence, observe);
            continue;
        }

        let original_payload_bytes = u64::try_from(frame.raw_bytes().len()).map_err(|_| {
            AcquisitionError::RunAccountingOverflow {
                field: "original_payload_bytes",
            }
        })?;
        let stop = match guard
            .project_record(
                summary.captured_frames,
                summary.captured_original_payload_bytes,
                frame.raw_bytes().len(),
                timers.deadline,
            )
            .await
        {
            Ok(check) => record_storage_check(summary, guard, check, "before_record", observe)
                .map(SessionEnd::RunSafety),
            Err(StorageObservationError::Deadline) => Some(SessionEnd::DurationLimit),
            Err(StorageObservationError::Capture(error)) => Some(SessionEnd::RunSafety(
                record_probe_failure(summary, &error, "before_record", observe),
            )),
        };
        if let Some(end) = stop
            .or_else(|| (Instant::now() >= timers.deadline).then_some(SessionEnd::DurationLimit))
        {
            record_excluded_frame(
                summary,
                session_id,
                frame.sequence(),
                original_payload_bytes,
                end.unwritten_frame_reason(),
                observe,
            )?;
            return Ok(end);
        }

        let record = order.stamp(profile, session_id, reading, &frame)?;
        let source_identity = record.metadata().identity().source().clone();
        let context = CaptureContext {
            station: order.station_key.as_ref(),
            sequence: order.disposition.as_ref(),
            deadline: summary.development.as_ref().map(|_| {
                timers
                    .deadline
                    .min(Instant::now() + crate::DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT)
            }),
        };
        let capture = capture_sink.capture_record(record, context).await?;
        order.confirm(
            profile,
            session_id,
            &frame,
            reading.utc,
            &source_identity,
            capture,
            resume,
            sequences,
            latest_payload,
            summary,
            observe,
        )?;
        match guard
            .check_storage(summary.captured_frames, timers.deadline)
            .await
        {
            Ok(check) => {
                if let Some(reason) =
                    record_storage_check(summary, guard, check, "after_capture", observe)
                {
                    return Ok(SessionEnd::RunSafety(reason));
                }
            }
            Err(StorageObservationError::Deadline) => return Ok(SessionEnd::DurationLimit),
            Err(StorageObservationError::Capture(error)) => {
                let reason = record_probe_failure(summary, &error, "after_capture", observe);
                return Ok(SessionEnd::RunSafety(reason));
            }
        }
    }
}

fn is_overlap(disposition: Option<SequenceDisposition>) -> bool {
    matches!(
        disposition,
        Some(SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. })
    )
}

fn record_skipped(
    summary: &mut SeedLinkCaptureSummary,
    session: &TransportSessionId,
    sequence: u64,
    disposition: SequenceDisposition,
    observe: &mut impl FnMut(&SeedLinkCaptureEvent),
) {
    summary.skipped_overlaps = summary.skipped_overlaps.saturating_add(1);
    observe(&SeedLinkCaptureEvent::OverlapSkipped {
        session_id: session.as_str().to_owned(),
        wire_sequence: sequence,
        sequence: disposition,
    });
}

struct FrameOrder {
    station_key: Option<eew_ingest::SeedLinkStationKey>,
    station_id: Option<String>,
    disposition: Option<SequenceDisposition>,
    payload_hash: [u8; 32],
    skip: Option<SequenceDisposition>,
}

impl FrameOrder {
    fn classify(
        profile: &ValidatedSeedLinkProvider,
        frame: &ExactSeedLinkFrame,
        sequences: &SequenceTracker,
        latest_payload: &BTreeMap<String, [u8; 32]>,
    ) -> Result<Self, AcquisitionError> {
        let station_key = if profile.is_multiplexed_development() {
            profile
                .session()
                .subscriptions()
                .iter()
                .find(|s| {
                    frame.station_id()
                        == Some(format!("{}_{}", s.key().network(), s.key().station()).as_str())
                })
                .map(|s| s.key().clone())
        } else {
            Some(profile.station_key().clone())
        };
        let station_id = station_key
            .as_ref()
            .map(|s| format!("{}_{}", s.network(), s.station()));
        let disposition = station_id
            .as_ref()
            .map(|s| sequences.classify(s, frame.sequence()))
            .transpose()?;
        let overlap = is_overlap(disposition);
        let payload_hash: [u8; 32] = Sha256::digest(frame.raw_bytes()).into();
        let proved_repeat = matches!(disposition, Some(SequenceDisposition::Duplicate { .. }))
            && station_id.as_ref().and_then(|s| latest_payload.get(s)) == Some(&payload_hash);
        let skip = disposition
            .filter(|_| overlap && (!profile.is_multiplexed_development() || proved_repeat));
        Ok(Self {
            station_key,
            station_id,
            disposition,
            payload_hash,
            skip,
        })
    }

    fn stamp(
        &self,
        profile: &ValidatedSeedLinkProvider,
        session_id: &TransportSessionId,
        reading: crate::ClockReading,
        frame: &ExactSeedLinkFrame,
    ) -> Result<RawTransportRecord, AcquisitionError> {
        let source_identity = if !profile.is_multiplexed_development() {
            profile.source_identity().clone()
        } else if let Some(key) = &self.station_key {
            profile.subscription_identity(key)?
        } else {
            let source = format!(
                "SEEDLINK_UNROUTED:{}",
                eew_domain::ContentHash::from_bytes(self.payload_hash)
            );
            eew_domain::SourceIdentity::new(&source, &source)?
        };
        let identity = RecordIdentity::new(
            profile.provider_id().clone(),
            profile.endpoint_id().clone(),
            session_id.clone(),
            source_identity,
            RecordSequence::new(frame.sequence())?,
        );
        Ok(RawTransportRecord::new(
            RawRecordMetadata::new(
                identity,
                reading.utc,
                reading.monotonic,
                EvidenceClass::ComponentOnly,
            ),
            frame.raw_bytes().to_vec(),
        )?)
    }

    #[allow(clippy::too_many_arguments)]
    fn confirm(
        &self,
        profile: &ValidatedSeedLinkProvider,
        session_id: &TransportSessionId,
        frame: &ExactSeedLinkFrame,
        receipt_utc: eew_domain::ServerReceiptTimestamp,
        source_identity: &eew_domain::SourceIdentity,
        capture: CaptureReceipt,
        resume: &mut ResumeState,
        sequences: &mut SequenceTracker,
        latest_payload: &mut BTreeMap<String, [u8; 32]>,
        summary: &mut SeedLinkCaptureSummary,
        observe: &mut impl FnMut(&SeedLinkCaptureEvent),
    ) -> Result<(), AcquisitionError> {
        if let (Some(key), Some(station_id)) = (&self.station_key, &self.station_id) {
            let cursor = match self.disposition {
                Some(SequenceDisposition::Reordered { highest_seen, .. }) => highest_seen,
                _ => frame.sequence(),
            };
            resume.set_cursor(profile.session(), key, cursor)?;
            sequences.observe(station_id, frame.sequence())?;
            if profile.is_multiplexed_development() {
                if !is_overlap(self.disposition) {
                    latest_payload.insert(station_id.clone(), self.payload_hash);
                }
                summary
                    .durable_resume_sequences
                    .insert(station_id.clone(), cursor);
            } else {
                summary.durable_resume_sequence = Some(cursor);
            }
        }
        summary.captured_frames = summary.captured_frames.checked_add(1).ok_or(
            AcquisitionError::RunAccountingOverflow {
                field: "captured_frames",
            },
        )?;
        if is_overlap(self.disposition) {
            summary.retained_unproved_overlap_frames =
                summary.retained_unproved_overlap_frames.saturating_add(1);
        }
        summary.captured_original_payload_bytes = summary
            .captured_original_payload_bytes
            .checked_add(u64::try_from(frame.raw_bytes().len()).map_err(|_| {
                AcquisitionError::RunAccountingOverflow {
                    field: "original_payload_bytes",
                }
            })?)
            .ok_or(AcquisitionError::RunAccountingOverflow {
                field: "captured_original_payload_bytes",
            })?;
        match self.disposition {
            Some(SequenceDisposition::Discontinuity { .. }) => {
                summary.sequence_discontinuities =
                    summary.sequence_discontinuities.saturating_add(1);
            }
            Some(SequenceDisposition::Reset { .. }) => {
                summary.sequence_resets = summary.sequence_resets.saturating_add(1);
            }
            Some(SequenceDisposition::LegacyV3Wrap { .. }) => {
                summary.legacy_v3_wraps = summary.legacy_v3_wraps.saturating_add(1);
            }
            Some(SequenceDisposition::First { .. } | SequenceDisposition::Contiguous { .. }) => {}
            Some(SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. }) => {
            }
            None => {
                summary.unrouted_captured_frames =
                    summary.unrouted_captured_frames.saturating_add(1);
            }
        }
        if let Some(sequence) = self.disposition {
            let waveform = observe_waveform(profile, frame, receipt_utc, summary);
            observe(&SeedLinkCaptureEvent::Captured {
                provider_id: profile.provider_id().as_str().to_owned(),
                endpoint_id: profile.endpoint_id().as_str().to_owned(),
                session_id: session_id.as_str().to_owned(),
                configured_subscription: source_identity.original().to_owned(),
                wire_station_id: frame.station_id().map(str::to_owned),
                wire_sequence: frame.sequence(),
                sequence,
                capture: Box::new(capture),
                waveform,
            });
        } else {
            observe(&SeedLinkCaptureEvent::CapturedUnrouted {
                provider_id: profile.provider_id().as_str().to_owned(),
                endpoint_id: profile.endpoint_id().as_str().to_owned(),
                session_id: session_id.as_str().to_owned(),
                wire_station_id: frame.station_id().map(str::to_owned),
                wire_sequence: frame.sequence(),
                capture: Box::new(capture),
            });
        }
        Ok(())
    }
}

fn observe_waveform(
    profile: &ValidatedSeedLinkProvider,
    frame: &ExactSeedLinkFrame,
    receipt: eew_domain::ServerReceiptTimestamp,
    summary: &mut SeedLinkCaptureSummary,
) -> WaveformObservation {
    let admitted = match admit_seedlink_waveform(frame, MiniSeedLimits::default()) {
        Ok(admitted) => admitted,
        Err(error) => {
            return WaveformObservation::Unavailable {
                stream: None,
                reason: error.to_string(),
            };
        }
    };
    let stream = admitted.source().source().canonical().to_owned();
    let subscription = profile.session().subscriptions().iter().find(|s| {
        s.key().network() == admitted.source().network()
            && s.key().station() == admitted.source().station()
    });
    let legacy_mismatch = !profile.is_multiplexed_development()
        && (admitted.source().network() != profile.station_key().network()
            || admitted.source().station() != profile.station_key().station());
    let wire_mismatch = profile.is_multiplexed_development()
        && frame.station_id()
            != Some(
                format!(
                    "{}_{}",
                    admitted.source().network(),
                    admitted.source().station()
                )
                .as_str(),
            );
    if subscription.is_none() || legacy_mismatch || wire_mismatch {
        return WaveformObservation::Unavailable {
            stream: Some(stream),
            reason: "decoded waveform station differs from the configured subscription".to_owned(),
        };
    }
    if summary.development.is_some() {
        let source = admitted.source();
        let selector = match profile.session().protocol() {
            eew_ingest::SeedLinkProtocol::V3 => {
                format!("{}{}.D", source.location(), source.channel())
            }
            eew_ingest::SeedLinkProtocol::V4 => {
                if profile.is_multiplexed_development() {
                    let suffix = match frame.format() {
                        eew_ingest::SeedLinkPayloadFormat::MiniSeed2 => "2D",
                        eew_ingest::SeedLinkPayloadFormat::MiniSeed3 => "3D",
                        _ => {
                            return WaveformObservation::Unavailable {
                                stream: Some(stream),
                                reason: "unsupported regional waveform format".to_owned(),
                            };
                        }
                    };
                    let prefix = format!("FDSN:{}_{}_", source.network(), source.station());
                    let Some(stream_id) = source.source().canonical().strip_prefix(&prefix) else {
                        return WaveformObservation::Unavailable {stream:Some(stream),reason:"regional canonical source does not contain the exact station prefix".to_owned()};
                    };
                    format!("{stream_id}.{suffix}")
                } else {
                    format!("{}_{}.D", source.location(), source.channel())
                }
            }
        };
        if !subscription.is_some_and(|s| s.selectors().contains(&selector)) {
            return WaveformObservation::Unavailable {
                stream: Some(stream),
                reason:
                    "decoded channel/location differs from the configured development selectors"
                        .to_owned(),
            };
        }
        return WaveformObservation::AdmittedUnqualifiedClock {
            stream,
            sample_start_utc: admitted.start_time_utc(),
            sample_end_exclusive_utc: admitted.expected_next_sample_time_utc(),
            timing_quality_percent: admitted.timing_quality().timing_quality_percent,
        };
    }
    let age = match receipt.data_age_since(admitted.expected_next_sample_time_utc()) {
        Ok(age) => age.duration().nanos(),
        Err(error) => {
            return WaveformObservation::Unavailable {
                stream: Some(stream),
                reason: error.to_string(),
            };
        }
    };
    if summary
        .latest_data_age_nanos_by_stream
        .contains_key(&stream)
        || summary.latest_data_age_nanos_by_stream.len() < MAX_SUMMARY_STREAMS
    {
        summary
            .latest_data_age_nanos_by_stream
            .insert(stream.clone(), age);
    } else {
        summary.summary_stream_capacity_exceeded =
            summary.summary_stream_capacity_exceeded.saturating_add(1);
    }
    WaveformObservation::Admitted {
        stream,
        data_age_nanos: age,
        timing_quality_percent: admitted.timing_quality().timing_quality_percent,
    }
}

fn record_transport_failure<F>(
    summary: &mut SeedLinkCaptureSummary,
    observe: &mut F,
    connection_attempt: u64,
    session_id: Option<&str>,
    error: SeedLinkTransportError,
) where
    F: FnMut(&SeedLinkCaptureEvent),
{
    summary.transport_failures = summary.transport_failures.saturating_add(1);
    observe(&SeedLinkCaptureEvent::TransportFailure {
        connection_attempt,
        session_id: session_id.map(str::to_owned),
        category: transport_error_category(&error),
        message: error.to_string(),
    });
}

async fn schedule_reconnect<F>(
    reconnect: &mut ReconnectSchedule,
    summary: &mut SeedLinkCaptureSummary,
    observe: &mut F,
    shutdown: &mut watch::Receiver<bool>,
    timers: &mut CaptureRunTimers,
    guard: &mut CaptureRunGuard,
    maximum_total_reconnects: u32,
) -> Result<Option<SessionEnd>, AcquisitionError>
where
    F: FnMut(&SeedLinkCaptureEvent),
{
    if summary.reconnects_scheduled >= u64::from(maximum_total_reconnects) {
        return Ok(Some(SessionEnd::ReconnectLimit));
    }
    match reconnect.after_failure() {
        ReconnectDecision::Retry { attempt, delay } => {
            summary.reconnects_scheduled = summary.reconnects_scheduled.checked_add(1).ok_or(
                AcquisitionError::RunAccountingOverflow {
                    field: "reconnects_scheduled",
                },
            )?;
            observe(&SeedLinkCaptureEvent::ReconnectScheduled {
                attempt,
                delay_millis: duration_millis(delay),
            });
            match await_guarded(
                tokio::time::sleep(delay),
                timers,
                guard,
                summary,
                shutdown,
                observe,
            )
            .await
            {
                GuardedAwait::Completed(()) => Ok(None),
                GuardedAwait::Shutdown => Ok(Some(SessionEnd::Shutdown)),
                GuardedAwait::DurationLimit => Ok(Some(SessionEnd::DurationLimit)),
                GuardedAwait::RunSafety(reason) => Ok(Some(SessionEnd::RunSafety(reason))),
            }
        }
        ReconnectDecision::Exhausted { .. } => Ok(Some(SessionEnd::ReconnectLimit)),
    }
}

fn new_session_id(
    clock: &dyn Clock,
    connection_attempt: u64,
) -> Result<TransportSessionId, AcquisitionError> {
    let reading = clock.now()?;
    Ok(TransportSessionId::new(format!(
        "seedlink-{}-{}-{connection_attempt}",
        process::id(),
        reading.utc.utc().unix_nanos()
    ))?)
}

fn shutdown_requested(shutdown: &watch::Receiver<bool>) -> bool {
    *shutdown.borrow()
}

fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn transport_error_category(error: &SeedLinkTransportError) -> &'static str {
    match error {
        SeedLinkTransportError::InvalidConfiguration { .. }
        | SeedLinkTransportError::ResumeConfigurationMismatch => "configuration",
        SeedLinkTransportError::DnsTimeout { .. }
        | SeedLinkTransportError::Dns { .. }
        | SeedLinkTransportError::NoResolvedAddress => "dns",
        SeedLinkTransportError::ConnectTimeout { .. }
        | SeedLinkTransportError::Connect { .. }
        | SeedLinkTransportError::PeerMismatch { .. } => "connect",
        SeedLinkTransportError::TlsConfiguration { .. }
        | SeedLinkTransportError::TlsServerName { .. }
        | SeedLinkTransportError::TlsTimeout { .. }
        | SeedLinkTransportError::TlsHandshake { .. } => "tls",
        SeedLinkTransportError::NegotiationTimeout { .. }
        | SeedLinkTransportError::NegotiationIo { .. }
        | SeedLinkTransportError::ResponseLineTooLong { .. }
        | SeedLinkTransportError::MalformedResponseLine { .. }
        | SeedLinkTransportError::CommandEncoding { .. }
        | SeedLinkTransportError::Protocol { .. }
        | SeedLinkTransportError::ServerRejected { .. } => "negotiation",
        SeedLinkTransportError::Frame(FrameReadError::CleanEof) => "clean_eof",
        SeedLinkTransportError::Frame(FrameReadError::Truncated { .. }) => "truncated_frame",
        SeedLinkTransportError::Frame(FrameReadError::Timeout { .. }) => "frame_timeout",
        SeedLinkTransportError::Frame(FrameReadError::Io { .. }) => "frame_io",
        SeedLinkTransportError::Frame(FrameReadError::Frame(_)) => "malformed_frame",
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        error::Error,
        io,
        path::Path,
        sync::{Arc, Mutex},
    };

    use eew_capture::{
        CaptureError, CaptureRunLedgerBounds, CaptureRunLedgerRegistration, CaptureStorage,
        CaptureStorageIdentity, CaptureStorageMonitor, CaptureStorageSnapshot,
        FilesystemCaptureStorage, verify_capture_directory,
    };
    use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
    use eew_ingest::{FrameError, SeedLinkProtocol, negotiate_seedlink_stream};
    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
    use tempfile::TempDir;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};

    use crate::{
        AppConfig, ConfigValidationContext, ExactPriorityCaptureVerifier, GroundworkPipeline,
        ManualClock, PriorityCaptureVerificationFailure, PriorityCaptureVerifier,
        SingleUnresolvedCaptureTeeIngress, SingleUnresolvedCaptureTeeIngressError, ValidatedConfig,
    };

    use super::*;

    const GREETING_V4: &[u8] =
        b"SeedLink v4.0 (fixture) :: SLPROTO:4.0 SLPROTO:3.1\r\nFixture network\r\n";

    fn ignore_capture_event(_event: &SeedLinkCaptureEvent) {}

    fn validated_config(path: &Path) -> Result<ValidatedConfig, Box<dyn Error>> {
        let path = path.to_string_lossy().replace('\\', "/");
        let ledger_parent = format!("{path}-ledgers");
        let activation_path = format!("{path}-activation.json");
        let raw: AppConfig = toml::from_str(&format!(
            r#"
                schema_version = 3
                [runtime]
                channel_capacity = 4
                [capture]
                max_payload_bytes = 8192
                [capture.run_safety]
                max_duration_millis = 60000
                capacity_check_interval_millis = 1000
                max_records = 100
                max_original_payload_bytes = 1048576
                max_finalized_bytes = 33554432
                max_temporary_bytes = 1048576
                max_file_count = 200
                max_staging_bytes = 1048576
                warning_free_bytes = 4194304
                stop_free_bytes = 2097152
                reserved_operator_bytes = 1048576
                [capture.data_directory]
                kind = "absolute"
                path = "{path}"
                [capture.ledger_parent]
                kind = "absolute"
                path = "{ledger_parent}"
                [capture.integration]
                mode = "reserved_multi_inflight"
                maximum_in_flight_records = 4
                priority_queue_capacity = 4
                persistence_queue_capacity = 4
                admission_timeout_millis = 1000
                shutdown_drain_timeout_millis = 5000
                maximum_exposure_events = 1024
                maximum_exposure_object_bytes = 65536
                capture_run_ledger_child_identity = "capture-run-ledger-v2"
                acquisition_exposure_child_identity = "acquisition-exposure-v1"
                execution_mode = "registered_live"
                evidence_class = "prospective"
                activation_registration_id = "synthetic-acquisition-tests"
                activation_registration_path = "{activation_path}"
                activation_registration_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                [provider]
                enabled = true
                id = "fixture-provider"
                [provider.seedlink]
                host = "seedlink.test"
                port = 18500
                protocol = "v4"
                security = "plaintext"
                network = "FR"
                station = "ABJF"
                selectors = ["00_HH?.D"]
                user_agent = "experimental-eew/0.1"
                connection_timeout_ms = 2000
                negotiation_timeout_ms = 2000
                frame_timeout_ms = 2000
                max_v4_payload_bytes = 4096
                max_frame_bytes = 4368
                reconnect_initial_ms = 1
                reconnect_maximum_ms = 2
                reconnect_maximum_attempts = 2
            "#
        ))?;
        Ok(ValidatedConfig::validate(
            raw,
            &ConfigValidationContext::new(None, path.into()),
        )?)
    }

    fn capture_state(
        config: &ValidatedConfig,
        storage: &Arc<FilesystemCaptureStorage>,
    ) -> Result<(CaptureRunGuard, CaptureRunTimers, SeedLinkCaptureSummary), Box<dyn Error>> {
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let policy = *config
            .capture_run_policy()
            .ok_or("capture run policy missing")?;
        let monitor: Arc<dyn CaptureStorageMonitor> = storage.clone();
        let (guard, preflight) = CaptureRunGuard::start(policy, monitor)?;
        let summary =
            SeedLinkCaptureSummary::new(policy, profile.reconnect().maximum_attempts(), preflight);
        Ok((guard, CaptureRunTimers::new(policy), summary))
    }

    fn tee_registration(
        run_id: &str,
        config: &ValidatedConfig,
    ) -> Result<CaptureRunLedgerRegistration, Box<dyn Error>> {
        let policy = *config
            .capture_run_policy()
            .ok_or("capture run policy missing")?;
        Ok(CaptureRunLedgerRegistration::new(
            run_id,
            EvidenceClass::ComponentOnly,
            CaptureRunLedgerBounds::new(policy.max_records(), 1, 1, 1, 1_000, 2_000)?,
        )?)
    }

    struct FailingPriorityVerifier;

    impl PriorityCaptureVerifier for FailingPriorityVerifier {
        fn verify(
            &self,
            _record: &RawTransportRecord,
            _admitted: &eew_capture::CaptureRecordFingerprint,
        ) -> Result<eew_capture::CaptureRecordFingerprint, PriorityCaptureVerificationFailure>
        {
            match PriorityCaptureVerificationFailure::new("fixture_failure") {
                Ok(failure) => Err(failure),
                Err(_) => unreachable!("static verifier category must be valid"),
            }
        }
    }

    struct FailingWriteStorage {
        inner: FilesystemCaptureStorage,
    }

    impl CaptureStorage for FailingWriteStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            self.inner.storage_identity()
        }

        fn write_immutable(&self, _file_name: &str, _bytes: &[u8]) -> Result<(), CaptureError> {
            Err(CaptureError::StorageFailure {
                operation: "fixture_write",
                message: "injected persistence failure".to_owned(),
            })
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

    struct ScriptedMonitor {
        snapshots: Mutex<VecDeque<CaptureStorageSnapshot>>,
    }

    impl ScriptedMonitor {
        fn new(snapshots: Vec<CaptureStorageSnapshot>) -> Self {
            Self {
                snapshots: Mutex::new(snapshots.into()),
            }
        }
    }

    impl CaptureStorageMonitor for ScriptedMonitor {
        fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
            self.snapshots
                .lock()
                .map_err(|_| CaptureError::StorageFailure {
                    operation: "scripted_acquisition_monitor",
                    message: "lock poisoned".to_owned(),
                })?
                .pop_front()
                .ok_or(CaptureError::StorageFailure {
                    operation: "scripted_acquisition_monitor",
                    message: "script exhausted".to_owned(),
                })
        }
    }

    fn scripted_capture_state(
        config: &ValidatedConfig,
        snapshots: Vec<CaptureStorageSnapshot>,
    ) -> Result<(CaptureRunGuard, CaptureRunTimers, SeedLinkCaptureSummary), Box<dyn Error>> {
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let policy = *config
            .capture_run_policy()
            .ok_or("capture run policy missing")?;
        let monitor: Arc<dyn CaptureStorageMonitor> = Arc::new(ScriptedMonitor::new(snapshots));
        let (guard, preflight) = CaptureRunGuard::start(policy, monitor)?;
        let summary =
            SeedLinkCaptureSummary::new(policy, profile.reconnect().maximum_attempts(), preflight);
        Ok((guard, CaptureRunTimers::new(policy), summary))
    }

    fn clock() -> Result<ManualClock, Box<dyn Error>> {
        Ok(ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(10),
        ))
    }

    fn valid_miniseed_v3() -> Result<Vec<u8>, miniseed_rs::MseedError> {
        encode(
            &MseedRecord::new_v3()
                .with_nslc("FR", "ABJF", "00", "HHZ")
                .with_start_time(NanoTime {
                    year: 2026,
                    day: 226,
                    hour: 1,
                    minute: 2,
                    second: 3,
                    nanosecond: 400_000_000,
                })
                .with_sample_rate(100.0)
                .with_encoding(EncodingFormat::Int32)
                .with_samples(Samples::Int(vec![1, -2, 3, -4])),
        )
    }

    fn v4_frame(sequence: u64, payload: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
        let station = b"FR_ABJF";
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"SE");
        bytes.push(b'3');
        bytes.push(b'D');
        bytes.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
        bytes.extend_from_slice(&sequence.to_le_bytes());
        bytes.push(u8::try_from(station.len())?);
        bytes.extend_from_slice(station);
        bytes.extend_from_slice(payload);
        Ok(bytes)
    }

    async fn read_line<S>(stream: &mut S) -> io::Result<String>
    where
        S: AsyncRead + Unpin,
    {
        let mut bytes = Vec::new();
        loop {
            let byte = stream.read_u8().await?;
            bytes.push(byte);
            if bytes.ends_with(b"\r\n") {
                bytes.truncate(bytes.len().saturating_sub(2));
                return String::from_utf8(bytes)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
            }
            if bytes.len() > 8_192 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "test command exceeded bound",
                ));
            }
        }
    }

    async fn mock_v4_server<S>(
        mut stream: S,
        expected_data: String,
        frames: Vec<Vec<u8>>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let expected = [
            "HELLO",
            "SLPROTO 4.0",
            "USERAGENT experimental-eew/0.1",
            "STATION FR_ABJF",
            "SELECT 00_HH?.D",
            expected_data.as_str(),
            "END",
        ];
        for (index, expected_line) in expected.iter().enumerate() {
            let actual = read_line(&mut stream).await?;
            if actual != *expected_line {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("expected {expected_line}, received {actual}"),
                ));
            }
            if index == 0 {
                stream.write_all(GREETING_V4).await?;
            } else if *expected_line != "END" {
                stream.write_all(b"OK\r\n").await?;
            }
            stream.flush().await?;
        }
        for frame in frames {
            stream.write_all(&frame).await?;
        }
        stream.flush().await
    }

    async fn mock_v4_server_holding<S>(
        mut stream: S,
        expected_data: String,
        release: tokio::sync::oneshot::Receiver<()>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let expected = [
            "HELLO",
            "SLPROTO 4.0",
            "USERAGENT experimental-eew/0.1",
            "STATION FR_ABJF",
            "SELECT 00_HH?.D",
            expected_data.as_str(),
            "END",
        ];
        for (index, expected_line) in expected.iter().enumerate() {
            let actual = read_line(&mut stream).await?;
            if actual != *expected_line {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("expected {expected_line}, received {actual}"),
                ));
            }
            if index == 0 {
                stream.write_all(GREETING_V4).await?;
            } else if *expected_line != "END" {
                stream.write_all(b"OK\r\n").await?;
            }
            stream.flush().await?;
        }
        let _release_result = release.await;
        Ok(())
    }

    async fn session(
        profile: &ValidatedSeedLinkProvider,
        resume: &ResumeState,
        expected_data: &str,
        frames: Vec<Vec<u8>>,
    ) -> Result<SeedLinkSession<DuplexStream>, Box<dyn Error>> {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(mock_v4_server(server, expected_data.to_owned(), frames));
        let session = negotiate_seedlink_stream(client, profile.session(), resume).await?;
        server_task.await??;
        Ok(session)
    }

    async fn holding_session(
        profile: &ValidatedSeedLinkProvider,
        resume: &ResumeState,
    ) -> Result<
        (
            SeedLinkSession<DuplexStream>,
            tokio::sync::oneshot::Sender<()>,
            tokio::task::JoinHandle<io::Result<()>>,
        ),
        Box<dyn Error>,
    > {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let (release_sender, release_receiver) = tokio::sync::oneshot::channel();
        let server_task = tokio::spawn(mock_v4_server_holding(
            server,
            "DATA".to_owned(),
            release_receiver,
        ));
        let session = negotiate_seedlink_stream(client, profile.session(), resume).await?;
        Ok((session, release_sender, server_task))
    }

    #[tokio::test]
    async fn tee_composition_advances_resume_and_event_only_after_durable_success()
    -> Result<(), Box<dyn Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let config = validated_config(capture_dir.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let payload = valid_miniseed_v3()?;
        let exact_frame = v4_frame(10, &payload)?;
        let storage = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        let mut ingress = SingleUnresolvedCaptureTeeIngress::start(
            storage.clone(),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            tee_registration("acquisition-tee-success", &config)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let mut session = session(profile, &resume, "DATA", vec![exact_frame]).await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let mut events = Vec::new();
        let end = capture_session(
            profile,
            &mut ingress,
            &clock()?,
            SeedLinkCaptureLimit::frames(1)?,
            &TransportSessionId::new("fixture-tee-success")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(end, SessionEnd::FrameLimit));
        assert_eq!(summary.captured_frames, 1);
        assert_eq!(summary.durable_resume_sequence, Some(10));
        assert_eq!(resume.cursor(profile.station_key()), Some(10));
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, SeedLinkCaptureEvent::Captured { .. }))
                .count(),
            1
        );
        assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 1);

        let tee = ingress.shutdown().await?;
        assert_eq!(tee.admitted_records, 1);
        assert_eq!(tee.resolved_records, 1);
        assert_eq!(tee.acquisition_committed_records, 1);
        assert!(tee.normal_final_verified);
        assert!(tee.capture_cross_check_passed);
        Ok(())
    }

    #[tokio::test]
    async fn tee_priority_loss_keeps_raw_but_rolls_back_sequence_resume_and_event()
    -> Result<(), Box<dyn Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let config = validated_config(capture_dir.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let exact_frame = v4_frame(10, &valid_miniseed_v3()?)?;
        let storage = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        let mut ingress = SingleUnresolvedCaptureTeeIngress::start(
            storage.clone(),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            tee_registration("acquisition-tee-priority-loss", &config)?,
            Arc::new(FailingPriorityVerifier),
        )?;
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let mut session = session(profile, &resume, "DATA", vec![exact_frame]).await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let mut events = Vec::new();
        let result = capture_session(
            profile,
            &mut ingress,
            &clock()?,
            SeedLinkCaptureLimit::frames(1)?,
            &TransportSessionId::new("fixture-tee-priority-loss")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await;
        assert!(matches!(
            result,
            Err(AcquisitionError::CaptureTeeIngress(
                SingleUnresolvedCaptureTeeIngressError::BranchLoss(_)
            ))
        ));
        assert!(resume.is_empty());
        assert_eq!(sequences.highest_seen("FR_ABJF"), None);
        assert_eq!(summary.captured_frames, 0);
        assert_eq!(summary.captured_original_payload_bytes, 0);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, SeedLinkCaptureEvent::Captured { .. }))
        );
        assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 1);

        let tee = ingress.shutdown().await?;
        assert_eq!(tee.acquisition_committed_records, 0);
        assert_eq!(tee.branch_loss_records, 1);
        assert_eq!(tee.raw_only_retained_records, 1);
        assert_eq!(tee.persistence_persisted_records, 1);
        assert!(tee.capture_cross_check_passed);
        Ok(())
    }

    #[tokio::test]
    async fn tee_persistence_loss_rolls_back_without_raw_or_captured_event()
    -> Result<(), Box<dyn Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let config = validated_config(capture_dir.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let exact_frame = v4_frame(10, &valid_miniseed_v3()?)?;
        let storage = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        let failing_storage: Arc<dyn CaptureStorage> = Arc::new(FailingWriteStorage {
            inner: FilesystemCaptureStorage::new(capture_dir.path())?,
        });
        let mut ingress = SingleUnresolvedCaptureTeeIngress::start(
            failing_storage,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            tee_registration("acquisition-tee-persistence-loss", &config)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let mut session = session(profile, &resume, "DATA", vec![exact_frame]).await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let mut events = Vec::new();
        let result = capture_session(
            profile,
            &mut ingress,
            &clock()?,
            SeedLinkCaptureLimit::frames(1)?,
            &TransportSessionId::new("fixture-tee-persistence-loss")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await;
        assert!(matches!(
            result,
            Err(AcquisitionError::CaptureTeeIngress(
                SingleUnresolvedCaptureTeeIngressError::BranchLoss(_)
            ))
        ));
        assert!(resume.is_empty());
        assert_eq!(sequences.highest_seen("FR_ABJF"), None);
        assert_eq!(summary.captured_frames, 0);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, SeedLinkCaptureEvent::Captured { .. }))
        );
        assert!(verify_capture_directory(storage.as_ref())?.is_empty());

        let tee = ingress.shutdown().await?;
        assert_eq!(tee.acquisition_committed_records, 0);
        assert_eq!(tee.branch_loss_records, 1);
        assert_eq!(tee.persistence_persisted_records, 0);
        assert_eq!(tee.capture_cross_check.verified_capture_records, 0);
        Ok(())
    }

    #[tokio::test]
    async fn tee_overlap_skip_creates_no_second_durable_admission() -> Result<(), Box<dyn Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let config = validated_config(capture_dir.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let payload = valid_miniseed_v3()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        let mut ingress = SingleUnresolvedCaptureTeeIngress::start(
            storage.clone(),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            tee_registration("acquisition-tee-overlap", &config)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let mut events = Vec::new();

        let mut first = session(profile, &resume, "DATA", vec![v4_frame(10, &payload)?]).await?;
        let first_end = capture_session(
            profile,
            &mut ingress,
            &clock()?,
            SeedLinkCaptureLimit::continuous(),
            &TransportSessionId::new("fixture-tee-overlap-1")?,
            &mut first,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(first_end, SessionEnd::Transport(_)));

        let mut second =
            session(profile, &resume, "DATA 10", vec![v4_frame(10, &payload)?]).await?;
        let second_end = capture_session(
            profile,
            &mut ingress,
            &clock()?,
            SeedLinkCaptureLimit::continuous(),
            &TransportSessionId::new("fixture-tee-overlap-2")?,
            &mut second,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(second_end, SessionEnd::Transport(_)));
        assert_eq!(summary.captured_frames, 1);
        assert_eq!(summary.skipped_overlaps, 1);
        assert_eq!(resume.cursor(profile.station_key()), Some(10));
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, SeedLinkCaptureEvent::Captured { .. }))
                .count(),
            1
        );

        let tee = ingress.shutdown().await?;
        assert_eq!(tee.admitted_records, 1);
        assert_eq!(tee.resolved_records, 1);
        assert_eq!(tee.acquisition_committed_records, 1);
        assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn tee_prewrite_capacity_stop_creates_no_admission_or_capture()
    -> Result<(), Box<dyn Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let config = validated_config(capture_dir.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let policy = *config.capture_run_policy().ok_or("policy missing")?;
        let exact_frame = v4_frame(77, &valid_miniseed_v3()?)?;
        let storage = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let (mut guard, mut timers, mut summary) = scripted_capture_state(
            &config,
            vec![
                CaptureStorageSnapshot::new(policy.required_start_available_bytes(), 0, 0, 0, 0),
                CaptureStorageSnapshot::new(policy.stop_free_bytes(), 0, 0, 0, 0),
            ],
        )?;
        let mut ingress = SingleUnresolvedCaptureTeeIngress::start(
            storage.clone(),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            tee_registration("acquisition-tee-capacity-stop", &config)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let mut session = session(profile, &resume, "DATA", vec![exact_frame]).await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let mut events = Vec::new();
        let end = capture_session(
            profile,
            &mut ingress,
            &clock()?,
            SeedLinkCaptureLimit::continuous(),
            &TransportSessionId::new("fixture-tee-capacity-stop")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(
            end,
            SessionEnd::RunSafety(CaptureRunStopReason::CapacityThreshold)
        ));
        assert!(resume.is_empty());
        assert_eq!(summary.captured_frames, 0);
        assert_eq!(summary.excluded_frames, 1);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, SeedLinkCaptureEvent::Captured { .. }))
        );
        assert!(verify_capture_directory(storage.as_ref())?.is_empty());

        let tee = ingress.shutdown().await?;
        assert_eq!(tee.admitted_records, 0);
        assert_eq!(tee.resolved_records, 0);
        assert_eq!(tee.acquisition_committed_records, 0);
        assert!(tee.normal_final_verified);
        assert!(tee.capture_cross_check_passed);
        Ok(())
    }

    #[tokio::test]
    async fn configured_frame_is_persisted_read_back_then_age_observed()
    -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let payload = valid_miniseed_v3()?;
        let exact_frame = v4_frame(10, &payload)?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8192)?;
        let mut client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let mut session = session(profile, &resume, "DATA", vec![exact_frame.clone()]).await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let session_id = TransportSessionId::new("fixture-session-1")?;
        let mut events = Vec::new();
        let end = capture_session(
            profile,
            &mut client,
            &clock()?,
            SeedLinkCaptureLimit::frames(1)?,
            &session_id,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(end, SessionEnd::FrameLimit));
        let _health = pipeline.shutdown().await?;
        let verified = verify_capture_directory(storage.as_ref())?;
        assert_eq!(verified.len(), 1);
        assert_eq!(verified[0].record().payload(), exact_frame);
        let identity = verified[0].record().metadata().identity();
        assert_eq!(identity.provider().as_str(), "fixture-provider");
        assert_eq!(identity.session().as_str(), "fixture-session-1");
        assert_eq!(identity.sequence().get(), 10);
        assert_eq!(summary.durable_resume_sequence, Some(10));
        assert!(
            summary
                .latest_data_age_nanos_by_stream
                .contains_key("FDSN:FR_ABJF_00_H_H_Z")
        );
        assert!(events.iter().any(|event| matches!(
            event,
            SeedLinkCaptureEvent::Captured {
                waveform: WaveformObservation::Admitted { .. },
                ..
            }
        )));
        Ok(())
    }

    #[tokio::test]
    async fn shadow_capture_notifies_pending_and_terminal_for_the_same_stamped_input()
    -> Result<(), Box<dyn Error>> {
        use crate::{InputPersistence, PreparedRawInput};
        use eew_ingest::SeedLinkStationKey;

        let dir = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(dir.path())?);
        let pipeline = GroundworkPipeline::start(storage.clone(), 1, 8192)?;
        let client = pipeline.client();
        let raw = crate::build_fixture_record(&clock()?, b"retained transport payload")?;
        let station = SeedLinkStationKey::new("XX", "TEST")?;
        let sequence = SequenceDisposition::First { current: 1 };
        let mut observations = Vec::new();
        let mut hook = |key: Option<&SeedLinkStationKey>,
                        order: Option<&SequenceDisposition>,
                        input: &PreparedRawInput,
                        status: &InputPersistence| {
            assert_eq!(key, Some(&station));
            assert_eq!(order, Some(&sequence));
            observations.push((
                input.clone(),
                match status {
                    InputPersistence::Pending => "pending",
                    InputPersistence::Committed(receipt) => {
                        assert!(input.plan().matches_receipt(receipt));
                        "committed"
                    }
                    InputPersistence::Failed(_) => "failed",
                    InputPersistence::OutcomeUnknown(_) => "unknown",
                },
            ));
        };
        let mut sink = RegionalShadowSink {
            capture: &client,
            observe: &mut hook,
        };
        let context = || CaptureContext {
            station: Some(&station),
            sequence: Some(&sequence),
            deadline: Some(Instant::now() + Duration::from_secs(5)),
        };
        let committed = sink.capture_record(raw.clone(), context()).await?;
        let failure = sink.capture_record(raw.clone(), context()).await;
        assert!(matches!(
            failure,
            Err(AcquisitionError::Pipeline(PipelineError::Capture(_)))
        ));
        pipeline.shutdown().await?;
        assert!(matches!(
            sink.capture_record(raw, context()).await,
            Err(AcquisitionError::Pipeline(PipelineError::ChannelClosed))
        ));
        let statuses: Vec<_> = observations.iter().map(|(_, status)| *status).collect();
        assert_eq!(
            statuses,
            ["pending", "committed", "pending", "unknown", "failed"]
        );
        assert!(Arc::ptr_eq(
            observations[0].0.record(),
            observations[1].0.record()
        ));
        assert!(Arc::ptr_eq(
            observations[2].0.record(),
            observations[3].0.record()
        ));
        assert_eq!(
            verify_capture_directory(storage.as_ref())?[0].receipt(),
            &committed
        );
        Ok(())
    }

    #[test]
    fn stalled_storage_preflight_leaves_the_shared_executor_responsive()
    -> Result<(), Box<dyn Error>> {
        use std::{sync::mpsc, thread};
        struct HeldProbe {
            entered: mpsc::Sender<()>,
            gate: Mutex<mpsc::Receiver<()>>,
        }
        impl CaptureStorageMonitor for HeldProbe {
            fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
                self.entered.send(()).unwrap_or(());
                self.gate
                    .lock()
                    .expect("test probe lock")
                    .recv()
                    .unwrap_or(());
                Err(CaptureError::StorageFailure {
                    operation: "authored_preflight",
                    message: "injected storage refusal".to_owned(),
                })
            }
        }
        let dir = TempDir::new()?;
        let config = validated_config(dir.path())?;
        let storage = Arc::new(FilesystemCaptureStorage::new(dir.path())?);
        let (entered, started) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let monitor = Arc::new(HeldProbe {
            entered,
            gate: Mutex::new(gate),
        });
        let (wake, request) = tokio::sync::oneshot::channel::<()>();
        let (heartbeat, observed) = mpsc::channel();
        let owner = thread::spawn(move || -> Result<(), String> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            runtime.block_on(async {
                let profile = config.provider().seedlink().ok_or("provider")?;
                let policy = *config.capture_run_policy().ok_or("run policy")?;
                let pipeline =
                    GroundworkPipeline::start(storage, 1, 8192).map_err(|e| e.to_string())?;
                let client = pipeline.client();
                let clock = clock().map_err(|e| e.to_string())?;
                let (_stop, shutdown) = watch::channel(false);
                let mut contacted = false;
                let capture = run_seedlink_capture(
                    profile,
                    &client,
                    &clock,
                    SeedLinkCaptureRunSafety::new(policy, monitor),
                    SeedLinkCaptureLimit::continuous(),
                    shutdown,
                    |event| {
                        contacted |=
                            matches!(event, SeedLinkCaptureEvent::ConnectionAttempted { .. })
                    },
                );
                let pulse = async {
                    request.await.map_err(|e| e.to_string())?;
                    heartbeat.send(()).map_err(|e| e.to_string())
                };
                let (result, pulse) = tokio::join!(capture, pulse);
                pulse?;
                assert!(matches!(result, Err(AcquisitionError::RunSafety(_))));
                assert!(!contacted);
                pipeline.shutdown().await.map_err(|e| e.to_string())?;
                Ok(())
            })
        });
        let entered = started.recv_timeout(Duration::from_secs(5)).is_ok();
        wake.send(()).unwrap_or(());
        let responsive = entered && observed.recv_timeout(Duration::from_secs(2)).is_ok();
        drop(release);
        owner.join().map_err(|_| "runtime owner panicked")??;
        assert!(
            responsive,
            "a storage snapshot blocked unrelated work on the acquisition runtime"
        );
        Ok(())
    }

    struct PendingCaptureSink;
    impl AcquisitionCaptureSink for PendingCaptureSink {
        async fn capture_record(
            &mut self,
            _record: RawTransportRecord,
            context: CaptureContext<'_>,
        ) -> Result<CaptureReceipt, AcquisitionError> {
            capture_by_deadline(std::future::pending(), context.deadline).await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn development_persistence_deadline_never_advances_the_durable_cursor()
    -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider")?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        summary.development = Some(DevelopmentCaptureContext {
            execution_mode: "development_provider",
            provider_contact_attempted: false,
            receipt_clock_quality: "unqualified_host_utc",
            clock_offset_nanos: None,
            clock_uncertainty_nanos: None,
            data_age_qualified: false,
            maximum_received_frames: 4,
            maximum_received_bytes: 32768,
            received_bytes: 0,
        });
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let mut session = session(
            profile,
            &resume,
            "DATA",
            vec![v4_frame(1, &valid_miniseed_v3()?)?],
        )
        .await?;
        let (_stop, mut shutdown) = watch::channel(false);
        let result = capture_session(
            profile,
            &mut PendingCaptureSink,
            &clock()?,
            SeedLinkCaptureLimit::frames(1)?,
            &TransportSessionId::new("development-deadline-test")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut ignore_capture_event,
        )
        .await;
        assert!(matches!(result, Err(AcquisitionError::PersistenceDeadline)));
        assert_eq!(summary.received_frames, 1);
        assert_eq!(summary.captured_frames, 0);
        assert_eq!(resume.cursor(profile.station_key()), None);
        Ok(())
    }

    #[tokio::test]
    async fn capture_duration_during_storage_observation_preserves_only_confirmed_frames()
    -> Result<(), Box<dyn Error>> {
        for buffered in [false, true] {
            for confirmed in [0, 1] {
                capture_at_held_storage_observation(buffered, confirmed).await?;
            }
        }
        Ok(())
    }

    async fn capture_at_held_storage_observation(
        buffered: bool,
        confirmed: u64,
    ) -> Result<(), Box<dyn Error>> {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };
        use tokio::sync::oneshot;

        struct HeldObservation {
            storage: Arc<FilesystemCaptureStorage>,
            calls: AtomicUsize,
            hold_at: usize,
            entered: Mutex<Option<oneshot::Sender<()>>>,
            release: Mutex<mpsc::Receiver<()>>,
        }

        impl CaptureStorageMonitor for HeldObservation {
            fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
                if self.calls.fetch_add(1, Ordering::Relaxed) == self.hold_at {
                    if let Some(entered) = self.entered.lock().expect("probe entry").take() {
                        entered.send(()).unwrap_or(());
                    }
                    self.release
                        .lock()
                        .expect("probe release")
                        .recv_timeout(Duration::from_secs(10))
                        .map_err(|error| CaptureError::StorageFailure {
                            operation: "authored_probe_gate",
                            message: error.to_string(),
                        })?;
                }
                self.storage.snapshot()
            }
        }

        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let policy = *config.capture_run_policy().ok_or("capture policy")?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8192)?;
        let client = pipeline.client();
        let (entered, mut probe_entered) = oneshot::channel();
        let (release, gate) = mpsc::channel();
        // Call zero is preflight, one is before the first write, and
        // two is the independent inventory after its receipt is confirmed.
        let monitor = Arc::new(HeldObservation {
            storage: storage.clone(),
            calls: AtomicUsize::new(0),
            hold_at: usize::try_from(confirmed)? + 1,
            entered: Mutex::new(Some(entered)),
            release: Mutex::new(gate),
        });
        let (mut guard, preflight) =
            CaptureRunGuard::start_queued(policy, monitor, &client, Duration::from_secs(5)).await?;
        let mut summary =
            SeedLinkCaptureSummary::new(policy, profile.reconnect().maximum_attempts(), preflight);
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let payload = valid_miniseed_v3()?;
        let mut session = session(
            profile,
            &resume,
            "DATA",
            vec![v4_frame(1, &payload)?, v4_frame(2, &payload)?],
        )
        .await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let (second_frame, mut second_received) = oneshot::channel();
        let mut second_frame = Some(second_frame);
        let mut events = Vec::new();
        let mut observe = |event: &SeedLinkCaptureEvent| {
            if matches!(
                event,
                SeedLinkCaptureEvent::FrameReceived {
                    wire_sequence: 2,
                    ..
                }
            ) && let Some(sender) = second_frame.take()
            {
                sender.send(()).unwrap_or(());
            }
            events.push(event.clone());
        };
        let session_id = TransportSessionId::new("fixture-storage-duration")?;
        let clock = clock()?;
        let mut timers = CaptureRunTimers::new(policy);
        timers.deadline = timers.started + Duration::from_secs(3);
        let deadline = timers.deadline;
        let end = {
            let args = SessionArgs {
                profile,
                clock: &clock,
                limit: SeedLinkCaptureLimit::continuous(),
                session_id: &session_id,
                session: &mut session,
                resume: &mut resume,
                sequences: &mut sequences,
                latest_payload: &mut latest_payload,
                summary: &mut summary,
                shutdown: &mut shutdown,
                timers: &mut timers,
                guard: &mut guard,
                observe: &mut observe,
            };
            let capture = async {
                if buffered {
                    let mut window = CaptureWindow::<NoShadow> {
                        limit: 2,
                        provisional: None,
                    };
                    buffered::run(args, &client, &mut window).await
                } else {
                    args.serial(&mut client.clone()).await
                }
            };
            tokio::pin!(capture);
            tokio::select! {
                result = &mut probe_entered => result?,
                _ = &mut capture => return Err("capture ended before the held probe".into()),
            }
            if buffered {
                tokio::select! {
                    result = &mut second_received => result?,
                    _ = &mut capture => return Err("capture ended before staging the second frame".into()),
                }
            }
            tokio::time::pause();
            tokio::time::advance(deadline.saturating_duration_since(Instant::now())).await;
            let result = capture.await;
            tokio::time::resume();
            result?
        };
        release.send(())?;
        let summary = finish_from_session_end(summary, end, &timers, &guard)?;
        assert_eq!(
            summary.termination,
            SeedLinkCaptureTermination::DurationLimit
        );
        assert_eq!(summary.stop_reason, None);
        assert_eq!(summary.capacity_probe_failures, 0);
        assert!(
            events
                .iter()
                .all(|e| !matches!(e, SeedLinkCaptureEvent::StorageProbeFailure { .. }))
        );
        assert_eq!(summary.received_frames, if buffered { 2 } else { 1 });
        assert_eq!(summary.captured_frames, confirmed);
        assert_eq!(summary.excluded_frames, summary.received_frames - confirmed);
        let cursor = (confirmed > 0).then_some(confirmed);
        assert_eq!(summary.durable_resume_sequence, cursor);
        assert_eq!(resume.cursor(profile.station_key()), cursor);
        let health = pipeline.shutdown().await?;
        assert_eq!(health.accepted_records, confirmed);
        assert_eq!(
            verify_capture_directory(storage.as_ref())?.len(),
            usize::try_from(confirmed)?
        );
        Ok(())
    }

    #[tokio::test]
    async fn clean_disconnect_is_explicit_and_does_not_advance_resume() -> Result<(), Box<dyn Error>>
    {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        let pipeline = GroundworkPipeline::start(storage, 2, 8192)?;
        let mut client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let mut session = session(profile, &resume, "DATA", Vec::new()).await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let mut events = Vec::new();
        let end = capture_session(
            profile,
            &mut client,
            &clock()?,
            SeedLinkCaptureLimit::frames(1)?,
            &TransportSessionId::new("fixture-disconnect")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(
            end,
            SessionEnd::Transport(SeedLinkTransportError::Frame(FrameReadError::CleanEof))
        ));
        assert!(resume.is_empty());
        assert_eq!(summary.captured_frames, 0);
        let _health = pipeline.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn malformed_complete_header_is_a_typed_transport_failure() -> Result<(), Box<dyn Error>>
    {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        let pipeline = GroundworkPipeline::start(storage, 2, 8192)?;
        let mut client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let mut malformed = vec![0_u8; 17];
        malformed[..2].copy_from_slice(b"SE");
        malformed[2] = b'?';
        malformed[3] = b'D';
        let mut session = session(profile, &resume, "DATA", vec![malformed]).await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let end = capture_session(
            profile,
            &mut client,
            &clock()?,
            SeedLinkCaptureLimit::frames(1)?,
            &TransportSessionId::new("fixture-malformed")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |_| {},
        )
        .await?;
        let SessionEnd::Transport(error) = end else {
            return Err("malformed frame did not return a transport failure".into());
        };
        assert_eq!(transport_error_category(&error), "malformed_frame");
        assert!(matches!(
            error,
            SeedLinkTransportError::Frame(FrameReadError::Frame(FrameError::InvalidV4Code { .. }))
        ));
        assert_eq!(summary.captured_frames, 0);
        let _health = pipeline.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn sequence_reset_zero_is_durably_captured_and_resumed() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let payload = valid_miniseed_v3()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8192)?;
        let mut client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let mut session = session(
            profile,
            &resume,
            "DATA",
            vec![v4_frame(10, &payload)?, v4_frame(0, &payload)?],
        )
        .await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let end = capture_session(
            profile,
            &mut client,
            &clock()?,
            SeedLinkCaptureLimit::frames(2)?,
            &TransportSessionId::new("fixture-reset")?,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |_| {},
        )
        .await?;
        assert!(matches!(end, SessionEnd::FrameLimit));
        assert_eq!(summary.sequence_resets, 1);
        assert_eq!(summary.durable_resume_sequence, Some(0));
        let _health = pipeline.shutdown().await?;
        let verified = verify_capture_directory(storage.as_ref())?;
        assert_eq!(verified.len(), 2);
        assert!(
            verified
                .iter()
                .any(|capture| { capture.record().metadata().identity().sequence().get() == 0 })
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn quiet_transport_stops_at_registered_monotonic_duration_without_wall_sleep()
    -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let policy = *config.capture_run_policy().ok_or("policy missing")?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        let pipeline = GroundworkPipeline::start(storage, 2, 8192)?;
        let mut client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let (mut session, release_sender, server_task) = holding_session(profile, &resume).await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let session_id = TransportSessionId::new("fixture-duration-stop")?;
        let end = {
            let capture_clock = clock()?;
            let mut observer = ignore_capture_event;
            let capture = capture_session(
                profile,
                &mut client,
                &capture_clock,
                SeedLinkCaptureLimit::continuous(),
                &session_id,
                &mut session,
                &mut resume,
                &mut sequences,
                &mut latest_payload,
                &mut summary,
                &mut shutdown,
                &mut timers,
                &mut guard,
                &mut observer,
            );
            tokio::pin!(capture);
            tokio::time::advance(policy.max_duration()).await;
            capture.await?
        };
        assert!(matches!(end, SessionEnd::DurationLimit));
        assert_eq!(summary.captured_frames, 0);
        assert_eq!(summary.unresolved_transport_boundaries, 1);
        let _send_result = release_sender.send(());
        server_task.await??;
        let _health = pipeline.shutdown().await?;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn quiet_transport_periodically_stops_at_capacity_threshold() -> Result<(), Box<dyn Error>>
    {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let policy = *config.capture_run_policy().ok_or("policy missing")?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let (mut guard, mut timers, mut summary) = scripted_capture_state(
            &config,
            vec![
                CaptureStorageSnapshot::new(policy.required_start_available_bytes(), 0, 0, 0, 0),
                CaptureStorageSnapshot::new(policy.stop_free_bytes(), 0, 0, 0, 0),
            ],
        )?;
        let pipeline = GroundworkPipeline::start(storage, 2, 8192)?;
        let mut client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let (mut session, release_sender, server_task) = holding_session(profile, &resume).await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let session_id = TransportSessionId::new("fixture-periodic-capacity-stop")?;
        let mut events = Vec::new();
        let end = {
            let capture_clock = clock()?;
            let mut observer = |event: &SeedLinkCaptureEvent| events.push(event.clone());
            let capture = capture_session(
                profile,
                &mut client,
                &capture_clock,
                SeedLinkCaptureLimit::continuous(),
                &session_id,
                &mut session,
                &mut resume,
                &mut sequences,
                &mut latest_payload,
                &mut summary,
                &mut shutdown,
                &mut timers,
                &mut guard,
                &mut observer,
            );
            tokio::pin!(capture);
            tokio::time::advance(policy.capacity_check_interval()).await;
            capture.await?
        };
        assert!(matches!(
            end,
            SessionEnd::RunSafety(CaptureRunStopReason::CapacityThreshold)
        ));
        assert_eq!(summary.unresolved_transport_boundaries, 1);
        assert!(summary.storage_warning_observed);
        assert!(events.iter().any(|event| matches!(
            event,
            SeedLinkCaptureEvent::StorageHealth {
                stop_reason: Some(CaptureRunStopReason::CapacityThreshold),
                ..
            }
        )));
        let _send_result = release_sender.send(());
        server_task.await??;
        let _health = pipeline.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn received_frame_is_explicitly_excluded_when_prewrite_capacity_stops()
    -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let policy = *config.capture_run_policy().ok_or("policy missing")?;
        let payload = valid_miniseed_v3()?;
        let exact_frame = v4_frame(77, &payload)?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let (mut guard, mut timers, mut summary) = scripted_capture_state(
            &config,
            vec![
                CaptureStorageSnapshot::new(policy.required_start_available_bytes(), 0, 0, 0, 0),
                CaptureStorageSnapshot::new(policy.stop_free_bytes(), 0, 0, 0, 0),
            ],
        )?;
        let pipeline = GroundworkPipeline::start(storage.clone(), 2, 8192)?;
        let mut client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let mut session = session(profile, &resume, "DATA", vec![exact_frame.clone()]).await?;
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let session_id = TransportSessionId::new("fixture-excluded-capacity")?;
        let mut events = Vec::new();
        let end = capture_session(
            profile,
            &mut client,
            &clock()?,
            SeedLinkCaptureLimit::continuous(),
            &session_id,
            &mut session,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(
            end,
            SessionEnd::RunSafety(CaptureRunStopReason::CapacityThreshold)
        ));
        assert_eq!(summary.received_frames, 1);
        assert_eq!(summary.captured_frames, 0);
        assert_eq!(sequences.highest_seen("FR_ABJF"), None);
        assert_eq!(resume.cursor(profile.station_key()), None);
        assert!(latest_payload.is_empty());
        assert_eq!(summary.excluded_frames, 1);
        assert_eq!(
            summary.excluded_original_payload_bytes,
            u64::try_from(exact_frame.len())?
        );
        assert!(events.iter().any(|event| matches!(
            event,
            SeedLinkCaptureEvent::ExposureExcluded {
                wire_sequence: 77,
                reason: CaptureRunStopReason::CapacityThreshold,
                ..
            }
        )));
        let _health = pipeline.shutdown().await?;
        assert!(verify_capture_directory(storage.as_ref())?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn resume_repetition_is_explicitly_skipped_without_duplicate_capture()
    -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let config = validated_config(directory.path())?;
        let profile = config.provider().seedlink().ok_or("provider disabled")?;
        let payload = valid_miniseed_v3()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let (mut guard, mut timers, mut summary) = capture_state(&config, &storage)?;
        let pipeline = GroundworkPipeline::start(storage.clone(), 4, 8192)?;
        let mut client = pipeline.client();
        let mut resume = ResumeState::new(profile.session());
        let mut sequences = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let mut latest_payload = BTreeMap::new();
        let (_shutdown_sender, mut shutdown) = watch::channel(false);
        let mut events = Vec::new();

        let mut first = session(profile, &resume, "DATA", vec![v4_frame(10, &payload)?]).await?;
        let first_end = capture_session(
            profile,
            &mut client,
            &clock()?,
            SeedLinkCaptureLimit::continuous(),
            &TransportSessionId::new("fixture-resume-1")?,
            &mut first,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(first_end, SessionEnd::Transport(_)));
        assert_eq!(resume.cursor(profile.station_key()), Some(10));

        let mut second = session(
            profile,
            &resume,
            "DATA 10",
            vec![v4_frame(10, &payload)?, v4_frame(11, &payload)?],
        )
        .await?;
        let second_end = capture_session(
            profile,
            &mut client,
            &clock()?,
            SeedLinkCaptureLimit::frames(2)?,
            &TransportSessionId::new("fixture-resume-2")?,
            &mut second,
            &mut resume,
            &mut sequences,
            &mut latest_payload,
            &mut summary,
            &mut shutdown,
            &mut timers,
            &mut guard,
            &mut |event| events.push(event.clone()),
        )
        .await?;
        assert!(matches!(second_end, SessionEnd::FrameLimit));
        assert_eq!(summary.captured_frames, 2);
        assert_eq!(summary.skipped_overlaps, 1);
        assert_eq!(resume.cursor(profile.station_key()), Some(11));
        assert!(events.iter().any(|event| matches!(
            event,
            SeedLinkCaptureEvent::OverlapSkipped {
                wire_sequence: 10,
                ..
            }
        )));
        let _health = pipeline.shutdown().await?;
        assert_eq!(verify_capture_directory(storage.as_ref())?.len(), 2);
        Ok(())
    }
}
