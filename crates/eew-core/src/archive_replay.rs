//! Bounded causal execution of finite historical archive records.
//!
//! Archive records have no captured receipt clock. The archive-ingest seam
//! therefore stamps each record's decoded end-exclusive instant as the
//! earliest conservative event-time boundary at which the complete record can
//! exist, while fixing its evidence class to historical scientific replay.
//! This module turns that boundary into one deterministic, monotonic execution
//! schedule for the production detector-input pipeline. It does not model
//! transport latency and cannot produce a warning-time claim.

use std::{cmp::Ordering, collections::BTreeSet, sync::Arc};

use eew_domain::{
    ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp,
    UtcTimestamp,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    Clock, ClockError, ComponentGroupKey, DetectorInputFrame, DetectorInputPipeline,
    DetectorInputPipelineConfig, DetectorInputPipelineError, DetectorInputPipelineStatistics,
    ManualClock, NormalizedWaveformRecord,
};

/// Stable identity for complete-record archive execution.
pub const CAUSAL_ARCHIVE_REPLAY_IDENTITY: &str = "eew-core/causal-archive-detector-input-replay/1";
/// Total ordering used before historical detector-input execution.
pub const CAUSAL_ARCHIVE_REPLAY_ORDERING_IDENTITY: &str =
    "eew.archive-replay.order/end-identity-v1";
/// Exact UTC-to-monotonic mapping used by the historical runner.
pub const CAUSAL_ARCHIVE_REPLAY_CLOCK_IDENTITY: &str = "eew.archive-replay.clock/end-offset-v1";
/// Value-free result schema emitted by the runner.
pub const CAUSAL_ARCHIVE_REPLAY_SUMMARY_SCHEMA: &str =
    "eew.causal-archive-detector-input-replay.summary/1";

/// Compiled hard ceiling on records in one historical execution.
pub const MAX_CAUSAL_ARCHIVE_REPLAY_RECORDS: usize = 100_000;
/// Compiled hard ceiling on complete-record availability span: seven days.
pub const MAX_CAUSAL_ARCHIVE_REPLAY_SPAN_NANOS: u64 = 7 * 24 * 60 * 60 * 1_000_000_000;
/// Compiled hard ceiling on retained detector-input frames.
pub const MAX_CAUSAL_ARCHIVE_REPLAY_OUTPUT_FRAMES: usize = 200_000;

const DEFAULT_MAX_RECORDS: usize = 10_000;
const DEFAULT_MAX_SPAN_NANOS: u64 = 60 * 60 * 1_000_000_000;
const DEFAULT_MAX_OUTPUT_FRAMES: usize = 100_000;

/// Explicit input, time, and output bounds for one finite archive execution.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct CausalArchiveReplayLimits {
    max_records: usize,
    max_availability_span_nanos: u64,
    max_output_frames: usize,
}

impl CausalArchiveReplayLimits {
    /// Validates caller-owned limits against compiled hard maxima.
    pub fn new(
        max_records: usize,
        max_availability_span_nanos: u64,
        max_output_frames: usize,
    ) -> Result<Self, CausalArchiveReplayError> {
        if !(1..=MAX_CAUSAL_ARCHIVE_REPLAY_RECORDS).contains(&max_records) {
            return Err(CausalArchiveReplayError::InvalidRecordLimit {
                actual: max_records,
                maximum: MAX_CAUSAL_ARCHIVE_REPLAY_RECORDS,
            });
        }
        if !(1..=MAX_CAUSAL_ARCHIVE_REPLAY_SPAN_NANOS).contains(&max_availability_span_nanos) {
            return Err(CausalArchiveReplayError::InvalidSpanLimit {
                actual: max_availability_span_nanos,
                maximum: MAX_CAUSAL_ARCHIVE_REPLAY_SPAN_NANOS,
            });
        }
        if !(1..=MAX_CAUSAL_ARCHIVE_REPLAY_OUTPUT_FRAMES).contains(&max_output_frames) {
            return Err(CausalArchiveReplayError::InvalidOutputFrameLimit {
                actual: max_output_frames,
                maximum: MAX_CAUSAL_ARCHIVE_REPLAY_OUTPUT_FRAMES,
            });
        }
        Ok(Self {
            max_records,
            max_availability_span_nanos,
            max_output_frames,
        })
    }

