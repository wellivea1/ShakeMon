//! Detections from a verified historical session.
//!
//! The backend has always read a session's waveform objects for the viewport
//! service, which draws raw counts. It verified the session's StationXML and
//! then discarded it, because nothing downstream needed it — which is why the
//! console could show a healthy station whose detector path had never run.
//!
//! This is that path. The session's own StationXML is admitted, its records are
//! normalized against it, the registered ADR-0041 coverage-watermark runner produces
//! detector-input frames, and [`eew_station::StationProcessor`] turns those
//! into candidates and picks. Each one becomes a product scheduled at its own
//! instant, so replaying the session releases detections where they happened
//! rather than all at once when it opens.
//!
//! ## What the counts are for
//!
//! [`DetectionRun::summary`] reports the complete value-free ADR-0041 run state,
//! including the registry and configuration hashes, coverage decisions,
//! barriers, recordization wait, and component spread. A legacy or invalid
//! descriptor still opens for raw-count viewports, but this module emits no
//! scientific product and records the exact registry refusal instead of
//! pretending the detector ran and found nothing.
//!
//! ## What this does not do
//!
//! It runs no live input, selects no threshold, and declares no event. Every
//! threshold carries `ThresholdBasis::Unselected`, every product says
//! `experimental` and `warning_capability: false`, and a candidate remains a
//! threshold crossing on one station.

use std::sync::Arc;

use eew_core::{
    ArchiveOrigin, CausalArchiveReplayLimits, NormalizedWaveformRecord, plan_causal_archive_replay,
    run_coverage_watermark_replay_cancellable,
    run_coverage_watermark_replay_cancellable_with_laf_pdr_response,
    run_coverage_watermark_replay_cancellable_with_pdr_response,
};
use eew_detect::recursive_sta_lta::{Config as StaLtaConfig, Detector as StaLtaDetector};
use eew_ingest::{
    AdmittedStationXmlSnapshot, MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance,
    admit_stationxml,
};
use eew_protocol::{Operation, ProducerIdentity, ProtocolTimestamp, Revision};
use eew_station::{
    StationError, StationProcessor, StationProcessorConfig,
    envelope::{candidate_envelope, pick_envelope},
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{
    BackendError,
    historical::{HistoricalStationProcessing, ReferenceKind, VerifiedSession},
    scenario::ScheduledProduct,
};

mod response_status;

#[cfg(test)]
mod magnitude_natural_tests;

/// The most records one session contributes to a detection run.
///
/// Below the archive runner's own ceiling on purpose. A session that would
/// exceed it is reported as truncated rather than silently detected on a
/// prefix, because a detection count from part of a session reads exactly like
/// one from all of it.
pub const MAX_DETECTION_RECORDS: usize = 20_000;

/// One reason attached to unavailable coverage decisions, with its denominator.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct BarrierReasonCount {
    pub reason: String,
    pub count: u64,
}

/// What one detection run found, without any sample values.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DetectionRunSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub station_motion: Option<crate::station_motion::MotionRunSummary>,
    pub schema_version: &'static str,
    /// Actual explicit input selection; absent on the unchanged legacy summary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub station_processing: Option<HistoricalStationProcessing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_correction_status: Option<response_status::ResponseStatus>,
    /// Frames actually offered to StationProcessor, including unavailable ones.
    /// Pipeline emissions can include a final frame not returned by the runner.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames_consumed: Option<u64>,
    pub runner_identity: &'static str,
    /// True only when the ADR-0041 runner completed successfully.
    pub scientific_path_available: bool,
    /// Why raw viewports opened without a scientific run.
    pub scientific_path_unavailable_reason: Option<String>,
    pub records_admitted: u64,
    pub records_refused: u64,
    pub records_normalized: u64,
    /// Records the session held that this run did not read.
    ///
    /// Non-zero means the numbers below describe a prefix of the session.
    pub records_beyond_limit: u64,
    /// Records that would not normalize, by count only.
    ///
    /// Usually a channel with no StationXML epoch covering it, which is a
    /// session problem rather than a detector one.
    pub records_not_normalized: u64,
    /// Station metadata documents that would not admit, and why.
    ///
    /// The usual reason a session produces viewports and no detections. Stated
    /// rather than counted, because "no detections" and "no readable metadata"
    /// need different responses.
    pub metadata_refusals: Vec<String>,
    pub required_streams: u64,
    pub optional_streams: u64,
    /// Records from declared optional streams retained for raw viewports and
    /// deliberately excluded from the required scientific watermark.
    pub optional_records_ignored: u64,
    /// Hash of every descriptor declaration, including optional status.
    pub descriptor_registry_sha256: Option<String>,
    /// Hash of the required streams that actually drive the watermark.
    pub coverage_registry_sha256: Option<String>,
    pub configuration_sha256: String,
    pub schedule_sha256: Option<String>,
    pub windows_decided: u64,
    pub coverage_ready_windows: u64,
    pub unavailable_windows: u64,
    pub unregistered_records: u64,
    pub barrier_reasons: Vec<BarrierReasonCount>,
    pub maximum_recordization_wait_nanos: i64,
    pub maximum_component_availability_spread_nanos: u64,
    pub frames_emitted: u64,
    /// Frames carrying canonical three-component samples a detector can read.
    ///
    /// Zero with a large `frames_emitted` is the ADR-0040 result, not a fault:
    /// see this module's own documentation.
    pub frames_available: u64,
    pub candidates: u64,
    pub picks: u64,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug)]
