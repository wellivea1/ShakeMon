//! `eewd` ownership of live StationXML pins, continuity, and
//! normalization.
//!
//! Schema-4 development uses committed views from a separate bounded retrieval
//! worker. Tests may also inject local-fixture transport into an exact validated
//! controller. A durable capture is pinned synchronously before it enters this
//! module's bounded command/normalization queue; verification and normalization
//! then run on the blocking pool. An acknowledged generation barrier prevents
//! queued or active older-generation work from publishing a normalized result.
//! Metadata failure, staleness, queue pressure, and invalidation never roll back
//! or suppress the already completed raw capture.

use std::sync::{Arc, Mutex};

use eew_capture::{
    CaptureReceipt, CaptureStorage, CaptureStorageMonitor, FilesystemCaptureStorage,
    verify_manifest_file,
};
use eew_core::{
    AcquisitionContinuityAcknowledgement, AcquisitionContinuityAcknowledgementOutcome,
    AcquisitionContinuityCommand, AcquisitionContinuityConsumer,
    AcquisitionContinuityConsumerFailure, AcquisitionContinuityConsumerKind,
    AcquisitionContinuityFuture, AcquisitionContinuityInvalidation, Clock, ClockReading,
    LiveStationXmlAttemptTransport, LiveStationXmlPinOutcome, LiveStationXmlPinSummary,
    LiveStationXmlPinUnavailable, LiveStationXmlRefreshController, LiveStationXmlRefreshError,
    LiveStationXmlRefreshResult, LiveStationXmlStateSummary, LiveStationXmlTransition,
    LiveStationXmlTransportKind, NormalizationError, StationXmlTransitionReceipt,
    WaveformNormalizationSummary,
};
use eew_domain::{ContentHash, TransportSessionId};
use eew_ingest::SeedLinkProtocol;
use serde::Serialize;
use thiserror::Error;
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};

/// Stable identity for the daemon ownership and pin-before-queue boundary.
pub const LIVE_STATIONXML_DAEMON_OWNER_IDENTITY_V1: &str =
    "eewd/live-stationxml-owner/injected-fixture-1";
pub const LIVE_STATIONXML_DAEMON_OWNER_IDENTITY: &str =
    "eewd/live-stationxml-owner/injected-fixture-2";

/// Fixed-size daemon state schema.
pub const LIVE_STATIONXML_DAEMON_SUMMARY_SCHEMA_V1: &str =
    "eew.stationxml.live-daemon-owner-summary/1";
pub const LIVE_STATIONXML_DAEMON_SUMMARY_SCHEMA: &str =
    "eew.stationxml.live-daemon-owner-summary/2";

/// Largest normalization queue accepted by this daemon seam.
pub const MAX_LIVE_STATIONXML_NORMALIZATION_QUEUE_CAPACITY: usize = 4_096;

const QUALIFICATION: &str = "network-locked acknowledged continuity and daemon integration evidence only; provider retrieval, operational metadata, scientific performance, latency performance, and warning capability remain unavailable";

/// Execution mode visible in daemon diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStationXmlDaemonMode {
    /// Validated production configuration authorizes no metadata execution.
    DisabledByConfiguration,
    /// A test supplied the exact injected local-fixture transport.
    InjectedLocalFixture,
    /// Real, finite development HTTPS retrieval; no operational qualification.
    DevelopmentProvider,
}

/// Exact bounded queue and waveform protocol configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LiveStationXmlDaemonConfig {
    protocol: SeedLinkProtocol,
    normalization_queue_capacity: usize,
}

impl LiveStationXmlDaemonConfig {
    /// Validates the queue independently of the capture queue.
    pub fn new(
        protocol: SeedLinkProtocol,
        normalization_queue_capacity: usize,
    ) -> Result<Self, LiveStationXmlDaemonError> {
        if !(1..=MAX_LIVE_STATIONXML_NORMALIZATION_QUEUE_CAPACITY)
            .contains(&normalization_queue_capacity)
        {
            return Err(LiveStationXmlDaemonError::InvalidQueueCapacity {
                observed: normalization_queue_capacity,
                maximum: MAX_LIVE_STATIONXML_NORMALIZATION_QUEUE_CAPACITY,
            });
        }
        Ok(Self {
            protocol,
            normalization_queue_capacity,
        })
    }

    #[must_use]
    pub const fn protocol(self) -> SeedLinkProtocol {
        self.protocol
    }

    #[must_use]
    pub const fn normalization_queue_capacity(self) -> usize {
        self.normalization_queue_capacity
    }
}

/// Why one durable record did not enter normalization.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStationXmlDispatchFailure {
    ConfigurationDisabled,
    Clock,
    Registry,
    ContinuityGeneration,
    QueueFull,
    WorkerClosed,
}

/// Immediate result after one durable capture requests a pin before queuing.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LiveStationXmlRecordDispatch {
    MetadataUnavailable {
        capture_record_id: String,
        continuity_generation: u64,
        failure: LiveStationXmlDispatchFailure,
        unavailable: Option<LiveStationXmlPinUnavailable>,
        pinned: Option<LiveStationXmlPinSummary>,
    },
    Queued {
        capture_record_id: String,
        continuity_generation: u64,
        pin: LiveStationXmlPinSummary,
    },
}

/// Stage at which one queued record became unavailable.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStationXmlProcessingFailureStage {
    CaptureVerification,
    ReceiptConsistency,
    PinConsistency,
    Normalization,
    ContinuityInvalidated,
    DiagnosticPersistence,
}

/// Last completed bounded normalization job.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LiveStationXmlProcessingSummary {
    Normalized {
        capture_record_id: String,
        continuity_generation: u64,
        pin: LiveStationXmlPinSummary,
        normalization: Box<WaveformNormalizationSummary>,
    },
    Unavailable {
        capture_record_id: String,
        continuity_generation: u64,
        pin: LiveStationXmlPinSummary,
        stage: LiveStationXmlProcessingFailureStage,
        category: &'static str,
    },
}

