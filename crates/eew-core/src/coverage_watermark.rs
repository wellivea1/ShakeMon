//! Coverage-watermark historical replay, ADR-0041.
//!
//! ADR-0040 replay waits a bounded 250 ms for a station's components to arrive
//! and emits whatever it holds when the wait expires. On the exact private
//! development slice that produced **zero** available GSC frames out of 2,742
//! and 22 available PASC frames out of 1,217, because archive records are
//! whole-record objects whose ends have nothing to do with each other: the
//! observed complete-record durations were 1.84–6.92 s for GSC and 0.49–3.55 s
//! for PASC, so by the time a station's third component was available its first
//! had been discarded.
//!
//! That is a real result about complete-record availability under a 250 ms wait,
//! and ADR-0041 decision 9 keeps it: the deadline is neither raised nor declared
//! passed. What this module changes is the *question*. Instead of "which
//! components arrived within 250 ms of each other", it asks "which one-second
//! intervals does the archive prove complete", and it answers that question
//! without ever looking at a sample the caller has not proven available.
//!
//! ## What it costs
//!
//! Time. A window here may be released several seconds after the interval it
//! describes, because it waits for the slowest stream's record to end. That is
//! useless for warning and fine for science, and the two are kept apart by
//! reporting the wait on every decision: `release_availability - window_end` is
//! recorded per window, so a reader can never mistake a scientifically usable
//! window for a timely one. ADR-0041 decision 12 fixes every result here at
//! evidence class 4 — scientific suitability only, never latency, never a
//! provider SLO, never warning time.
//!
//! ## What it shares
//!
//! Everything after the decision. ADR-0041 decision 8 requires one downstream
//! implementation, and this uses [`DetectorInputPipeline`] itself rather than a
//! parallel chain that resembles it: same health assessment, same response
//! correction, same resampling, same orientation, same coherence, in the same
//! order, from the same struct. The only thing that differs is
//! [`ComponentReleasePolicy`], which decides *when* a window is done, not what
//! is then done to it.

use std::collections::BTreeMap;

use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_ingest::TimingPrecision;
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    BarrierReason, CausalArchiveReplayError, CausalArchiveReplayLimits, CausalArchiveReplayPlan,
    CausalArchiveReplayPlanSummary, Clock, ClockError, ComponentGroupKey, ComponentReleasePolicy,
    ComponentRole, CoverageFrontierSummary, CoverageFrontiers, DetectorInputFrame,
    DetectorInputPipeline, DetectorInputPipelineConfig, DetectorInputPipelineError,
    DetectorInputPipelineStatistics, ExpectedGroupIdentity, ExpectedStreamIdentity,
    ExpectedStreamRegistry, FrontierAdvance, FrontierError, GridSampleRate, ManualClock,
    NormalizedWaveformRecord, PdrResponseCoefficients, ResponseCorrectionProfile, SampleGrid,
    SampleGridError, StreamObservation, WindowIndex,
};

/// Historical version-1 identity of the coverage-watermark runner, ADR-0041.
pub const COVERAGE_WATERMARK_REPLAY_IDENTITY_V1: &str =
    "eew-core/causal-coverage-watermark-detector-input-replay/1";
/// Current runner identity. Version 2 closes EOF at each declared group's own
/// last registered availability rather than extending it to an unrelated
/// station's final record.
pub const COVERAGE_WATERMARK_REPLAY_IDENTITY: &str =
    "eew-core/causal-coverage-watermark-detector-input-replay/2";
/// Value-free result schema emitted by the runner, ADR-0041 decision 1.
pub const COVERAGE_WATERMARK_REPLAY_SUMMARY_SCHEMA_V1: &str =
    "eew.causal-coverage-watermark-replay.summary/1";
/// Current result schema. Version 2 additively retains every barrier reason,
/// rather than letting the final EOF barrier erase an earlier basis mismatch.
pub const COVERAGE_WATERMARK_REPLAY_SUMMARY_SCHEMA_V2: &str =
    "eew.causal-coverage-watermark-replay.summary/2";
/// Version 3 makes the already accepted
/// representational-precision phase contract explicit: a record within the
/// declared timing precision advances coverage on the declared grid, while its
/// exact observed residual remains in the downstream component summary.
pub const COVERAGE_WATERMARK_REPLAY_SUMMARY_SCHEMA_V3: &str =
    "eew.causal-coverage-watermark-replay.summary/3";
/// Current result schema. Version 4 reports station-local EOF behavior from
/// runner version 2.
pub const COVERAGE_WATERMARK_REPLAY_SUMMARY_SCHEMA: &str =
    "eew.causal-coverage-watermark-replay.summary/4";

/// One typed barrier observation and its exact denominator.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CoverageBarrierReasonCount {
    pub reason: String,
    pub count: u64,
}

/// One contribution to a decided window, named without its samples.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CoverageContribution {
    pub capture_record_id: String,
    pub canonical_source: String,
    /// The instant the complete record existed: its own decoded end, ADR-0040.
    pub complete_record_availability_utc: UtcTimestamp,
}

/// Why a decided window carries no coverage-ready component window.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum CoverageUnavailable {
    /// No record of this group reached this window at all.
    NoContribution,
    /// At least one expected stream does not hold every sample of the window.
    ///
    /// Names the streams and the last barrier each recorded, because "the
    /// vertical stopped at a metadata epoch change" and "the vertical never
    /// started" need different responses and a bare count distinguishes neither.
    IncompleteCoverage { missing: Vec<MissingComponent> },
}