struct RunContext {
    motion_summary: Option<crate::station_motion::MotionRunSummary>,
    station_processing: Option<HistoricalStationProcessing>,
    records_admitted: u64,
    records_refused: u64,
    records_normalized: u64,
    records_beyond_limit: u64,
    records_not_normalized: u64,
    metadata_refusals: Vec<String>,
    required_streams: u64,
    optional_streams: u64,
    optional_records_ignored: u64,
    descriptor_registry_sha256: Option<String>,
    coverage_registry_sha256: Option<String>,
    configuration_sha256: String,
}

/// The detections a session produced, and what the run itself did.
#[derive(Clone, Debug)]
pub struct DetectionRun {
    scheduled: Vec<ScheduledProduct>,
    summary: DetectionRunSummary,
    magnitude_windows: Vec<crate::station_motion::MagnitudeWaveformWindow>,
}

impl DetectionRun {
    pub(crate) fn magnitude_windows(&self) -> &[crate::station_motion::MagnitudeWaveformWindow] {
        &self.magnitude_windows
    }
    /// Products in schedule order.
    #[must_use]
    pub fn scheduled(&self) -> &[ScheduledProduct] {
        &self.scheduled
    }

    /// Transfer the original schedule after source and post-event consumers
    /// finish borrowing this run. Retained magnitude windows are then dropped.
    #[must_use]
    pub fn into_scheduled(self) -> Vec<ScheduledProduct> {
        self.scheduled
    }

    #[must_use]
    pub const fn summary(&self) -> &DetectionRunSummary {
        &self.summary
    }

    /// A raw-only session, and what prevented its scientific path.
    #[must_use]
    fn unavailable(context: RunContext, reason: String) -> Self {
        let mut motion_summary = context.motion_summary;
        if let Some(summary) = motion_summary.as_mut() {
            summary.unavailable_reason = Some(reason.clone());
        }
        Self {
            magnitude_windows: Vec::new(),
            scheduled: Vec::new(),
            summary: DetectionRunSummary {
                station_motion: motion_summary,
                schema_version: summary_schema(context.station_processing),
                station_processing: context.station_processing,
                response_correction_status: None,
                frames_consumed: context.station_processing.map(|_| 0),
                runner_identity: eew_core::COVERAGE_WATERMARK_REPLAY_IDENTITY,
                scientific_path_available: false,
                scientific_path_unavailable_reason: Some(reason),
                records_admitted: context.records_admitted,
                records_refused: context.records_refused,
                records_normalized: context.records_normalized,
                records_beyond_limit: context.records_beyond_limit,
                records_not_normalized: context.records_not_normalized,
                metadata_refusals: context.metadata_refusals,
                required_streams: context.required_streams,
                optional_streams: context.optional_streams,
                optional_records_ignored: context.optional_records_ignored,
                descriptor_registry_sha256: context.descriptor_registry_sha256,
                coverage_registry_sha256: context.coverage_registry_sha256,
                configuration_sha256: context.configuration_sha256,
                schedule_sha256: None,
                windows_decided: 0,
                coverage_ready_windows: 0,
                unavailable_windows: 0,
                unregistered_records: 0,
                barrier_reasons: Vec::new(),
                maximum_recordization_wait_nanos: 0,
                maximum_component_availability_spread_nanos: 0,
                frames_emitted: 0,
                frames_available: 0,
                candidates: 0,
                picks: 0,
                warning_capability: false,
                qualification: concat!(
                    "experimental historical scientific replay only; no detector selection, ",
                    "warning capability, live latency, or operational qualification",
                ),
            },
        }
    }
}

// Private source inputs have a deliberately narrower contract than the public
// complete schedule. Motion remains in the retained schedule for its consumers.
pub(crate) trait SourceDetections {
    fn summary(&self) -> &DetectionRunSummary;
    fn source_products(&self) -> &[ScheduledProduct];
    fn magnitude_windows(&self) -> &[crate::station_motion::MagnitudeWaveformWindow];
}

