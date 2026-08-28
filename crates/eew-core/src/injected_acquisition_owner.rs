//! One network-locked acquisition/session/sequence/resume/continuity owner for
//! ADR-0064 Packages B through D.
//!
//! The owner consumes only an explicitly injected transport. It serializes
//! connection and complete-frame exposure events, permits branch work to remain
//! in flight, advances durable sequence/resume state only from the ordered
//! `acquisition_committed` frontier, and requires acknowledged downstream
//! generation barriers before a later generation becomes visible.

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use eew_capture::{
    AcquisitionExposureFrameDisposition, AcquisitionExposureLedgerRegistration,
    AcquisitionExposureReconnectDisposition, AcquisitionExposureRecordReference,
    AcquisitionExposureResumeDisposition, AcquisitionExposureSequenceDisposition,
    AcquisitionExposureStopReason, AcquisitionExposureTransportFailure,
    AcquisitionExposureTransportPhase, CaptureError, CaptureReceipt, CaptureRunExecutionContext,
    CaptureRunExecutionMode, CaptureRunLedgerError, CaptureRunLedgerRegistrationV2, CaptureStorage,
    FilesystemCaptureStorage,
};
use eew_domain::{
    DomainError, EndpointId, EvidenceClass, ProviderId, RawRecordMetadata, RawTransportRecord,
    RecordIdentity, RecordSequence, SourceIdentity, TransportSessionId,
};
use eew_ingest::{
    ReconnectDecision, ReconnectPolicy, ReconnectSchedule, ResumeState, SeedLinkSessionConfig,
    SeedLinkStationKey, SeedLinkTransportError, SequenceDisposition, SequenceError,
    SequenceTracker,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    AcquisitionContinuityCommit, AcquisitionContinuityError, AcquisitionContinuityFinalization,
    AcquisitionContinuityHub, AcquisitionContinuityHubSummary, AcquisitionContinuityInvalidation,
    AcquisitionContinuityInvalidationCause, Clock, ClockError, ExactPriorityCaptureVerifier,
    ExposureTrackedCaptureAdmission, ExposureTrackedCaptureConfiguration,
    ExposureTrackedCaptureError, ExposureTrackedCaptureResolution, ExposureTrackedCaptureShutdown,
    ExposureTrackedCaptureTeeIngress, PreparedCaptureStorageTopology, ReservedCaptureAuthorization,
    ValidatedCaptureExecutionMode, ValidatedCaptureRunPolicy,
    ValidatedReservedMultiInflightCapture,
};

pub const INJECTED_ACQUISITION_COMMIT_SCHEMA: &str = "eew.acquisition.injected-owner-commit/1";
pub const INJECTED_ACQUISITION_OWNER_SUMMARY_SCHEMA_V1: &str =
    "eew.acquisition.injected-owner-summary/1";
pub const INJECTED_ACQUISITION_OWNER_SUMMARY_SCHEMA_V2: &str =
    "eew.acquisition.injected-owner-summary/2";
pub const INJECTED_ACQUISITION_OWNER_SUMMARY_SCHEMA: &str =
    "eew.acquisition.injected-owner-summary/3";

const QUALIFICATION: &str = "network-locked injected acquisition ownership evidence only; not provider, complete-exposure, scientific, latency, warning, or operational qualification";
const INJECTED_ENDPOINT_HOST: &str = "injected.invalid";
const FIXTURE_ENDPOINT_PREFIX: &str = "fixture://";
// One next complete-frame path, three events for each already pending
// resolution (tee resolution, optional continuity invalidation, and durable
// resume acknowledgement), one possible stop, and normal three-event closure.
const OWNER_NEXT_FRAME_FIXED_EVENT_RESERVE: u64 = 10;
// A connection attempt may produce attempt/failure/reconnect/wait-failure/stop
// before the normal three-event closure.
const OWNER_CONNECTION_EVENT_RESERVE: u64 = 8;

pub type InjectedAcquisitionFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InjectedAcquisitionTransportKind {
    InjectedLocalFixture,
    Network,
}

#[derive(Clone, Debug)]
pub struct InjectedAcquisitionProfile {
    provider_id: ProviderId,
    endpoint_id: EndpointId,
    source_identity: SourceIdentity,
    station_key: SeedLinkStationKey,
    session: SeedLinkSessionConfig,
    reconnect: ReconnectPolicy,
}

impl InjectedAcquisitionProfile {
    pub fn new(
        provider_id: ProviderId,
        endpoint_id: EndpointId,
        source_identity: SourceIdentity,
        session: SeedLinkSessionConfig,
        reconnect: ReconnectPolicy,
    ) -> Result<Self, InjectedAcquisitionOwnerError> {
        if !endpoint_id.as_str().starts_with(FIXTURE_ENDPOINT_PREFIX) {
            return Err(InjectedAcquisitionOwnerError::InvalidProfile {
                reason: "endpoint identity must use the fixture scheme",
            });
        }
        if session.endpoint().host() != INJECTED_ENDPOINT_HOST {
            return Err(InjectedAcquisitionOwnerError::InvalidProfile {
                reason: "injected session endpoint host must be injected.invalid",
            });
        }
        if session.subscriptions().len() != 1 {
            return Err(InjectedAcquisitionOwnerError::InvalidProfile {
                reason: "injected owner requires exactly one station subscription",
            });
        }
        let station_key = session.subscriptions()[0].key().clone();
        Ok(Self {
            provider_id,
            endpoint_id,
            source_identity,
            station_key,
            session,
            reconnect,
        })
    }

    #[must_use]
    pub const fn provider_id(&self) -> &ProviderId {
        &self.provider_id
    }

    #[must_use]
    pub const fn endpoint_id(&self) -> &EndpointId {
        &self.endpoint_id
    }

    #[must_use]
    pub const fn source_identity(&self) -> &SourceIdentity {
        &self.source_identity
    }

    #[must_use]
    pub const fn station_key(&self) -> &SeedLinkStationKey {
        &self.station_key
    }

    #[must_use]
    pub const fn session(&self) -> &SeedLinkSessionConfig {
        &self.session
    }

    #[must_use]
    pub const fn reconnect(&self) -> ReconnectPolicy {
        self.reconnect
    }