/// Fixed-size current daemon ownership state. At most one dispatch and one
/// processing result are retained; no record payload or StationXML body appears.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LiveStationXmlDaemonSummary {
    pub schema_version: &'static str,
    pub owner_identity: &'static str,
    pub mode: LiveStationXmlDaemonMode,
    pub normalization_queue_capacity: usize,
    pub durable_captures_observed: u64,
    pub metadata_pins_available: u64,
    pub metadata_pins_unavailable: u64,
    pub normalization_jobs_queued: u64,
    pub normalization_queue_full: u64,
    pub normalization_worker_closed: u64,
    pub normalization_jobs_processed: u64,
    pub captures_reverified: u64,
    pub capture_verification_failures: u64,
    pub normalization_failures: u64,
    pub diagnostic_persistence_failures: u64,
    pub normalized_records: u64,
    pub current_continuity_generation: u64,
    pub continuity_invalidations_applied: u64,
    pub continuity_invalidated_jobs: u64,
    pub last_dispatch: Option<LiveStationXmlRecordDispatch>,
    pub last_processing: Option<LiveStationXmlProcessingSummary>,
    pub last_invalidation: Option<AcquisitionContinuityInvalidation>,
    pub provider_contact_enabled: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

impl LiveStationXmlDaemonSummary {
    fn new(mode: LiveStationXmlDaemonMode, normalization_queue_capacity: usize) -> Self {
        Self {
            schema_version: LIVE_STATIONXML_DAEMON_SUMMARY_SCHEMA,
            owner_identity: LIVE_STATIONXML_DAEMON_OWNER_IDENTITY,
            mode,
            normalization_queue_capacity,
            durable_captures_observed: 0,
            metadata_pins_available: 0,
            metadata_pins_unavailable: 0,
            normalization_jobs_queued: 0,
            normalization_queue_full: 0,
            normalization_worker_closed: 0,
            normalization_jobs_processed: 0,
            captures_reverified: 0,
            capture_verification_failures: 0,
            normalization_failures: 0,
            diagnostic_persistence_failures: 0,
            normalized_records: 0,
            current_continuity_generation: 0,
            continuity_invalidations_applied: 0,
            continuity_invalidated_jobs: 0,
            last_dispatch: None,
            last_processing: None,
            last_invalidation: None,
            provider_contact_enabled: false,
            experimental: true,
            warning_capability: false,
            qualification: QUALIFICATION,
        }
    }
}

enum PinController {
    Injected(Box<LiveStationXmlRefreshController>),
    Development {
        view: watch::Receiver<eew_core::LiveStationXmlRegistry>,
        last_observed: Option<eew_domain::MonotonicTimestamp>,
    },
}

impl PinController {
    fn pin(
        &mut self,
        observed: ClockReading,
    ) -> Result<LiveStationXmlPinOutcome, LiveStationXmlDaemonError> {
        match self {
            Self::Injected(controller) => Ok(controller.pin(observed)?),
            Self::Development {
                view,
                last_observed,
            } => {
                if let Some(previous) = *last_observed
                    && observed.monotonic < previous
                {
                    return Err(eew_core::LiveStationXmlRegistryError::ClockMovedBackwards {
                        previous: previous.nanos(),
                        observed: observed.monotonic.nanos(),
                    }
                    .into());
                }
                *last_observed = Some(observed.monotonic);
                // Only immutable content/committed state crosses this watch.
                // No network or disk lock is held while issuing a pin.
                Ok(view.borrow_and_update().clone().pin(observed)?)
            }
        }
    }

    fn summary(
        &self,
        observed: ClockReading,
    ) -> Result<LiveStationXmlStateSummary, LiveStationXmlDaemonError> {
        match self {
            Self::Injected(controller) => Ok(controller.summary(observed)?),
            Self::Development { view, .. } => Ok(view.borrow().summary(observed)?),
        }
    }
}

enum OwnerMode {
    Disabled,
    Finalized,
    Injected {
        controller: PinController,
        sender: mpsc::Sender<WorkerMessage>,
        worker: JoinHandle<Result<(), LiveStationXmlDaemonError>>,
    },
}

enum WorkerMessage {
    Normalize {
        capture: Box<CaptureReceipt>,
        pin: eew_core::LiveStationXmlPin,
        continuity_generation: u64,
    },
    Invalidate {
        invalidation: AcquisitionContinuityInvalidation,
        acknowledgement: oneshot::Sender<()>,
    },
    Shutdown {
        acknowledgement: oneshot::Sender<()>,
    },
}

/// Process-owned metadata state and bounded normalization worker.
pub struct LiveStationXmlDaemonOwner {
    mode: OwnerMode,
    summary: Arc<Mutex<LiveStationXmlDaemonSummary>>,
}

impl LiveStationXmlDaemonOwner {
    /// Creates the only mode available from production configuration today.
    pub fn disabled(
        normalization_queue_capacity: usize,
    ) -> Result<Self, LiveStationXmlDaemonError> {
        validate_queue_capacity(normalization_queue_capacity)?;
        Ok(Self {
            mode: OwnerMode::Disabled,
            summary: Arc::new(Mutex::new(LiveStationXmlDaemonSummary::new(
                LiveStationXmlDaemonMode::DisabledByConfiguration,
                normalization_queue_capacity,
            ))),
        })
    }

    /// Starts the network-locked fixture path around one exact validated
    /// controller. The caller still must provide an injected transport to
    /// `refresh_injected`; a production bounded-HTTPS executor is refused.
    pub fn start_injected(
        config: LiveStationXmlDaemonConfig,
        controller: LiveStationXmlRefreshController,
        capture_storage: Arc<dyn CaptureStorage>,
    ) -> Self {
        Self::start(
            config,
            PinController::Injected(Box::new(controller)),
            capture_storage,
            LiveStationXmlDaemonMode::InjectedLocalFixture,
            None,
            None,
        )
    }

    /// Network-locked tests exercise the same optional scientific consumer.
    pub fn start_injected_with_station_processing(
        config: LiveStationXmlDaemonConfig,
        controller: LiveStationXmlRefreshController,
        capture_storage: Arc<dyn CaptureStorage>,
        station: Arc<Mutex<crate::development_station::Owner>>,
    ) -> Self {
        Self::start(
            config,
            PinController::Injected(Box::new(controller)),
            capture_storage,
            LiveStationXmlDaemonMode::InjectedLocalFixture,
            None,
            Some(station),
        )
    }

