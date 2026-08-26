//! Network-locked `eewd` ownership of live StationXML pins and normalization.
//!
//! The production configuration remains disabled in this release. Tests may
//! inject the existing local-fixture transport into an exact validated
//! controller. A durable capture is pinned synchronously before it enters this
//! module's bounded normalization queue; verification and normalization then run
//! on the blocking pool. Metadata failure, staleness, and queue pressure never
//! roll back or suppress the already completed raw capture.

use std::sync::{Arc, Mutex};

use eew_capture::{CaptureReceipt, CaptureStorage, verify_manifest_file};
use eew_core::{
    Clock, LiveStationXmlAttemptTransport, LiveStationXmlPinOutcome, LiveStationXmlPinSummary,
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
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

/// Stable identity for the daemon ownership and pin-before-queue boundary.
pub const LIVE_STATIONXML_DAEMON_OWNER_IDENTITY: &str =
    "eewd/live-stationxml-owner/injected-fixture-1";

/// Fixed-size daemon state schema.
pub const LIVE_STATIONXML_DAEMON_SUMMARY_SCHEMA: &str =
    "eew.stationxml.live-daemon-owner-summary/1";

/// Largest normalization queue accepted by this daemon seam.
pub const MAX_LIVE_STATIONXML_NORMALIZATION_QUEUE_CAPACITY: usize = 4_096;

const QUALIFICATION: &str = "network-locked daemon integration evidence only; provider retrieval, operational metadata, scientific performance, latency performance, and warning capability remain unavailable";

/// Execution mode visible in daemon diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStationXmlDaemonMode {
    /// Validated production configuration authorizes no metadata execution.
    DisabledByConfiguration,
    /// A test supplied the exact injected local-fixture transport.
    InjectedLocalFixture,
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
    QueueFull,
    WorkerClosed,
}

/// Immediate result after one durable capture requests a pin before queuing.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LiveStationXmlRecordDispatch {
    MetadataUnavailable {
        capture_record_id: String,
        failure: LiveStationXmlDispatchFailure,
        unavailable: Option<LiveStationXmlPinUnavailable>,
        pinned: Option<LiveStationXmlPinSummary>,
    },
    Queued {
        capture_record_id: String,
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
}

/// Last completed bounded normalization job.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LiveStationXmlProcessingSummary {
    Normalized {
        capture_record_id: String,
        pin: LiveStationXmlPinSummary,
        normalization: Box<WaveformNormalizationSummary>,
    },
    Unavailable {
        capture_record_id: String,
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
    pub normalized_records: u64,
    pub last_dispatch: Option<LiveStationXmlRecordDispatch>,
    pub last_processing: Option<LiveStationXmlProcessingSummary>,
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
            normalized_records: 0,
            last_dispatch: None,
            last_processing: None,
            provider_contact_enabled: false,
            experimental: true,
            warning_capability: false,
            qualification: QUALIFICATION,
        }
    }
}

enum OwnerMode {
    Disabled,
    Injected {
        controller: Box<LiveStationXmlRefreshController>,
        sender: mpsc::Sender<WorkerMessage>,
        worker: JoinHandle<Result<(), LiveStationXmlDaemonError>>,
    },
}