    #[must_use]
    pub const fn max_records(self) -> usize {
        self.max_records
    }

    #[must_use]
    pub const fn max_availability_span_nanos(self) -> u64 {
        self.max_availability_span_nanos
    }

    #[must_use]
    pub const fn max_output_frames(self) -> usize {
        self.max_output_frames
    }
}

impl Default for CausalArchiveReplayLimits {
    fn default() -> Self {
        Self {
            max_records: DEFAULT_MAX_RECORDS,
            max_availability_span_nanos: DEFAULT_MAX_SPAN_NANOS,
            max_output_frames: DEFAULT_MAX_OUTPUT_FRAMES,
        }
    }
}

/// One value-free entry in the canonical complete-record schedule.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CausalArchiveReplayScheduleEntry {
    pub schedule_ordinal: u64,
    pub availability_utc: UtcTimestamp,
    pub scheduled_monotonic: MonotonicTimestamp,
    pub provider_id: String,
    pub endpoint_id: String,
    pub session_id: String,
    pub canonical_source: String,
    pub original_source: String,
    pub archive_record_ordinal: u64,
    pub capture_record_id: String,
}

/// Deterministic, value-free description of a finite archive plan.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CausalArchiveReplayPlanSummary {
    pub ordering_identity: &'static str,
    pub clock_identity: &'static str,
    pub evidence_class: EvidenceClass,
    pub limits: CausalArchiveReplayLimits,
    pub record_count: u64,
    pub availability_origin_utc: UtcTimestamp,
    pub last_availability_utc: UtcTimestamp,
    pub availability_span_nanos: u64,
    pub equal_availability_groups: u64,
    pub maximum_equal_availability_group_size: u64,
    pub schedule_sha256: String,
    pub schedule: Vec<CausalArchiveReplayScheduleEntry>,
}

/// A verified and canonically ordered finite archive plan.
#[derive(Debug)]
pub struct CausalArchiveReplayPlan {
    /// One allocation per admitted record. Planning wraps each record once, so
    /// the assembler's fan-out across windows shares it rather than copying
    /// decoded and physical sample buffers per window.
    records: Vec<Arc<NormalizedWaveformRecord>>,
    summary: CausalArchiveReplayPlanSummary,
}

impl CausalArchiveReplayPlan {
    #[must_use]
    pub const fn summary(&self) -> &CausalArchiveReplayPlanSummary {
        &self.summary
    }

    #[must_use]
    pub fn schedule(&self) -> &[CausalArchiveReplayScheduleEntry] {
        &self.summary.schedule
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// The verified records and their plan, for a runner in this crate.
    ///
    /// Kept crate-internal: a plan's validation is the reason it can be trusted,
    /// and handing the records out publicly would let a caller assemble one
    /// without it.
    pub(crate) fn into_parts(
        self,
    ) -> (
        Vec<Arc<NormalizedWaveformRecord>>,
        CausalArchiveReplayPlanSummary,
    ) {
        (self.records, self.summary)
    }
}

/// Value-free result of one complete archive-to-detector-input execution.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalArchiveDetectorInputReplaySummary {
    pub schema_version: &'static str,
    pub runner_identity: &'static str,
    pub plan: CausalArchiveReplayPlanSummary,
    pub component_deadline_nanos: u64,
    pub frames_before_final_flush: u64,
    pub frames_from_final_flush: u64,
    pub final_flush_performed: bool,
    pub final_clock_utc: ServerReceiptTimestamp,
    pub final_clock_monotonic: MonotonicTimestamp,
    pub output_frame_summary_sha256: String,
    pub group_scientific_outputs: Vec<CausalArchiveReplayGroupOutputSummary>,
    pub pipeline_statistics: DetectorInputPipelineStatistics,
}

/// Station/instrument-local scientific output identity independent of the
/// finite plan's global monotonic origin.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CausalArchiveReplayGroupOutputSummary {
    pub group: ComponentGroupKey,
    pub frame_count: u64,
    pub available_frame_count: u64,
    pub unavailable_frame_count: u64,
    pub scientific_output_sha256: String,
}