    /// Binds an enabled development configuration to committed metadata views.
    /// The application separately owns its bounded retrieval worker.
    pub fn start_development(
        config: &eew_core::ValidatedConfig,
        view: watch::Receiver<eew_core::LiveStationXmlRegistry>,
        capture_storage: Arc<dyn CaptureStorage>,
        diagnostic_storage: Arc<FilesystemCaptureStorage>,
    ) -> Result<Self, LiveStationXmlDaemonError> {
        Self::start_development_with_station_processing(
            config,
            view,
            capture_storage,
            diagnostic_storage,
            None,
        )
    }

    pub fn start_development_with_station_processing(
        config: &eew_core::ValidatedConfig,
        view: watch::Receiver<eew_core::LiveStationXmlRegistry>,
        capture_storage: Arc<dyn CaptureStorage>,
        diagnostic_storage: Arc<FilesystemCaptureStorage>,
        station: Option<Arc<Mutex<crate::development_station::Owner>>>,
    ) -> Result<Self, LiveStationXmlDaemonError> {
        if !config.provider_execution_ready() || !config.live_stationxml().is_enabled() {
            return Err(LiveStationXmlDaemonError::ProviderContactForbidden);
        }
        let eew_core::ValidatedLiveStationXmlActivation::Development(profile) =
            config.live_stationxml()
        else {
            return Err(LiveStationXmlDaemonError::MetadataDisabled);
        };
        if view.borrow().config() != profile.registry() {
            return Err(LiveStationXmlDaemonError::ProviderContactForbidden);
        }
        let provider = config
            .provider()
            .seedlink()
            .ok_or(LiveStationXmlDaemonError::MetadataDisabled)?;
        let queue = LiveStationXmlDaemonConfig::new(
            provider.session().protocol(),
            config.channel_capacity(),
        )?;
        let stop_free_bytes = config
            .capture_run_policy()
            .ok_or(LiveStationXmlDaemonError::MetadataDisabled)?
            .stop_free_bytes();
        Ok(Self::start(
            queue,
            PinController::Development {
                view,
                last_observed: None,
            },
            capture_storage,
            LiveStationXmlDaemonMode::DevelopmentProvider,
            Some((diagnostic_storage, stop_free_bytes)),
            station,
        ))
    }

    fn start(
        config: LiveStationXmlDaemonConfig,
        controller: PinController,
        capture_storage: Arc<dyn CaptureStorage>,
        mode: LiveStationXmlDaemonMode,
        diagnostics: Option<(Arc<FilesystemCaptureStorage>, u64)>,
        station: Option<Arc<Mutex<crate::development_station::Owner>>>,
    ) -> Self {
        let (sender, receiver) = mpsc::channel(config.normalization_queue_capacity());
        let mut initial =
            LiveStationXmlDaemonSummary::new(mode, config.normalization_queue_capacity());
        if mode == LiveStationXmlDaemonMode::DevelopmentProvider {
            initial.owner_identity = "eewd/live-stationxml-owner/development-1";
            initial.provider_contact_enabled = true;
            initial.qualification = "real development metadata and waveform normalization only; receipt UTC is unqualified, waveform data age unknown; no detector, latency or operational qualification";
        }
        let summary = Arc::new(Mutex::new(initial));
        let worker_summary = Arc::clone(&summary);
        let worker = tokio::spawn(run_worker(
            receiver,
            capture_storage,
            config.protocol(),
            worker_summary,
            diagnostics,
            station,
        ));
        Self {
            mode: OwnerMode::Injected {
                controller,
                sender,
                worker,
            },
            summary,
        }
    }

    /// Executes one due refresh only when the transport proves it is an injected
    /// local fixture. This check occurs before the controller calls transport.
    pub fn refresh_injected<T: LiveStationXmlAttemptTransport, C: Clock>(
        &mut self,
        transport: &mut T,
        clock: &C,
        retrieval_session: TransportSessionId,
    ) -> Result<LiveStationXmlRefreshResult, LiveStationXmlDaemonError> {
        if transport.transport_kind() != LiveStationXmlTransportKind::InjectedLocalFixture {
            return Err(LiveStationXmlDaemonError::ProviderContactForbidden);
        }
        let OwnerMode::Injected {
            controller: PinController::Injected(controller),
            ..
        } = &mut self.mode
        else {
            return Err(LiveStationXmlDaemonError::MetadataDisabled);
        };
        Ok(controller.refresh(transport, clock, retrieval_session)?)
    }

    /// Returns controller state only for the injected fixture mode.
    pub fn metadata_state<C: Clock>(
        &self,
        clock: &C,
    ) -> Result<LiveStationXmlStateSummary, LiveStationXmlDaemonError> {
        let OwnerMode::Injected { controller, .. } = &self.mode else {
            return Err(LiveStationXmlDaemonError::MetadataDisabled);
        };
        controller.summary(clock.now()?)
    }

    /// Persists and applies one explicit, forward-only rollback in injected
    /// mode. The rollback changes only future pins; already queued records keep
    /// the exact immutable pin obtained before they entered the queue.
    pub fn rollback_injected<C: Clock>(
        &mut self,
        expected_active_version: u64,
        target_snapshot_sha256: ContentHash,
        operator_reason: &str,
        clock: &C,
    ) -> Result<(LiveStationXmlTransition, StationXmlTransitionReceipt), LiveStationXmlDaemonError>
    {
        let observed = clock.now()?;
        let OwnerMode::Injected {
            controller: PinController::Injected(controller),
            ..
        } = &mut self.mode
        else {
            return Err(LiveStationXmlDaemonError::MetadataDisabled);
        };
        Ok(controller.rollback(
            expected_active_version,
            target_snapshot_sha256,
            operator_reason,
            observed,
        )?)
    }

