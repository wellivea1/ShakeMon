//! Detections from a verified historical session.
//!
//! The backend has always read a session's waveform objects for the viewport
//! service, which draws raw counts. It verified the session's StationXML and
//! then discarded it, because nothing downstream needed it — which is why the
//! console could show a healthy station whose detector path had never run.
//!
//! This is that path. The session's own StationXML is admitted, its records are
//! normalized against it, the registered ADR-0040 archive runner produces
//! detector-input frames, and [`eew_station::StationProcessor`] turns those
//! into candidates and picks. Each one becomes a product scheduled at its own
//! instant, so replaying the session releases detections where they happened
//! rather than all at once when it opens.
//!
//! ## What the counts are for
//!
//! [`DetectionRun::summary`] reports frames emitted and frames available. On a
//! real archive slice those numbers are frequently 2,742 and **zero**: archive
//! records are whole-record objects whose ends have nothing to do with each
//! other, and the ADR-0040 component deadline is 250 ms. A console that showed
//! no detections without saying that would look like a console whose detector
//! found nothing, which is a different claim entirely.
//!
//! ADR-0041's coverage-watermark runner is the successor that answers the
//! question this one cannot. It requires an expected-stream registry naming
//! each stream's component role, and a session descriptor does not declare
//! roles — so wiring it here needs a descriptor change first, and deriving the
//! role from the channel suffix is exactly what ADR-0041 decision 3 forbids.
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
    run_causal_archive_detector_input_replay,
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

use crate::{
    BackendError,
    historical::{ReferenceKind, VerifiedSession},
    scenario::ScheduledProduct,
};

/// The most records one session contributes to a detection run.
///
/// Below the archive runner's own ceiling on purpose. A session that would
/// exceed it is reported as truncated rather than silently detected on a
/// prefix, because a detection count from part of a session reads exactly like
/// one from all of it.
pub const MAX_DETECTION_RECORDS: usize = 20_000;

/// What one detection run found, without any sample values.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DetectionRunSummary {
    pub schema_version: &'static str,
    pub runner_identity: &'static str,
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
    pub frames_emitted: u64,
    /// Frames carrying canonical three-component samples a detector can read.
    ///
    /// Zero with a large `frames_emitted` is the ADR-0040 result, not a fault:
    /// see this module's own documentation.
    pub frames_available: u64,
    pub candidates: u64,
    pub picks: u64,
}

/// The detections a session produced, and what the run itself did.
#[derive(Clone, Debug)]
pub struct DetectionRun {
    scheduled: Vec<ScheduledProduct>,
    summary: DetectionRunSummary,
}

impl DetectionRun {
    /// Products in schedule order.
    #[must_use]
    pub fn scheduled(&self) -> &[ScheduledProduct] {
        &self.scheduled
    }

    #[must_use]
    pub const fn summary(&self) -> &DetectionRunSummary {
        &self.summary
    }