/// One expected stream that did not cover a decided window.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct MissingComponent {
    pub fdsn: String,
    pub role: ComponentRole,
    pub last_barrier: Option<BarrierReason>,
}

/// What one decided window turned out to be.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CoverageWindowOutcome {
    /// Every expected stream proved every sample; a component window was
    /// emitted and processed by the shared downstream chain.
    CoverageReady,
    Unavailable(CoverageUnavailable),
}

/// The value-free record of one window decision, ADR-0041 decision 6.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CoverageWindowDecision {
    pub group: String,
    pub window_index: i64,
    pub window_start_utc: UtcTimestamp,
    pub window_end_exclusive_utc: UtcTimestamp,
    pub outcome: CoverageWindowOutcome,
    /// The watermark that made this window decidable.
    pub decision_watermark_utc: UtcTimestamp,
    /// The availability instant at which the decision was actually taken.
    pub release_availability_utc: UtcTimestamp,
    /// `release_availability - window_end`. The wait this replay imposes, kept
    /// on every decision so a scientifically usable window can never be read as
    /// a timely one.
    pub recordization_wait_nanos: i64,
    pub earliest_contribution_availability_utc: Option<UtcTimestamp>,
    pub latest_contribution_availability_utc: Option<UtcTimestamp>,
    /// Latest minus earliest contributing availability: how far apart the
    /// components of one instrument became available.
    pub component_availability_spread_nanos: Option<u64>,
    pub contributions: Vec<CoverageContribution>,
}

/// Per-group counts over one execution.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CoverageGroupSummary {
    pub group: String,
    pub decided_windows: u64,
    pub coverage_ready_windows: u64,
    pub unavailable_windows: u64,
    pub frames: u64,
    pub available_frames: u64,
    /// Downstream frames drained at EOF for a partial interval the station's
    /// own observation frontier could not decide. They are counted but never
    /// exposed as coverage-decided scientific frames.
    pub undecidable_eof_frames: u64,
    pub scientific_output_sha256: String,
    /// Largest observed `release_availability - window_end` for this group.
    pub maximum_recordization_wait_nanos: i64,
    /// Largest observed component availability spread for this group.
    pub maximum_component_availability_spread_nanos: u64,
}

/// Value-free result of one coverage-watermark execution.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CoverageWatermarkReplaySummary {
    pub schema_version: &'static str,
    pub runner_identity: &'static str,
    pub window_identity: &'static str,
    pub plan: CausalArchiveReplayPlanSummary,
    pub frontiers: CoverageFrontierSummary,
    pub decided_windows: u64,
    pub coverage_ready_windows: u64,
    pub unavailable_windows: u64,
    /// Sum of per-group partial EOF frames drained without a coverage decision.
    pub undecidable_eof_frames: u64,
    /// Records whose FDSN identity is not in the registry. They are admitted to
    /// no frontier and can decide nothing; a run with many of them is a run
    /// whose registry describes a different station than its input.
    pub unregistered_records: u64,
    /// Every barrier observed during execution, including reasons later
    /// followed by EOF. Sorted by the stable snake-case reason string.
    pub barrier_reasons: Vec<CoverageBarrierReasonCount>,
    pub groups: Vec<CoverageGroupSummary>,
    pub decision_summary_sha256: String,
    pub pipeline_statistics: DetectorInputPipelineStatistics,
    pub final_clock_utc: ServerReceiptTimestamp,
    pub final_clock_monotonic: MonotonicTimestamp,
    /// Deliberately fixed. ADR-0041 decision 12: scientific suitability only.
    pub evidence_class_note: &'static str,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

/// Frames, their decisions, and the execution summary.
#[derive(Clone, Debug, PartialEq)]
pub struct CoverageWatermarkReplayResult {
    frames: Vec<DetectorInputFrame>,
    decisions: Vec<CoverageWindowDecision>,
    summary: CoverageWatermarkReplaySummary,
}

impl CoverageWatermarkReplayResult {
    #[must_use]
    pub fn frames(&self) -> &[DetectorInputFrame] {
        &self.frames
    }

    #[must_use]
    pub fn into_frames(self) -> Vec<DetectorInputFrame> {
        self.frames
    }

    #[must_use]
    pub fn decisions(&self) -> &[CoverageWindowDecision] {
        &self.decisions
    }

    #[must_use]
    pub const fn summary(&self) -> &CoverageWatermarkReplaySummary {
        &self.summary
    }
}