    /// Pins the active metadata version after durable capture and before the
    /// record enters the bounded normalization queue.
    ///
    /// Any returned error is local metadata-path evidence. The caller must log
    /// it but must not undo or suppress the already completed raw capture.
    pub fn observe_durable_capture<C: Clock>(
        &mut self,
        capture: &CaptureReceipt,
        clock: &C,
    ) -> Result<LiveStationXmlRecordDispatch, LiveStationXmlDaemonError> {
        let continuity_generation = current_continuity_generation(&self.summary)?;
        let observed = match clock.now() {
            Ok(observed) => observed,
            Err(error) => {
                increment_observed(&self.summary)?;
                let dispatch = LiveStationXmlRecordDispatch::MetadataUnavailable {
                    capture_record_id: capture.record_id.clone(),
                    continuity_generation,
                    failure: LiveStationXmlDispatchFailure::Clock,
                    unavailable: None,
                    pinned: None,
                };
                record_dispatch(&self.summary, dispatch)?;
                return Err(error.into());
            }
        };
        self.observe_durable_capture_at(capture, continuity_generation, observed)
    }

    fn observe_durable_capture_at(
        &mut self,
        capture: &CaptureReceipt,
        continuity_generation: u64,
        observed: ClockReading,
    ) -> Result<LiveStationXmlRecordDispatch, LiveStationXmlDaemonError> {
        increment_observed(&self.summary)?;
        let current_generation = current_continuity_generation(&self.summary)?;
        if continuity_generation != current_generation {
            let dispatch = LiveStationXmlRecordDispatch::MetadataUnavailable {
                capture_record_id: capture.record_id.clone(),
                continuity_generation,
                failure: LiveStationXmlDispatchFailure::ContinuityGeneration,
                unavailable: None,
                pinned: None,
            };
            record_dispatch(&self.summary, dispatch)?;
            return Err(LiveStationXmlDaemonError::ContinuityGenerationMismatch {
                expected: current_generation,
                observed: continuity_generation,
            });
        }
        let OwnerMode::Injected {
            controller, sender, ..
        } = &mut self.mode
        else {
            let dispatch = LiveStationXmlRecordDispatch::MetadataUnavailable {
                capture_record_id: capture.record_id.clone(),
                continuity_generation,
                failure: LiveStationXmlDispatchFailure::ConfigurationDisabled,
                unavailable: None,
                pinned: None,
            };
            record_dispatch(&self.summary, dispatch.clone())?;
            return Ok(dispatch);
        };
        let pin = match controller.pin(observed) {
            Ok(pin) => pin,
            Err(error) => {
                let dispatch = LiveStationXmlRecordDispatch::MetadataUnavailable {
                    capture_record_id: capture.record_id.clone(),
                    continuity_generation,
                    failure: LiveStationXmlDispatchFailure::Registry,
                    unavailable: None,
                    pinned: None,
                };
                record_dispatch(&self.summary, dispatch)?;
                return Err(error);
            }
        };
        let pin = match pin {
            LiveStationXmlPinOutcome::Available(pin) => pin,
            LiveStationXmlPinOutcome::Unavailable(unavailable) => {
                let dispatch = LiveStationXmlRecordDispatch::MetadataUnavailable {
                    capture_record_id: capture.record_id.clone(),
                    continuity_generation,
                    failure: LiveStationXmlDispatchFailure::Registry,
                    unavailable: Some(unavailable),
                    pinned: None,
                };
                record_dispatch(&self.summary, dispatch.clone())?;
                return Ok(dispatch);
            }
        };
        let pin_summary = pin.summary();
        let message = WorkerMessage::Normalize {
            capture: Box::new(capture.clone()),
            pin,
            continuity_generation,
        };
        let dispatch = match sender.try_send(message) {
            Ok(()) => LiveStationXmlRecordDispatch::Queued {
                capture_record_id: capture.record_id.clone(),
                continuity_generation,
                pin: pin_summary,
            },
            Err(mpsc::error::TrySendError::Full(_)) => {
                LiveStationXmlRecordDispatch::MetadataUnavailable {
                    capture_record_id: capture.record_id.clone(),
                    continuity_generation,
                    failure: LiveStationXmlDispatchFailure::QueueFull,
                    unavailable: None,
                    pinned: Some(pin_summary),
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                LiveStationXmlRecordDispatch::MetadataUnavailable {
                    capture_record_id: capture.record_id.clone(),
                    continuity_generation,
                    failure: LiveStationXmlDispatchFailure::WorkerClosed,
                    unavailable: None,
                    pinned: Some(pin_summary),
                }
            }
        };
        record_dispatch(&self.summary, dispatch.clone())?;
        Ok(dispatch)
    }

    async fn apply_continuity_invalidation(
        &mut self,
        invalidation: AcquisitionContinuityInvalidation,
    ) -> Result<(), LiveStationXmlDaemonError> {
        begin_continuity_invalidation(&self.summary, &invalidation)?;
        let OwnerMode::Injected { sender, .. } = &mut self.mode else {
            return Ok(());
        };
        let (acknowledgement, receiver) = oneshot::channel();
        sender
            .send(WorkerMessage::Invalidate {
                invalidation,
                acknowledgement,
            })
            .await
            .map_err(|_| LiveStationXmlDaemonError::WorkerClosed)?;
        receiver
            .await
            .map_err(|_| LiveStationXmlDaemonError::ContinuityAcknowledgementClosed)
    }

    async fn finalize_downstream(&mut self) -> Result<(), LiveStationXmlDaemonError> {
        let mode = std::mem::replace(&mut self.mode, OwnerMode::Finalized);
        match mode {
            OwnerMode::Disabled | OwnerMode::Finalized => Ok(()),
            OwnerMode::Injected { sender, worker, .. } => {
                let (acknowledgement, receiver) = oneshot::channel();
                sender
                    .send(WorkerMessage::Shutdown { acknowledgement })
                    .await
                    .map_err(|_| LiveStationXmlDaemonError::WorkerClosed)?;
                receiver
                    .await
                    .map_err(|_| LiveStationXmlDaemonError::ShutdownAcknowledgementClosed)?;
                worker
                    .await
                    .map_err(|error| LiveStationXmlDaemonError::WorkerJoin {
                        message: error.to_string(),
                    })??;
                Ok(())
            }
        }
    }

    /// Returns one fixed-size local state snapshot.
    pub fn summary(&self) -> Result<LiveStationXmlDaemonSummary, LiveStationXmlDaemonError> {
        clone_summary(&self.summary)
    }

    /// Drains every accepted normalization job and returns final bounded state.
    pub async fn shutdown(
        mut self,
    ) -> Result<LiveStationXmlDaemonSummary, LiveStationXmlDaemonError> {
        self.finalize_downstream().await?;
        clone_summary(&self.summary)
    }
}

impl AcquisitionContinuityConsumer for LiveStationXmlDaemonOwner {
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
            let outcome = match &command {
                AcquisitionContinuityCommand::Commit(commit) => {
                    let dispatch = self
                        .observe_durable_capture_at(
                            &commit.capture,
                            commit.continuity_generation,
                            commit.effective_time,
                        )
                        .map_err(continuity_consumer_failure)?;
                    match dispatch {
                        LiveStationXmlRecordDispatch::Queued { .. } => {
                            AcquisitionContinuityAcknowledgementOutcome::Applied
                        }
                        LiveStationXmlRecordDispatch::MetadataUnavailable { .. } => {
                            AcquisitionContinuityAcknowledgementOutcome::DownstreamUnavailable
                        }
                    }
                }
                AcquisitionContinuityCommand::Invalidate(invalidation) => {
                    self.apply_continuity_invalidation(invalidation.clone())
                        .await
                        .map_err(continuity_consumer_failure)?;
                    AcquisitionContinuityAcknowledgementOutcome::Applied
                }
                AcquisitionContinuityCommand::Finalize(finalization) => {
                    confirm_application_finalization(&self.summary, finalization)?;
                    self.finalize_downstream()
                        .await
                        .map_err(continuity_consumer_failure)?;
                    AcquisitionContinuityAcknowledgementOutcome::Applied
                }
            };
            Ok(AcquisitionContinuityAcknowledgement::new(
                AcquisitionContinuityConsumerKind::StationXml,
                command,
                outcome,
            ))
        })
    }
}