impl SourceDetections for DetectionRun {
    fn summary(&self) -> &DetectionRunSummary {
        &self.summary
    }
    fn source_products(&self) -> &[ScheduledProduct] {
        &self.scheduled
    }
    fn magnitude_windows(&self) -> &[crate::station_motion::MagnitudeWaveformWindow] {
        DetectionRun::magnitude_windows(self)
    }
}

pub(crate) struct PreparedDetection<S> {
    scheduled: S,
    summary: DetectionRunSummary,
    magnitude_windows: Vec<crate::station_motion::MagnitudeWaveformWindow>,
}

impl PreparedDetection<crate::replay_schedule::RetainedSchedule> {
    pub(crate) fn schedule_view(&self) -> crate::replay_schedule::ScheduleView<'_> {
        crate::replay_schedule::PreparationSchedule::view(&self.scheduled)
    }
    pub(crate) fn release_source_inputs(&mut self) {
        self.scheduled.release_source_inputs();
        self.magnitude_windows = Vec::new();
    }
}

impl<S> PreparedDetection<S> {
    pub(crate) fn summary(&self) -> &DetectionRunSummary {
        &self.summary
    }
    pub(crate) fn into_schedule(self) -> S {
        self.scheduled
    }
    fn unavailable(context: RunContext, reason: String) -> Self
    where
        S: Default,
    {
        let original = DetectionRun::unavailable(context, reason);
        Self {
            scheduled: S::default(),
            summary: original.summary,
            magnitude_windows: original.magnitude_windows,
        }
    }
}

impl SourceDetections for PreparedDetection<crate::replay_schedule::RetainedSchedule> {
    fn summary(&self) -> &DetectionRunSummary {
        &self.summary
    }
    fn source_products(&self) -> &[ScheduledProduct] {
        self.scheduled.source_products()
    }
    fn magnitude_windows(&self) -> &[crate::station_motion::MagnitudeWaveformWindow] {
        &self.magnitude_windows
    }
}

/// What a session's station metadata yielded.
#[derive(Clone, Debug, Default)]
pub struct SessionMetadata {
    pub snapshots: Vec<AdmittedStationXmlSnapshot>,
    /// Documents that would not admit, and why.
    ///
    /// Counted and described rather than fatal. A session whose metadata cannot
    /// be read still has counts to draw, and refusing to open it would turn
    /// "this session has no detections" into "this session does not exist" --
    /// which is a much larger claim, and the wrong one.
    pub refusals: Vec<String>,
}

/// Admits the StationXML a verified session carries.
///
/// Takes the bytes, so it must run before the waveform read takes the rest.
///
/// # Errors
///
/// Returns [`BackendError`] only when a file's verified bytes are already gone,
/// which is a fault in the caller's ordering rather than in the session.
pub fn admit_session_metadata(
    session: &mut VerifiedSession,
) -> Result<SessionMetadata, BackendError> {
    let descriptor = session.descriptor().clone();
    let mut metadata = SessionMetadata::default();
    let profile = descriptor
        .metadata_parser_identity
        .as_deref()
        .map(eew_ingest::StationXmlAdmissionProfile::from_parser_identity)
        .transpose()
        .map_err(|error| BackendError::HistoricalSessionInvalid {
            reason: error.to_string(),
        })?
        .unwrap_or_default();
    // No declared retrieval URL means no provenance, and metadata admitted
    // without provenance is metadata whose origin nobody can check. The bytes
    // are still taken, so the viewport read's own accounting is unchanged.
    if descriptor.metadata_source_url.is_none()
        && descriptor
            .files
            .iter()
            .all(|file| file.metadata_source_url.is_none())
    {
        for file in session.files_mut() {
            if file.reference.kind == ReferenceKind::StationMetadata {
                let _ = file.take_verified_bytes();
            }
        }
        metadata
            .refusals
            .push("the session declares no metadata source URL".to_owned());
        return Ok(metadata);
    }
    let mut metadata_index = 0_usize;
    for file in session.files_mut() {
        if file.reference.kind != ReferenceKind::StationMetadata {
            continue;
        }
        let reference = format!("station metadata reference {metadata_index}");
        metadata_index = metadata_index.saturating_add(1);
        let bytes =
            file.take_verified_bytes()
                .ok_or_else(|| BackendError::VerifiedBytesConsumed {
                    path: reference.clone(),
                })?;
        let Some(source_url) = file
            .reference
            .metadata_source_url
            .as_ref()
            .or(descriptor.metadata_source_url.as_ref())
        else {
            metadata
                .refusals
                .push(format!("{reference} declares no metadata source URL"));
            continue;
        };
        let provenance = StationXmlSnapshotProvenance::new(
            eew_domain::ProviderId::new(descriptor.provider.as_str()).map_err(|error| {
                BackendError::HistoricalSessionInvalid {
                    reason: error.to_string(),
                }
            })?,
            eew_domain::EndpointId::new(descriptor.endpoint.as_str()).map_err(|error| {
                BackendError::HistoricalSessionInvalid {
                    reason: error.to_string(),
                }
            })?,
            // The session is the acquisition, so its identity is the transport
            // session every snapshot it carries was retrieved under.
            eew_domain::TransportSessionId::new(format!("SESSION:{}", descriptor.session_id))
                .map_err(|error| BackendError::HistoricalSessionInvalid {
                    reason: error.to_string(),
                })?,
            eew_domain::ServerReceiptTimestamp::new(
                eew_domain::UtcTimestamp::from_unix_nanos(descriptor.start_unix_nanos).map_err(
                    |error| BackendError::HistoricalSessionInvalid {
                        reason: error.to_string(),
                    },
                )?,
            ),
            source_url.as_str(),
        );
        let provenance = match provenance {
            Ok(provenance) => provenance.with_admission_profile(profile),
            Err(error) => {
                metadata.refusals.push(format!("{reference}: {error}"));
                continue;
            }
        };
        match admit_stationxml(&bytes, provenance, StationXmlLimits::default()) {
            Ok(snapshot) => metadata.snapshots.push(snapshot),
            Err(error) => metadata.refusals.push(format!("{reference}: {error}")),
        }
    }
    Ok(metadata)
}