/// Typed planning or execution failure. No partial result is returned.
#[derive(Debug, Error, PartialEq)]
pub enum CoverageWatermarkError {
    #[error("coverage-watermark preparation cancelled; no partial result returned")]
    Cancelled,
    #[error(
        "the joint archive correction requires the registered CI.LAF. and CI.PDR. groups and the /6 base profile"
    )]
    InvalidLafPdrResponseScope,
    #[error("group {group} declares streams at {first} Hz and {second} Hz; one grid is required")]
    GroupRateDisagreement {
        group: String,
        first: u32,
        second: u32,
    },
    #[error(
        "group {group} declares streams at phase {first} ns and {second} ns; one grid is required"
    )]
    GroupPhaseDisagreement {
        group: String,
        first: i64,
        second: i64,
    },
    #[error("group {group} has no declared streams")]
    EmptyGroup { group: String },
    #[error(
        "coverage-watermark replay decided {actual} windows; the configured maximum is {maximum}"
    )]
    DecisionCapacityExceeded { actual: usize, maximum: usize },
    #[error(
        "window {window_index} of {group} would release at {release_nanos}, before the {watermark_nanos} watermark that decided it"
    )]
    ReleasedBeforeWatermark {
        group: String,
        window_index: i64,
        release_nanos: i64,
        watermark_nanos: i64,
    },
    #[error("group {group} would decide window {window_index} a second time")]
    WindowDecidedTwice { group: String, window_index: i64 },
    #[error("coverage-watermark replay summary could not be serialized: {message}")]
    SummarySerialization { message: String },
    #[error("coverage-watermark replay count cannot be represented")]
    CountOverflow,
    #[error("a downstream EOF frame did not match any declared expected group")]
    ResidualFrameWithoutExpectedGroup,
    #[error(transparent)]
    Frontier(#[from] FrontierError),
    #[error(transparent)]
    Grid(#[from] SampleGridError),
    #[error(transparent)]
    Clock(#[from] ClockError),
    #[error(transparent)]
    Plan(#[from] CausalArchiveReplayError),
    #[error(transparent)]
    Pipeline(#[from] DetectorInputPipelineError),
}

#[derive(Clone, Debug, Default)]
struct GroupCounters {
    decided: u64,
    coverage_ready: u64,
    unavailable: u64,
    frames: u64,
    available_frames: u64,
    undecidable_eof_frames: u64,
    maximum_wait_nanos: i64,
    maximum_spread_nanos: u64,
}

/// The stateful coverage-watermark stager.
///
/// Owns the frontiers, the per-group decision cursor, and one shared
/// [`DetectorInputPipeline`]. It never holds a sample of its own: records live
/// in the pipeline's assembler and leave it inside emitted windows.
#[derive(Debug)]
pub struct CoverageWatermarkStager {
    frontiers: CoverageFrontiers,
    grids: BTreeMap<ExpectedGroupIdentity, SampleGrid>,
    group_keys: BTreeMap<ExpectedGroupIdentity, ComponentGroupKey>,
    decided_through: BTreeMap<ExpectedGroupIdentity, WindowIndex>,
    counters: BTreeMap<ExpectedGroupIdentity, GroupCounters>,
    group_output_hashes: BTreeMap<ExpectedGroupIdentity, Sha256>,
    pipeline: DetectorInputPipeline,
    max_decisions: usize,
    unregistered_records: u64,
}

impl CoverageWatermarkStager {
    /// Builds a stager over a declared registry.
    ///
    /// # Errors
    ///
    /// Returns [`CoverageWatermarkError`] when a group's declared streams do not
    /// share one exact sample grid. ADR-0041 decision 5 requires an exact
    /// simultaneous component grid, and a group whose declaration already
    /// disagrees could never produce one.
    pub fn new(
        registry: ExpectedStreamRegistry,
        pipeline_config: DetectorInputPipelineConfig,
        max_decisions: usize,
    ) -> Result<Self, CoverageWatermarkError> {
        let mut grids = BTreeMap::new();
        for group in registry.groups() {
            let members = registry.group_streams(group).ok_or_else(|| {
                CoverageWatermarkError::EmptyGroup {
                    group: group.label(),
                }
            })?;
            let mut declared: Option<(u32, i64)> = None;
            for identity in members {
                let stream =
                    registry
                        .get(identity)
                        .ok_or_else(|| CoverageWatermarkError::EmptyGroup {
                            group: group.label(),
                        })?;
                match declared {
                    None => declared = Some((stream.sample_rate_hz, stream.phase_nanos)),
                    Some((rate, phase)) => {
                        if rate != stream.sample_rate_hz {
                            return Err(CoverageWatermarkError::GroupRateDisagreement {
                                group: group.label(),
                                first: rate,
                                second: stream.sample_rate_hz,
                            });
                        }
                        if phase != stream.phase_nanos {
                            return Err(CoverageWatermarkError::GroupPhaseDisagreement {
                                group: group.label(),
                                first: phase,
                                second: stream.phase_nanos,
                            });
                        }
                    }
                }
            }
            let (rate, phase) = declared.ok_or_else(|| CoverageWatermarkError::EmptyGroup {
                group: group.label(),
            })?;
            let rate = GridSampleRate::new(rate)?;
            let anchor = UtcTimestamp::from_unix_nanos(phase)
                .map_err(|_| SampleGridError::InstantOutOfRange { unix_nanos: phase })?;
            grids.insert(group.clone(), SampleGrid::anchored_at(anchor, rate));
        }

        Ok(Self {
            frontiers: CoverageFrontiers::new(registry),
            grids,
            group_keys: BTreeMap::new(),
            decided_through: BTreeMap::new(),
            counters: BTreeMap::new(),
            group_output_hashes: BTreeMap::new(),
            pipeline: DetectorInputPipeline::with_release_policy(
                pipeline_config,
                ComponentReleasePolicy::CoverageWatermark,
            ),
            max_decisions,
            unregistered_records: 0,
        })
    }

    #[must_use]
    pub const fn frontiers(&self) -> &CoverageFrontiers {
        &self.frontiers
    }
}

/// The identity a record claims, independent of its transport session.
fn record_identity(record: &NormalizedWaveformRecord) -> Option<ExpectedStreamIdentity> {
    let source = record.admitted_miniseed().source();
    ExpectedStreamIdentity::new(
        source.network(),
        source.station(),
        source.location(),
        source.channel(),
    )
    .ok()
}

/// The instant the complete record existed, ADR-0040.
fn record_availability(record: &NormalizedWaveformRecord) -> UtcTimestamp {
    record.admitted_miniseed().expected_next_sample_time_utc()
}

/// What this record proves about its stream.
///
/// A record whose grid disagrees with the declaration proves a barrier rather
/// than coverage: adopting the record's own rate or phase would let a stream
/// silently change grid mid run, and every window after the change would be
/// measured against a basis the caller never approved.
fn observation_for(
    registry: &ExpectedStreamRegistry,
    identity: &ExpectedStreamIdentity,
    record: &NormalizedWaveformRecord,
) -> Option<StreamObservation> {
    let expected = registry.get(identity)?;
    let admitted = record.admitted_miniseed();
    let start = admitted.start_time_utc();
    let end_exclusive = admitted.expected_next_sample_time_utc();

    let observed_rate = admitted.effective_sample_rate_hz();
    let declared_rate = f64::from(expected.sample_rate_hz);
    if (observed_rate - declared_rate).abs() > f64::EPSILON * declared_rate.max(1.0) {
        return Some(StreamObservation::Barrier {
            through_utc: end_exclusive,
            reason: BarrierReason::SampleRateMismatch,
        });
    }
    let period = crate::WINDOW_DURATION_NANOS / i64::from(expected.sample_rate_hz);
    let observed_phase = start.unix_nanos().rem_euclid(period);
    let residual = phase_residual_nanos(observed_phase, expected.phase_nanos, period);
    let declared_precision = TimingPrecision::for_basis(expected.timing_basis);
    let observed_precision = admitted.timing_precision();
    let allowed = declared_precision.allowed_boundary_residual_nanos(observed_precision);
    if residual.unsigned_abs() > allowed
        || residual.unsigned_abs().saturating_mul(2) >= period.unsigned_abs()
    {
        return Some(StreamObservation::Barrier {
            through_utc: end_exclusive,
            reason: BarrierReason::PhaseMismatch,
        });
    }
    if admitted.timing_precision().basis() != expected.timing_basis {
        return Some(StreamObservation::Barrier {
            through_utc: end_exclusive,
            reason: BarrierReason::TimingBasisChanged,
        });
    }
    let snapshot = record.metadata().snapshot();
    if snapshot.raw_sha256() != expected.metadata_snapshot_sha256 {
        return Some(StreamObservation::Barrier {
            through_utc: end_exclusive,
            reason: BarrierReason::MetadataSnapshotChanged,
        });
    }
    if record.metadata().epoch().epoch_sha256().to_hex() != expected.metadata_epoch_id {
        return Some(StreamObservation::Barrier {
            through_utc: end_exclusive,
            reason: BarrierReason::MetadataEpochChanged,
        });
    }
    // Coverage is measured on the frozen declared grid. A residual inside the
    // encoded precision is not a different sample index, so snap only the
    // frontier span; the unchanged record reaches ComponentAssembler, whose
    // summary retains the exact observed phase/residual and precision.
    let snapped_start = start
        .unix_nanos()
        .checked_sub(residual)
        .and_then(|nanos| UtcTimestamp::from_unix_nanos(nanos).ok());
    let snapped_end = end_exclusive
        .unix_nanos()
        .checked_sub(residual)
        .and_then(|nanos| UtcTimestamp::from_unix_nanos(nanos).ok());
    match (snapped_start, snapped_end) {
        (Some(start_utc), Some(end_exclusive_utc)) => Some(StreamObservation::Coverage {
            start_utc,
            end_exclusive_utc,
        }),
        _ => Some(StreamObservation::Barrier {
            through_utc: end_exclusive,
            reason: BarrierReason::PhaseMismatch,
        }),
    }
}

fn phase_residual_nanos(observed: i64, declared: i64, period: i64) -> i64 {
    let direct = observed.saturating_sub(declared);
    if direct.saturating_mul(2) > period {
        direct.saturating_sub(period)
    } else if direct.saturating_mul(2) <= period.saturating_neg() {
        direct.saturating_add(period)
    } else {
        direct
    }
}

/// Station-local scientific identity of one frame.
///
/// Deliberately narrower than the ADR-0040 runner's group hash, which also
/// covers record lineage. ADR-0041 decision 10 requires two legal
/// packetizations of the same samples to produce identical station-local
/// scientific output, and lineage is exactly the part that legitimately
/// differs between them: a different cut produces different record identities
/// and a different timing reference record, from the same signal.
///
/// So this covers the grid, the geometry, the validity and the sample values,
/// and nothing about which records carried them. The lineage is not discarded —
/// it stays on every frame and in every decision's contributions — it is simply
/// not part of the answer to "is this the same science".
fn update_scientific_hash(
    hasher: &mut Sha256,
    frame: &DetectorInputFrame,
) -> Result<(), CoverageWatermarkError> {
    let component = frame.component_window().summary();
    let basis = &component.window_timing_basis;
    let orientation = frame.orientation().summary();
    let scientific = (
        (
            basis.window_index,
            basis.window_start_utc,
            basis.window_end_exclusive_utc,
            basis.sample_rate_hz,
            basis.sample_period_nanos,
            basis.phase_nanos,
        ),
        (
            &component.eligibility,
            &component.quality_reasons,
            frame.summary().instrument_residual_delay_nanos,
        ),
        (
            &orientation.availability,
            &orientation.design,
            &orientation.validity,
            orientation.output_start_utc,
            orientation.output_end_exclusive_utc,
            orientation.output_vector_count,
        ),
        (
            orientation.output_z_up_value_sha256,
            orientation.output_north_value_sha256,
            orientation.output_east_value_sha256,
        ),
    );
    let bytes = serde_json::to_vec(&scientific).map_err(|error| {
        CoverageWatermarkError::SummarySerialization {
            message: error.to_string(),
        }
    })?;
    let length = u64::try_from(bytes.len()).map_err(|_| CoverageWatermarkError::CountOverflow)?;
    hasher.update(length.to_le_bytes());
    hasher.update(bytes);
    Ok(())
}

fn hash_serializable<T: Serialize>(
    domain: &[u8],
    value: &T,
) -> Result<String, CoverageWatermarkError> {
    let bytes = serde_json::to_vec(value).map_err(|error| {
        CoverageWatermarkError::SummarySerialization {
            message: error.to_string(),
        }
    })?;
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(bytes);
    Ok(eew_domain::ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

fn increment_barrier_reason(
    counts: &mut BTreeMap<&'static str, u64>,
    reason: BarrierReason,
    increment: u64,
) {
    let count = counts.entry(reason.as_str()).or_default();
    *count = count.saturating_add(increment);
}

/// Runs one coverage-watermark execution over a verified ADR-0040 plan.
///
/// The plan's validation is ADR-0041 decision 2: evidence class 4, zero
/// historical monotonic receipt, and synthetic arrival exactly equal to the
/// decoded end-exclusive instant. Reusing it rather than restating it is what
/// keeps the successor's input semantics identical to the baseline's.
///
/// # Errors
///
/// Returns [`CoverageWatermarkError`] on a bound, a frontier inconsistency, a
/// clock fault, or any downstream stage failure. No partial result is returned.
pub fn run_coverage_watermark_replay(
    plan: CausalArchiveReplayPlan,
    registry: ExpectedStreamRegistry,
    pipeline_config: DetectorInputPipelineConfig,
    limits: CausalArchiveReplayLimits,
) -> Result<CoverageWatermarkReplayResult, CoverageWatermarkError> {
    run_coverage_watermark_replay_cancellable(plan, registry, pipeline_config, limits, &|| false)
}

/// Prepare a complete replay result with cooperative cancellation between
/// bounded record/decision groups. Cancellation returns no partial result.
///
/// # Errors
/// Returns the existing execution errors or [`CoverageWatermarkError::Cancelled`].
pub fn run_coverage_watermark_replay_cancellable(
    plan: CausalArchiveReplayPlan,
    registry: ExpectedStreamRegistry,
    pipeline_config: DetectorInputPipelineConfig,
    limits: CausalArchiveReplayLimits,
    cancelled: &dyn Fn() -> bool,
) -> Result<CoverageWatermarkReplayResult, CoverageWatermarkError> {
    run_coverage_watermark_replay_inner(plan, registry, pipeline_config, limits, None, cancelled)
}

/// Runs the same bounded historical replay with the pinned coefficients for an
/// explicitly configured archived PDR response profile.
///
/// # Errors
/// Returns the existing execution errors or [`CoverageWatermarkError::Cancelled`].
pub fn run_coverage_watermark_replay_cancellable_with_pdr_response(
    plan: CausalArchiveReplayPlan,
    registry: ExpectedStreamRegistry,
    pipeline_config: DetectorInputPipelineConfig,
    limits: CausalArchiveReplayLimits,
    pdr_response: PdrResponseCoefficients,
    cancelled: &dyn Fn() -> bool,
) -> Result<CoverageWatermarkReplayResult, CoverageWatermarkError> {
    run_coverage_watermark_replay_inner(
        plan,
        registry,
        pipeline_config,
        limits,
        Some(PdrArchiveCorrection::EntireReplay(pdr_response)),
        cancelled,
    )
}

/// Runs the registered LAF/PDR archive pair on the same verified coverage clock.
/// Each group's response is admitted and applied by its existing corrector.
///
/// # Errors
///
/// Returns an error on a different instrument scope or any normal replay failure.
pub fn run_coverage_watermark_replay_cancellable_with_laf_pdr_response(
    plan: CausalArchiveReplayPlan,
    registry: ExpectedStreamRegistry,
    pipeline_config: DetectorInputPipelineConfig,
    limits: CausalArchiveReplayLimits,
    pdr_response: PdrResponseCoefficients,
    cancelled: &dyn Fn() -> bool,
) -> Result<CoverageWatermarkReplayResult, CoverageWatermarkError> {
    if pipeline_config.response_correction_profile()
        != ResponseCorrectionProfile::NyquistRegularizedV6
        || registry.groups().count() != 2
        || !registry.groups().all(|group| {
            group.network() == "CI"
                && matches!(group.station(), "LAF" | "PDR")
                && group.location().is_empty()
                && group.channel_family() == "HH"
        })
    {
        return Err(CoverageWatermarkError::InvalidLafPdrResponseScope);
    }
    run_coverage_watermark_replay_inner(
        plan,
        registry,
        pipeline_config,
        limits,
        Some(PdrArchiveCorrection::RegisteredGroup(pdr_response)),
        cancelled,
    )
}

enum PdrArchiveCorrection {
    EntireReplay(PdrResponseCoefficients),
    RegisteredGroup(PdrResponseCoefficients),
}

fn run_coverage_watermark_replay_inner(
    plan: CausalArchiveReplayPlan,
    registry: ExpectedStreamRegistry,
    pipeline_config: DetectorInputPipelineConfig,
    limits: CausalArchiveReplayLimits,
    pdr_response: Option<PdrArchiveCorrection>,
    cancelled: &dyn Fn() -> bool,
) -> Result<CoverageWatermarkReplayResult, CoverageWatermarkError> {
    if cancelled() {
        return Err(CoverageWatermarkError::Cancelled);
    }
    let (records, plan_summary) = plan.into_parts();
    let mut stager =
        CoverageWatermarkStager::new(registry, pipeline_config, limits.max_output_frames())?;
    if let Some(correction) = pdr_response {
        stager.pipeline = match correction {
            PdrArchiveCorrection::EntireReplay(coefficients) => {
                stager.pipeline.with_pdr_response_coefficients(coefficients)
            }
            PdrArchiveCorrection::RegisteredGroup(coefficients) => {
                stager.pipeline.with_archived_pdr_correction(coefficients)
            }
        };
    }

    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(plan_summary.availability_origin_utc),
        MonotonicTimestamp::from_nanos(0),
    );
    let mut current_monotonic_nanos = 0_u64;
    let mut frames = Vec::new();
    let mut decisions = Vec::new();
    let mut barrier_reasons: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut group_last_record_indices = BTreeMap::new();

    for (record_index, (record, scheduled)) in
        records.iter().zip(&plan_summary.schedule).enumerate()
    {
        if cancelled() {
            return Err(CoverageWatermarkError::Cancelled);
        }
        // The monotonic clock advances with availability, exactly as the
        // ADR-0040 runner's does. It orders processing; it no longer decides.
        let scheduled_nanos = scheduled.scheduled_monotonic.nanos();
        if let Some(delta) = scheduled_nanos.checked_sub(current_monotonic_nanos)
            && delta != 0
        {
            clock.advance(DurationNanos::from_nanos(delta))?;
            current_monotonic_nanos = scheduled_nanos;
        }

        let availability = record_availability(record);
        let Some(identity) = record_identity(record) else {
            stager.unregistered_records = stager.unregistered_records.saturating_add(1);
            continue;
        };
        let Some(observation) = observation_for(stager.frontiers.registry(), &identity, record)
        else {
            // Not a declared stream. It gains no frontier and decides nothing,
            // ADR-0041 decision 3, and it is counted so a registry naming
            // the wrong streams cannot look like a quiet run.
            stager.unregistered_records = stager.unregistered_records.saturating_add(1);
            continue;
        };

        let covering = matches!(observation, StreamObservation::Coverage { .. });
        if let StreamObservation::Barrier { reason, .. } = observation {
            increment_barrier_reason(&mut barrier_reasons, reason, 1);
        }
        if covering {
            // Admitted before the frontier moves, so that the window the
            // watermark then decides already holds this record's samples.
            stager.pipeline.ingest(record, &clock)?;
        }
        let advance = stager.frontiers.observe(&identity, observation)?;
        if matches!(advance, Some(FrontierAdvance::GapProven { .. })) {
            increment_barrier_reason(&mut barrier_reasons, BarrierReason::ProvenGap, 1);
        }

        let group = identity.group();
        group_last_record_indices.insert(group.clone(), record_index);
        decide_group(
            &mut stager,
            &group,
            record,
            availability,
            &clock,
            &mut frames,
            &mut decisions,
        )?;
    }

    // ADR-0041 decision 5: end of input is an explicit barrier, and every
    // retained undecided window is flushed exactly once. Without it a group
    // whose third component never arrived would end the run still pending, and
    // a station that never appears in a denominator is a station that cannot be
    // reported missing.
    if !records.is_empty() {
        let groups: Vec<ExpectedGroupIdentity> = stager.grids.keys().cloned().collect();
        for group in groups {
            if cancelled() {
                return Err(CoverageWatermarkError::Cancelled);
            }
            let group_record = group_last_record_indices
                .get(&group)
                .and_then(|index| records.get(*index));
            let availability = group_record.map_or(plan_summary.last_availability_utc, |record| {
                record_availability(record)
            });
            let eof_barriers = stager.frontiers.barrier_group_counted(
                &group,
                availability,
                BarrierReason::EndOfInput,
            )?;
            increment_barrier_reason(
                &mut barrier_reasons,
                BarrierReason::EndOfInput,
                eof_barriers,
            );
            if let Some(last) = group_record {
                decide_group(
                    &mut stager,
                    &group,
                    last,
                    availability,
                    &clock,
                    &mut frames,
                    &mut decisions,
                )?;
            }
        }
    }

    // Anything still retained had no station-local watermark that reached its
    // window end. Drain it to leave the shared pipeline empty, but count rather
    // than expose those frames: they have no coverage decision and therefore
    // cannot become scientific output.
    let residual = stager.pipeline.finish(&clock)?;
    if cancelled() {
        return Err(CoverageWatermarkError::Cancelled);
    }
    let undecidable_eof_frames =
        u64::try_from(residual.len()).map_err(|_| CoverageWatermarkError::CountOverflow)?;
    for frame in residual {
        let component_group = &frame.component_window().summary().group;
        let expected_group = stager
            .group_keys
            .iter()
            .find_map(|(expected, registered)| {
                (registered == component_group).then(|| expected.clone())
            })
            .ok_or(CoverageWatermarkError::ResidualFrameWithoutExpectedGroup)?;
        let counters = stager.counters.entry(expected_group).or_default();
        counters.undecidable_eof_frames = counters.undecidable_eof_frames.saturating_add(1);
    }

    let final_clock = clock.now()?;
    let groups = stager.group_summaries()?;
    let decided_windows =
        u64::try_from(decisions.len()).map_err(|_| CoverageWatermarkError::CountOverflow)?;
    let coverage_ready_windows = groups
        .iter()
        .map(|group| group.coverage_ready_windows)
        .sum();
    let unavailable_windows = groups.iter().map(|group| group.unavailable_windows).sum();
    let decision_summary_sha256 =
        hash_serializable(b"eew-coverage-watermark-decisions-v2\0", &decisions)?;

    let summary = CoverageWatermarkReplaySummary {
        schema_version: COVERAGE_WATERMARK_REPLAY_SUMMARY_SCHEMA,
        runner_identity: COVERAGE_WATERMARK_REPLAY_IDENTITY,
        window_identity: crate::COVERAGE_WATERMARK_COMPONENT_WINDOW_IDENTITY,
        plan: plan_summary,
        frontiers: stager.frontiers.summary(),
        decided_windows,
        coverage_ready_windows,
        unavailable_windows,
        undecidable_eof_frames,
        unregistered_records: stager.unregistered_records,
        barrier_reasons: barrier_reasons
            .into_iter()
            .map(|(reason, count)| CoverageBarrierReasonCount {
                reason: reason.to_owned(),
                count,
            })
            .collect(),
        groups,
        decision_summary_sha256,
        pipeline_statistics: stager.pipeline.statistics(),
        final_clock_utc: final_clock.utc,
        final_clock_monotonic: final_clock.monotonic,
        evidence_class_note: concat!(
            "historical scientific replay, evidence class 4; establishes no captured or ",
            "modeled latency, no live completion objective, no provider availability, ",
            "no warning time, and no detector accuracy",
        ),
        warning_capability: false,
        qualification: concat!(
            "coverage-watermark component assembly and the shared detector-input chain only; ",
            "not response-removal accuracy, scientific suitability, or operational qualification",
        ),
    };

    Ok(CoverageWatermarkReplayResult {
        frames,
        decisions,
        summary,
    })
}

/// Decides every window of one group that its watermark now reaches.
fn decide_group(
    stager: &mut CoverageWatermarkStager,
    group: &ExpectedGroupIdentity,
    record: &NormalizedWaveformRecord,
    release_availability: UtcTimestamp,
    clock: &dyn Clock,
    frames: &mut Vec<DetectorInputFrame>,
    decisions: &mut Vec<CoverageWindowDecision>,
) -> Result<(), CoverageWatermarkError> {
    let Some(watermark) = stager.frontiers.decision_watermark(group) else {
        return Ok(());
    };
    let Some(grid) = stager.grids.get(group).copied() else {
        return Ok(());
    };

    // A window is decidable only once its *end* is at or below the watermark.
    // `window_containing` returns the window the watermark falls inside, whose
    // end is strictly past it, so the last decidable window is the one before.
    let through = grid.window_containing(watermark)?.previous()?;

    let group_key = match stager.group_keys.get(group) {
        Some(key) => key.clone(),
        None => {
            let key =
                ComponentGroupKey::for_record(record).map_err(DetectorInputPipelineError::from)?;
            stager.group_keys.insert(group.clone(), key.clone());
            key
        }
    };

    let released = stager
        .pipeline
        .release_through(&group_key, through, clock)?;
    let mut by_window: BTreeMap<i64, DetectorInputFrame> = BTreeMap::new();
    for frame in released {
        let index = frame
            .component_window()
            .summary()
            .window_timing_basis
            .window_index;
        by_window.insert(index, frame);
    }

    let first = match stager.decided_through.get(group) {
        Some(previous) => previous.get().checked_add(1),
        // Nothing has been decided yet, so the run starts at the earliest
        // window any contribution reached. Deciding from the beginning of the
        // epoch instead would emit billions of empty decisions.
        None => by_window.keys().next().copied(),
    };
    let Some(first) = first else {
        return Ok(());
    };
    if first > through.get() {
        // The watermark has not reached a new window; nothing new is decidable.
        // Any frames released above belong to windows already decided, which
        // would be a state fault rather than an ordinary outcome.
        if let Some((index, _)) = by_window.into_iter().next() {
            return Err(CoverageWatermarkError::WindowDecidedTwice {
                group: group.label(),
                window_index: index,
            });
        }
        return Ok(());
    }

    for index in first..=through.get() {
        if decisions.len() >= stager.max_decisions {
            return Err(CoverageWatermarkError::DecisionCapacityExceeded {
                actual: decisions.len().saturating_add(1),
                maximum: stager.max_decisions,
            });
        }
        let window = WindowIndex::from_index(index);
        let window_start_utc = grid.window_start(window)?;
        let window_end_exclusive_utc = grid.window_start(window.next()?)?;

        // ADR-0041 decision 7's no-early-release rule, checked rather than
        // assumed: nothing may be released before the availability that decided
        // it, and the watermark itself must be at or past the window's end.
        if release_availability.unix_nanos() < watermark.unix_nanos()
            || watermark.unix_nanos() < window_end_exclusive_utc.unix_nanos()
        {
            return Err(CoverageWatermarkError::ReleasedBeforeWatermark {
                group: group.label(),
                window_index: index,
                release_nanos: release_availability.unix_nanos(),
                watermark_nanos: watermark.unix_nanos(),
            });
        }

        let frame = by_window.remove(&index);
        let contributions = frame.as_ref().map_or_else(Vec::new, |frame| {
            frame
                .component_window()
                .records()
                .iter()
                .map(|record| CoverageContribution {
                    capture_record_id: record.input_record_id().to_owned(),
                    canonical_source: record
                        .admitted_miniseed()
                        .source()
                        .source()
                        .canonical()
                        .to_owned(),
                    complete_record_availability_utc: record_availability(record),
                })
                .collect()
        });
        let earliest = contributions
            .iter()
            .map(|entry| entry.complete_record_availability_utc)
            .min();
        let latest = contributions
            .iter()
            .map(|entry| entry.complete_record_availability_utc)
            .max();
        let spread = match (earliest, latest) {
            (Some(earliest), Some(latest)) => {
                u64::try_from(latest.unix_nanos().saturating_sub(earliest.unix_nanos())).ok()
            }
            _ => None,
        };

        let covered =
            stager
                .frontiers
                .group_covers(group, window_start_utc, window_end_exclusive_utc);
        let outcome = if covered && frame.is_some() {
            CoverageWindowOutcome::CoverageReady
        } else if frame.is_none() && contributions.is_empty() {
            CoverageWindowOutcome::Unavailable(CoverageUnavailable::NoContribution)
        } else {
            let missing = stager
                .frontiers
                .group_uncovered(group, window_start_utc, window_end_exclusive_utc)
                .into_iter()
                .filter_map(|(identity, last_barrier)| {
                    let stream = stager.frontiers.registry().get(&identity)?;
                    Some(MissingComponent {
                        fdsn: identity.fdsn(),
                        role: stream.role,
                        last_barrier,
                    })
                })
                .collect();
            CoverageWindowOutcome::Unavailable(CoverageUnavailable::IncompleteCoverage { missing })
        };

        let recordization_wait_nanos = release_availability
            .unix_nanos()
            .saturating_sub(window_end_exclusive_utc.unix_nanos());
        let decision = CoverageWindowDecision {
            group: group.label(),
            window_index: index,
            window_start_utc,
            window_end_exclusive_utc,
            outcome,
            decision_watermark_utc: watermark,
            release_availability_utc: release_availability,
            recordization_wait_nanos,
            earliest_contribution_availability_utc: earliest,
            latest_contribution_availability_utc: latest,
            component_availability_spread_nanos: spread,
            contributions,
        };

        let counters = stager.counters.entry(group.clone()).or_default();
        counters.decided = counters.decided.saturating_add(1);
        match decision.outcome {
            CoverageWindowOutcome::CoverageReady => {
                counters.coverage_ready = counters.coverage_ready.saturating_add(1);
            }
            CoverageWindowOutcome::Unavailable(_) => {
                counters.unavailable = counters.unavailable.saturating_add(1);
            }
        }
        counters.maximum_wait_nanos = counters.maximum_wait_nanos.max(recordization_wait_nanos);
        if let Some(spread) = spread {
            counters.maximum_spread_nanos = counters.maximum_spread_nanos.max(spread);
        }
        if let Some(frame) = frame {
            counters.frames = counters.frames.saturating_add(1);
            if frame.canonical().is_some() {
                counters.available_frames = counters.available_frames.saturating_add(1);
            }
            let hasher = stager.group_output_hashes.entry(group.clone()).or_default();
            update_scientific_hash(hasher, &frame)?;
            frames.push(frame);
        }
        decisions.push(decision);
        stager.decided_through.insert(group.clone(), window);
    }

    // Every released frame must have matched a decided window. One left over
    // means a window was released that the decision loop did not cover, which
    // would be an emitted window with no record of why.
    if let Some((index, _)) = by_window.into_iter().next() {
        return Err(CoverageWatermarkError::WindowDecidedTwice {
            group: group.label(),
            window_index: index,
        });
    }
    Ok(())
}

impl CoverageWatermarkStager {
    fn group_summaries(&self) -> Result<Vec<CoverageGroupSummary>, CoverageWatermarkError> {
        self.grids
            .keys()
            .map(|group| {
                let counters = self.counters.get(group).cloned().unwrap_or_default();
                let scientific_output_sha256 = self.group_output_hashes.get(group).map_or_else(
                    || eew_domain::ContentHash::from_bytes([0_u8; 32]).to_hex(),
                    |hasher| {
                        eew_domain::ContentHash::from_bytes(hasher.clone().finalize().into())
                            .to_hex()
                    },
                );
                Ok(CoverageGroupSummary {
                    group: group.label(),
                    decided_windows: counters.decided,
                    coverage_ready_windows: counters.coverage_ready,
                    unavailable_windows: counters.unavailable,
                    frames: counters.frames,
                    available_frames: counters.available_frames,
                    undecidable_eof_frames: counters.undecidable_eof_frames,
                    scientific_output_sha256,
                    maximum_recordization_wait_nanos: counters.maximum_wait_nanos,
                    maximum_component_availability_spread_nanos: counters.maximum_spread_nanos,
                })
            })
            .collect()
    }
}