async fn run_worker(
    mut receiver: mpsc::Receiver<WorkerMessage>,
    storage: Arc<dyn CaptureStorage>,
    protocol: SeedLinkProtocol,
    summary: Arc<Mutex<LiveStationXmlDaemonSummary>>,
    diagnostics: Option<(Arc<FilesystemCaptureStorage>, u64)>,
    station: Option<Arc<Mutex<crate::development_station::Owner>>>,
) -> Result<(), LiveStationXmlDaemonError> {
    loop {
        let message = if station.is_some() {
            match tokio::time::timeout(std::time::Duration::from_millis(50), receiver.recv()).await
            {
                Ok(message) => message,
                Err(_) => {
                    station_tick(&station, &summary, false).await?;
                    continue;
                }
            }
        } else {
            receiver.recv().await
        };
        let Some(message) = message else {
            break;
        };
        match message {
            WorkerMessage::Normalize {
                capture,
                pin,
                continuity_generation,
            } => {
                if continuity_generation != current_continuity_generation(&summary)? {
                    record_processing(
                        &summary,
                        continuity_invalidated_processing(
                            capture.record_id.clone(),
                            continuity_generation,
                            pin.summary(),
                        ),
                    )?;
                    continue;
                }
                let storage = Arc::clone(&storage);
                let diagnostics = diagnostics.clone();
                let station = station.clone();
                let worker_summary = Arc::clone(&summary);
                let processing = tokio::task::spawn_blocking(move || {
                    let mut normalized = None;
                    let processing = process_capture(
                        storage.as_ref(),
                        protocol,
                        *capture,
                        pin,
                        continuity_generation,
                        &mut normalized,
                    );
                    if let Some((storage, stop_free_bytes)) = diagnostics
                        && persist_processing(&storage, stop_free_bytes, &processing).is_err()
                    {
                        station_reset(&station)?;
                        return Ok(diagnostic_failure(processing));
                    }
                    if let Some(station) = station {
                        let mut station = station
                            .lock()
                            .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?;
                        if continuity_generation != current_continuity_generation(&worker_summary)?
                        {
                            station.discard();
                        } else if let Some(record) = normalized {
                            let products = station.ingest(&Arc::new(record));
                            let current = worker_summary
                                .lock()
                                .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?;
                            if continuity_generation == current.current_continuity_generation {
                                station.admit(products);
                            } else {
                                station.discard();
                            }
                        } else {
                            station.invalidate();
                        }
                        station.publish_live_view(false);
                    }
                    Ok::<_, LiveStationXmlDaemonError>(processing)
                })
                .await
                .map_err(|error| LiveStationXmlDaemonError::WorkerJoin {
                    message: error.to_string(),
                })??;
                record_processing(&summary, processing)?;
            }
            WorkerMessage::Invalidate {
                invalidation,
                acknowledgement,
            } => {
                confirm_continuity_invalidation(&summary, &invalidation)?;
                station_reset(&station)?;
                acknowledgement
                    .send(())
                    .map_err(|()| LiveStationXmlDaemonError::ContinuityAcknowledgementClosed)?;
            }
            WorkerMessage::Shutdown { acknowledgement } => {
                station_tick(&station, &summary, true).await?;
                acknowledgement
                    .send(())
                    .map_err(|()| LiveStationXmlDaemonError::ShutdownAcknowledgementClosed)?;
                return Ok(());
            }
        }
    }
    Err(LiveStationXmlDaemonError::WorkerClosed)
}

fn station_reset(
    station: &Option<Arc<Mutex<crate::development_station::Owner>>>,
) -> Result<(), LiveStationXmlDaemonError> {
    if let Some(station) = station {
        station
            .lock()
            .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?
            .invalidate();
    }
    Ok(())
}