    fn station_id(&self) -> String {
        format!(
            "{}_{}",
            self.station_key.network(),
            self.station_key.station()
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InjectedAcquisitionSessionDescriptor {
    provider_id: ProviderId,
    endpoint_id: EndpointId,
    source_identity: SourceIdentity,
    station_key: SeedLinkStationKey,
    session_id: TransportSessionId,
}

impl InjectedAcquisitionSessionDescriptor {
    #[must_use]
    pub const fn new(
        provider_id: ProviderId,
        endpoint_id: EndpointId,
        source_identity: SourceIdentity,
        station_key: SeedLinkStationKey,
        session_id: TransportSessionId,
    ) -> Self {
        Self {
            provider_id,
            endpoint_id,
            source_identity,
            station_key,
            session_id,
        }
    }

    #[must_use]
    pub const fn session_id(&self) -> &TransportSessionId {
        &self.session_id
    }

    fn matches(&self, profile: &InjectedAcquisitionProfile) -> bool {
        self.provider_id == profile.provider_id
            && self.endpoint_id == profile.endpoint_id
            && self.source_identity == profile.source_identity
            && self.station_key == profile.station_key
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InjectedAcquisitionFrame {
    sequence: u64,
    payload: Vec<u8>,
}

impl InjectedAcquisitionFrame {
    pub fn new(sequence: u64, payload: Vec<u8>) -> Result<Self, InjectedAcquisitionOwnerError> {
        RecordSequence::new(sequence)?;
        if payload.is_empty() {
            return Err(InjectedAcquisitionOwnerError::Domain(
                DomainError::EmptyPayload,
            ));
        }
        Ok(Self { sequence, payload })
    }

    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    #[must_use]
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InjectedAcquisitionRejectedFrame {
    frame: InjectedAcquisitionFrame,
    disposition: AcquisitionExposureFrameDisposition,
}

impl InjectedAcquisitionRejectedFrame {
    pub fn new(
        frame: InjectedAcquisitionFrame,
        disposition: AcquisitionExposureFrameDisposition,
    ) -> Result<Self, InjectedAcquisitionOwnerError> {
        if !matches!(
            disposition,
            AcquisitionExposureFrameDisposition::FramingRejected
                | AcquisitionExposureFrameDisposition::VersionRejected
                | AcquisitionExposureFrameDisposition::LengthRejected
                | AcquisitionExposureFrameDisposition::IdentityRejected
                | AcquisitionExposureFrameDisposition::BoundRejected
        ) {
            return Err(InjectedAcquisitionOwnerError::InvalidRejectedFrameDisposition);
        }
        Ok(Self { frame, disposition })
    }

    #[must_use]
    pub const fn frame(&self) -> &InjectedAcquisitionFrame {
        &self.frame
    }

    #[must_use]
    pub const fn disposition(&self) -> AcquisitionExposureFrameDisposition {
        self.disposition
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InjectedAcquisitionTransportFailure {
    phase: AcquisitionExposureTransportPhase,
    category: AcquisitionExposureTransportFailure,
}

impl InjectedAcquisitionTransportFailure {
    #[must_use]
    pub const fn new(
        phase: AcquisitionExposureTransportPhase,
        category: AcquisitionExposureTransportFailure,
    ) -> Self {
        Self { phase, category }
    }

    #[must_use]
    pub const fn phase(self) -> AcquisitionExposureTransportPhase {
        self.phase
    }

    #[must_use]
    pub const fn category(self) -> AcquisitionExposureTransportFailure {
        self.category
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InjectedAcquisitionConnectionRequest {
    pub attempt_ordinal: u32,
    pub resume_cursor: Option<u64>,
    pub resume_cursor_sha256: Option<String>,
}

pub enum InjectedAcquisitionConnectOutcome {
    Session(Box<dyn InjectedAcquisitionSession>),
    ShutdownRequested,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InjectedAcquisitionReadOutcome {
    Frame(InjectedAcquisitionFrame),
    RejectedCompleteFrame(InjectedAcquisitionRejectedFrame),
    ShutdownRequested,
}

pub trait InjectedAcquisitionSession: Send {
    fn descriptor(&self) -> &InjectedAcquisitionSessionDescriptor;

    fn next_frame<'a>(
        &'a mut self,
    ) -> InjectedAcquisitionFuture<
        'a,
        Result<InjectedAcquisitionReadOutcome, InjectedAcquisitionTransportFailure>,
    >;
}

pub trait InjectedAcquisitionTransport: Send {
    fn kind(&self) -> InjectedAcquisitionTransportKind;

    fn connect<'a>(
        &'a mut self,
        request: InjectedAcquisitionConnectionRequest,
    ) -> InjectedAcquisitionFuture<
        'a,
        Result<InjectedAcquisitionConnectOutcome, InjectedAcquisitionTransportFailure>,
    >;

    fn wait_reconnect<'a>(
        &'a mut self,
        _delay: Duration,
    ) -> InjectedAcquisitionFuture<'a, Result<(), InjectedAcquisitionTransportFailure>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Clone)]
struct PendingOwnerRecord {
    station_id: String,
    session_id: TransportSessionId,
    caller_token: u64,
    sequence: u64,
    sequence_disposition: SequenceDisposition,
    payload_bytes: u64,
}

#[derive(Clone)]
struct SeenWireSequence {
    session_id: TransportSessionId,
    sequence_disposition: AcquisitionExposureSequenceDisposition,
    received_event_ordinal: u64,
    record_id: String,
    payload_sha256: String,
    payload_size_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InjectedAcquisitionCommit {
    pub schema_version: &'static str,
    pub ingress_ordinal: u64,
    pub caller_token: u64,
    pub session_id: String,
    pub wire_sequence: u64,
    pub sequence: SequenceDisposition,
    pub capture: CaptureReceipt,
    pub resolution: ExposureTrackedCaptureResolution,
    pub resume_event_ordinal: u64,
    pub continuity_generation: u64,
    pub provider_contacted: bool,
    pub complete_exposure: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InjectedAcquisitionOwnerSummary {
    pub schema_version: &'static str,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub connection_attempts: u32,
    pub negotiated_sessions: u32,
    pub transport_failures: u32,
    pub reconnects_scheduled: u32,
    pub received_frames: u64,
    pub admitted_frames: u64,
    pub terminal_frames: u64,
    pub acquisition_committed_frames: u64,
    pub acquisition_committed_original_bytes: u64,
    pub durable_resume_sequence: Option<u64>,
    pub speculative_highest_sequence: Option<u64>,
    pub durable_highest_sequence: Option<u64>,
    pub continuity_generation: u64,
    pub downstream_continuity: AcquisitionContinuityHubSummary,
    pub commits: Vec<InjectedAcquisitionCommit>,
    pub shutdown: ExposureTrackedCaptureShutdown,
    pub all_observed_boundaries_accounted: bool,
    pub provider_contacted: bool,
    pub complete_exposure: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub latency_improvement: bool,
    pub throughput_improvement: bool,
    pub experimental: bool,
    pub qualification: &'static str,
}

pub struct InjectedAcquisitionOwner {
    profile: InjectedAcquisitionProfile,
    transport: Box<dyn InjectedAcquisitionTransport>,
    active_session: Option<Box<dyn InjectedAcquisitionSession>>,
    ingress: Option<ExposureTrackedCaptureTeeIngress>,
    speculative_sequences: SequenceTracker,
    durable_sequences: SequenceTracker,
    resume: ResumeState,
    reconnect: ReconnectSchedule,
    downstream_continuity: AcquisitionContinuityHub,
    pending: BTreeMap<u64, PendingOwnerRecord>,
    seen_sequences: BTreeMap<u64, SeenWireSequence>,
    seen_session_ids: BTreeSet<String>,
    maximum_seen_sequences: usize,
    maximum_session_ids: usize,
    next_caller_token: u64,
    connection_attempts: u32,
    negotiated_sessions: u32,
    transport_failures: u32,
    reconnects_scheduled: u32,
    received_frames: u64,
    admitted_frames: u64,
    terminal_frames: u64,
    acquisition_committed_frames: u64,
    acquisition_committed_original_bytes: u64,
    commits: Vec<InjectedAcquisitionCommit>,
    shutdown_requested: bool,
    permanently_stopped: bool,
}

impl InjectedAcquisitionOwner {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        topology: &PreparedCaptureStorageTopology,
        reserved: &ValidatedReservedMultiInflightCapture,
        policy: ValidatedCaptureRunPolicy,
        maximum_payload_bytes: usize,
        run_id: impl Into<String>,
        profile: InjectedAcquisitionProfile,
        transport: Box<dyn InjectedAcquisitionTransport>,
        downstream_continuity: AcquisitionContinuityHub,
    ) -> Result<Self, InjectedAcquisitionOwnerError> {
        Self::start_with_verifier(
            topology,
            reserved,
            policy,
            maximum_payload_bytes,
            run_id,
            profile,
            transport,
            downstream_continuity,
            Arc::new(ExactPriorityCaptureVerifier),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with_verifier(
        topology: &PreparedCaptureStorageTopology,
        reserved: &ValidatedReservedMultiInflightCapture,
        policy: ValidatedCaptureRunPolicy,
        maximum_payload_bytes: usize,
        run_id: impl Into<String>,
        profile: InjectedAcquisitionProfile,
        transport: Box<dyn InjectedAcquisitionTransport>,
        downstream_continuity: AcquisitionContinuityHub,
        verifier: Arc<dyn crate::PriorityCaptureVerifier>,
    ) -> Result<Self, InjectedAcquisitionOwnerError> {
        if transport.kind() != InjectedAcquisitionTransportKind::InjectedLocalFixture {
            return Err(InjectedAcquisitionOwnerError::NetworkTransportForbidden);
        }
        if reserved.execution_mode() != ValidatedCaptureExecutionMode::InjectedLocalFixture {
            return Err(InjectedAcquisitionOwnerError::RegisteredLiveForbidden);
        }
        let registered_acknowledgement_timeout = reserved.bounds().admission_timeout_millis();
        if downstream_continuity.acknowledgement_timeout_millis()
            != registered_acknowledgement_timeout
        {
            return Err(
                InjectedAcquisitionOwnerError::ContinuityAcknowledgementTimeoutMismatch {
                    expected_millis: registered_acknowledgement_timeout,
                    observed_millis: downstream_continuity.acknowledgement_timeout_millis(),
                },
            );
        }
        let context =
            CaptureRunExecutionContext::injected_local_fixture(reserved.evidence_class())?;
        let run_id = run_id.into();
        let tee_registration = CaptureRunLedgerRegistrationV2::new(
            run_id.clone(),
            context.clone(),
            reserved.bounds(),
        )?;
        let exposure_registration = AcquisitionExposureLedgerRegistration::new(
            run_id,
            context,
            reserved.maximum_exposure_events(),
            reserved.maximum_exposure_object_bytes(),
        )?;
        let raw_storage = Arc::new(FilesystemCaptureStorage::new(topology.raw_capture_root())?);
        let tee_storage = Arc::new(FilesystemCaptureStorage::new(
            topology.capture_run_ledger_root(),
        )?);
        let exposure_storage = Arc::new(FilesystemCaptureStorage::new(
            topology.acquisition_exposure_root(),
        )?);
        require_storage_identity(
            "raw_capture",
            raw_storage.as_ref(),
            topology.raw_capture_identity(),
        )?;
        require_storage_identity(
            "capture_run_ledger",
            tee_storage.as_ref(),
            topology.capture_run_ledger_identity(),
        )?;
        require_storage_identity(
            "acquisition_exposure",
            exposure_storage.as_ref(),
            topology.acquisition_exposure_identity(),
        )?;
        let ingress = ExposureTrackedCaptureTeeIngress::start(
            raw_storage,
            tee_storage,
            exposure_storage,
            verifier,
            ExposureTrackedCaptureConfiguration::new(
                tee_registration,
                exposure_registration,
                policy,
                maximum_payload_bytes,
            ),
        )?;
        Self::from_ingress(profile, transport, downstream_continuity, ingress)
    }

    fn from_ingress(
        profile: InjectedAcquisitionProfile,
        transport: Box<dyn InjectedAcquisitionTransport>,
        downstream_continuity: AcquisitionContinuityHub,
        ingress: ExposureTrackedCaptureTeeIngress,
    ) -> Result<Self, InjectedAcquisitionOwnerError> {
        let speculative_sequences = SequenceTracker::new(profile.session().protocol(), 1)?;
        let durable_sequences = SequenceTracker::new(profile.session().protocol(), 1)?;
        let resume = ResumeState::new(profile.session());
        let reconnect = ReconnectSchedule::new(profile.reconnect());
        let maximum_seen_sequences =
            usize::try_from(ingress.maximum_records().checked_add(1).ok_or(
                InjectedAcquisitionOwnerError::AccountingOverflow {
                    field: "maximum_seen_sequences",
                },
            )?)
            .map_err(|_| InjectedAcquisitionOwnerError::AccountingOverflow {
                field: "maximum_seen_sequences",
            })?;
        let maximum_session_ids =
            usize::try_from(ingress.remaining_exposure_events()).map_err(|_| {
                InjectedAcquisitionOwnerError::AccountingOverflow {
                    field: "maximum_session_ids",
                }
            })?;
        let commit_capacity = usize::try_from(ingress.maximum_records()).map_err(|_| {
            InjectedAcquisitionOwnerError::AccountingOverflow {
                field: "commit_capacity",
            }
        })?;
        Ok(Self {
            profile,
            transport,
            active_session: None,
            ingress: Some(ingress),
            speculative_sequences,
            durable_sequences,
            resume,
            reconnect,
            downstream_continuity,
            pending: BTreeMap::new(),
            seen_sequences: BTreeMap::new(),
            seen_session_ids: BTreeSet::new(),
            maximum_seen_sequences,
            maximum_session_ids,
            next_caller_token: 1,
            connection_attempts: 0,
            negotiated_sessions: 0,
            transport_failures: 0,
            reconnects_scheduled: 0,
            received_frames: 0,
            admitted_frames: 0,
            terminal_frames: 0,
            acquisition_committed_frames: 0,
            acquisition_committed_original_bytes: 0,
            commits: Vec::with_capacity(commit_capacity),
            shutdown_requested: false,
            permanently_stopped: false,
        })
    }

    pub fn request_shutdown(&mut self) {
        self.shutdown_requested = true;
    }

    pub async fn run(
        mut self,
        clock: &dyn Clock,
    ) -> Result<InjectedAcquisitionOwnerSummary, InjectedAcquisitionOwnerError> {
        while !self.shutdown_requested && !self.permanently_stopped {
            if self.active_session.is_none() {
                if !self.pending.is_empty() {
                    self.resolve_one(clock).await?;
                    continue;
                }
                if !self.connection_event_capacity_available()? {
                    let reason = if self.admitted_frames >= self.ingress_ref()?.maximum_records() {
                        AcquisitionExposureStopReason::RecordLimit
                    } else {
                        AcquisitionExposureStopReason::AdmissionFailure
                    };
                    self.ingress_mut()?.record_owner_stop(reason, None)?;
                    self.permanently_stopped = true;
                    continue;
                }
                self.connect_next().await?;
                continue;
            }
            if !self.next_frame_capacity_available()? {
                if self.pending.is_empty() {
                    if self.ingress_ref()?.remaining_exposure_events() > 0 {
                        let reason =
                            if self.admitted_frames >= self.ingress_ref()?.maximum_records() {
                                AcquisitionExposureStopReason::RecordLimit
                            } else {
                                AcquisitionExposureStopReason::AdmissionFailure
                            };
                        self.ingress_mut()?.record_owner_stop(reason, None)?;
                    }
                    self.permanently_stopped = true;
                } else {
                    self.resolve_one(clock).await?;
                }
                continue;
            }
            let read = self
                .active_session
                .as_mut()
                .ok_or(InjectedAcquisitionOwnerError::SessionMissing)?
                .next_frame()
                .await;
            match read {
                Ok(InjectedAcquisitionReadOutcome::Frame(frame)) => {
                    self.process_frame(frame, clock).await?;
                }
                Ok(InjectedAcquisitionReadOutcome::RejectedCompleteFrame(frame)) => {
                    self.process_rejected_frame(frame, clock)?;
                }
                Ok(InjectedAcquisitionReadOutcome::ShutdownRequested) => {
                    self.shutdown_requested = true;
                    self.active_session = None;
                }
                Err(failure) => {
                    self.record_transport_failure(failure, clock).await?;
                }
            }
        }
        self.active_session = None;
        while !self.pending.is_empty() {
            self.resolve_one(clock).await?;
        }
        let ingress = self
            .ingress
            .take()
            .ok_or(InjectedAcquisitionOwnerError::IngressMissing)?;
        let continuity_generation = ingress.continuity_generation();
        let context = ingress.execution_context().clone();
        let shutdown = ingress.shutdown().await?;
        let downstream_before_finalization = self.downstream_continuity.summary();
        let finalization = AcquisitionContinuityFinalization::new(
            continuity_generation,
            downstream_before_finalization.committed_records_acknowledged,
            downstream_before_finalization.invalidations_acknowledged,
            clock.now()?,
        )?;
        self.downstream_continuity.finalize(finalization).await?;
        let downstream_continuity = self.downstream_continuity.summary();
        let registered_consumer_count =
            u64::try_from(downstream_continuity.registered_consumers.len()).map_err(|_| {
                InjectedAcquisitionOwnerError::AccountingOverflow {
                    field: "registered_consumer_count",
                }
            })?;
        if shutdown.tee.acquisition_committed_records != self.acquisition_committed_frames
            || shutdown.exposure.received_frame_count != self.received_frames
            || shutdown.exposure.terminal_pre_admission_count != self.terminal_frames
            || shutdown.exposure.tee_admission_count != self.admitted_frames
            || shutdown.exposure.acquisition_committed_count != self.acquisition_committed_frames
            || shutdown.exposure.continuity_generation != continuity_generation
            || downstream_continuity.current_generation != continuity_generation
            || downstream_continuity.committed_records_acknowledged
                != self.acquisition_committed_frames
            || downstream_continuity.invalidations_acknowledged != continuity_generation
            || downstream_continuity.finalization_acknowledged_consumers
                != registered_consumer_count
            || !downstream_continuity.finalized
            || downstream_continuity.poisoned
            || !shutdown.all_observed_boundaries_accounted
            || shutdown.provider_contacted
            || shutdown.complete_exposure
            || shutdown.scientific_processing
            || shutdown.warning_capability
        {
            return Err(InjectedAcquisitionOwnerError::FinalCrossCheckMismatch);
        }
        let station_id = self.profile.station_id();
        Ok(InjectedAcquisitionOwnerSummary {
            schema_version: INJECTED_ACQUISITION_OWNER_SUMMARY_SCHEMA,
            execution_mode: context.mode(),
            evidence_class: context.evidence_class(),
            connection_attempts: self.connection_attempts,
            negotiated_sessions: self.negotiated_sessions,
            transport_failures: self.transport_failures,
            reconnects_scheduled: self.reconnects_scheduled,
            received_frames: self.received_frames,
            admitted_frames: self.admitted_frames,
            terminal_frames: self.terminal_frames,
            acquisition_committed_frames: self.acquisition_committed_frames,
            acquisition_committed_original_bytes: self.acquisition_committed_original_bytes,
            durable_resume_sequence: self.resume.cursor(self.profile.station_key()),
            speculative_highest_sequence: self.speculative_sequences.highest_seen(&station_id),
            durable_highest_sequence: self.durable_sequences.highest_seen(&station_id),
            continuity_generation,
            downstream_continuity,
            commits: self.commits,
            shutdown,
            all_observed_boundaries_accounted: true,
            provider_contacted: false,
            complete_exposure: false,
            scientific_processing: false,
            warning_capability: false,
            latency_improvement: false,
            throughput_improvement: false,
            experimental: true,
            qualification: QUALIFICATION,
        })
    }

    async fn connect_next(&mut self) -> Result<(), InjectedAcquisitionOwnerError> {
        let attempt_ordinal = self.connection_attempts.checked_add(1).ok_or(
            InjectedAcquisitionOwnerError::AccountingOverflow {
                field: "connection_attempts",
            },
        )?;
        let cursor = self.resume.cursor(self.profile.station_key());
        let cursor_hash = cursor.map(|value| resume_cursor_hash(&self.profile, value));
        let attempt_event = self
            .ingress_mut()?
            .record_connection_attempt(attempt_ordinal, cursor_hash.clone())?;
        self.connection_attempts = attempt_ordinal;
        let request = InjectedAcquisitionConnectionRequest {
            attempt_ordinal,
            resume_cursor: cursor,
            resume_cursor_sha256: cursor_hash.clone(),
        };
        match self.transport.connect(request).await {
            Ok(InjectedAcquisitionConnectOutcome::ShutdownRequested) => {
                self.shutdown_requested = true;
            }
            Ok(InjectedAcquisitionConnectOutcome::Session(session)) => {
                let descriptor = session.descriptor().clone();
                let session_hash = sha256_hex(descriptor.session_id().as_str().as_bytes());
                if !descriptor.matches(&self.profile)
                    || self.seen_session_ids.contains(&session_hash)
                {
                    self.ingress_mut()?.record_transport_failure(
                        AcquisitionExposureTransportPhase::Handshake,
                        AcquisitionExposureTransportFailure::PeerIdentity,
                    )?;
                    self.transport_failures =
                        checked_add_u32(self.transport_failures, "transport_failures")?;
                    self.schedule_reconnect().await?;
                    return Ok(());
                }
                if self.seen_session_ids.len() >= self.maximum_session_ids {
                    self.ingress_mut()?.record_transport_failure(
                        AcquisitionExposureTransportPhase::Handshake,
                        AcquisitionExposureTransportFailure::Resource,
                    )?;
                    self.transport_failures =
                        checked_add_u32(self.transport_failures, "transport_failures")?;
                    self.ingress_mut()?
                        .record_owner_stop(AcquisitionExposureStopReason::AdmissionFailure, None)?;
                    self.permanently_stopped = true;
                    return Ok(());
                }
                self.ingress_mut()?
                    .record_negotiated_session(session_hash.clone())?;
                let resume_disposition = if cursor.is_some() {
                    AcquisitionExposureResumeDisposition::Advanced
                } else {
                    AcquisitionExposureResumeDisposition::Unavailable
                };
                self.ingress_mut()?.record_resume(
                    resume_disposition,
                    cursor_hash,
                    Some(attempt_event.event_ordinal),
                )?;
                self.seen_session_ids.insert(session_hash);
                self.negotiated_sessions =
                    checked_add_u32(self.negotiated_sessions, "negotiated_sessions")?;
                self.active_session = Some(session);
            }
            Err(failure) => {
                self.ingress_mut()?
                    .record_transport_failure(failure.phase(), failure.category())?;
                self.transport_failures =
                    checked_add_u32(self.transport_failures, "transport_failures")?;
                self.schedule_reconnect().await?;
            }
        }
        Ok(())
    }

    async fn record_transport_failure(
        &mut self,
        failure: InjectedAcquisitionTransportFailure,
        clock: &dyn Clock,
    ) -> Result<(), InjectedAcquisitionOwnerError> {
        self.ingress_mut()?
            .record_transport_failure(failure.phase(), failure.category())?;
        self.transport_failures = checked_add_u32(self.transport_failures, "transport_failures")?;
        self.active_session = None;
        while !self.pending.is_empty() {
            self.resolve_one(clock).await?;
        }
        if !self.permanently_stopped {
            self.schedule_reconnect().await?;
        }
        Ok(())
    }

    async fn schedule_reconnect(&mut self) -> Result<(), InjectedAcquisitionOwnerError> {
        let mut candidate = self.reconnect.clone();
        let decision = candidate.after_failure();
        let cursor = self.resume.cursor(self.profile.station_key());
        let cursor_hash = cursor.map(|value| resume_cursor_hash(&self.profile, value));
        match decision {
            ReconnectDecision::Retry { delay, .. } => {
                let next_attempt = self.connection_attempts.checked_add(1).ok_or(
                    InjectedAcquisitionOwnerError::AccountingOverflow {
                        field: "connection_attempts",
                    },
                )?;
                let delay_millis = u64::try_from(delay.as_millis()).map_err(|_| {
                    InjectedAcquisitionOwnerError::AccountingOverflow {
                        field: "reconnect_delay_millis",
                    }
                })?;
                self.ingress_mut()?.record_reconnect(
                    AcquisitionExposureReconnectDisposition::Scheduled,
                    next_attempt,
                    Some(delay_millis),
                    cursor_hash,
                )?;
                self.reconnect = candidate;
                self.reconnects_scheduled =
                    checked_add_u32(self.reconnects_scheduled, "reconnects_scheduled")?;
                if let Err(failure) = self.transport.wait_reconnect(delay).await {
                    self.ingress_mut()?
                        .record_transport_failure(failure.phase(), failure.category())?;
                    self.transport_failures =
                        checked_add_u32(self.transport_failures, "transport_failures")?;
                    self.ingress_mut()?
                        .record_owner_stop(AcquisitionExposureStopReason::TransportFailure, None)?;
                    self.permanently_stopped = true;
                }
            }
            ReconnectDecision::Exhausted { .. } => {
                let attempt = self.connection_attempts.max(1);
                self.ingress_mut()?.record_reconnect(
                    AcquisitionExposureReconnectDisposition::Exhausted,
                    attempt,
                    None,
                    cursor_hash,
                )?;
                self.ingress_mut()?
                    .record_owner_stop(AcquisitionExposureStopReason::TransportFailure, None)?;
                self.reconnect = candidate;
                self.permanently_stopped = true;
            }
        }
        Ok(())
    }

    async fn process_frame(
        &mut self,
        frame: InjectedAcquisitionFrame,
        clock: &dyn Clock,
    ) -> Result<(), InjectedAcquisitionOwnerError> {
        self.require_pending_alignment()?;
        let descriptor = self
            .active_session
            .as_ref()
            .ok_or(InjectedAcquisitionOwnerError::SessionMissing)?
            .descriptor()
            .clone();
        let reading = clock.now()?;
        let record = RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    self.profile.provider_id().clone(),
                    self.profile.endpoint_id().clone(),
                    descriptor.session_id().clone(),
                    self.profile.source_identity().clone(),
                    RecordSequence::new(frame.sequence())?,
                ),
                reading.utc,
                reading.monotonic,
                self.ingress_ref()?.execution_context().evidence_class(),
            ),
            frame.payload().to_vec(),
        )?;
        let reference = AcquisitionExposureRecordReference::from_record(&record)?;
        let station_id = self.profile.station_id();
        let mut speculative_candidate = self.speculative_sequences.clone();
        let sequence = speculative_candidate.observe(&station_id, frame.sequence())?;
        if matches!(
            sequence,
            SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. }
        ) {
            let related = self
                .seen_sequences
                .get(&frame.sequence())
                .or_else(|| self.seen_sequences.values().next_back())
                .cloned()
                .ok_or(InjectedAcquisitionOwnerError::OverlapRelationMissing)?;
            let disposition = if matches!(sequence, SequenceDisposition::Duplicate { .. })
                && related.session_id == *descriptor.session_id()
                && related.record_id == reference.record_id
            {
                if related.payload_sha256 == reference.payload_sha256
                    && related.payload_size_bytes == reference.payload_size_bytes
                {
                    AcquisitionExposureFrameDisposition::DuplicateIdentical
                } else {
                    AcquisitionExposureFrameDisposition::DuplicateConflicting
                }
            } else {
                AcquisitionExposureFrameDisposition::ReorderedOverlap
            };
            let classification = self.seen_sequences.get(&frame.sequence()).map_or(
                AcquisitionExposureSequenceDisposition::Discontinuity,
                |seen| seen.sequence_disposition,
            );
            let terminal = self.ingress_mut()?.record_complete_frame_terminal(
                &record,
                classification,
                disposition,
                Some(related.received_event_ordinal),
            )?;
            self.received_frames = checked_add_u64(self.received_frames, "received_frames")?;
            self.terminal_frames = checked_add_u64(self.terminal_frames, "terminal_frames")?;
            self.acknowledge_excluded_continuity(&terminal, reading)
                .await?;
            if disposition == AcquisitionExposureFrameDisposition::DuplicateConflicting {
                self.permanently_stopped = true;
            }
            return Ok(());
        }
        let exposure_sequence = exposure_sequence(sequence)?;
        let caller_token = self.next_caller_token;
        let admission = self
            .ingress_mut()?
            .submit(record, caller_token, exposure_sequence)
            .await?;
        self.received_frames = checked_add_u64(self.received_frames, "received_frames")?;
        let received_event_ordinal = match &admission {
            ExposureTrackedCaptureAdmission::Admitted { received_event, .. }
            | ExposureTrackedCaptureAdmission::Excluded { received_event, .. } => {
                received_event.event_ordinal
            }
        };
        match admission {
            ExposureTrackedCaptureAdmission::Admitted { tee, .. } => {
                if tee.caller_token != caller_token {
                    return Err(InjectedAcquisitionOwnerError::CallerTokenMismatch {
                        expected: caller_token,
                        observed: tee.caller_token,
                    });
                }
                if matches!(
                    sequence,
                    SequenceDisposition::Reset { .. } | SequenceDisposition::LegacyV3Wrap { .. }
                ) {
                    self.seen_sequences.clear();
                }
                if self.seen_sequences.len() >= self.maximum_seen_sequences {
                    return Err(
                        InjectedAcquisitionOwnerError::SeenSequenceCapacityExceeded {
                            maximum: self.maximum_seen_sequences,
                        },
                    );
                }
                self.seen_sequences.insert(
                    frame.sequence(),
                    SeenWireSequence {
                        session_id: descriptor.session_id().clone(),
                        sequence_disposition: exposure_sequence,
                        received_event_ordinal,
                        record_id: reference.record_id,
                        payload_sha256: reference.payload_sha256,
                        payload_size_bytes: reference.payload_size_bytes,
                    },
                );
                let payload_bytes = u64::try_from(frame.payload().len()).map_err(|_| {
                    InjectedAcquisitionOwnerError::AccountingOverflow {
                        field: "payload_bytes",
                    }
                })?;
                if self
                    .pending
                    .insert(
                        tee.ingress_ordinal,
                        PendingOwnerRecord {
                            station_id,
                            session_id: descriptor.session_id().clone(),
                            caller_token,
                            sequence: frame.sequence(),
                            sequence_disposition: sequence,
                            payload_bytes,
                        },
                    )
                    .is_some()
                {
                    return Err(InjectedAcquisitionOwnerError::PendingDuplicate {
                        ingress_ordinal: tee.ingress_ordinal,
                    });
                }
                self.speculative_sequences = speculative_candidate;
                self.admitted_frames = checked_add_u64(self.admitted_frames, "admitted_frames")?;
                self.next_caller_token = self.next_caller_token.checked_add(1).ok_or(
                    InjectedAcquisitionOwnerError::AccountingOverflow {
                        field: "next_caller_token",
                    },
                )?;
                self.require_pending_alignment()?;
            }
            ExposureTrackedCaptureAdmission::Excluded {
                frame_disposition,
                terminal_event,
                continuity_event,
                ..
            } => {
                self.terminal_frames = checked_add_u64(self.terminal_frames, "terminal_frames")?;
                self.acknowledge_terminal_continuity(
                    frame_disposition,
                    terminal_event.event_ordinal,
                    continuity_event.as_ref(),
                    reading,
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn acknowledge_excluded_continuity(
        &mut self,
        admission: &ExposureTrackedCaptureAdmission,
        effective_time: crate::ClockReading,
    ) -> Result<(), InjectedAcquisitionOwnerError> {
        let ExposureTrackedCaptureAdmission::Excluded {
            frame_disposition,
            terminal_event,
            continuity_event,
            ..
        } = admission
        else {
            self.permanently_stopped = true;
            return Err(InjectedAcquisitionOwnerError::ContinuityBoundaryMismatch);
        };
        self.acknowledge_terminal_continuity(
            *frame_disposition,
            terminal_event.event_ordinal,
            continuity_event.as_ref(),
            effective_time,
        )
        .await
    }

    async fn acknowledge_terminal_continuity(
        &mut self,
        disposition: AcquisitionExposureFrameDisposition,
        triggering_event_ordinal: u64,
        continuity_event: Option<&eew_capture::AcquisitionExposureEventReceipt>,
        effective_time: crate::ClockReading,
    ) -> Result<(), InjectedAcquisitionOwnerError> {
        let cause = (disposition == AcquisitionExposureFrameDisposition::DuplicateConflicting)
            .then_some(AcquisitionContinuityInvalidationCause::DuplicateConflict);
        if cause.is_some() != continuity_event.is_some() {
            self.permanently_stopped = true;
            return Err(InjectedAcquisitionOwnerError::ContinuityBoundaryMismatch);
        }
        if let (Some(cause), Some(continuity_event)) = (cause, continuity_event) {
            let next_generation = self.ingress_ref()?.continuity_generation();
            let previous_generation = next_generation
                .checked_sub(1)
                .ok_or(InjectedAcquisitionOwnerError::ContinuityBoundaryMismatch)?;
            let invalidation = AcquisitionContinuityInvalidation::new(
                cause,
                triggering_event_ordinal,
                continuity_event.event_ordinal,
                previous_generation,
                next_generation,
                self.commits
                    .last()
                    .map(|commit| commit.capture.record_id.clone()),
                self.resume.cursor(self.profile.station_key()),
                effective_time,
            )?;
            if let Err(error) = self.downstream_continuity.invalidate(invalidation).await {
                self.permanently_stopped = true;
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn process_rejected_frame(
        &mut self,
        rejected: InjectedAcquisitionRejectedFrame,
        clock: &dyn Clock,
    ) -> Result<(), InjectedAcquisitionOwnerError> {
        self.require_pending_alignment()?;
        let descriptor = self
            .active_session
            .as_ref()
            .ok_or(InjectedAcquisitionOwnerError::SessionMissing)?
            .descriptor()
            .clone();
        let frame = rejected.frame();
        let reading = clock.now()?;
        let record = RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    self.profile.provider_id().clone(),
                    self.profile.endpoint_id().clone(),
                    descriptor.session_id().clone(),
                    self.profile.source_identity().clone(),
                    RecordSequence::new(frame.sequence())?,
                ),
                reading.utc,
                reading.monotonic,
                self.ingress_ref()?.execution_context().evidence_class(),
            ),
            frame.payload().to_vec(),
        )?;
        let mut speculative_candidate = self.speculative_sequences.clone();
        let sequence =
            speculative_candidate.observe(&self.profile.station_id(), frame.sequence())?;
        let classification = match sequence {
            SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. } => self
                .seen_sequences
                .get(&frame.sequence())
                .or_else(|| self.seen_sequences.values().next_back())
                .map_or(
                    AcquisitionExposureSequenceDisposition::Discontinuity,
                    |seen| seen.sequence_disposition,
                ),
            value => exposure_sequence(value)?,
        };
        self.ingress_mut()?.record_complete_frame_terminal(
            &record,
            classification,
            rejected.disposition(),
            None,
        )?;
        self.received_frames = checked_add_u64(self.received_frames, "received_frames")?;
        self.terminal_frames = checked_add_u64(self.terminal_frames, "terminal_frames")?;
        Ok(())
    }

    async fn resolve_one(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<(), InjectedAcquisitionOwnerError> {
        self.require_pending_alignment()?;
        let resolution = self
            .ingress_mut()?
            .next_resolution()
            .await?
            .ok_or(InjectedAcquisitionOwnerError::ResolutionMissing)?;
        let ingress_ordinal = resolution.tee.ingress_ordinal;
        let pending = self
            .pending
            .get(&ingress_ordinal)
            .cloned()
            .ok_or(InjectedAcquisitionOwnerError::PendingMissing { ingress_ordinal })?;
        if resolution.tee.caller_token != pending.caller_token {
            return Err(InjectedAcquisitionOwnerError::CallerTokenMismatch {
                expected: pending.caller_token,
                observed: resolution.tee.caller_token,
            });
        }
        let continuity_event = resolution.continuity_event.clone();
        let invalidation_cause = continuity_invalidation_cause(
            resolution.tee.authorization,
            pending.sequence_disposition,
        );
        if continuity_event.is_some() != invalidation_cause.is_some() {
            self.permanently_stopped = true;
            return Err(InjectedAcquisitionOwnerError::ContinuityBoundaryMismatch);
        }
        if resolution.tee.authorization == ReservedCaptureAuthorization::AcquisitionCommitted {
            let mut durable_candidate = self.durable_sequences.clone();
            let observed = durable_candidate.observe(&pending.station_id, pending.sequence)?;
            if observed != pending.sequence_disposition {
                return Err(InjectedAcquisitionOwnerError::DurableSequenceMismatch);
            }
            let cursor = durable_candidate
                .highest_seen(&pending.station_id)
                .ok_or(InjectedAcquisitionOwnerError::DurableSequenceMissing)?;
            let mut resume_candidate = self.resume.clone();
            resume_candidate.set_cursor(
                self.profile.session(),
                self.profile.station_key(),
                cursor,
            )?;
            let cursor_hash = resume_cursor_hash(&self.profile, cursor);
            let resume_event = self.ingress_mut()?.record_resume(
                AcquisitionExposureResumeDisposition::Advanced,
                Some(cursor_hash),
                Some(resolution.exposure_event.event_ordinal),
            )?;
            let capture = resolution
                .tee
                .capture
                .clone()
                .ok_or(InjectedAcquisitionOwnerError::CommittedCaptureMissing)?;
            let downstream_effective_time = clock.now()?;
            let continuity_generation = self.ingress_ref()?.continuity_generation();
            self.durable_sequences = durable_candidate;
            self.resume = resume_candidate;
            self.reconnect.record_success();
            self.pending.remove(&ingress_ordinal);
            self.acquisition_committed_frames = checked_add_u64(
                self.acquisition_committed_frames,
                "acquisition_committed_frames",
            )?;
            self.acquisition_committed_original_bytes = self
                .acquisition_committed_original_bytes
                .checked_add(pending.payload_bytes)
                .ok_or(InjectedAcquisitionOwnerError::AccountingOverflow {
                    field: "acquisition_committed_original_bytes",
                })?;
            if let (Some(continuity_event), Some(cause)) =
                (continuity_event.as_ref(), invalidation_cause)
            {
                let previous_generation = continuity_generation
                    .checked_sub(1)
                    .ok_or(InjectedAcquisitionOwnerError::ContinuityBoundaryMismatch)?;
                let invalidation = AcquisitionContinuityInvalidation::new(
                    cause,
                    resolution.exposure_event.event_ordinal,
                    continuity_event.event_ordinal,
                    previous_generation,
                    continuity_generation,
                    Some(capture.record_id.clone()),
                    Some(cursor),
                    downstream_effective_time,
                )?;
                if let Err(error) = self.downstream_continuity.invalidate(invalidation).await {
                    self.permanently_stopped = true;
                    return Err(error.into());
                }
            }
            let downstream_commit = AcquisitionContinuityCommit::new(
                continuity_generation,
                capture.clone(),
                resolution.exposure_event.event_ordinal,
                resume_event.event_ordinal,
                downstream_effective_time,
            )?;
            if let Err(error) = self
                .downstream_continuity
                .dispatch_commit(downstream_commit)
                .await
            {
                self.permanently_stopped = true;
                return Err(error.into());
            }
            self.commits.push(InjectedAcquisitionCommit {
                schema_version: INJECTED_ACQUISITION_COMMIT_SCHEMA,
                ingress_ordinal,
                caller_token: resolution.tee.caller_token,
                session_id: pending.session_id.as_str().to_owned(),
                wire_sequence: pending.sequence,
                sequence: pending.sequence_disposition,
                capture,
                resolution,
                resume_event_ordinal: resume_event.event_ordinal,
                continuity_generation,
                provider_contacted: false,
                complete_exposure: false,
                scientific_processing: false,
                warning_capability: false,
                qualification: QUALIFICATION,
            });
        } else {
            self.pending.remove(&ingress_ordinal);
            if let (Some(continuity_event), Some(cause)) =
                (continuity_event.as_ref(), invalidation_cause)
            {
                let continuity_generation = self.ingress_ref()?.continuity_generation();
                let previous_generation = continuity_generation
                    .checked_sub(1)
                    .ok_or(InjectedAcquisitionOwnerError::ContinuityBoundaryMismatch)?;
                let invalidation = AcquisitionContinuityInvalidation::new(
                    cause,
                    resolution.exposure_event.event_ordinal,
                    continuity_event.event_ordinal,
                    previous_generation,
                    continuity_generation,
                    self.commits
                        .last()
                        .map(|commit| commit.capture.record_id.clone()),
                    self.resume.cursor(self.profile.station_key()),
                    clock.now()?,
                )?;
                if let Err(error) = self.downstream_continuity.invalidate(invalidation).await {
                    self.permanently_stopped = true;
                    return Err(error.into());
                }
            }
            if matches!(
                resolution.tee.authorization,
                ReservedCaptureAuthorization::BranchLoss
                    | ReservedCaptureAuthorization::WithheldAfterStorageViolation
            ) {
                self.permanently_stopped = true;
            }
        }
        self.require_pending_alignment()?;
        Ok(())
    }

    fn require_pending_alignment(&self) -> Result<(), InjectedAcquisitionOwnerError> {
        let owner = self.pending.len();
        let ingress = self.ingress_ref()?.pending_count();
        if owner != ingress {
            return Err(InjectedAcquisitionOwnerError::PendingCountMismatch { owner, ingress });
        }
        Ok(())
    }

    fn next_frame_capacity_available(&self) -> Result<bool, InjectedAcquisitionOwnerError> {
        let pending = u64::try_from(self.pending.len()).map_err(|_| {
            InjectedAcquisitionOwnerError::AccountingOverflow {
                field: "pending_event_reserve",
            }
        })?;
        let required = pending
            .checked_mul(3)
            .and_then(|events| events.checked_add(OWNER_NEXT_FRAME_FIXED_EVENT_RESERVE))
            .ok_or(InjectedAcquisitionOwnerError::AccountingOverflow {
                field: "next_frame_event_reserve",
            })?;
        Ok(self.ingress_ref()?.accepting_records()
            && self.ingress_ref()?.remaining_exposure_events() >= required)
    }

    fn connection_event_capacity_available(&self) -> Result<bool, InjectedAcquisitionOwnerError> {
        self.require_pending_alignment()?;
        Ok(self.ingress_ref()?.accepting_records()
            && self.ingress_ref()?.remaining_exposure_events() >= OWNER_CONNECTION_EVENT_RESERVE)
    }

    fn ingress_ref(
        &self,
    ) -> Result<&ExposureTrackedCaptureTeeIngress, InjectedAcquisitionOwnerError> {
        self.ingress
            .as_ref()
            .ok_or(InjectedAcquisitionOwnerError::IngressMissing)
    }

    fn ingress_mut(
        &mut self,
    ) -> Result<&mut ExposureTrackedCaptureTeeIngress, InjectedAcquisitionOwnerError> {
        self.ingress
            .as_mut()
            .ok_or(InjectedAcquisitionOwnerError::IngressMissing)
    }
}

fn require_storage_identity(
    root: &'static str,
    storage: &FilesystemCaptureStorage,
    expected: eew_capture::CaptureStorageIdentity,
) -> Result<(), InjectedAcquisitionOwnerError> {
    if storage.storage_identity() != Some(expected) {
        return Err(InjectedAcquisitionOwnerError::StorageIdentityMismatch { root });
    }
    Ok(())
}

fn exposure_sequence(
    value: SequenceDisposition,
) -> Result<AcquisitionExposureSequenceDisposition, InjectedAcquisitionOwnerError> {
    match value {
        SequenceDisposition::First { .. } => Ok(AcquisitionExposureSequenceDisposition::First),
        SequenceDisposition::Contiguous { .. } => {
            Ok(AcquisitionExposureSequenceDisposition::Contiguous)
        }
        SequenceDisposition::Discontinuity { .. } => {
            Ok(AcquisitionExposureSequenceDisposition::Discontinuity)
        }
        SequenceDisposition::Reset { .. } => Ok(AcquisitionExposureSequenceDisposition::Reset),
        SequenceDisposition::LegacyV3Wrap { .. } => {
            Ok(AcquisitionExposureSequenceDisposition::LegacyWrap)
        }
        SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. } => {
            Err(InjectedAcquisitionOwnerError::OverlapReachedAdmission)
        }
    }
}

fn continuity_invalidation_cause(
    authorization: ReservedCaptureAuthorization,
    sequence: SequenceDisposition,
) -> Option<AcquisitionContinuityInvalidationCause> {
    match authorization {
        ReservedCaptureAuthorization::BranchLoss => {
            Some(AcquisitionContinuityInvalidationCause::BranchLoss)
        }
        ReservedCaptureAuthorization::WithheldAfterStorageViolation => {
            Some(AcquisitionContinuityInvalidationCause::StorageIntegrityLoss)
        }
        ReservedCaptureAuthorization::AcquisitionCommitted => match sequence {
            SequenceDisposition::Discontinuity { .. } => {
                Some(AcquisitionContinuityInvalidationCause::SequenceDiscontinuity)
            }
            SequenceDisposition::Reset { .. } => {
                Some(AcquisitionContinuityInvalidationCause::SequenceReset)
            }
            SequenceDisposition::LegacyV3Wrap { .. } => {
                Some(AcquisitionContinuityInvalidationCause::LegacySequenceWrap)
            }
            SequenceDisposition::First { .. }
            | SequenceDisposition::Contiguous { .. }
            | SequenceDisposition::Duplicate { .. }
            | SequenceDisposition::Reordered { .. } => None,
        },
        ReservedCaptureAuthorization::WithheldAfterPriorLoss
        | ReservedCaptureAuthorization::CallerCancelled => None,
    }
}

fn resume_cursor_hash(profile: &InjectedAcquisitionProfile, cursor: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"eew.injected-resume-cursor/1\0");
    hasher.update(profile.provider_id().as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(profile.endpoint_id().as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(profile.station_key().network().as_bytes());
    hasher.update(b"_");
    hasher.update(profile.station_key().station().as_bytes());
    hasher.update(b"\0");
    hasher.update(cursor.to_be_bytes());
    hex_lower(&hasher.finalize())
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

fn checked_add_u64(value: u64, field: &'static str) -> Result<u64, InjectedAcquisitionOwnerError> {
    value
        .checked_add(1)
        .ok_or(InjectedAcquisitionOwnerError::AccountingOverflow { field })
}

fn checked_add_u32(value: u32, field: &'static str) -> Result<u32, InjectedAcquisitionOwnerError> {
    value
        .checked_add(1)
        .ok_or(InjectedAcquisitionOwnerError::AccountingOverflow { field })
}

#[derive(Debug, Error)]
pub enum InjectedAcquisitionOwnerError {
    #[error(transparent)]
    Capture(#[from] CaptureError),
    #[error(transparent)]
    Ledger(#[from] CaptureRunLedgerError),
    #[error(transparent)]
    Exposure(#[from] eew_capture::AcquisitionExposureError),
    #[error(transparent)]
    Composition(#[from] ExposureTrackedCaptureError),
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error(transparent)]
    Clock(#[from] ClockError),
    #[error(transparent)]
    Sequence(#[from] SequenceError),
    #[error(transparent)]
    Resume(#[from] SeedLinkTransportError),
    #[error(transparent)]
    Continuity(#[from] AcquisitionContinuityError),
    #[error("injected acquisition profile is invalid: {reason}")]
    InvalidProfile { reason: &'static str },
    #[error("injected rejected-frame disposition is not a pre-admission refusal")]
    InvalidRejectedFrameDisposition,
    #[error("network-labelled acquisition transport is forbidden before construction")]
    NetworkTransportForbidden,
    #[error("registered-live acquisition is forbidden in ADR-0064 Packages A through D")]
    RegisteredLiveForbidden,
    #[error("prepared `{root}` filesystem identity changed before owner start")]
    StorageIdentityMismatch { root: &'static str },
    #[error("injected acquisition ingress is missing")]
    IngressMissing,
    #[error("injected acquisition session is missing")]
    SessionMissing,
    #[error("ordered acquisition resolution is missing")]
    ResolutionMissing,
    #[error("pending owner record {ingress_ordinal} is missing")]
    PendingMissing { ingress_ordinal: u64 },
    #[error("pending owner record {ingress_ordinal} is duplicated")]
    PendingDuplicate { ingress_ordinal: u64 },
    #[error("owner pending count {owner} disagrees with ingress pending count {ingress}")]
    PendingCountMismatch { owner: usize, ingress: usize },
    #[error("overlap relation is missing from bounded owner state")]
    OverlapRelationMissing,
    #[error("overlap classification reached the tee admission path")]
    OverlapReachedAdmission,
    #[error("durable sequence classification disagrees with the speculative pending entry")]
    DurableSequenceMismatch,
    #[error("durable sequence cursor is missing after an authorized commit")]
    DurableSequenceMissing,
    #[error("acquisition-committed resolution has no raw capture receipt")]
    CommittedCaptureMissing,
    #[error("capture resolution and continuity invalidation boundary disagree")]
    ContinuityBoundaryMismatch,
    #[error(
        "continuity acknowledgement timeout {observed_millis} ms disagrees with registered admission timeout {expected_millis} ms"
    )]
    ContinuityAcknowledgementTimeoutMismatch {
        expected_millis: u64,
        observed_millis: u64,
    },
    #[error("caller token mismatch: expected {expected}, observed {observed}")]
    CallerTokenMismatch { expected: u64, observed: u64 },
    #[error("bounded seen-sequence capacity {maximum} is exhausted")]
    SeenSequenceCapacityExceeded { maximum: usize },
    #[error("injected acquisition accounting overflowed `{field}`")]
    AccountingOverflow { field: &'static str },
    #[error("owner/tee/exposure final accounting disagrees")]
    FinalCrossCheckMismatch,
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        error::Error,
        fs,
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    use eew_capture::{
        AcquisitionExposureEvent, CaptureStorageInventory, CaptureStorageInventoryMonitor,
        CaptureStorageMonitor, CaptureStorageSnapshot, FilesystemCaptureStorage,
        verify_acquisition_exposure_ledger,
    };
    use eew_domain::{
        EndpointId, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp, SourceIdentity,
        TransportSessionId, UtcTimestamp,
    };
    use eew_ingest::{
        FrameLimits, SeedLinkEndpoint, SeedLinkProtocol, SeedLinkStationSubscription,
        SeedLinkTransportSecurity,
    };
    use tempfile::TempDir;

    use crate::{
        AcquisitionContinuityAcknowledgement, AcquisitionContinuityAcknowledgementOutcome,
        AcquisitionContinuityCommand, AcquisitionContinuityConsumer,
        AcquisitionContinuityConsumerFailure, AcquisitionContinuityConsumerKind,
        AcquisitionContinuityFuture, ConfigValidationContext, ManualClock,
        PriorityCaptureVerificationFailure, PriorityCaptureVerifier, ValidatedConfig,
        prepare_capture_storage_topology,
    };

    use super::*;

    struct OwnerFixture {
        _temporary: TempDir,
        config: ValidatedConfig,
        topology: PreparedCaptureStorageTopology,
    }

    struct AcknowledgingContinuityConsumer;

    impl AcquisitionContinuityConsumer for AcknowledgingContinuityConsumer {
        fn kind(&self) -> AcquisitionContinuityConsumerKind {
            AcquisitionContinuityConsumerKind::StationXml
        }

        fn apply<'a>(
            &'a mut self,
            command: AcquisitionContinuityCommand,
        ) -> AcquisitionContinuityFuture<
            'a,
            Result<AcquisitionContinuityAcknowledgement, AcquisitionContinuityConsumerFailure>,
        > {
            Box::pin(async move {
                Ok(AcquisitionContinuityAcknowledgement::new(
                    AcquisitionContinuityConsumerKind::StationXml,
                    command,
                    AcquisitionContinuityAcknowledgementOutcome::Applied,
                ))
            })
        }
    }

    fn continuity_hub() -> Result<AcquisitionContinuityHub, InjectedAcquisitionOwnerError> {
        Ok(AcquisitionContinuityHub::new(
            vec![Box::new(AcknowledgingContinuityConsumer)],
            Duration::from_millis(1_000),
        )?)
    }

    type ContinuityTrace = Arc<Mutex<Vec<AcquisitionContinuityCommand>>>;

    struct RecordingContinuityConsumer {
        commands: ContinuityTrace,
        fail_invalidation: bool,
    }

    impl AcquisitionContinuityConsumer for RecordingContinuityConsumer {
        fn kind(&self) -> AcquisitionContinuityConsumerKind {
            AcquisitionContinuityConsumerKind::StationXml
        }

        fn apply<'a>(
            &'a mut self,
            command: AcquisitionContinuityCommand,
        ) -> AcquisitionContinuityFuture<
            'a,
            Result<AcquisitionContinuityAcknowledgement, AcquisitionContinuityConsumerFailure>,
        > {
            Box::pin(async move {
                self.commands
                    .lock()
                    .expect("continuity trace lock")
                    .push(command.clone());
                if self.fail_invalidation
                    && matches!(command, AcquisitionContinuityCommand::Invalidate(_))
                {
                    return Err(AcquisitionContinuityConsumerFailure::AcknowledgementClosed);
                }
                Ok(AcquisitionContinuityAcknowledgement::new(
                    AcquisitionContinuityConsumerKind::StationXml,
                    command,
                    AcquisitionContinuityAcknowledgementOutcome::Applied,
                ))
            })
        }
    }

    fn recording_continuity_hub(
        fail_invalidation: bool,
    ) -> Result<(AcquisitionContinuityHub, ContinuityTrace), InjectedAcquisitionOwnerError> {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let hub = AcquisitionContinuityHub::new(
            vec![Box::new(RecordingContinuityConsumer {
                commands: Arc::clone(&commands),
                fail_invalidation,
            })],
            Duration::from_millis(1_000),
        )?;
        Ok((hub, commands))
    }

    impl OwnerFixture {
        fn new(
            maximum_records: u64,
            maximum_in_flight: u64,
            maximum_exposure_events: u64,
        ) -> Result<Self, Box<dyn Error>> {
            let temporary = TempDir::new()?;
            let raw = temporary.path().join("raw");
            let ledger = temporary.path().join("ledger");
            let text = format!(
                r#"
schema_version = 3
[runtime]
channel_capacity = 8
[capture]
max_payload_bytes = 2048
[capture.run_safety]
max_duration_millis = 60000
capacity_check_interval_millis = 1000
max_records = {maximum_records}
max_original_payload_bytes = 1048576
max_finalized_bytes = 4194304
max_temporary_bytes = 1048576
max_file_count = 64
max_staging_bytes = 1048576
warning_free_bytes = 3145728
stop_free_bytes = 2097152
reserved_operator_bytes = 1048576
[capture.data_directory]
kind = "absolute"
path = "{}"
[capture.ledger_parent]
kind = "absolute"
path = "{}"
[capture.integration]
mode = "reserved_multi_inflight"
maximum_in_flight_records = {maximum_in_flight}
priority_queue_capacity = {maximum_in_flight}
persistence_queue_capacity = {maximum_in_flight}
admission_timeout_millis = 1000
shutdown_drain_timeout_millis = 5000
maximum_exposure_events = {maximum_exposure_events}
maximum_exposure_object_bytes = 4096
capture_run_ledger_child_identity = "capture-run-ledger-v2"
acquisition_exposure_child_identity = "acquisition-exposure-v1"
execution_mode = "injected_local_fixture"
evidence_class = "synthetic_fault_injection"
[provider]
enabled = false
"#,
                toml_path(&raw),
                toml_path(&ledger),
            );
            let config = ValidatedConfig::from_toml_bytes(
                text.as_bytes(),
                &ConfigValidationContext::new(None, temporary.path().join("platform")),
            )?;
            let topology = prepare_capture_storage_topology(
                config
                    .reserved_multi_inflight()
                    .ok_or("reserved configuration missing")?
                    .storage_topology(),
            )?;
            Ok(Self {
                _temporary: temporary,
                config,
                topology,
            })
        }

        fn start(
            &self,
            run_id: &str,
            profile: InjectedAcquisitionProfile,
            transport: Box<dyn InjectedAcquisitionTransport>,
        ) -> Result<InjectedAcquisitionOwner, InjectedAcquisitionOwnerError> {
            self.start_with_continuity(run_id, profile, transport, continuity_hub()?)
        }

        fn start_with_continuity(
            &self,
            run_id: &str,
            profile: InjectedAcquisitionProfile,
            transport: Box<dyn InjectedAcquisitionTransport>,
            downstream_continuity: AcquisitionContinuityHub,
        ) -> Result<InjectedAcquisitionOwner, InjectedAcquisitionOwnerError> {
            InjectedAcquisitionOwner::start(
                &self.topology,
                self.config
                    .reserved_multi_inflight()
                    .expect("fixture has reserved configuration"),
                *self
                    .config
                    .capture_run_policy()
                    .expect("fixture has finite policy"),
                self.config.max_payload_bytes(),
                run_id,
                profile,
                transport,
                downstream_continuity,
            )
        }

        fn start_with_verifier_and_continuity(
            &self,
            run_id: &str,
            profile: InjectedAcquisitionProfile,
            transport: Box<dyn InjectedAcquisitionTransport>,
            downstream_continuity: AcquisitionContinuityHub,
            verifier: Arc<dyn PriorityCaptureVerifier>,
        ) -> Result<InjectedAcquisitionOwner, InjectedAcquisitionOwnerError> {
            InjectedAcquisitionOwner::start_with_verifier(
                &self.topology,
                self.config
                    .reserved_multi_inflight()
                    .expect("fixture has reserved configuration"),
                *self
                    .config
                    .capture_run_policy()
                    .expect("fixture has finite policy"),
                self.config.max_payload_bytes(),
                run_id,
                profile,
                transport,
                downstream_continuity,
                verifier,
            )
        }

        fn exposure_events(&self) -> Result<Vec<AcquisitionExposureEvent>, Box<dyn Error>> {
            let reserved = self
                .config
                .reserved_multi_inflight()
                .ok_or("reserved configuration missing")?;
            let storage = FilesystemCaptureStorage::new(self.topology.acquisition_exposure_root())?;
            Ok(verify_acquisition_exposure_ledger(
                &storage,
                reserved.maximum_exposure_events(),
                reserved.maximum_exposure_object_bytes(),
            )?
            .events()
            .iter()
            .map(|event| event.event().clone())
            .collect())
        }
    }

    fn start_with_storages<S>(
        fixture: &OwnerFixture,
        run_id: &str,
        profile: InjectedAcquisitionProfile,
        transport: Box<dyn InjectedAcquisitionTransport>,
        raw_storage: Arc<S>,
        exposure_storage: Arc<dyn CaptureStorage>,
        verifier: Arc<dyn PriorityCaptureVerifier>,
    ) -> Result<InjectedAcquisitionOwner, InjectedAcquisitionOwnerError>
    where
        S: CaptureStorage + CaptureStorageInventoryMonitor + 'static,
    {
        let reserved = fixture
            .config
            .reserved_multi_inflight()
            .expect("fixture has reserved configuration");
        let context =
            CaptureRunExecutionContext::injected_local_fixture(reserved.evidence_class())?;
        let tee_registration =
            CaptureRunLedgerRegistrationV2::new(run_id, context.clone(), reserved.bounds())?;
        let exposure_registration = AcquisitionExposureLedgerRegistration::new(
            run_id,
            context,
            reserved.maximum_exposure_events(),
            reserved.maximum_exposure_object_bytes(),
        )?;
        let tee_storage: Arc<dyn CaptureStorage> = Arc::new(FilesystemCaptureStorage::new(
            fixture.topology.capture_run_ledger_root(),
        )?);
        let ingress = ExposureTrackedCaptureTeeIngress::start(
            raw_storage,
            tee_storage,
            exposure_storage,
            verifier,
            ExposureTrackedCaptureConfiguration::new(
                tee_registration,
                exposure_registration,
                *fixture
                    .config
                    .capture_run_policy()
                    .expect("fixture has finite policy"),
                fixture.config.max_payload_bytes(),
            ),
        )?;
        InjectedAcquisitionOwner::from_ingress(profile, transport, continuity_hub()?, ingress)
    }

    struct FixedAvailableStorage {
        inner: FilesystemCaptureStorage,
        available_bytes: u64,
    }

    impl CaptureStorage for FixedAvailableStorage {
        fn storage_identity(&self) -> Option<eew_capture::CaptureStorageIdentity> {
            self.inner.storage_identity()
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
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

    impl CaptureStorageMonitor for FixedAvailableStorage {
        fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
            let actual = self.inner.snapshot()?;
            Ok(CaptureStorageSnapshot::new(
                self.available_bytes,
                actual.finalized_bytes(),
                actual.temporary_bytes(),
                actual.finalized_file_count(),
                actual.temporary_file_count(),
            ))
        }
    }

    impl CaptureStorageInventoryMonitor for FixedAvailableStorage {
        fn inventory_storage_identity(&self) -> Option<eew_capture::CaptureStorageIdentity> {
            self.inner.inventory_storage_identity()
        }

        fn inventory(
            &self,
            maximum_objects: usize,
        ) -> Result<CaptureStorageInventory, CaptureError> {
            let actual = self.inner.inventory(maximum_objects)?;
            CaptureStorageInventory::from_objects(self.available_bytes, actual.objects().to_vec())
        }
    }

    struct FailExposureEventStorage {
        inner: FilesystemCaptureStorage,
        event_needle: &'static [u8],
        failed: AtomicBool,
    }

    impl CaptureStorage for FailExposureEventStorage {
        fn storage_identity(&self) -> Option<eew_capture::CaptureStorageIdentity> {
            self.inner.storage_identity()
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            if file_name.ends_with(".acquisition-exposure-event.json")
                && contains_bytes(bytes, self.event_needle)
                && !self.failed.swap(true, Ordering::SeqCst)
            {
                return Err(CaptureError::StorageFailure {
                    operation: "registered_owner_exposure_failure",
                    message: "injected acquisition-owner exposure write refusal".to_owned(),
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

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    #[derive(Default)]
    struct TransportTrace {
        connection_requests: Mutex<Vec<InjectedAcquisitionConnectionRequest>>,
        reconnect_delays: Mutex<Vec<Duration>>,
        read_calls: AtomicUsize,
    }

    enum ConnectStep {
        Session {
            descriptor: InjectedAcquisitionSessionDescriptor,
            reads: VecDeque<
                Result<InjectedAcquisitionReadOutcome, InjectedAcquisitionTransportFailure>,
            >,
        },
        Failure(InjectedAcquisitionTransportFailure),
        Shutdown,
    }

    struct ScriptedTransport {
        kind: InjectedAcquisitionTransportKind,
        steps: VecDeque<ConnectStep>,
        trace: Arc<TransportTrace>,
    }

    impl ScriptedTransport {
        fn new(
            kind: InjectedAcquisitionTransportKind,
            steps: Vec<ConnectStep>,
        ) -> (Self, Arc<TransportTrace>) {
            let trace = Arc::new(TransportTrace::default());
            (
                Self {
                    kind,
                    steps: steps.into(),
                    trace: trace.clone(),
                },
                trace,
            )
        }
    }

    struct ScriptedSession {
        descriptor: InjectedAcquisitionSessionDescriptor,
        reads:
            VecDeque<Result<InjectedAcquisitionReadOutcome, InjectedAcquisitionTransportFailure>>,
        trace: Arc<TransportTrace>,
    }

    impl InjectedAcquisitionSession for ScriptedSession {
        fn descriptor(&self) -> &InjectedAcquisitionSessionDescriptor {
            &self.descriptor
        }

        fn next_frame<'a>(
            &'a mut self,
        ) -> InjectedAcquisitionFuture<
            'a,
            Result<InjectedAcquisitionReadOutcome, InjectedAcquisitionTransportFailure>,
        > {
            self.trace.read_calls.fetch_add(1, Ordering::SeqCst);
            let outcome = self
                .reads
                .pop_front()
                .unwrap_or(Ok(InjectedAcquisitionReadOutcome::ShutdownRequested));
            Box::pin(async move { outcome })
        }
    }

    impl InjectedAcquisitionTransport for ScriptedTransport {
        fn kind(&self) -> InjectedAcquisitionTransportKind {
            self.kind
        }

        fn connect<'a>(
            &'a mut self,
            request: InjectedAcquisitionConnectionRequest,
        ) -> InjectedAcquisitionFuture<
            'a,
            Result<InjectedAcquisitionConnectOutcome, InjectedAcquisitionTransportFailure>,
        > {
            self.trace
                .connection_requests
                .lock()
                .expect("trace lock")
                .push(request);
            let step = self.steps.pop_front().unwrap_or(ConnectStep::Shutdown);
            let trace = self.trace.clone();
            Box::pin(async move {
                match step {
                    ConnectStep::Session { descriptor, reads } => Ok(
                        InjectedAcquisitionConnectOutcome::Session(Box::new(ScriptedSession {
                            descriptor,
                            reads,
                            trace,
                        })),
                    ),
                    ConnectStep::Failure(failure) => Err(failure),
                    ConnectStep::Shutdown => {
                        Ok(InjectedAcquisitionConnectOutcome::ShutdownRequested)
                    }
                }
            })
        }

        fn wait_reconnect<'a>(
            &'a mut self,
            delay: Duration,
        ) -> InjectedAcquisitionFuture<'a, Result<(), InjectedAcquisitionTransportFailure>>
        {
            self.trace
                .reconnect_delays
                .lock()
                .expect("trace lock")
                .push(delay);
            Box::pin(async { Ok(()) })
        }
    }

    fn profile(protocol: SeedLinkProtocol) -> Result<InjectedAcquisitionProfile, Box<dyn Error>> {
        let endpoint = SeedLinkEndpoint::new(
            INJECTED_ENDPOINT_HOST,
            18_000,
            SeedLinkTransportSecurity::Plaintext,
        )?;
        let station = SeedLinkStationKey::new("FR", "ABJF")?;
        let subscription = SeedLinkStationSubscription::new(station, vec!["00_HH?.D".to_owned()])?;
        let session = SeedLinkSessionConfig::new(
            endpoint,
            protocol,
            vec![subscription],
            (protocol == SeedLinkProtocol::V4).then(|| "experimental-eew/0.1".to_owned()),
            Duration::from_secs(2),
            Duration::from_secs(2),
            FrameLimits::conservative(),
        )?;
        Ok(InjectedAcquisitionProfile::new(
            ProviderId::new("fixture-provider")?,
            EndpointId::new("fixture://injected.invalid/FR/ABJF")?,
            SourceIdentity::new("FR.ABJF.00.HHZ.D", "FR.ABJF.00.HHZ.D")?,
            session,
            ReconnectPolicy::new(Duration::from_millis(1), Duration::from_millis(4), 3)?,
        )?)
    }

    fn descriptor(
        profile: &InjectedAcquisitionProfile,
        session_id: &str,
    ) -> Result<InjectedAcquisitionSessionDescriptor, Box<dyn Error>> {
        Ok(InjectedAcquisitionSessionDescriptor::new(
            profile.provider_id().clone(),
            profile.endpoint_id().clone(),
            profile.source_identity().clone(),
            profile.station_key().clone(),
            TransportSessionId::new(session_id)?,
        ))
    }

    fn frame(
        sequence: u64,
        payload: &[u8],
    ) -> Result<InjectedAcquisitionReadOutcome, InjectedAcquisitionOwnerError> {
        Ok(InjectedAcquisitionReadOutcome::Frame(
            InjectedAcquisitionFrame::new(sequence, payload.to_vec())?,
        ))
    }

    fn rejected_frame(
        sequence: u64,
        payload: &[u8],
        disposition: AcquisitionExposureFrameDisposition,
    ) -> Result<InjectedAcquisitionReadOutcome, InjectedAcquisitionOwnerError> {
        Ok(InjectedAcquisitionReadOutcome::RejectedCompleteFrame(
            InjectedAcquisitionRejectedFrame::new(
                InjectedAcquisitionFrame::new(sequence, payload.to_vec())?,
                disposition,
            )?,
        ))
    }

    fn fixed_clock() -> Result<ManualClock, Box<dyn Error>> {
        Ok(ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_700_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(42),
        ))
    }

    fn toml_path(path: &Path) -> String {
        path.display().to_string().replace('\\', "/")
    }

    fn is_empty_directory(path: &Path) -> Result<bool, std::io::Error> {
        Ok(fs::read_dir(path)?.next().is_none())
    }

    #[test]
    fn network_transport_is_rejected_before_execution_or_evidence_writes()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::Network,
            vec![ConnectStep::Shutdown],
        );
        let result = fixture.start("network-refusal", profile, Box::new(transport));
        assert!(matches!(
            result,
            Err(InjectedAcquisitionOwnerError::NetworkTransportForbidden)
        ));
        assert!(
            trace
                .connection_requests
                .lock()
                .expect("trace lock")
                .is_empty()
        );
        assert!(is_empty_directory(fixture.topology.raw_capture_root())?);
        assert!(is_empty_directory(
            fixture.topology.capture_run_ledger_root()
        )?);
        assert!(is_empty_directory(
            fixture.topology.acquisition_exposure_root()
        )?);
        Ok(())
    }

    #[test]
    fn continuity_acknowledgement_timeout_must_match_registered_admission_timeout()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Shutdown],
        );
        let continuity = AcquisitionContinuityHub::new(
            vec![Box::new(AcknowledgingContinuityConsumer)],
            Duration::from_millis(2_000),
        )?;
        let result = fixture.start_with_continuity(
            "continuity-timeout-mismatch",
            profile,
            Box::new(transport),
            continuity,
        );
        assert!(matches!(
            result,
            Err(
                InjectedAcquisitionOwnerError::ContinuityAcknowledgementTimeoutMismatch {
                    expected_millis: 1_000,
                    observed_millis: 2_000,
                }
            )
        ));
        assert_eq!(trace.read_calls.load(Ordering::SeqCst), 0);
        assert!(is_empty_directory(fixture.topology.raw_capture_root())?);
        assert!(is_empty_directory(
            fixture.topology.capture_run_ledger_root()
        )?);
        assert!(is_empty_directory(
            fixture.topology.acquisition_exposure_root()
        )?);
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_before_connect_has_no_transport_or_frame_boundary()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Shutdown],
        );
        let mut owner = fixture.start("shutdown-before-connect", profile, Box::new(transport))?;
        owner.request_shutdown();
        let summary = owner.run(&fixed_clock()?).await?;
        assert_eq!(summary.connection_attempts, 0);
        assert_eq!(summary.received_frames, 0);
        assert_eq!(summary.acquisition_committed_frames, 0);
        assert!(summary.all_observed_boundaries_accounted);
        assert!(
            trace
                .connection_requests
                .lock()
                .expect("trace lock")
                .is_empty()
        );
        assert!(fixture.exposure_events()?.iter().all(|event| !matches!(
            event,
            AcquisitionExposureEvent::ConnectionAttempt { .. }
                | AcquisitionExposureEvent::FrameReceived { .. }
        )));
        Ok(())
    }

    #[tokio::test]
    async fn ordered_multi_inflight_commits_advance_only_the_durable_prefix()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let reads = VecDeque::from([
            Ok(frame(10, b"one")?),
            Ok(frame(11, b"two")?),
            Ok(frame(12, b"three")?),
            Ok(InjectedAcquisitionReadOutcome::ShutdownRequested),
        ]);
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "session-a")?,
                reads,
            }],
        );
        let summary = fixture
            .start("ordered-prefix", profile, Box::new(transport))?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(summary.received_frames, 3);
        assert_eq!(summary.admitted_frames, 3);
        assert_eq!(summary.acquisition_committed_frames, 3);
        assert_eq!(summary.durable_resume_sequence, Some(12));
        assert_eq!(summary.speculative_highest_sequence, Some(12));
        assert_eq!(summary.durable_highest_sequence, Some(12));
        assert_eq!(summary.shutdown.tee.maximum_pending_records_observed, 2);
        assert_eq!(summary.commits.len(), 3);
        assert_eq!(summary.commits[0].wire_sequence, 10);
        assert_eq!(summary.commits[1].wire_sequence, 11);
        assert_eq!(summary.commits[2].wire_sequence, 12);
        assert_eq!(trace.read_calls.load(Ordering::SeqCst), 4);
        let events = fixture.exposure_events()?;
        assert!(matches!(
            events.first(),
            Some(AcquisitionExposureEvent::ConnectionAttempt {
                attempt_ordinal: 1,
                resume_cursor_sha256: None
            })
        ));
        assert!(matches!(
            events.get(1),
            Some(AcquisitionExposureEvent::NegotiatedSession { .. })
        ));
        assert!(matches!(
            events.get(2),
            Some(AcquisitionExposureEvent::Resume {
                disposition: AcquisitionExposureResumeDisposition::Unavailable,
                ..
            })
        ));
        for (index, event) in events.iter().enumerate() {
            if matches!(event, AcquisitionExposureEvent::TeeResolution { .. }) {
                assert!(matches!(
                    events.get(index + 1),
                    Some(AcquisitionExposureEvent::Resume {
                        disposition: AcquisitionExposureResumeDisposition::Advanced,
                        ..
                    })
                ));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn failure_drains_pending_before_reconnect_from_the_durable_cursor()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 80)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let connect_failure = InjectedAcquisitionTransportFailure::new(
            AcquisitionExposureTransportPhase::Connect,
            AcquisitionExposureTransportFailure::Refused,
        );
        let read_failure = InjectedAcquisitionTransportFailure::new(
            AcquisitionExposureTransportPhase::Read,
            AcquisitionExposureTransportFailure::Closed,
        );
        let first_session_reads = VecDeque::from([
            Ok(frame(7, b"durable-before-reconnect")?),
            Err(read_failure),
        ]);
        let second_session_reads =
            VecDeque::from([Ok(InjectedAcquisitionReadOutcome::ShutdownRequested)]);
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![
                ConnectStep::Failure(connect_failure),
                ConnectStep::Session {
                    descriptor: descriptor(&profile, "session-after-connect-failure")?,
                    reads: first_session_reads,
                },
                ConnectStep::Session {
                    descriptor: descriptor(&profile, "session-after-read-failure")?,
                    reads: second_session_reads,
                },
            ],
        );
        let expected_cursor_hash = resume_cursor_hash(&profile, 7);
        let summary = fixture
            .start("drain-before-reconnect", profile, Box::new(transport))?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(summary.connection_attempts, 3);
        assert_eq!(summary.negotiated_sessions, 2);
        assert_eq!(summary.transport_failures, 2);
        assert_eq!(summary.reconnects_scheduled, 2);
        assert_eq!(summary.durable_resume_sequence, Some(7));
        let requests = trace.connection_requests.lock().expect("trace lock");
        assert_eq!(
            requests
                .iter()
                .map(|request| request.attempt_ordinal)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(requests[0].resume_cursor, None);
        assert_eq!(requests[1].resume_cursor, None);
        assert_eq!(requests[2].resume_cursor, Some(7));
        assert_eq!(
            requests[2].resume_cursor_sha256.as_deref(),
            Some(expected_cursor_hash.as_str())
        );
        drop(requests);
        let events = fixture.exposure_events()?;
        let read_failure_index = events
            .iter()
            .position(|event| {
                matches!(
                    event,
                    AcquisitionExposureEvent::TransportFailure {
                        phase: AcquisitionExposureTransportPhase::Read,
                        category: AcquisitionExposureTransportFailure::Closed
                    }
                )
            })
            .ok_or("read failure event missing")?;
        let durable_resolution_index = events
            .iter()
            .position(|event| matches!(event, AcquisitionExposureEvent::TeeResolution { .. }))
            .ok_or("tee resolution event missing")?;
        let advanced_resume_index = events
            .iter()
            .position(|event| {
                matches!(
                    event,
                    AcquisitionExposureEvent::Resume {
                        disposition: AcquisitionExposureResumeDisposition::Advanced,
                        related_event_ordinal: Some(_),
                        ..
                    }
                )
            })
            .ok_or("advanced resume event missing")?;
        let reconnect_after_drain_index = events
            .iter()
            .enumerate()
            .skip(advanced_resume_index + 1)
            .find_map(|(index, event)| {
                matches!(event, AcquisitionExposureEvent::Reconnect { .. }).then_some(index)
            })
            .ok_or("post-drain reconnect event missing")?;
        let third_attempt_index = events
            .iter()
            .position(|event| {
                matches!(
                    event,
                    AcquisitionExposureEvent::ConnectionAttempt {
                        attempt_ordinal: 3,
                        ..
                    }
                )
            })
            .ok_or("third connection attempt missing")?;
        assert!(read_failure_index < durable_resolution_index);
        assert!(durable_resolution_index < advanced_resume_index);
        assert!(advanced_resume_index < reconnect_after_drain_index);
        assert!(reconnect_after_drain_index < third_attempt_index);
        Ok(())
    }

    #[tokio::test]
    async fn branch_loss_never_advances_resume_or_reconnect_state() -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let read_failure = InjectedAcquisitionTransportFailure::new(
            AcquisitionExposureTransportPhase::Read,
            AcquisitionExposureTransportFailure::Closed,
        );
        let reads = VecDeque::from([
            Ok(frame(10, b"priority-branch-will-fail")?),
            Err(read_failure),
        ]);
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "branch-loss-session")?,
                reads,
            }],
        );
        let (continuity, continuity_trace) = recording_continuity_hub(false)?;
        let summary = fixture
            .start_with_verifier_and_continuity(
                "branch-loss-no-cursor",
                profile,
                Box::new(transport),
                continuity,
                Arc::new(RejectingVerifier),
            )?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(summary.received_frames, 1);
        assert_eq!(summary.admitted_frames, 1);
        assert_eq!(summary.acquisition_committed_frames, 0);
        assert_eq!(summary.durable_resume_sequence, None);
        assert_eq!(summary.speculative_highest_sequence, Some(10));
        assert_eq!(summary.durable_highest_sequence, None);
        assert_eq!(summary.reconnects_scheduled, 0);
        assert_eq!(summary.continuity_generation, 1);
        assert_eq!(summary.downstream_continuity.invalidations_acknowledged, 1);
        assert_eq!(
            summary.downstream_continuity.committed_records_acknowledged,
            0
        );
        let commands = continuity_trace.lock().expect("continuity trace lock");
        assert!(matches!(
            commands.as_slice(),
            [
                AcquisitionContinuityCommand::Invalidate(AcquisitionContinuityInvalidation {
                    cause: AcquisitionContinuityInvalidationCause::BranchLoss,
                    previous_generation: 0,
                    next_generation: 1,
                    last_durable_record_id: None,
                    last_durable_resume_cursor: None,
                    ..
                }),
                AcquisitionContinuityCommand::Finalize(AcquisitionContinuityFinalization {
                    continuity_generation: 1,
                    committed_records_acknowledged: 0,
                    invalidations_acknowledged: 1,
                    ..
                })
            ]
        ));
        assert!(summary.commits.is_empty());
        assert_eq!(summary.shutdown.tee.branch_loss_records, 1);
        assert_eq!(
            trace.connection_requests.lock().expect("trace lock").len(),
            1
        );
        assert!(fixture.exposure_events()?.iter().all(|event| !matches!(
            event,
            AcquisitionExposureEvent::Resume {
                disposition: AcquisitionExposureResumeDisposition::Advanced,
                related_event_ordinal: Some(_),
                ..
            }
        )));
        Ok(())
    }

    #[tokio::test]
    async fn discontinuity_reset_and_duplicate_conflict_are_explicit_continuity_boundaries()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(8, 2, 128)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let reads = VecDeque::from([
            Ok(frame(10, b"ten")?),
            Ok(frame(12, b"twelve")?),
            Ok(frame(0, b"reset")?),
            Ok(frame(1, b"one")?),
            Ok(frame(1, b"one")?),
            Ok(frame(1, b"conflicting-one")?),
        ]);
        let (transport, _trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "continuity-session")?,
                reads,
            }],
        );
        let (continuity, continuity_trace) = recording_continuity_hub(false)?;
        let summary = fixture
            .start_with_continuity(
                "continuity-and-duplicates",
                profile,
                Box::new(transport),
                continuity,
            )?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(summary.received_frames, 6);
        assert_eq!(summary.admitted_frames, 4);
        assert_eq!(summary.terminal_frames, 2);
        assert_eq!(summary.acquisition_committed_frames, 4);
        assert_eq!(summary.durable_resume_sequence, Some(1));
        assert_eq!(summary.continuity_generation, 3);
        assert_eq!(summary.commits[0].continuity_generation, 0);
        assert_eq!(summary.commits[1].continuity_generation, 1);
        assert_eq!(summary.commits[2].continuity_generation, 2);
        // The conflicting duplicate arrives while the original sequence-1
        // record is still pending, so its stop barrier precedes publication of
        // that already durable record.
        assert_eq!(summary.commits[3].continuity_generation, 3);
        assert_eq!(summary.downstream_continuity.current_generation, 3);
        assert_eq!(
            summary.downstream_continuity.committed_records_acknowledged,
            4
        );
        assert_eq!(summary.downstream_continuity.invalidations_acknowledged, 3);
        let continuity_commands = continuity_trace.lock().expect("continuity trace lock");
        assert_eq!(continuity_commands.len(), 8);
        for (index, generation) in [0, 1, 2, 3].into_iter().enumerate() {
            let command_index = if index == 0 { 0 } else { index * 2 };
            let AcquisitionContinuityCommand::Commit(commit) = &continuity_commands[command_index]
            else {
                return Err("expected generation-tagged downstream commit".into());
            };
            assert_eq!(commit.continuity_generation, generation);
            assert_eq!(commit.capture, summary.commits[index].capture);
        }
        for (index, cause) in [
            AcquisitionContinuityInvalidationCause::SequenceDiscontinuity,
            AcquisitionContinuityInvalidationCause::SequenceReset,
            AcquisitionContinuityInvalidationCause::DuplicateConflict,
        ]
        .into_iter()
        .enumerate()
        {
            let AcquisitionContinuityCommand::Invalidate(invalidation) =
                &continuity_commands[index * 2 + 1]
            else {
                return Err("expected downstream invalidation barrier".into());
            };
            assert_eq!(invalidation.cause, cause);
            assert_eq!(invalidation.previous_generation, u64::try_from(index)?);
            assert_eq!(invalidation.next_generation, u64::try_from(index + 1)?);
            assert!(invalidation.triggering_exposure_event_ordinal > 0);
            assert!(invalidation.continuity_event_ordinal > 0);
        }
        assert!(matches!(
            continuity_commands.last(),
            Some(AcquisitionContinuityCommand::Finalize(
                AcquisitionContinuityFinalization {
                    continuity_generation: 3,
                    committed_records_acknowledged: 4,
                    invalidations_acknowledged: 3,
                    ..
                }
            ))
        ));
        assert!(matches!(
            summary.commits[1].sequence,
            SequenceDisposition::Discontinuity {
                previous: 10,
                current: 12,
                skipped_values: 1
            }
        ));
        assert!(matches!(
            summary.commits[2].sequence,
            SequenceDisposition::Reset {
                previous: 12,
                current: 0
            }
        ));
        let events = fixture.exposure_events()?;
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event,
                    AcquisitionExposureEvent::FrameTerminal {
                        disposition: AcquisitionExposureFrameDisposition::DuplicateIdentical,
                        ..
                    }
                ))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event,
                    AcquisitionExposureEvent::FrameTerminal {
                        disposition: AcquisitionExposureFrameDisposition::DuplicateConflicting,
                        ..
                    }
                ))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event,
                    AcquisitionExposureEvent::ContinuityInvalidated { .. }
                ))
                .count(),
            3
        );
        Ok(())
    }

    #[tokio::test]
    async fn unacknowledged_invalidation_stops_before_later_generation_visibility()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let reads = VecDeque::from([
            Ok(frame(10, b"ten")?),
            Ok(frame(12, b"twelve")?),
            Ok(frame(13, b"thirteen")?),
            Ok(frame(14, b"fourteen")?),
        ]);
        let (transport, transport_trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "continuity-ack-failure-session")?,
                reads,
            }],
        );
        let (continuity, continuity_trace) = recording_continuity_hub(true)?;
        let result = fixture
            .start_with_continuity(
                "continuity-ack-failure",
                profile,
                Box::new(transport),
                continuity,
            )?
            .run(&fixed_clock()?)
            .await;
        assert!(matches!(
            result,
            Err(InjectedAcquisitionOwnerError::Continuity(
                AcquisitionContinuityError::ConsumerFailure {
                    source: AcquisitionContinuityConsumerFailure::AcknowledgementClosed,
                    ..
                }
            ))
        ));
        assert_eq!(transport_trace.read_calls.load(Ordering::SeqCst), 3);
        let commands = continuity_trace.lock().expect("continuity trace lock");
        assert_eq!(commands.len(), 2);
        assert!(matches!(
            commands[0],
            AcquisitionContinuityCommand::Commit(AcquisitionContinuityCommit {
                continuity_generation: 0,
                ..
            })
        ));
        assert!(matches!(
            commands[1],
            AcquisitionContinuityCommand::Invalidate(AcquisitionContinuityInvalidation {
                cause: AcquisitionContinuityInvalidationCause::SequenceDiscontinuity,
                previous_generation: 0,
                next_generation: 1,
                ..
            })
        ));
        Ok(())
    }

    #[tokio::test]
    async fn legacy_v3_wrap_invalidates_before_the_wrapped_commit_is_published()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V3)?;
        let reads = VecDeque::from([
            Ok(frame(0x00ff_ffff, b"v3-high")?),
            Ok(frame(0, b"v3-wrap")?),
            Ok(InjectedAcquisitionReadOutcome::ShutdownRequested),
        ]);
        let (transport, _trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "legacy-v3-session")?,
                reads,
            }],
        );
        let summary = fixture
            .start("legacy-v3-wrap", profile, Box::new(transport))?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(summary.acquisition_committed_frames, 2);
        assert_eq!(summary.durable_resume_sequence, Some(0));
        assert_eq!(summary.continuity_generation, 1);
        assert_eq!(summary.commits[0].continuity_generation, 0);
        assert_eq!(summary.commits[1].continuity_generation, 1);
        assert!(matches!(
            summary.commits[1].sequence,
            SequenceDisposition::LegacyV3Wrap {
                previous: 0x00ff_ffff,
                current: 0
            }
        ));
        Ok(())
    }

    #[tokio::test]
    async fn repeated_sequence_from_a_replacement_session_is_reordered_overlap()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 80)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let read_failure = InjectedAcquisitionTransportFailure::new(
            AcquisitionExposureTransportPhase::Read,
            AcquisitionExposureTransportFailure::Closed,
        );
        let (transport, _trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![
                ConnectStep::Session {
                    descriptor: descriptor(&profile, "overlap-session-a")?,
                    reads: VecDeque::from([
                        Ok(frame(5, b"same-wire-sequence")?),
                        Err(read_failure),
                    ]),
                },
                ConnectStep::Session {
                    descriptor: descriptor(&profile, "overlap-session-b")?,
                    reads: VecDeque::from([
                        Ok(frame(5, b"same-wire-sequence")?),
                        Ok(InjectedAcquisitionReadOutcome::ShutdownRequested),
                    ]),
                },
            ],
        );
        let summary = fixture
            .start("cross-session-overlap", profile, Box::new(transport))?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(summary.received_frames, 2);
        assert_eq!(summary.admitted_frames, 1);
        assert_eq!(summary.terminal_frames, 1);
        assert_eq!(summary.acquisition_committed_frames, 1);
        assert_eq!(summary.durable_resume_sequence, Some(5));
        assert!(fixture.exposure_events()?.iter().any(|event| matches!(
            event,
            AcquisitionExposureEvent::FrameTerminal {
                disposition: AcquisitionExposureFrameDisposition::ReorderedOverlap,
                related_event_ordinal: Some(_),
                ..
            }
        )));
        Ok(())
    }

    #[tokio::test]
    async fn wrong_and_reused_session_descriptors_never_reach_frame_reads()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 96)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let mut wrong_descriptor = descriptor(&profile, "wrong-provider-session")?;
        wrong_descriptor.provider_id = ProviderId::new("other-provider")?;
        let reused_descriptor = descriptor(&profile, "reused-session")?;
        let read_failure = InjectedAcquisitionTransportFailure::new(
            AcquisitionExposureTransportPhase::Read,
            AcquisitionExposureTransportFailure::Closed,
        );
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![
                ConnectStep::Session {
                    descriptor: wrong_descriptor,
                    reads: VecDeque::from([Ok(frame(1, b"must-not-be-read")?)]),
                },
                ConnectStep::Session {
                    descriptor: reused_descriptor.clone(),
                    reads: VecDeque::from([Err(read_failure)]),
                },
                ConnectStep::Session {
                    descriptor: reused_descriptor,
                    reads: VecDeque::from([Ok(frame(2, b"must-also-not-be-read")?)]),
                },
                ConnectStep::Session {
                    descriptor: descriptor(&profile, "replacement-session")?,
                    reads: VecDeque::from([Ok(InjectedAcquisitionReadOutcome::ShutdownRequested)]),
                },
            ],
        );
        let summary = fixture
            .start("descriptor-isolation", profile, Box::new(transport))?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(summary.connection_attempts, 4);
        assert_eq!(summary.negotiated_sessions, 2);
        assert_eq!(summary.transport_failures, 3);
        assert_eq!(summary.reconnects_scheduled, 3);
        assert_eq!(summary.received_frames, 0);
        assert_eq!(trace.read_calls.load(Ordering::SeqCst), 2);
        let requests = trace.connection_requests.lock().expect("trace lock");
        assert_eq!(
            requests
                .iter()
                .map(|request| request.attempt_ordinal)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        Ok(())
    }

    #[tokio::test]
    async fn bounded_session_identity_registry_stops_before_reading_an_untracked_session()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 80)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let read_failure = InjectedAcquisitionTransportFailure::new(
            AcquisitionExposureTransportPhase::Read,
            AcquisitionExposureTransportFailure::Closed,
        );
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![
                ConnectStep::Session {
                    descriptor: descriptor(&profile, "bounded-session-a")?,
                    reads: VecDeque::from([Err(read_failure)]),
                },
                ConnectStep::Session {
                    descriptor: descriptor(&profile, "bounded-session-b")?,
                    reads: VecDeque::from([Ok(frame(1, b"must-not-be-read")?)]),
                },
            ],
        );
        let mut owner =
            fixture.start("bounded-session-identities", profile, Box::new(transport))?;
        owner.maximum_session_ids = 1;
        let summary = owner.run(&fixed_clock()?).await?;
        assert_eq!(summary.connection_attempts, 2);
        assert_eq!(summary.negotiated_sessions, 1);
        assert_eq!(summary.transport_failures, 2);
        assert_eq!(summary.reconnects_scheduled, 1);
        assert_eq!(summary.received_frames, 0);
        assert_eq!(trace.read_calls.load(Ordering::SeqCst), 1);
        assert!(fixture.exposure_events()?.iter().any(|event| matches!(
            event,
            AcquisitionExposureEvent::TransportFailure {
                phase: AcquisitionExposureTransportPhase::Handshake,
                category: AcquisitionExposureTransportFailure::Resource
            }
        )));
        Ok(())
    }

    #[tokio::test]
    async fn exposure_event_budget_stops_before_an_unaccountable_next_frame()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(2, 2, 18)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let read_failure = InjectedAcquisitionTransportFailure::new(
            AcquisitionExposureTransportPhase::Read,
            AcquisitionExposureTransportFailure::Closed,
        );
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![
                ConnectStep::Session {
                    descriptor: descriptor(&profile, "capacity-session-a")?,
                    reads: VecDeque::from([Ok(frame(1, b"fits")?), Err(read_failure)]),
                },
                ConnectStep::Session {
                    descriptor: descriptor(&profile, "capacity-session-b")?,
                    reads: VecDeque::from([Ok(frame(2, b"must-not-be-obtained")?)]),
                },
            ],
        );
        let summary = fixture
            .start("event-budget-stop", profile, Box::new(transport))?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(summary.received_frames, 1);
        assert_eq!(summary.acquisition_committed_frames, 1);
        assert_eq!(trace.read_calls.load(Ordering::SeqCst), 2);
        assert!(summary.all_observed_boundaries_accounted);
        assert!(fixture.exposure_events()?.iter().any(|event| matches!(
            event,
            AcquisitionExposureEvent::IntakeStopped {
                reason: AcquisitionExposureStopReason::AdmissionFailure,
                received_event_ordinal: None
            }
        )));
        Ok(())
    }

    #[tokio::test]
    async fn frame_event_write_failure_precedes_raw_admission_and_commit_state()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "frame-event-failure-session")?,
                reads: VecDeque::from([Ok(frame(1, b"must-not-reach-the-tee")?)]),
            }],
        );
        let raw_storage = Arc::new(FixedAvailableStorage {
            inner: FilesystemCaptureStorage::new(fixture.topology.raw_capture_root())?,
            available_bytes: 1_u64 << 40,
        });
        let exposure_storage: Arc<dyn CaptureStorage> = Arc::new(FailExposureEventStorage {
            inner: FilesystemCaptureStorage::new(fixture.topology.acquisition_exposure_root())?,
            event_needle: b"\"event_type\":\"frame_received\"",
            failed: AtomicBool::new(false),
        });
        let owner = start_with_storages(
            &fixture,
            "frame-event-write-failure",
            profile,
            Box::new(transport),
            raw_storage,
            exposure_storage,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let error = match owner.run(&fixed_clock()?).await {
            Ok(_) => return Err("frame event failure unexpectedly completed".into()),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("registered_owner_exposure_failure")
        );
        assert_eq!(trace.read_calls.load(Ordering::SeqCst), 1);
        let raw = FilesystemCaptureStorage::new(fixture.topology.raw_capture_root())?;
        assert!(raw.list_file_names()?.is_empty());
        let events = fixture.exposure_events()?;
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, AcquisitionExposureEvent::FrameReceived { .. }))
        );
        assert!(events.iter().all(|event| !matches!(
            event,
            AcquisitionExposureEvent::Resume {
                disposition: AcquisitionExposureResumeDisposition::Advanced,
                related_event_ordinal: Some(_),
                ..
            }
        )));
        Ok(())
    }

    #[tokio::test]
    async fn durable_branch_success_followed_by_resolution_event_failure_stays_unpublished()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let (transport, _trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "resolution-event-failure-session")?,
                reads: VecDeque::from([
                    Ok(frame(9, b"raw-branches-complete")?),
                    Ok(InjectedAcquisitionReadOutcome::ShutdownRequested),
                ]),
            }],
        );
        let raw_storage = Arc::new(FixedAvailableStorage {
            inner: FilesystemCaptureStorage::new(fixture.topology.raw_capture_root())?,
            available_bytes: 1_u64 << 40,
        });
        let exposure_storage: Arc<dyn CaptureStorage> = Arc::new(FailExposureEventStorage {
            inner: FilesystemCaptureStorage::new(fixture.topology.acquisition_exposure_root())?,
            event_needle: b"\"event_type\":\"tee_resolution\"",
            failed: AtomicBool::new(false),
        });
        let owner = start_with_storages(
            &fixture,
            "resolution-event-write-failure",
            profile,
            Box::new(transport),
            raw_storage,
            exposure_storage,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let error = match owner.run(&fixed_clock()?).await {
            Ok(_) => return Err("resolution event failure unexpectedly completed".into()),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("registered_owner_exposure_failure")
        );
        let raw = FilesystemCaptureStorage::new(fixture.topology.raw_capture_root())?;
        assert_eq!(raw.list_file_names()?.len(), 2);
        let events = fixture.exposure_events()?;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AcquisitionExposureEvent::TeeAdmission { .. }))
        );
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, AcquisitionExposureEvent::TeeResolution { .. }))
        );
        assert!(events.iter().all(|event| !matches!(
            event,
            AcquisitionExposureEvent::Resume {
                disposition: AcquisitionExposureResumeDisposition::Advanced,
                related_event_ordinal: Some(_),
                ..
            }
        )));
        Ok(())
    }

    async fn deterministic_hashes() -> Result<(Vec<String>, String, String), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let (transport, _trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "deterministic-session")?,
                reads: VecDeque::from([
                    Ok(frame(20, b"twenty")?),
                    Ok(frame(22, b"twenty-two")?),
                    Ok(InjectedAcquisitionReadOutcome::ShutdownRequested),
                ]),
            }],
        );
        let raw_storage = Arc::new(FixedAvailableStorage {
            inner: FilesystemCaptureStorage::new(fixture.topology.raw_capture_root())?,
            available_bytes: 1_u64 << 40,
        });
        let exposure_storage: Arc<dyn CaptureStorage> = Arc::new(FilesystemCaptureStorage::new(
            fixture.topology.acquisition_exposure_root(),
        )?);
        let summary = start_with_storages(
            &fixture,
            "deterministic-owner",
            profile,
            Box::new(transport),
            raw_storage,
            exposure_storage,
            Arc::new(ExactPriorityCaptureVerifier),
        )?
        .run(&fixed_clock()?)
        .await?;
        let reserved = fixture
            .config
            .reserved_multi_inflight()
            .ok_or("reserved configuration missing")?;
        let exposure = verify_acquisition_exposure_ledger(
            &FilesystemCaptureStorage::new(fixture.topology.acquisition_exposure_root())?,
            reserved.maximum_exposure_events(),
            reserved.maximum_exposure_object_bytes(),
        )?;
        Ok((
            exposure
                .events()
                .iter()
                .map(|event| event.sha256())
                .collect(),
            summary
                .shutdown
                .exposure
                .final_sha256
                .ok_or("exposure final hash missing")?,
            summary
                .shutdown
                .tee
                .ledger
                .final_sha256
                .ok_or("tee final hash missing")?,
        ))
    }

    #[tokio::test]
    async fn identical_injected_runs_have_identical_event_and_final_hashes()
    -> Result<(), Box<dyn Error>> {
        assert_eq!(deterministic_hashes().await?, deterministic_hashes().await?);
        Ok(())
    }

    #[tokio::test]
    async fn injected_pre_admission_refusals_are_terminal_without_sequence_or_raw_commit()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 96)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let dispositions = [
            AcquisitionExposureFrameDisposition::FramingRejected,
            AcquisitionExposureFrameDisposition::VersionRejected,
            AcquisitionExposureFrameDisposition::LengthRejected,
            AcquisitionExposureFrameDisposition::IdentityRejected,
            AcquisitionExposureFrameDisposition::BoundRejected,
        ];
        let mut reads = VecDeque::new();
        for (index, disposition) in dispositions.into_iter().enumerate() {
            reads.push_back(Ok(rejected_frame(
                u64::try_from(index + 1)?,
                b"complete-but-rejected",
                disposition,
            )?));
        }
        reads.push_back(Ok(frame(6, b"first-admitted-frame")?));
        reads.push_back(Ok(InjectedAcquisitionReadOutcome::ShutdownRequested));
        let (transport, _trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "pre-admission-refusal-session")?,
                reads,
            }],
        );
        let summary = fixture
            .start("pre-admission-refusals", profile, Box::new(transport))?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(summary.received_frames, 6);
        assert_eq!(summary.terminal_frames, 5);
        assert_eq!(summary.admitted_frames, 1);
        assert_eq!(summary.acquisition_committed_frames, 1);
        assert_eq!(summary.durable_resume_sequence, Some(6));
        assert_eq!(summary.speculative_highest_sequence, Some(6));
        assert!(matches!(
            summary.commits[0].sequence,
            SequenceDisposition::First { current: 6 }
        ));
        let events = fixture.exposure_events()?;
        for disposition in dispositions {
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(
                        event,
                        AcquisitionExposureEvent::FrameTerminal {
                            disposition: observed,
                            related_event_ordinal: None,
                            ..
                        } if *observed == disposition
                    ))
                    .count(),
                1
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn oversized_complete_frame_does_not_poison_the_next_durable_sequence()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 2, 64)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let oversized = InjectedAcquisitionFrame::new(1, vec![b'x'; 2_049])?;
        let (transport, _trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "oversized-frame-session")?,
                reads: VecDeque::from([
                    Ok(InjectedAcquisitionReadOutcome::Frame(oversized)),
                    Ok(frame(2, b"durable-after-rejection")?),
                    Ok(InjectedAcquisitionReadOutcome::ShutdownRequested),
                ]),
            }],
        );
        let summary = fixture
            .start("oversized-then-durable", profile, Box::new(transport))?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(summary.received_frames, 2);
        assert_eq!(summary.terminal_frames, 1);
        assert_eq!(summary.admitted_frames, 1);
        assert_eq!(summary.acquisition_committed_frames, 1);
        assert_eq!(summary.durable_resume_sequence, Some(2));
        assert_eq!(summary.speculative_highest_sequence, Some(2));
        assert!(matches!(
            summary.commits[0].sequence,
            SequenceDisposition::First { current: 2 }
        ));
        assert!(fixture.exposure_events()?.iter().any(|event| matches!(
            event,
            AcquisitionExposureEvent::FrameTerminal {
                disposition: AcquisitionExposureFrameDisposition::BoundRejected,
                related_event_ordinal: None,
                ..
            }
        )));
        Ok(())
    }

    #[tokio::test]
    async fn owner_event_reserve_drains_discontinuous_pending_work_and_still_finalizes()
    -> Result<(), Box<dyn Error>> {
        let fixture = OwnerFixture::new(4, 4, 28)?;
        let profile = profile(SeedLinkProtocol::V4)?;
        let (transport, trace) = ScriptedTransport::new(
            InjectedAcquisitionTransportKind::InjectedLocalFixture,
            vec![ConnectStep::Session {
                descriptor: descriptor(&profile, "discontinuous-capacity-session")?,
                reads: VecDeque::from([
                    Ok(frame(1, b"one")?),
                    Ok(frame(3, b"three")?),
                    Ok(frame(5, b"five")?),
                    Ok(frame(7, b"must-not-be-obtained")?),
                ]),
            }],
        );
        let summary = fixture
            .start("discontinuous-event-reserve", profile, Box::new(transport))?
            .run(&fixed_clock()?)
            .await?;
        assert_eq!(trace.read_calls.load(Ordering::SeqCst), 3);
        assert_eq!(summary.received_frames, 3);
        assert_eq!(summary.acquisition_committed_frames, 3);
        assert_eq!(summary.continuity_generation, 2);
        assert!(summary.all_observed_boundaries_accounted);
        assert!(summary.shutdown.exposure.final_sha256.is_some());
        Ok(())
    }

    struct RejectingVerifier;

    impl PriorityCaptureVerifier for RejectingVerifier {
        fn verify(
            &self,
            _record: &RawTransportRecord,
            _admitted: &eew_capture::CaptureRecordFingerprint,
        ) -> Result<eew_capture::CaptureRecordFingerprint, PriorityCaptureVerificationFailure>
        {
            Err(
                PriorityCaptureVerificationFailure::new("injected_owner_branch_loss")
                    .expect("static category is valid"),
            )
        }
    }
}