    /// An empty run, and what explains it.
    #[must_use]
    pub fn empty(reason_records: u64, metadata_refusals: Vec<String>) -> Self {
        Self {
            scheduled: Vec::new(),
            summary: DetectionRunSummary {
                schema_version: "eew.detection-run.summary/1",
                runner_identity: eew_core::CAUSAL_ARCHIVE_REPLAY_IDENTITY,
                records_normalized: 0,
                records_beyond_limit: 0,
                records_not_normalized: reason_records,
                metadata_refusals,
                frames_emitted: 0,
                frames_available: 0,
                candidates: 0,
                picks: 0,
            },
        }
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
    // No declared retrieval URL means no provenance, and metadata admitted
    // without provenance is metadata whose origin nobody can check. The bytes
    // are still taken, so the viewport read's own accounting is unchanged.
    let Some(source_url) = descriptor.metadata_source_url.clone() else {
        for file in session.files_mut() {
            if file.reference.kind == ReferenceKind::StationMetadata {
                let _ = file.take_verified_bytes();
            }
        }
        metadata
            .refusals
            .push("the session declares no metadata source URL".to_owned());
        return Ok(metadata);
    };
    for file in session.files_mut() {
        if file.reference.kind != ReferenceKind::StationMetadata {
            continue;
        }
        let bytes =
            file.take_verified_bytes()
                .ok_or_else(|| BackendError::VerifiedBytesConsumed {
                    path: file.reference.path.display().to_string(),
                })?;
        let path = file.reference.path.display().to_string();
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
            Ok(provenance) => provenance,
            Err(error) => {
                metadata.refusals.push(format!("{path}: {error}"));
                continue;
            }
        };
        match admit_stationxml(&bytes, provenance, StationXmlLimits::default()) {
            Ok(snapshot) => metadata.snapshots.push(snapshot),
            Err(error) => metadata.refusals.push(format!("{path}: {error}")),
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
    records: Vec<Arc<NormalizedWaveformRecord>>,
    records_beyond_limit: u64,
    records_not_normalized: u64,
    metadata_refusals: Vec<String>,
) -> Result<DetectionRun, BackendError> {
    if records.is_empty() {
        let mut run = DetectionRun::empty(records_not_normalized, metadata_refusals);
        run.summary.records_beyond_limit = records_beyond_limit;
        return Ok(run);
    }
    let records_normalized = u64::try_from(records.len()).unwrap_or(u64::MAX);
    let limits = CausalArchiveReplayLimits::default();
    let owned: Vec<NormalizedWaveformRecord> = records
        .into_iter()
        .map(|record| (*record).clone())
        .collect();
    let plan = plan_causal_archive_replay(owned, limits).map_err(|error| {
        BackendError::HistoricalSessionInvalid {
            reason: format!("the session's records could not be planned: {error}"),
        }
    })?;
    let result = run_causal_archive_detector_input_replay(plan, detector_input_config()?).map_err(
        |error| BackendError::HistoricalSessionInvalid {
            reason: format!("the session's records could not be replayed: {error}"),
        },
    )?;

    let mut processor = StationProcessor::new(StationProcessorConfig::unselected(), build_detector)
        .map_err(station_failed)?;
    let clock = eew_core::ManualClock::new(
        eew_domain::ServerReceiptTimestamp::new(session_origin.utc()),
        eew_domain::MonotonicTimestamp::from_nanos(0),
    );

    let mut scheduled = Vec::new();
    let mut candidates = 0_u64;
    let mut picks = 0_u64;
    let session_start_nanos = session_origin.utc().unix_nanos();
    for frame in result.frames() {
        let outcome = processor.observe(frame, &clock).map_err(station_failed)?;
        for candidate in outcome.candidates() {
            candidates = candidates.saturating_add(1);
            scheduled.push(ScheduledProduct {
                at_ns: offset_ns(
                    session_start_nanos,
                    candidate.first_crossing_utc.unix_nanos(),
                ),
                operation: Operation::Upsert,
                envelope: candidate_envelope(
                    producer,
                    protocol_instant(candidate.first_crossing_utc)?,
                    Revision::new(1).map_err(|error| BackendError::HistoricalSessionInvalid {
                        reason: error.to_string(),
                    })?,
                    candidate,
                )
                .map_err(station_failed)?,
            });
        }
        for pick in outcome.picks() {
            picks = picks.saturating_add(1);
            scheduled.push(ScheduledProduct {
                at_ns: offset_ns(session_start_nanos, pick.onset_utc.unix_nanos()),
                operation: Operation::Upsert,
                envelope: pick_envelope(
                    producer,
                    protocol_instant(pick.onset_utc)?,
                    Revision::new(1).map_err(|error| BackendError::HistoricalSessionInvalid {
                        reason: error.to_string(),
                    })?,
                    pick,
                )
                .map_err(station_failed)?,
            });
        }
    }
    // Event-time order, so a replay releases them in the order they happened
    // rather than in the order the frames were processed.
    scheduled.sort_by_key(|product| product.at_ns);

    let statistics = result.summary().pipeline_statistics.clone();
    Ok(DetectionRun {
        scheduled,
        summary: DetectionRunSummary {
            schema_version: "eew.detection-run.summary/1",
            runner_identity: eew_core::CAUSAL_ARCHIVE_REPLAY_IDENTITY,
            records_normalized,
            records_beyond_limit,
            records_not_normalized,
            metadata_refusals,
            frames_emitted: statistics.emitted_frames,
            frames_available: statistics.available_frames,
            candidates,
            picks,
        },
    })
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

fn build_detector(rate_hz: f64) -> Result<StaLtaDetector, StationError> {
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

fn detector_input_config() -> Result<eew_core::DetectorInputPipelineConfig, BackendError> {
    let invalid = |error: &dyn std::fmt::Display| BackendError::HistoricalSessionInvalid {
        reason: format!("the detector-input configuration is unusable: {error}"),
    };
    Ok(eew_core::DetectorInputPipelineConfig::new(
        eew_core::ComponentAssemblyConfig::new(
            eew_core::DEFAULT_COMPONENT_REORDER_WINDOW_NANOS,
            64,
            256,
            64,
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
    ))
}