async fn station_tick(
    station: &Option<Arc<Mutex<crate::development_station::Owner>>>,
    summary: &Arc<Mutex<LiveStationXmlDaemonSummary>>,
    finish: bool,
) -> Result<(), LiveStationXmlDaemonError> {
    let Some(station) = station.clone() else {
        return Ok(());
    };
    let summary = Arc::clone(summary);
    tokio::task::spawn_blocking(move || {
        let generation = current_continuity_generation(&summary)?;
        let mut station = station
            .lock()
            .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?;
        let products = station.advance(finish);
        let current = summary
            .lock()
            .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?;
        if generation == current.current_continuity_generation {
            station.admit(products);
        } else {
            station.discard();
        }
        station.publish_live_view(finish);
        Ok::<_, LiveStationXmlDaemonError>(())
    })
    .await
    .map_err(|error| LiveStationXmlDaemonError::WorkerJoin {
        message: error.to_string(),
    })?
}

/// Independent, per-record normalization evidence ceiling for development runs.
pub const MAX_DEVELOPMENT_NORMALIZATION_RECORD_BYTES: usize = 32 * 1024;

fn persist_processing(
    storage: &FilesystemCaptureStorage,
    stop_free_bytes: u64,
    processing: &LiveStationXmlProcessingSummary,
) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "schema_version": "eew.development-normalization/1",
        "execution_mode": "development_provider", "receipt_clock_quality": "unqualified_host_utc",
        "waveform_data_age_qualified": false, "processing": processing,
    }))?;
    if bytes.len() > MAX_DEVELOPMENT_NORMALIZATION_RECORD_BYTES
        || storage.snapshot()?.available_bytes()
            <= stop_free_bytes + MAX_DEVELOPMENT_NORMALIZATION_RECORD_BYTES as u64
    {
        return Err("normalization diagnostic capacity unavailable".into());
    }
    let id = match processing {
        LiveStationXmlProcessingSummary::Normalized {
            capture_record_id, ..
        }
        | LiveStationXmlProcessingSummary::Unavailable {
            capture_record_id, ..
        } => capture_record_id,
    };
    let name = format!("{id}.normalization.json");
    storage.write_immutable(&name, &bytes)?;
    if storage.read(&name)? != bytes {
        return Err("normalization diagnostic readback mismatch".into());
    }
    Ok(())
}

fn diagnostic_failure(
    processing: LiveStationXmlProcessingSummary,
) -> LiveStationXmlProcessingSummary {
    let (capture_record_id, continuity_generation, pin) = match processing {
        LiveStationXmlProcessingSummary::Normalized {
            capture_record_id,
            continuity_generation,
            pin,
            ..
        }
        | LiveStationXmlProcessingSummary::Unavailable {
            capture_record_id,
            continuity_generation,
            pin,
            ..
        } => (capture_record_id, continuity_generation, pin),
    };
    LiveStationXmlProcessingSummary::Unavailable {
        capture_record_id,
        continuity_generation,
        pin,
        stage: LiveStationXmlProcessingFailureStage::DiagnosticPersistence,
        category: "diagnostic_persistence",
    }
}

fn process_capture(
    storage: &dyn CaptureStorage,
    protocol: SeedLinkProtocol,
    capture: CaptureReceipt,
    pin: eew_core::LiveStationXmlPin,
    continuity_generation: u64,
    normalized_out: &mut Option<eew_core::NormalizedWaveformRecord>,
) -> LiveStationXmlProcessingSummary {
    let pin_summary = pin.summary();
    let verified = match verify_manifest_file(storage, &capture.manifest_file) {
        Ok(verified) => verified,
        Err(error) => {
            return LiveStationXmlProcessingSummary::Unavailable {
                capture_record_id: capture.record_id,
                continuity_generation,
                pin: pin_summary,
                stage: LiveStationXmlProcessingFailureStage::CaptureVerification,
                category: error.category().as_str(),
            };
        }
    };
    if verified.receipt() != &capture {
        return LiveStationXmlProcessingSummary::Unavailable {
            capture_record_id: capture.record_id,
            continuity_generation,
            pin: pin_summary,
            stage: LiveStationXmlProcessingFailureStage::ReceiptConsistency,
            category: "receipt_mismatch",
        };
    }
    match pin.normalize_verified_capture(&verified, protocol) {
        Ok(normalized) => {
            let normalization = normalized.summary();
            if normalization.capture_record_id != capture.record_id
                || normalization.metadata_snapshot_sha256 != pin_summary.snapshot_sha256
            {
                return LiveStationXmlProcessingSummary::Unavailable {
                    capture_record_id: capture.record_id,
                    continuity_generation,
                    pin: pin_summary,
                    stage: LiveStationXmlProcessingFailureStage::PinConsistency,
                    category: "normalized_lineage_mismatch",
                };
            }
            *normalized_out = Some(normalized);
            LiveStationXmlProcessingSummary::Normalized {
                capture_record_id: capture.record_id,
                continuity_generation,
                pin: pin_summary,
                normalization: Box::new(normalization),
            }
        }
        Err(error) => LiveStationXmlProcessingSummary::Unavailable {
            capture_record_id: capture.record_id,
            continuity_generation,
            pin: pin_summary,
            stage: LiveStationXmlProcessingFailureStage::Normalization,
            category: normalization_error_category(&error),
        },
    }
}

fn normalization_error_category(error: &NormalizationError) -> &'static str {
    match error {
        NormalizationError::Frame(_) => "seedlink_frame",
        NormalizationError::MiniSeed(_) => "miniseed",
        NormalizationError::TransportSequenceMismatch { .. } => "transport_sequence",
        NormalizationError::InvalidTransportSource { .. } => "transport_source",
        NormalizationError::TransportSubscriptionMismatch { .. } => "transport_subscription",
        NormalizationError::TransportStationMismatch { .. } => "transport_station",
        NormalizationError::ReversedRecordInterval { .. } => "record_interval",
        NormalizationError::MissingEpoch { .. } => "missing_metadata_epoch",
        NormalizationError::EpochBoundaryCrossing { .. } => "metadata_epoch_crossing",
        NormalizationError::AmbiguousEpoch { .. } => "ambiguous_metadata_epoch",
        NormalizationError::SampleRateMismatch { .. } => "sample_rate",
        NormalizationError::ResolutionInvariant => "resolution_invariant",
    }
}