enum WorkerMessage {
    Normalize {
        capture: Box<CaptureReceipt>,
        pin: eew_core::LiveStationXmlPin,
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
        let (sender, receiver) = mpsc::channel(config.normalization_queue_capacity());
        let summary = Arc::new(Mutex::new(LiveStationXmlDaemonSummary::new(
            LiveStationXmlDaemonMode::InjectedLocalFixture,
            config.normalization_queue_capacity(),
        )));
        let worker_summary = Arc::clone(&summary);
        let worker = tokio::spawn(run_worker(
            receiver,
            capture_storage,
            config.protocol(),
            worker_summary,
        ));
        Self {
            mode: OwnerMode::Injected {
                controller: Box::new(controller),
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
        let OwnerMode::Injected { controller, .. } = &mut self.mode else {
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
        Ok(controller.summary(clock.now()?)?)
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
        let OwnerMode::Injected { controller, .. } = &mut self.mode else {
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
        increment_observed(&self.summary)?;
        let OwnerMode::Injected {
            controller, sender, ..
        } = &mut self.mode
        else {
            let dispatch = LiveStationXmlRecordDispatch::MetadataUnavailable {
                capture_record_id: capture.record_id.clone(),
                failure: LiveStationXmlDispatchFailure::ConfigurationDisabled,
                unavailable: None,
                pinned: None,
            };
            record_dispatch(&self.summary, dispatch.clone())?;
            return Ok(dispatch);
        };

        let observed = match clock.now() {
            Ok(observed) => observed,
            Err(error) => {
                let dispatch = LiveStationXmlRecordDispatch::MetadataUnavailable {
                    capture_record_id: capture.record_id.clone(),
                    failure: LiveStationXmlDispatchFailure::Clock,
                    unavailable: None,
                    pinned: None,
                };
                record_dispatch(&self.summary, dispatch)?;
                return Err(error.into());
            }
        };
        let pin = match controller.pin(observed) {
            Ok(pin) => pin,
            Err(error) => {
                let dispatch = LiveStationXmlRecordDispatch::MetadataUnavailable {
                    capture_record_id: capture.record_id.clone(),
                    failure: LiveStationXmlDispatchFailure::Registry,
                    unavailable: None,
                    pinned: None,
                };
                record_dispatch(&self.summary, dispatch)?;
                return Err(error.into());
            }
        };
        let pin = match pin {
            LiveStationXmlPinOutcome::Available(pin) => pin,
            LiveStationXmlPinOutcome::Unavailable(unavailable) => {
                let dispatch = LiveStationXmlRecordDispatch::MetadataUnavailable {
                    capture_record_id: capture.record_id.clone(),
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
        };
        let dispatch = match sender.try_send(message) {
            Ok(()) => LiveStationXmlRecordDispatch::Queued {
                capture_record_id: capture.record_id.clone(),
                pin: pin_summary,
            },
            Err(mpsc::error::TrySendError::Full(_)) => {
                LiveStationXmlRecordDispatch::MetadataUnavailable {
                    capture_record_id: capture.record_id.clone(),
                    failure: LiveStationXmlDispatchFailure::QueueFull,
                    unavailable: None,
                    pinned: Some(pin_summary),
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                LiveStationXmlRecordDispatch::MetadataUnavailable {
                    capture_record_id: capture.record_id.clone(),
                    failure: LiveStationXmlDispatchFailure::WorkerClosed,
                    unavailable: None,
                    pinned: Some(pin_summary),
                }
            }
        };
        record_dispatch(&self.summary, dispatch.clone())?;
        Ok(dispatch)
    }

    /// Returns one fixed-size local state snapshot.
    pub fn summary(&self) -> Result<LiveStationXmlDaemonSummary, LiveStationXmlDaemonError> {
        clone_summary(&self.summary)
    }

    /// Drains every accepted normalization job and returns final bounded state.
    pub async fn shutdown(self) -> Result<LiveStationXmlDaemonSummary, LiveStationXmlDaemonError> {
        match self.mode {
            OwnerMode::Disabled => {}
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
            }
        }
        clone_summary(&self.summary)
    }
}

async fn run_worker(
    mut receiver: mpsc::Receiver<WorkerMessage>,
    storage: Arc<dyn CaptureStorage>,
    protocol: SeedLinkProtocol,
    summary: Arc<Mutex<LiveStationXmlDaemonSummary>>,
) -> Result<(), LiveStationXmlDaemonError> {
    while let Some(message) = receiver.recv().await {
        match message {
            WorkerMessage::Normalize { capture, pin } => {
                let storage = Arc::clone(&storage);
                let processing = tokio::task::spawn_blocking(move || {
                    process_capture(storage.as_ref(), protocol, *capture, pin)
                })
                .await
                .map_err(|error| LiveStationXmlDaemonError::WorkerJoin {
                    message: error.to_string(),
                })?;
                record_processing(&summary, processing)?;
            }
            WorkerMessage::Shutdown { acknowledgement } => {
                acknowledgement
                    .send(())
                    .map_err(|()| LiveStationXmlDaemonError::ShutdownAcknowledgementClosed)?;
                return Ok(());
            }
        }
    }
    Err(LiveStationXmlDaemonError::WorkerClosed)
}

fn process_capture(
    storage: &dyn CaptureStorage,
    protocol: SeedLinkProtocol,
    capture: CaptureReceipt,
    pin: eew_core::LiveStationXmlPin,
) -> LiveStationXmlProcessingSummary {
    let pin_summary = pin.summary();
    let verified = match verify_manifest_file(storage, &capture.manifest_file) {
        Ok(verified) => verified,
        Err(error) => {
            return LiveStationXmlProcessingSummary::Unavailable {
                capture_record_id: capture.record_id,
                pin: pin_summary,
                stage: LiveStationXmlProcessingFailureStage::CaptureVerification,
                category: error.category().as_str(),
            };
        }
    };
    if verified.receipt() != &capture {
        return LiveStationXmlProcessingSummary::Unavailable {
            capture_record_id: capture.record_id,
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
                    pin: pin_summary,
                    stage: LiveStationXmlProcessingFailureStage::PinConsistency,
                    category: "normalized_lineage_mismatch",
                };
            }
            LiveStationXmlProcessingSummary::Normalized {
                capture_record_id: capture.record_id,
                pin: pin_summary,
                normalization: Box::new(normalization),
            }
        }
        Err(error) => LiveStationXmlProcessingSummary::Unavailable {
            capture_record_id: capture.record_id,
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
                | LiveStationXmlDispatchFailure::Registry => {}
            }
        }
    }
    summary.last_dispatch = Some(dispatch);
    Ok(())
}

fn record_processing(
    summary: &Arc<Mutex<LiveStationXmlDaemonSummary>>,
    processing: LiveStationXmlProcessingSummary,
) -> Result<(), LiveStationXmlDaemonError> {
    let mut summary = summary
        .lock()
        .map_err(|_| LiveStationXmlDaemonError::SummaryPoisoned)?;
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
    #[error("provider-backed StationXML execution is forbidden in this release")]
    ProviderContactForbidden,
    #[error("live StationXML execution is disabled by validated configuration")]
    MetadataDisabled,
    #[error("live StationXML normalization worker is closed")]
    WorkerClosed,
    #[error("live StationXML normalization worker failed: {message}")]
    WorkerJoin { message: String },
    #[error("live StationXML shutdown acknowledgement channel closed")]
    ShutdownAcknowledgementClosed,
    #[error("live StationXML daemon summary lock is poisoned")]
    SummaryPoisoned,
    #[error(transparent)]
    Clock(#[from] eew_core::ClockError),
    #[error(transparent)]
    Registry(#[from] eew_core::LiveStationXmlRegistryError),
    #[error(transparent)]
    Refresh(#[from] LiveStationXmlRefreshError),
}