/// Runs detection over one verified session's records.
///
/// `records` are the session's normalized waveform records, in any order: the
/// archive plan sorts them by complete-record end, so delivery order cannot
/// reach the science.
///
/// # Errors
///
/// Returns [`BackendError`] when the plan or the run fails. An empty input is
/// not an error: a session with nothing detectable produces nothing.
pub fn run(
    producer: &ProducerIdentity,
    session_origin: ProtocolTimestamp,
    descriptor: &crate::historical::HistoricalSession,
    archive: &crate::archive::ArchiveRead,
) -> Result<DetectionRun, BackendError> {
    run_with_frame_observer(producer, session_origin, descriptor, archive, |_frame| {})
}

/// Observes exact consumed physical frames for bounded local development
/// reference checks. This publishes no sample values and changes no producer.
pub fn run_with_frame_observer(
    producer: &ProducerIdentity,
    session_origin: ProtocolTimestamp,
    descriptor: &crate::historical::HistoricalSession,
    archive: &crate::archive::ArchiveRead,
    observe_frame: impl FnMut(&eew_core::DetectorInputFrame),
) -> Result<DetectionRun, BackendError> {
    run_cancellable(
        producer,
        session_origin,
        descriptor,
        archive,
        observe_frame,
        &|| false,
    )
}

pub(crate) fn run_cancellable(
    producer: &ProducerIdentity,
    session_origin: ProtocolTimestamp,
    descriptor: &crate::historical::HistoricalSession,
    archive: &crate::archive::ArchiveRead,
    observe_frame: impl FnMut(&eew_core::DetectorInputFrame),
    cancelled: &dyn Fn() -> bool,
) -> Result<DetectionRun, BackendError> {
    let run = run_into::<Vec<ScheduledProduct>>(
        producer,
        session_origin,
        descriptor,
        archive,
        observe_frame,
        cancelled,
    )?;
    Ok(DetectionRun {
        scheduled: run.scheduled,
        summary: run.summary,
        magnitude_windows: run.magnitude_windows,
    })
}

pub(crate) fn run_prepared(
    producer: &ProducerIdentity,
    session_origin: ProtocolTimestamp,
    descriptor: &crate::historical::HistoricalSession,
    archive: &crate::archive::ArchiveRead,
    cancelled: &dyn Fn() -> bool,
) -> Result<PreparedDetection<crate::replay_schedule::RetainedSchedule>, BackendError> {
    run_into(
        producer,
        session_origin,
        descriptor,
        archive,
        |_| {},
        cancelled,
    )
}