fn current_continuity_generation(
    summary: &Arc<Mutex<LiveStationXmlDaemonSummary>>,
) -> Result<u64, LiveStationXmlDaemonError> {
    summary
        .lock()
        .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)
        .map(|summary| summary.current_continuity_generation)
}

fn begin_continuity_invalidation(
    summary: &Arc<Mutex<LiveStationXmlDaemonSummary>>,
    invalidation: &AcquisitionContinuityInvalidation,
) -> Result<(), LiveStationXmlDaemonError> {
    let mut summary = summary
        .lock()
        .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?;
    let expected_next = summary
        .current_continuity_generation
        .checked_add(1)
        .ok_or(LiveStationXmlDaemonError::ContinuityGenerationOverflow)?;
    if invalidation.previous_generation != summary.current_continuity_generation
        || invalidation.next_generation != expected_next
    {
        return Err(LiveStationXmlDaemonError::ContinuityInvalidationMismatch {
            current: summary.current_continuity_generation,
            previous: invalidation.previous_generation,
            next: invalidation.next_generation,
        });
    }
    summary.current_continuity_generation = invalidation.next_generation;
    summary.continuity_invalidations_applied = summary
        .continuity_invalidations_applied
        .checked_add(1)
        .ok_or(LiveStationXmlDaemonError::ContinuityGenerationOverflow)?;
    summary.last_dispatch = None;
    summary.last_processing = None;
    summary.last_invalidation = Some(invalidation.clone());
    Ok(())
}

fn confirm_continuity_invalidation(
    summary: &Arc<Mutex<LiveStationXmlDaemonSummary>>,
    invalidation: &AcquisitionContinuityInvalidation,
) -> Result<(), LiveStationXmlDaemonError> {
    let summary = summary
        .lock()
        .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?;
    if summary.current_continuity_generation != invalidation.next_generation
        || summary.last_invalidation.as_ref() != Some(invalidation)
    {
        return Err(LiveStationXmlDaemonError::ContinuityInvalidationMismatch {
            current: summary.current_continuity_generation,
            previous: invalidation.previous_generation,
            next: invalidation.next_generation,
        });
    }
    Ok(())
}

fn confirm_application_finalization(
    summary: &Arc<Mutex<LiveStationXmlDaemonSummary>>,
    finalization: &eew_core::AcquisitionContinuityFinalization,
) -> Result<(), AcquisitionContinuityConsumerFailure> {
    let summary = summary
        .lock()
        .map_err(|_| AcquisitionContinuityConsumerFailure::InternalState)?;
    if summary.current_continuity_generation != finalization.continuity_generation
        || summary.durable_captures_observed != finalization.committed_records_acknowledged
        || summary.continuity_invalidations_applied != finalization.invalidations_acknowledged
    {
        return Err(AcquisitionContinuityConsumerFailure::InvalidGeneration);
    }
    Ok(())
}

fn continuity_invalidated_processing(
    capture_record_id: String,
    continuity_generation: u64,
    pin: LiveStationXmlPinSummary,
) -> LiveStationXmlProcessingSummary {
    LiveStationXmlProcessingSummary::Unavailable {
        capture_record_id,
        continuity_generation,
        pin,
        stage: LiveStationXmlProcessingFailureStage::ContinuityInvalidated,
        category: "continuity_invalidated",
    }
}

fn invalidate_processing(
    processing: LiveStationXmlProcessingSummary,
) -> LiveStationXmlProcessingSummary {
    match processing {
        LiveStationXmlProcessingSummary::Normalized {
            capture_record_id,
            continuity_generation,
            pin,
            ..
        }
        | LiveStationXmlProcessingSummary::Unavailable {
            capture_record_id,
            continuity_generation,
            pin,
            ..
        } => continuity_invalidated_processing(capture_record_id, continuity_generation, pin),
    }
}

fn processing_generation(processing: &LiveStationXmlProcessingSummary) -> u64 {
    match processing {
        LiveStationXmlProcessingSummary::Normalized {
            continuity_generation,
            ..
        }
        | LiveStationXmlProcessingSummary::Unavailable {
            continuity_generation,
            ..
        } => *continuity_generation,
    }
}

fn continuity_consumer_failure(
    error: LiveStationXmlDaemonError,
) -> AcquisitionContinuityConsumerFailure {
    match error {
        LiveStationXmlDaemonError::WorkerClosed => {
            AcquisitionContinuityConsumerFailure::QueueClosed
        }
        LiveStationXmlDaemonError::ContinuityAcknowledgementClosed
        | LiveStationXmlDaemonError::ShutdownAcknowledgementClosed => {
            AcquisitionContinuityConsumerFailure::AcknowledgementClosed
        }
        LiveStationXmlDaemonError::WorkerJoin { .. } => {
            AcquisitionContinuityConsumerFailure::WorkerFailed
        }
        LiveStationXmlDaemonError::ContinuityGenerationMismatch { .. }
        | LiveStationXmlDaemonError::ContinuityInvalidationMismatch { .. }
        | LiveStationXmlDaemonError::ContinuityGenerationOverflow => {
            AcquisitionContinuityConsumerFailure::InvalidGeneration
        }
        LiveStationXmlDaemonError::InvalidQueueCapacity { .. }
        | LiveStationXmlDaemonError::ProviderContactForbidden
        | LiveStationXmlDaemonError::MetadataDisabled
        | LiveStationXmlDaemonError::SummaryPoisoned
        | LiveStationXmlDaemonError::Clock(_)
        | LiveStationXmlDaemonError::Registry(_)
        | LiveStationXmlDaemonError::Refresh(_) => {
            AcquisitionContinuityConsumerFailure::InternalState
        }
    }
}

fn increment_observed(
    summary: &Arc<Mutex<LiveStationXmlDaemonSummary>>,
) -> Result<(), LiveStationXmlDaemonError> {
    let mut summary = summary
        .lock()
        .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?;
    summary.durable_captures_observed = summary.durable_captures_observed.saturating_add(1);
    Ok(())
}