/// Frames plus their bounded, value-free execution summary.
#[derive(Clone, Debug, PartialEq)]
pub struct CausalArchiveDetectorInputReplayResult {
    frames: Vec<DetectorInputFrame>,
    summary: CausalArchiveDetectorInputReplaySummary,
}

impl CausalArchiveDetectorInputReplayResult {
    #[must_use]
    pub fn frames(&self) -> &[DetectorInputFrame] {
        &self.frames
    }

    #[must_use]
    pub fn into_frames(self) -> Vec<DetectorInputFrame> {
        self.frames
    }

    #[must_use]
    pub const fn summary(&self) -> &CausalArchiveDetectorInputReplaySummary {
        &self.summary
    }
}

/// Typed planning or execution failure. No partial result is returned.
#[derive(Debug, Error, PartialEq)]
pub enum CausalArchiveReplayError {
    #[error("causal archive replay record limit {actual} is outside 1..={maximum}")]
    InvalidRecordLimit { actual: usize, maximum: usize },
    #[error("causal archive replay span limit {actual} is outside 1..={maximum} ns")]
    InvalidSpanLimit { actual: u64, maximum: u64 },
    #[error("causal archive replay output limit {actual} is outside 1..={maximum}")]
    InvalidOutputFrameLimit { actual: usize, maximum: usize },
    #[error("causal archive replay requires at least one complete record")]
    EmptyInput,
    #[error("causal archive replay input has {actual} records; configured maximum is {maximum}")]
    RecordLimitExceeded { actual: usize, maximum: usize },
    #[error(
        "capture {capture_record_id} has evidence {observed:?}; historical scientific replay is required"
    )]
    UnsupportedEvidenceClass {
        capture_record_id: String,
        observed: EvidenceClass,
    },
    #[error(
        "capture {capture_record_id} carries historical monotonic receipt {observed_nanos}; zero is required"
    )]
    HistoricalMonotonicReceiptPresent {
        capture_record_id: String,
        observed_nanos: u64,
    },
    #[error(
        "capture {capture_record_id} arrival {arrival_utc_nanos} does not equal decoded complete-record end {record_end_utc_nanos}"
    )]
    CompleteRecordAvailabilityMismatch {
        capture_record_id: String,
        arrival_utc_nanos: i64,
        record_end_utc_nanos: i64,
    },
    #[error("capture record {capture_record_id} occurs more than once in one archive plan")]
    DuplicateCaptureRecord { capture_record_id: String },
    #[error("capture {capture_record_id} repeats an archive record identity in one plan")]
    DuplicateRecordIdentity { capture_record_id: String },
    #[error(
        "archive availability clock moved backwards or overflowed from {origin_utc_nanos} to {last_utc_nanos}"
    )]
    AvailabilityClockInvalid {
        origin_utc_nanos: i64,
        last_utc_nanos: i64,
    },
    #[error(
        "archive availability span {actual_nanos} ns exceeds configured maximum {maximum_nanos} ns"
    )]
    AvailabilitySpanExceeded {
        actual_nanos: u64,
        maximum_nanos: u64,
    },
    #[error("causal archive replay emitted more than the configured {maximum} frames")]
    OutputFrameCapacityExceeded { maximum: usize },
    #[error("causal archive replay count cannot be represented as u64")]
    CountOverflow,
    #[error("causal archive replay summary could not be serialized: {message}")]
    SummarySerialization { message: String },
    #[error(transparent)]
    Clock(#[from] ClockError),
    #[error(transparent)]
    Pipeline(#[from] DetectorInputPipelineError),
}

/// Validates archive semantics and constructs the canonical complete-record plan.
pub fn plan_causal_archive_replay(
    mut records: Vec<NormalizedWaveformRecord>,
    limits: CausalArchiveReplayLimits,
) -> Result<CausalArchiveReplayPlan, CausalArchiveReplayError> {
    if records.is_empty() {
        return Err(CausalArchiveReplayError::EmptyInput);
    }
    if records.len() > limits.max_records() {
        return Err(CausalArchiveReplayError::RecordLimitExceeded {
            actual: records.len(),
            maximum: limits.max_records(),
        });
    }

    let mut capture_ids = BTreeSet::new();
    let mut record_identities = BTreeSet::new();
    for record in &records {
        validate_archive_record(record)?;
        let capture_record_id = record.capture().record_id.clone();
        if !capture_ids.insert(capture_record_id.clone()) {
            return Err(CausalArchiveReplayError::DuplicateCaptureRecord { capture_record_id });
        }
        if !record_identities.insert(record.raw_transport().identity().clone()) {
            return Err(CausalArchiveReplayError::DuplicateRecordIdentity { capture_record_id });
        }
    }

    records.sort_by(compare_archive_records);
    let availability_origin_utc = record_availability(&records[0]);
    let last_availability_utc = records
        .last()
        .map(record_availability)
        .ok_or(CausalArchiveReplayError::EmptyInput)?;
    let availability_span_nanos =
        checked_utc_offset(availability_origin_utc, last_availability_utc)?;
    if availability_span_nanos > limits.max_availability_span_nanos() {
        return Err(CausalArchiveReplayError::AvailabilitySpanExceeded {
            actual_nanos: availability_span_nanos,
            maximum_nanos: limits.max_availability_span_nanos(),
        });
    }

    let mut schedule = Vec::with_capacity(records.len());
    for (ordinal, record) in records.iter().enumerate() {
        let availability_utc = record_availability(record);
        let scheduled_monotonic = MonotonicTimestamp::from_nanos(checked_utc_offset(
            availability_origin_utc,
            availability_utc,
        )?);
        let identity = record.raw_transport().identity();
        schedule.push(CausalArchiveReplayScheduleEntry {
            schedule_ordinal: u64::try_from(ordinal)
                .map_err(|_| CausalArchiveReplayError::CountOverflow)?,
            availability_utc,
            scheduled_monotonic,
            provider_id: identity.provider().as_str().to_owned(),
            endpoint_id: identity.endpoint().as_str().to_owned(),
            session_id: identity.session().as_str().to_owned(),
            canonical_source: identity.source().canonical().to_owned(),
            original_source: identity.source().original().to_owned(),
            archive_record_ordinal: identity.sequence().get(),
            capture_record_id: record.capture().record_id.clone(),
        });
    }
    let (equal_availability_groups, maximum_equal_availability_group_size) =
        equal_availability_statistics(&schedule)?;
    let schedule_sha256 = hash_serializable(b"eew-causal-archive-replay-schedule-v1\0", &schedule)?;

    Ok(CausalArchiveReplayPlan {
        // One allocation per admitted record, made once here.
        records: records.into_iter().map(Arc::new).collect(),
        summary: CausalArchiveReplayPlanSummary {
            ordering_identity: CAUSAL_ARCHIVE_REPLAY_ORDERING_IDENTITY,
            clock_identity: CAUSAL_ARCHIVE_REPLAY_CLOCK_IDENTITY,
            evidence_class: EvidenceClass::HistoricalScientificReplay,
            limits,
            record_count: u64::try_from(schedule.len())
                .map_err(|_| CausalArchiveReplayError::CountOverflow)?,
            availability_origin_utc,
            last_availability_utc,
            availability_span_nanos,
            equal_availability_groups,
            maximum_equal_availability_group_size,
            schedule_sha256,
            schedule,
        },
    })
}

/// Runs one fresh detector-input pipeline over a verified complete-record plan.
pub fn run_causal_archive_detector_input_replay(
    plan: CausalArchiveReplayPlan,
    pipeline_config: DetectorInputPipelineConfig,
) -> Result<CausalArchiveDetectorInputReplayResult, CausalArchiveReplayError> {
    let CausalArchiveReplayPlan { records, summary } = plan;
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(summary.availability_origin_utc),
        MonotonicTimestamp::from_nanos(0),
    );
    let mut pipeline = DetectorInputPipeline::new(pipeline_config);
    let mut frames = Vec::new();
    let mut current_monotonic_nanos = 0_u64;

    for (record, scheduled) in records.iter().zip(&summary.schedule) {
        let scheduled_nanos = scheduled.scheduled_monotonic.nanos();
        let delta = scheduled_nanos.checked_sub(current_monotonic_nanos).ok_or(
            CausalArchiveReplayError::AvailabilityClockInvalid {
                origin_utc_nanos: summary.availability_origin_utc.unix_nanos(),
                last_utc_nanos: scheduled.availability_utc.unix_nanos(),
            },
        )?;
        if delta != 0 {
            clock.advance(DurationNanos::from_nanos(delta))?;
            current_monotonic_nanos = scheduled_nanos;
        }
        let reading = clock.now()?;
        if reading.utc.utc() != scheduled.availability_utc
            || reading.monotonic != scheduled.scheduled_monotonic
        {
            return Err(CausalArchiveReplayError::AvailabilityClockInvalid {
                origin_utc_nanos: summary.availability_origin_utc.unix_nanos(),
                last_utc_nanos: scheduled.availability_utc.unix_nanos(),
            });
        }
        let emitted = pipeline.ingest(record, &clock)?.into_frames();
        append_frames(&mut frames, emitted, summary.limits.max_output_frames())?;
    }

    let frames_before_final_flush = frames.len();
    let before_flush_clock = clock.now()?;
    let final_frames = pipeline.finish(&clock)?;
    let frames_from_final_flush = final_frames.len();
    append_frames(
        &mut frames,
        final_frames,
        summary.limits.max_output_frames(),
    )?;
    let after_flush_clock = clock.now()?;
    if before_flush_clock != after_flush_clock {
        return Err(CausalArchiveReplayError::AvailabilityClockInvalid {
            origin_utc_nanos: summary.availability_origin_utc.unix_nanos(),
            last_utc_nanos: summary.last_availability_utc.unix_nanos(),
        });
    }

    let output_frame_summary_sha256 = hash_frame_summaries(&frames)?;
    let group_scientific_outputs = hash_group_scientific_outputs(&frames)?;
    let pipeline_statistics = pipeline.statistics();
    let component_deadline_nanos = pipeline_config.component_assembly().reorder_window_nanos();

    Ok(CausalArchiveDetectorInputReplayResult {
        frames,
        summary: CausalArchiveDetectorInputReplaySummary {
            schema_version: CAUSAL_ARCHIVE_REPLAY_SUMMARY_SCHEMA,
            runner_identity: CAUSAL_ARCHIVE_REPLAY_IDENTITY,
            plan: summary,
            component_deadline_nanos,
            frames_before_final_flush: u64::try_from(frames_before_final_flush)
                .map_err(|_| CausalArchiveReplayError::CountOverflow)?,
            frames_from_final_flush: u64::try_from(frames_from_final_flush)
                .map_err(|_| CausalArchiveReplayError::CountOverflow)?,
            final_flush_performed: true,
            final_clock_utc: after_flush_clock.utc,
            final_clock_monotonic: after_flush_clock.monotonic,
            output_frame_summary_sha256,
            group_scientific_outputs,
            pipeline_statistics,
        },
    })
}

