//! Finite development application wiring around the existing serial acquisition
//! and immutable capture owners. This is not the registered RT0 execution path.

use std::{fs, sync::Arc};

use eew_capture::{CaptureStorage, FilesystemCaptureStorage, verify_capture_directory_bounded};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;
use tokio::sync::watch;

use crate::{
    Clock, ClockReading, GroundworkHealth, GroundworkPipeline, SeedLinkCaptureEvent,
    SeedLinkCaptureSummary, ValidatedConfig, WaveformObservation, find_repository_root,
    run_development_seedlink_capture,
};

mod stream_admission;
pub use stream_admission::{
    DevelopmentStreamAdmission, DevelopmentStreamRow, DevelopmentStreamWitness,
};

/// Maximum observation/drain wait for accepted writes during development.
/// A timed-out filesystem worker may still be active; its outcome stays unknown.
pub const DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(5);

/// Fixed-size counters; incomplete or malformed transport never becomes zero loss.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct DevelopmentCaptureObservations {
    pub connection_attempts: u64,
    pub received_frames: u64,
    pub captured_frames: u64,
    pub skipped_overlaps: u64,
    pub excluded_frames: u64,
    pub transport_failures: u64,
    pub decoded_frames: u64,
    pub waveform_unavailable_frames: u64,
}

impl DevelopmentCaptureObservations {
    /// Accounts each capture event once, including retained unrouted regional input.
    pub fn observe(&mut self, event: &SeedLinkCaptureEvent) {
        match event {
            SeedLinkCaptureEvent::ConnectionAttempted { .. } => self.connection_attempts += 1,
            SeedLinkCaptureEvent::FrameReceived { .. } => self.received_frames += 1,
            SeedLinkCaptureEvent::Captured { waveform, .. } => {
                self.captured_frames += 1;
                match waveform {
                    WaveformObservation::Unavailable { .. } => {
                        self.waveform_unavailable_frames += 1
                    }
                    _ => self.decoded_frames += 1,
                }
            }
            SeedLinkCaptureEvent::CapturedUnrouted { .. } => {
                self.captured_frames += 1;
                self.waveform_unavailable_frames += 1;
            }
            SeedLinkCaptureEvent::OverlapSkipped { .. } => self.skipped_overlaps += 1,
            SeedLinkCaptureEvent::ExposureExcluded { .. } => self.excluded_frames += 1,
            SeedLinkCaptureEvent::TransportFailure { .. } => self.transport_failures += 1,
            _ => {}
        }
    }
}

/// Persisted bounded result. A start marker without this result is interrupted,
/// never a successful or automatically resumable run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DevelopmentCaptureResult {
    pub schema_version: &'static str,
    pub execution_mode: &'static str,
    pub status: &'static str,
    pub started_at: ClockReading,
    pub completed_at: Option<ClockReading>,
    pub provider_contact_attempted: bool,
    pub receipt_clock_quality: &'static str,
    pub data_age_qualified: bool,
    pub observations: DevelopmentCaptureObservations,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_admission: Option<DevelopmentStreamAdmission>,
    pub unresolved_complete_frames: u64,
    pub read_back_verified_records: Option<usize>,
    pub acquisition: Option<SeedLinkCaptureSummary>,
    pub pipeline: Option<GroundworkHealth>,
    pub failure_category: Option<&'static str>,
    pub complete_exposure: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub operationally_qualified: bool,
    pub qualification: &'static str,
}