fn record_dispatch(
    summary: &Arc<Mutex<LiveStationXmlDaemonSummary>>,
    dispatch: LiveStationXmlRecordDispatch,
) -> Result<(), LiveStationXmlDaemonError> {
    let mut summary = summary
        .lock()
        .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?;
    match &dispatch {
        LiveStationXmlRecordDispatch::Queued { .. } => {
            summary.metadata_pins_available = summary.metadata_pins_available.saturating_add(1);
            summary.normalization_jobs_queued = summary.normalization_jobs_queued.saturating_add(1);
        }
        LiveStationXmlRecordDispatch::MetadataUnavailable {
            failure, pinned, ..
        } => {
            if pinned.is_some() {
                summary.metadata_pins_available = summary.metadata_pins_available.saturating_add(1);
            } else {
                summary.metadata_pins_unavailable =
                    summary.metadata_pins_unavailable.saturating_add(1);
            }
            match failure {
                LiveStationXmlDispatchFailure::QueueFull => {
                    summary.normalization_queue_full =
                        summary.normalization_queue_full.saturating_add(1);
                }
                LiveStationXmlDispatchFailure::WorkerClosed => {
                    summary.normalization_worker_closed =
                        summary.normalization_worker_closed.saturating_add(1);
                }
                LiveStationXmlDispatchFailure::ConfigurationDisabled
                | LiveStationXmlDispatchFailure::Clock
                | LiveStationXmlDispatchFailure::Registry
                | LiveStationXmlDispatchFailure::ContinuityGeneration => {}
            }
        }
    }
    summary.last_dispatch = Some(dispatch);
    Ok(())
}

fn record_processing(
    summary: &Arc<Mutex<LiveStationXmlDaemonSummary>>,
    mut processing: LiveStationXmlProcessingSummary,
) -> Result<(), LiveStationXmlDaemonError> {
    let mut summary = summary
        .lock()
        .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?;
    if processing_generation(&processing) != summary.current_continuity_generation {
        processing = invalidate_processing(processing);
    }
    summary.normalization_jobs_processed = summary.normalization_jobs_processed.saturating_add(1);
    match &processing {
        LiveStationXmlProcessingSummary::Normalized { .. } => {
            summary.captures_reverified = summary.captures_reverified.saturating_add(1);
            summary.normalized_records = summary.normalized_records.saturating_add(1);
        }
        LiveStationXmlProcessingSummary::Unavailable { stage, .. } => match stage {
            LiveStationXmlProcessingFailureStage::CaptureVerification
            | LiveStationXmlProcessingFailureStage::ReceiptConsistency => {
                summary.capture_verification_failures =
                    summary.capture_verification_failures.saturating_add(1);
            }
            LiveStationXmlProcessingFailureStage::PinConsistency
            | LiveStationXmlProcessingFailureStage::Normalization => {
                summary.captures_reverified = summary.captures_reverified.saturating_add(1);
                summary.normalization_failures = summary.normalization_failures.saturating_add(1);
            }
            LiveStationXmlProcessingFailureStage::ContinuityInvalidated => {
                summary.continuity_invalidated_jobs =
                    summary.continuity_invalidated_jobs.saturating_add(1);
            }
            LiveStationXmlProcessingFailureStage::DiagnosticPersistence => {
                summary.diagnostic_persistence_failures =
                    summary.diagnostic_persistence_failures.saturating_add(1);
            }
        },
    }
    summary.last_processing = Some(processing);
    Ok(())
}

fn clone_summary(
    summary: &Arc<Mutex<LiveStationXmlDaemonSummary>>,
) -> Result<LiveStationXmlDaemonSummary, LiveStationXmlDaemonError> {
    summary
        .lock()
        .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)
        .map(|summary| summary.clone())
}

fn validate_queue_capacity(capacity: usize) -> Result<(), LiveStationXmlDaemonError> {
    if !(1..=MAX_LIVE_STATIONXML_NORMALIZATION_QUEUE_CAPACITY).contains(&capacity) {
        return Err(LiveStationXmlDaemonError::InvalidQueueCapacity {
            observed: capacity,
            maximum: MAX_LIVE_STATIONXML_NORMALIZATION_QUEUE_CAPACITY,
        });
    }
    Ok(())
}

/// Configuration, execution-lock, state, or worker failure.
#[derive(Debug, Error)]
pub enum LiveStationXmlDaemonError {
    #[error(
        "live StationXML normalization queue capacity {observed} must be between 1 and {maximum}"
    )]
    InvalidQueueCapacity { observed: usize, maximum: usize },
    #[error("provider-backed StationXML execution is forbidden in this owner configuration")]
    ProviderContactForbidden,
    #[error("live StationXML execution is disabled by validated configuration")]
    MetadataDisabled,
    #[error("live StationXML normalization worker is closed")]
    WorkerClosed,
    #[error("live StationXML normalization worker failed: {message}")]
    WorkerJoin { message: String },
    #[error("live StationXML shutdown acknowledgement channel closed")]
    ShutdownAcknowledgementClosed,
    #[error("live StationXML continuity acknowledgement channel closed")]
    ContinuityAcknowledgementClosed,
    #[error(
        "live StationXML continuity generation {observed} disagrees with current generation {expected}"
    )]
    ContinuityGenerationMismatch { expected: u64, observed: u64 },
    #[error(
        "live StationXML invalidation {previous} -> {next} disagrees with current generation {current}"
    )]
    ContinuityInvalidationMismatch {
        current: u64,
        previous: u64,
        next: u64,
    },
    #[error("live StationXML continuity generation overflowed")]
    ContinuityGenerationOverflow,
    #[error("live StationXML daemon summary lock is poisoned")]
    SummaryPoisoned,
    #[error(transparent)]
    Clock(#[from] eew_core::ClockError),
    #[error(transparent)]
    Registry(#[from] eew_core::LiveStationXmlRegistryError),
    #[error(transparent)]
    Refresh(#[from] LiveStationXmlRefreshError),
}