fn validate_archive_record(
    record: &NormalizedWaveformRecord,
) -> Result<(), CausalArchiveReplayError> {
    let capture_record_id = record.capture().record_id.clone();
    let raw = record.raw_transport();
    if raw.evidence_class() != EvidenceClass::HistoricalScientificReplay {
        return Err(CausalArchiveReplayError::UnsupportedEvidenceClass {
            capture_record_id,
            observed: raw.evidence_class(),
        });
    }
    if raw.arrival_monotonic().nanos() != 0 {
        return Err(
            CausalArchiveReplayError::HistoricalMonotonicReceiptPresent {
                capture_record_id,
                observed_nanos: raw.arrival_monotonic().nanos(),
            },
        );
    }
    let arrival_utc_nanos = raw.arrival_utc().utc().unix_nanos();
    let record_end_utc_nanos = record
        .admitted_miniseed()
        .expected_next_sample_time_utc()
        .unix_nanos();
    if arrival_utc_nanos != record_end_utc_nanos {
        return Err(
            CausalArchiveReplayError::CompleteRecordAvailabilityMismatch {
                capture_record_id,
                arrival_utc_nanos,
                record_end_utc_nanos,
            },
        );
    }
    Ok(())
}

fn record_availability(record: &NormalizedWaveformRecord) -> UtcTimestamp {
    record.admitted_miniseed().expected_next_sample_time_utc()
}