fn run_into<S: crate::replay_schedule::PreparationSchedule>(
    producer: &ProducerIdentity,
    session_origin: ProtocolTimestamp,
    descriptor: &crate::historical::HistoricalSession,
    archive: &crate::archive::ArchiveRead,
    mut observe_frame: impl FnMut(&eew_core::DetectorInputFrame),
    cancelled: &dyn Fn() -> bool,
) -> Result<PreparedDetection<S>, BackendError> {
    crate::preparation::checkpoint(cancelled)?;
    let records: Vec<Arc<NormalizedWaveformRecord>> = archive.normalized().to_vec();
    let records_admitted = u64::try_from(archive.records_read()).unwrap_or(u64::MAX);
    let records_refused = u64::try_from(archive.refused_count()).unwrap_or(u64::MAX);
    let records_beyond_limit = archive.records_beyond_detection_limit();
    let records_not_normalized = archive.records_not_normalized();
    let record_window_limit = descriptor.component_windows_per_record().map_err(|error| {
        BackendError::HistoricalSessionInvalid {
            reason: error.to_string(),
        }
    })?;
    let config = detector_input_config(descriptor.station_processing, record_window_limit)?;
    let primary_pipeline = hash_configuration(&config)?;
    let laf_pdr_joint =
        descriptor.station_processing == Some(HistoricalStationProcessing::LafPdrJointDevelopment);
    let joint_pdr_pipeline = laf_pdr_joint
        .then(|| {
            hash_configuration(&config.with_response_correction_profile(
                eew_core::ResponseCorrectionProfile::PdrFixedDevelopment,
            ))
        })
        .transpose()?;
    let configuration_sha256 = joint_pdr_pipeline.as_ref().map_or_else(
        || primary_pipeline.clone(),
        |pdr_pipeline| {
            let mut hash = Sha256::new();
            hash.update(b"eew-historical-laf-pdr-joint-pipelines/1\0");
            hash.update(primary_pipeline.as_bytes());
            hash.update(pdr_pipeline.as_bytes());
            eew_domain::ContentHash::from_bytes(hash.finalize().into()).to_hex()
        },
    );
    let motion_summary = descriptor
        .station_motion_development
        .as_ref()
        .map(|motion| {
            crate::station_motion::MotionRunSummary::unavailable(
                motion,
                &configuration_sha256,
                "not run".to_owned(),
            )
        })
        .transpose()?;
    let records_normalized = u64::try_from(records.len()).unwrap_or(u64::MAX);
    let mut context = RunContext {
        motion_summary,
        station_processing: descriptor.station_processing,
        records_admitted,
        records_refused,
        records_normalized,
        records_beyond_limit,
        records_not_normalized,
        metadata_refusals: archive.metadata_refusals().to_vec(),
        required_streams: 0,
        optional_streams: 0,
        optional_records_ignored: 0,
        descriptor_registry_sha256: None,
        coverage_registry_sha256: None,
        configuration_sha256,
    };
    let prepared = match descriptor.prepare_expected_stream_registry() {
        Ok(prepared) => prepared,
        Err(error) => return Ok(PreparedDetection::unavailable(context, error.to_string())),
    };
    context.required_streams = u64::try_from(prepared.required_streams).unwrap_or(u64::MAX);
    context.optional_streams = u64::try_from(prepared.optional_streams).unwrap_or(u64::MAX);
    context.descriptor_registry_sha256 = Some(prepared.descriptor_registry_sha256.clone());
    context.coverage_registry_sha256 = Some(prepared.registry.summary().registry_sha256.clone());
    if let Err(reason) = validate_declared_geometry(&prepared, &records) {
        return Ok(PreparedDetection::unavailable(context, reason));
    }
    if records_beyond_limit != 0 {
        return Ok(PreparedDetection::unavailable(
            context,
            concat!(
                "the session exceeded the bounded scientific record limit; ",
                "prefix execution is prohibited"
            )
            .to_owned(),
        ));
    }
    if records.is_empty() {
        return Ok(PreparedDetection::unavailable(
            context,
            "the session contained no normalized scientific records".to_owned(),
        ));
    }
    let limits = CausalArchiveReplayLimits::default();
    let mut owned = Vec::with_capacity(records.len());
    for record in records {
        crate::preparation::checkpoint(cancelled)?;
        if normalized_identity(&record)
            .is_some_and(|identity| prepared.optional_identities.contains(&identity))
        {
            context.optional_records_ignored = context.optional_records_ignored.saturating_add(1);
        } else {
            owned.push((*record).clone());
        }
    }
    if owned.is_empty() {
        return Ok(PreparedDetection::unavailable(
            context,
            "the session contained no normalized required-stream records".to_owned(),
        ));
    }
    let plan = plan_causal_archive_replay(owned, limits).map_err(|error| {
        BackendError::HistoricalSessionInvalid {
            reason: format!("the session's records could not be planned: {error}"),
        }
    })?;
    let schedule_sha256 = plan.summary().schedule_sha256.clone();
    let pdr_fixed =
        descriptor.station_processing == Some(HistoricalStationProcessing::PdrFixedDevelopment);
    let result = if pdr_fixed || laf_pdr_joint {
        let coefficients = archive.pdr_response().cloned().ok_or_else(|| {
            BackendError::HistoricalSessionInvalid {
                reason: "the verified PDR response coefficients are unavailable".to_owned(),
            }
        })?;
        let run = if laf_pdr_joint {
            run_coverage_watermark_replay_cancellable_with_laf_pdr_response
        } else {
            run_coverage_watermark_replay_cancellable_with_pdr_response
        };
        run(
            plan,
            prepared.registry,
            config,
            limits,
            coefficients,
            cancelled,
        )
    } else {
        run_coverage_watermark_replay_cancellable(
            plan,
            prepared.registry,
            config,
            limits,
            cancelled,
        )
    }
    .map_err(|error| BackendError::HistoricalSessionInvalid {
        reason: format!("the session's records could not be replayed: {error}"),
    })?;

    let mut processor = (!pdr_fixed)
        .then(|| StationProcessor::new(StationProcessorConfig::unselected(), build_detector))
        .transpose()
        .map_err(station_failed)?;
    let mut scheduled = S::default();
    let mut motion = crate::station_motion::Publisher::new(
        producer,
        descriptor,
        archive,
        &context.configuration_sha256,
        &primary_pipeline,
        joint_pdr_pipeline.as_deref(),
    )?;
    let mut candidates = 0_u64;
    let mut picks = 0_u64;
    let session_start_nanos = session_origin.utc().unix_nanos();
    let replay = result.summary().clone();
    let frames_consumed = result.frames().len();
    let mut response_correction_status = context
        .station_processing
        .map(|_| response_status::ResponseStatus::default());
    for frame in result.into_frames() {
        crate::preparation::checkpoint(cancelled)?;
        observe_frame(&frame);
        if let Some(status) = &mut response_correction_status {
            status.observe(&frame);
        }
        if let Some(publisher) = motion.as_mut() {
            scheduled.extend_products(publisher.observe(&frame)?, cancelled)?;
        }
        let Some(processor) = &mut processor else {
            continue;
        };
        if laf_pdr_joint
            && eew_core::ResponseCorrectionProfile::is_registered_pdr_fixed_group(
                &frame.component_window().summary().group,
            )
        {
            continue;
        }
        let created_utc = frame.summary().processing_completed_at_utc;
        let scheduled_at_ns = offset_ns(session_start_nanos, created_utc.unix_nanos());
        // Historical replay has no measured wall-runtime station latency. Its
        // deterministic clock is placed exactly at the validated frame-ready
        // boundary, in the same replay-monotonic domain, so zero handoff and
        // compute are explicit rather than fabricated from host elapsed time.
        let clock = eew_core::ManualClock::new(
            eew_domain::ServerReceiptTimestamp::new(created_utc),
            frame.summary().processing_completed_at_monotonic,
        );
        let outcome = processor.observe(&frame, &clock).map_err(station_failed)?;
        for candidate in outcome.candidates() {
            candidates = candidates.saturating_add(1);
            scheduled.push_product(ScheduledProduct {
                at_ns: scheduled_at_ns,
                operation: Operation::Upsert,
                envelope: candidate_envelope(
                    producer,
                    protocol_instant(created_utc)?,
                    Revision::new(1).map_err(|error| BackendError::HistoricalSessionInvalid {
                        reason: error.to_string(),
                    })?,
                    candidate,
                )
                .map_err(station_failed)?,
            })?;
        }
        for pick in outcome.picks() {
            picks = picks.saturating_add(1);
            scheduled.push_product(ScheduledProduct {
                at_ns: scheduled_at_ns,
                operation: Operation::Upsert,
                envelope: pick_envelope(
                    producer,
                    protocol_instant(created_utc)?,
                    Revision::new(1).map_err(|error| BackendError::HistoricalSessionInvalid {
                        reason: error.to_string(),
                    })?,
                    pick,
                )
                .map_err(station_failed)?,
            })?;
        }
    }
    drop(processor);
    if let Some(publisher) = motion.as_mut() {
        scheduled.extend_products(publisher.finish()?, cancelled)?;
    }
    // Event-time order, so a replay releases them in the order they happened
    // rather than in the order the frames were processed.
    scheduled.sort_products();

    let statistics = replay.pipeline_statistics.clone();
    let maximum_recordization_wait_nanos = replay
        .groups
        .iter()
        .map(|group| group.maximum_recordization_wait_nanos)
        .max()
        .unwrap_or(0);
    let maximum_component_availability_spread_nanos = replay
        .groups
        .iter()
        .map(|group| group.maximum_component_availability_spread_nanos)
        .max()
        .unwrap_or(0);
    let mut magnitude_windows = motion
        .as_mut()
        .map(|publisher| std::mem::take(&mut publisher.magnitude_windows))
        .unwrap_or_default();
    magnitude_windows.sort_by_key(|window| (window.at_ns, window.instrument_group));
    let mut motion_summary = motion.map(|publisher| publisher.summary);
    let (nowcast_products, nowcast_summary) =
        crate::nowcast::run(producer, descriptor, scheduled.view(), cancelled)?;
    scheduled.extend_products(nowcast_products, cancelled)?;
    scheduled.sort_products();
    if let Some(summary) = motion_summary.as_mut()
        && summary.direct_nowcast.is_some()
    {
        summary.direct_nowcast = Some(nowcast_summary);
    }
    Ok(PreparedDetection {
        magnitude_windows,
        scheduled,
        summary: DetectionRunSummary {
            station_motion: motion_summary,
            schema_version: summary_schema(context.station_processing),
            station_processing: context.station_processing,
            response_correction_status,
            frames_consumed: context
                .station_processing
                .map(|_| u64::try_from(frames_consumed).unwrap_or(u64::MAX)),
            runner_identity: eew_core::COVERAGE_WATERMARK_REPLAY_IDENTITY,
            scientific_path_available: true,
            scientific_path_unavailable_reason: None,
            records_admitted: context.records_admitted,
            records_refused: context.records_refused,
            records_normalized: context.records_normalized,
            records_beyond_limit: context.records_beyond_limit,
            records_not_normalized: context.records_not_normalized,
            metadata_refusals: context.metadata_refusals,
            required_streams: context.required_streams,
            optional_streams: context.optional_streams,
            optional_records_ignored: context.optional_records_ignored,
            descriptor_registry_sha256: context.descriptor_registry_sha256,
            coverage_registry_sha256: context.coverage_registry_sha256,
            configuration_sha256: context.configuration_sha256,
            schedule_sha256: Some(schedule_sha256),
            windows_decided: replay.decided_windows,
            coverage_ready_windows: replay.coverage_ready_windows,
            unavailable_windows: replay.unavailable_windows,
            unregistered_records: replay.unregistered_records,
            barrier_reasons: replay
                .barrier_reasons
                .iter()
                .map(|reason| BarrierReasonCount {
                    reason: reason.reason.clone(),
                    count: reason.count,
                })
                .collect(),
            maximum_recordization_wait_nanos,
            maximum_component_availability_spread_nanos,
            frames_emitted: statistics.emitted_frames,
            frames_available: statistics.available_frames,
            candidates,
            picks,
            warning_capability: false,
            qualification: if pdr_fixed {
                "Experimental historical station motion. Detection disabled. Warning capability disabled."
            } else if laf_pdr_joint {
                "Experimental historical LAF/PDR station motion with the unselected LAF detector only. Warning capability disabled."
            } else {
                concat!(
                    "experimental historical scientific replay only; no detector selection, ",
                    "warning capability, live latency, or operational qualification",
                )
            },
        },
    })
}