#[derive(Debug, Error)]
pub enum DevelopmentCaptureError {
    #[error("an enabled schema-4 development configuration is required")]
    Configuration,
    #[error("development run parent must already exist outside any Git worktree")]
    RunDirectory,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Capture(#[from] eew_capture::CaptureError),
    #[error(transparent)]
    Pipeline(#[from] crate::PipelineError),
    #[error(transparent)]
    Clock(#[from] crate::ClockError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("development run diagnostic exceeded 64 KiB")]
    DiagnosticBound,
}

/// Owns one explicitly requested run. Never mutates or reuses an existing run
/// directory. Shutdown drains accepted capture work before final verification.
pub async fn run_development_capture(
    config: &ValidatedConfig,
    clock: &dyn Clock,
    shutdown: watch::Receiver<bool>,
) -> Result<DevelopmentCaptureResult, DevelopmentCaptureError> {
    if config.live_stationxml().is_enabled() {
        return Err(DevelopmentCaptureError::Configuration);
    }
    DevelopmentCaptureRun::prepare(config, clock)?
        .run(clock, shutdown, |_| {})
        .await
}

/// One newly reserved development run shared with daemon metadata ownership.
/// Preparation writes only local start provenance; it never contacts a provider.
pub struct DevelopmentCaptureRun {
    config: ValidatedConfig,
    diagnostics: FilesystemCaptureStorage,
    storage: Arc<FilesystemCaptureStorage>,
    started_at: ClockReading,
    executed: bool,
}

impl DevelopmentCaptureRun {
    pub fn prepare(
        config: &ValidatedConfig,
        clock: &dyn Clock,
    ) -> Result<Self, DevelopmentCaptureError> {
        if !config.provider_execution_ready() {
            return Err(DevelopmentCaptureError::Configuration);
        }
        let development = config
            .development_capture()
            .ok_or(DevelopmentCaptureError::Configuration)?;
        let provider = config
            .provider()
            .seedlink()
            .ok_or(DevelopmentCaptureError::Configuration)?;
        let parent = development
            .run_directory()
            .parent()
            .ok_or(DevelopmentCaptureError::RunDirectory)?;
        let parent = fs::canonicalize(parent)?;
        if !parent.is_dir() || find_repository_root(&parent).is_some() {
            return Err(DevelopmentCaptureError::RunDirectory);
        }
        // Atomic create refuses retained evidence, aliases and concurrent owners.
        fs::create_dir(development.run_directory())?;
        let diagnostics = FilesystemCaptureStorage::open_existing(development.run_directory())?;
        let started_at = clock.now()?;
        let start = json!({
            "schema_version": "eew.development-capture.start/1",
            "execution_mode": "development_provider", "started_at": started_at,
            "provider_id": provider.provider_id(), "endpoint_id": provider.endpoint_id(),
            "configured_subscription": provider.source_identity(),
            "protocol": provider.session().protocol(), "security": provider.session().endpoint().security(),
            "connection_timeout_millis": provider.session().connection_timeout().as_millis(),
            "negotiation_timeout_millis": provider.session().negotiation_timeout().as_millis(),
            "max_frame_bytes": provider.session().frame_limits().max_frame_bytes(),
            "max_v4_payload_bytes": provider.session().frame_limits().max_v4_payload_bytes(),
            "frame_timeout_millis": provider.session().frame_limits().read_timeout().as_millis(),
            "source_terms_id": development.source_terms_id(), "rights_reference": development.rights_reference(),
            "retention_days": development.retention_days(), "retention_enforcement": "operator_owned_no_automatic_deletion",
            "receipt_clock_quality": "unqualified_host_utc", "clock_offset_nanos": null,
            "clock_uncertainty_nanos": null, "data_age_qualified": false,
            "purpose": "bounded_protocol_debugging", "raw_record_evidence_class": "component_only",
            "evidence_class_explanation": "isolated acquisition evidence from real provider input; not synthetic or prospective qualification",
            "run_policy": config.capture_run_policy().map(|policy| crate::acquisition::CaptureRunPolicySummary::new(*policy, provider.reconnect().maximum_attempts())),
            "queue_capacity": config.channel_capacity(), "maximum_payload_bytes": config.max_payload_bytes(),
            "restart_policy": "new_run_directory_required; durable_resume_within_run_only",
            "public_redistribution_authorized": false, "warning_capability": false,
            "development_stationxml_enabled": config.live_stationxml().is_enabled(),
        });
        persist(&diagnostics, "start.json", &start)?;
        let storage = Arc::new(FilesystemCaptureStorage::new(config.capture_directory())?);
        Ok(Self {
            config: config.clone(),
            diagnostics,
            storage,
            started_at,
            executed: false,
        })
    }

    #[must_use]
    pub fn storage(&self) -> Arc<FilesystemCaptureStorage> {
        Arc::clone(&self.storage)
    }

    /// Persist a bounded immutable daemon diagnostic alongside the raw run result.
    pub fn persist_diagnostic(
        &self,
        name: &str,
        value: &impl Serialize,
    ) -> Result<(), DevelopmentCaptureError> {
        persist(&self.diagnostics, name, value)
    }

    /// The observer only handles bounded local state; network and normalization
    /// work must run independently. It cannot undo a durable raw receipt.
    pub async fn run<F: FnMut(&SeedLinkCaptureEvent)>(
        &mut self,
        clock: &dyn Clock,
        shutdown: watch::Receiver<bool>,
        mut observe: F,
    ) -> Result<DevelopmentCaptureResult, DevelopmentCaptureError> {
        if self.executed {
            return Err(DevelopmentCaptureError::Configuration);
        }
        self.executed = true;
        let config = &self.config;
        let storage = &self.storage;
        let started_at = self.started_at;
        let pipeline = GroundworkPipeline::start(
            storage.clone(),
            config.channel_capacity(),
            config.max_payload_bytes(),
        )?;
        let mut observations = DevelopmentCaptureObservations::default();
        let mut stream_admission = config
            .provider()
            .seedlink()
            .and_then(DevelopmentStreamAdmission::new);
        let acquisition = run_development_seedlink_capture(
            config,
            &pipeline.client(),
            clock,
            storage.clone(),
            shutdown,
            |event| {
                observations.observe(event);
                if let Some(streams) = &mut stream_admission {
                    streams.observe(event);
                }
                observe(event);
            },
        )
        .await;
        let pipeline =
            tokio::time::timeout(DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, pipeline.shutdown()).await;
        let mut failure = match &acquisition {
            Err(crate::AcquisitionError::Clock(_)) => Some("receipt_clock"),
            Err(crate::AcquisitionError::RunSafety(_)) => Some("run_safety_preflight"),
            Err(crate::AcquisitionError::PersistenceDeadline) => Some("persistence_deadline"),
            Err(_) => Some("acquisition"),
            Ok(_) => None,
        };
        let pipeline = pipeline.ok().and_then(Result::ok);
        if pipeline.is_none() {
            failure = Some("pipeline_shutdown");
        }
        let limit = usize::try_from(
            config
                .capture_run_policy()
                .ok_or(DevelopmentCaptureError::Configuration)?
                .max_records(),
        )
        .map_err(|_| DevelopmentCaptureError::Configuration)?;
        let read_back = if pipeline.is_some() {
            Some(verify_capture_directory_bounded(storage.as_ref(), limit))
        } else {
            None
        };
        let verified_count = match read_back {
            Some(Ok(records)) => {
                if records.len() as u64 != observations.captured_frames {
                    failure = Some("capture_reconciliation");
                }
                Some(records.len())
            }
            Some(Err(_)) => {
                failure = Some("read_back");
                None
            }
            None => None,
        };
        let unresolved = observations.received_frames.saturating_sub(
            observations.captured_frames
                + observations.skipped_overlaps
                + observations.excluded_frames,
        );
        if unresolved != 0 && failure.is_none() {
            failure = Some("unresolved_complete_frames");
        }
        let completed_at = clock.now().ok();
        if completed_at.is_none() {
            failure = Some("completion_clock");
        }
        let result = DevelopmentCaptureResult {
            schema_version: "eew.development-capture.result/1",
            execution_mode: "development_provider",
            status: if failure.is_some() {
                "failed"
            } else {
                "stopped"
            },
            started_at,
            completed_at,
            provider_contact_attempted: observations.connection_attempts > 0,
            receipt_clock_quality: "unqualified_host_utc",
            data_age_qualified: false,
            observations,
            stream_admission,
            unresolved_complete_frames: unresolved,
            read_back_verified_records: verified_count,
            acquisition: acquisition.ok(),
            pipeline,
            failure_category: failure,
            complete_exposure: false,
            scientific_processing: false,
            warning_capability: false,
            operationally_qualified: false,
            qualification: "real development transport only; unknown loss at disconnect or interrupted boundaries; no trusted data age, complete exposure, captured-latency, scientific or operational qualification",
        };
        persist(&self.diagnostics, "result.json", &result)?;
        Ok(result)
    }
}

fn persist(
    storage: &dyn CaptureStorage,
    name: &str,
    value: &impl Serialize,
) -> Result<(), DevelopmentCaptureError> {
    let bytes = serde_json::to_vec_pretty(value)?;
    if bytes.len() > 64 * 1024 {
        return Err(DevelopmentCaptureError::DiagnosticBound);
    }
    storage.write_immutable(name, &bytes)?;
    if storage.read(name)? != bytes {
        return Err(DevelopmentCaptureError::RunDirectory);
    }
    Ok(())
}