fn compare_archive_records(
    left: &NormalizedWaveformRecord,
    right: &NormalizedWaveformRecord,
) -> Ordering {
    let left_identity = left.raw_transport().identity();
    let right_identity = right.raw_transport().identity();
    record_availability(left)
        .cmp(&record_availability(right))
        .then_with(|| {
            left_identity
                .provider()
                .as_str()
                .cmp(right_identity.provider().as_str())
        })
        .then_with(|| {
            left_identity
                .endpoint()
                .as_str()
                .cmp(right_identity.endpoint().as_str())
        })
        .then_with(|| {
            left_identity
                .session()
                .as_str()
                .cmp(right_identity.session().as_str())
        })
        .then_with(|| {
            left_identity
                .source()
                .canonical()
                .cmp(right_identity.source().canonical())
        })
        .then_with(|| {
            left_identity
                .source()
                .original()
                .cmp(right_identity.source().original())
        })
        .then_with(|| {
            left_identity
                .sequence()
                .get()
                .cmp(&right_identity.sequence().get())
        })
        .then_with(|| left.capture().record_id.cmp(&right.capture().record_id))
}

fn checked_utc_offset(
    origin: UtcTimestamp,
    current: UtcTimestamp,
) -> Result<u64, CausalArchiveReplayError> {
    let delta = current
        .unix_nanos()
        .checked_sub(origin.unix_nanos())
        .ok_or(CausalArchiveReplayError::AvailabilityClockInvalid {
            origin_utc_nanos: origin.unix_nanos(),
            last_utc_nanos: current.unix_nanos(),
        })?;
    u64::try_from(delta).map_err(|_| CausalArchiveReplayError::AvailabilityClockInvalid {
        origin_utc_nanos: origin.unix_nanos(),
        last_utc_nanos: current.unix_nanos(),
    })
}