fn normalized_identity(
    record: &NormalizedWaveformRecord,
) -> Option<eew_core::ExpectedStreamIdentity> {
    let source = record.admitted_miniseed().source();
    eew_core::ExpectedStreamIdentity::new(
        source.network(),
        source.station(),
        source.location(),
        source.channel(),
    )
    .ok()
}

fn validate_declared_geometry(
    prepared: &crate::historical::PreparedExpectedStreamRegistry,
    records: &[Arc<NormalizedWaveformRecord>],
) -> Result<(), String> {
    for record in records {
        let Some(identity) = normalized_identity(record) else {
            continue;
        };
        let Some(expected) = prepared.declared_streams.get(&identity) else {
            continue;
        };
        // A basis mismatch belongs to the ADR-0041 typed barrier path. Only a
        // record on the exact declared snapshot/epoch can validate the role.
        if record.metadata().snapshot().raw_sha256() != expected.metadata_snapshot_sha256
            || record.metadata().epoch().epoch_sha256().to_hex() != expected.metadata_epoch_id
        {
            continue;
        }
        let class =
            eew_core::classify_component_orientation(record.metadata().epoch().dip_degrees());
        let compatible = matches!(
            (expected.role, class),
            (
                eew_core::ComponentRole::Vertical,
                eew_core::ComponentOrientationClass::Vertical
            ) | (
                eew_core::ComponentRole::NorthHorizontal | eew_core::ComponentRole::EastHorizontal,
                eew_core::ComponentOrientationClass::Horizontal
            )
        );
        if !compatible {
            return Err(format!(
                "expected stream {} declares role {}, but its exact metadata epoch is {class:?}",
                identity.fdsn(),
                expected.role.as_str(),
            ));
        }
    }
    Ok(())
}