fn equal_availability_statistics(
    schedule: &[CausalArchiveReplayScheduleEntry],
) -> Result<(u64, u64), CausalArchiveReplayError> {
    let mut groups = 0_u64;
    let mut maximum = 1_usize;
    let mut run = 1_usize;
    for pair in schedule.windows(2) {
        if pair[0].availability_utc == pair[1].availability_utc {
            run = run
                .checked_add(1)
                .ok_or(CausalArchiveReplayError::CountOverflow)?;
        } else {
            if run > 1 {
                groups = groups
                    .checked_add(1)
                    .ok_or(CausalArchiveReplayError::CountOverflow)?;
            }
            maximum = maximum.max(run);
            run = 1;
        }
    }
    if run > 1 {
        groups = groups
            .checked_add(1)
            .ok_or(CausalArchiveReplayError::CountOverflow)?;
    }
    maximum = maximum.max(run);
    Ok((
        groups,
        u64::try_from(maximum).map_err(|_| CausalArchiveReplayError::CountOverflow)?,
    ))
}

fn append_frames(
    destination: &mut Vec<DetectorInputFrame>,
    mut emitted: Vec<DetectorInputFrame>,
    maximum: usize,
) -> Result<(), CausalArchiveReplayError> {
    let total = destination
        .len()
        .checked_add(emitted.len())
        .ok_or(CausalArchiveReplayError::OutputFrameCapacityExceeded { maximum })?;
    if total > maximum {
        return Err(CausalArchiveReplayError::OutputFrameCapacityExceeded { maximum });
    }
    destination.append(&mut emitted);
    Ok(())
}