fn hash_configuration(
    config: &eew_core::DetectorInputPipelineConfig,
) -> Result<String, BackendError> {
    let bytes =
        serde_json::to_vec(config).map_err(|error| BackendError::HistoricalSessionInvalid {
            reason: format!("the detector-input configuration could not be serialized: {error}"),
        })?;
    let mut hasher = Sha256::new();
    hasher.update(b"eew-backend-historical-detector-input-configuration-v1\0");
    hasher.update(bytes);
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// The origin every session's archive records are read under.
#[must_use]
pub fn origin_for(
    descriptor: &crate::historical::HistoricalSession,
    object_key: &str,
) -> ArchiveOrigin {
    ArchiveOrigin {
        provider: descriptor.provider.clone(),
        endpoint: descriptor.endpoint.clone(),
        object_key: object_key.to_owned(),
        // The session identity is the authorization this replay runs under.
        receipt_sha256: descriptor.session_id.clone(),
    }
}

/// The miniSEED limits a session's records are admitted under.
#[must_use]
pub fn miniseed_limits() -> MiniSeedLimits {
    MiniSeedLimits::default()
}

pub(crate) fn build_detector(rate_hz: f64) -> Result<StaLtaDetector, StationError> {
    StaLtaDetector::new(StaLtaConfig::unselected(), rate_hz).map_err(|error| {
        StationError::UnusableDetector {
            rate_hz,
            detail: error.to_string(),
        }
    })
}

fn station_failed(error: StationError) -> BackendError {
    BackendError::HistoricalSessionInvalid {
        reason: format!("station processing failed: {error}"),
    }
}

fn protocol_instant(instant: eew_domain::UtcTimestamp) -> Result<ProtocolTimestamp, BackendError> {
    Ok(ProtocolTimestamp::from_utc(instant))
}

/// Where an instant falls in the replay, clamped at the session start.
///
/// A product whose instant precedes the session start would otherwise wrap to a
/// huge offset and never be released.
fn offset_ns(session_start_nanos: i64, instant_nanos: i64) -> u64 {
    u64::try_from(instant_nanos.saturating_sub(session_start_nanos)).unwrap_or(0)
}

fn summary_schema(selection: Option<HistoricalStationProcessing>) -> &'static str {
    if selection.is_some() {
        "eew.detection-run.summary/3"
    } else {
        "eew.detection-run.summary/2"
    }
}

pub(crate) fn detector_input_config(
    selection: Option<HistoricalStationProcessing>,
    maximum_windows_per_record: usize,
) -> Result<eew_core::DetectorInputPipelineConfig, BackendError> {
    let invalid = |error: &dyn std::fmt::Display| BackendError::HistoricalSessionInvalid {
        reason: format!("the detector-input configuration is unusable: {error}"),
    };
    // Explicit profiles use the same bounded assembly configuration as the admitted
    // physical development consumer. Released sessions keep their old limits.
    let (maximum_pending_records, maximum_pending_windows) = if selection.is_some() {
        (512, 2_048)
    } else {
        (64, 256)
    };
    let config = eew_core::DetectorInputPipelineConfig::new(
        eew_core::ComponentAssemblyConfig::new(
            eew_core::DEFAULT_COMPONENT_REORDER_WINDOW_NANOS,
            maximum_pending_records,
            maximum_pending_windows,
            maximum_windows_per_record,
            32,
            128,
            512,
        )
        .map_err(|error| invalid(&error))?,
        eew_core::WaveformHealthConfig::default(),
        eew_core::CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 64, 4_096)
            .map_err(|error| invalid(&error))?,
        eew_core::CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)
            .map_err(|error| invalid(&error))?,
        eew_core::CanonicalOrientationConfig::bounded(),
        eew_core::ComponentCoherenceConfig::new(2, 32, 32, 4_096)
            .map_err(|error| invalid(&error))?,
    );
    let profile = match selection {
        None => return Ok(config),
        Some(HistoricalStationProcessing::CompensatedAnchorV5Development) => {
            eew_core::ResponseCorrectionProfile::CompensatedAnchorV5
        }
        Some(
            HistoricalStationProcessing::NyquistRegularizedV6Development
            | HistoricalStationProcessing::LafPdrJointDevelopment,
        ) => eew_core::ResponseCorrectionProfile::NyquistRegularizedV6,
        Some(HistoricalStationProcessing::RpvPhaseSlopeDevelopment) => {
            eew_core::ResponseCorrectionProfile::RpvPhaseSlopeDevelopment
        }
        Some(HistoricalStationProcessing::PdrFixedDevelopment) => {
            eew_core::ResponseCorrectionProfile::PdrFixedDevelopment
        }
    };
    Ok(config.with_response_correction_profile(profile))
}