fn hash_serializable<T: Serialize>(
    domain: &[u8],
    value: &T,
) -> Result<String, CausalArchiveReplayError> {
    let bytes = serde_json::to_vec(value).map_err(|error| {
        CausalArchiveReplayError::SummarySerialization {
            message: error.to_string(),
        }
    })?;
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(bytes);
    Ok(ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

fn hash_frame_summaries(frames: &[DetectorInputFrame]) -> Result<String, CausalArchiveReplayError> {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-causal-archive-replay-frame-summaries-v1\0");
    for frame in frames {
        let bytes = serde_json::to_vec(&frame.summary()).map_err(|error| {
            CausalArchiveReplayError::SummarySerialization {
                message: error.to_string(),
            }
        })?;
        let length =
            u64::try_from(bytes.len()).map_err(|_| CausalArchiveReplayError::CountOverflow)?;
        hasher.update(length.to_le_bytes());
        hasher.update(bytes);
    }
    Ok(ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

struct GroupScientificAccumulator {
    group: ComponentGroupKey,
    frame_count: u64,
    available_frame_count: u64,
    unavailable_frame_count: u64,
    hasher: Sha256,
}

fn hash_group_scientific_outputs(
    frames: &[DetectorInputFrame],
) -> Result<Vec<CausalArchiveReplayGroupOutputSummary>, CausalArchiveReplayError> {
    let mut groups = std::collections::BTreeMap::new();
    for frame in frames {
        let group = frame.component_window().summary().group.clone();
        let accumulator = groups.entry(group.clone()).or_insert_with(|| {
            let mut hasher = Sha256::new();
            hasher.update(b"eew-causal-archive-replay-group-scientific-output-v1\0");
            GroupScientificAccumulator {
                group,
                frame_count: 0,
                available_frame_count: 0,
                unavailable_frame_count: 0,
                hasher,
            }
        });
        accumulator.frame_count = accumulator
            .frame_count
            .checked_add(1)
            .ok_or(CausalArchiveReplayError::CountOverflow)?;
        if frame.orientation().canonical().is_some() {
            accumulator.available_frame_count = accumulator
                .available_frame_count
                .checked_add(1)
                .ok_or(CausalArchiveReplayError::CountOverflow)?;
        } else {
            accumulator.unavailable_frame_count = accumulator
                .unavailable_frame_count
                .checked_add(1)
                .ok_or(CausalArchiveReplayError::CountOverflow)?;
        }
        update_group_scientific_hash(&mut accumulator.hasher, frame)?;
    }

    Ok(groups
        .into_values()
        .map(|accumulator| CausalArchiveReplayGroupOutputSummary {
            group: accumulator.group,
            frame_count: accumulator.frame_count,
            available_frame_count: accumulator.available_frame_count,
            unavailable_frame_count: accumulator.unavailable_frame_count,
            scientific_output_sha256: ContentHash::from_bytes(accumulator.hasher.finalize().into())
                .to_hex(),
        })
        .collect())
}

fn update_group_scientific_hash(
    hasher: &mut Sha256,
    frame: &DetectorInputFrame,
) -> Result<(), CausalArchiveReplayError> {
    let detector = frame.summary();
    let component = frame.component_window().summary();
    let orientation = frame.orientation().summary();
    let coherence = frame.component_coherence().summary();
    let scientific = (
        (
            &component.group,
            &component.window_timing_basis,
            &component.eligibility,
            &component.quality_reasons,
        ),
        (
            detector.instrument_residual_delay_nanos,
            &orientation.input_components,
            &orientation.availability,
            &orientation.design,
            &orientation.validity,
            orientation.output_start_utc,
            orientation.output_end_exclusive_utc,
            orientation.output_vector_count,
        ),
        (
            orientation.input_component_set_sha256,
            orientation.output_z_up_value_sha256,
            orientation.output_north_value_sha256,
            orientation.output_east_value_sha256,
            orientation.upstream_reset_channels,
        ),
        (
            &coherence.continuity,
            &coherence.availability,
            &coherence.recommendation,
            coherence.current_window_valid_vectors,
            coherence.retained_vectors_before_input,
            coherence.discarded_retained_vectors_on_reset,
            coherence.retained_vectors_after_input,
        ),
        (
            coherence.analysis_start_utc,
            coherence.analysis_end_exclusive_utc,
            coherence.analysis_duration_nanos,
            coherence.analysis_nominal_sample_duration_nanos,
            &coherence.analysis_input_segments,
            coherence.analysis_basis_sha256,
            coherence.analysis_input_lineage_sha256,
            coherence.observation_sha256,
            coherence.state_reset,
        ),
    );
    let bytes = serde_json::to_vec(&scientific).map_err(|error| {
        CausalArchiveReplayError::SummarySerialization {
            message: error.to_string(),
        }
    })?;
    let length = u64::try_from(bytes.len()).map_err(|_| CausalArchiveReplayError::CountOverflow)?;
    hasher.update(length.to_le_bytes());
    hasher.update(bytes);
    Ok(())
}
