//! Bounded causal component-relationship observations over canonical axes.
//!
//! This first seam reports centered zero-lag correlation for the three
//! canonical axis pairs. It is deliberately an observation-only diagnostic:
//! no correlation threshold changes station eligibility or emits a numeric
//! weight. The EarthScope MUSTANG cross-talk metric is retained as a conceptual
//! reference, not an equivalence claim; that metric uses event-selected
//! 30-minute windows, while this implementation uses a caller-owned causal
//! trailing sample window.

use std::collections::{BTreeMap, VecDeque};

use eew_domain::{ContentHash, UtcTimestamp};
use eew_ingest::{DEFAULT_MAX_MINISEED_SAMPLES, TimingPrecisionBasis};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    CanonicalOrientationAvailability, CanonicalOrientationComponentWindow,
    CanonicalOrientationComponentWindowSummary, CanonicalOrientationConfig,
    CanonicalOrientationDesignSummary, CanonicalOrientationUnavailableReason, CanonicalZneSamples,
    CanonicalZneVector, CausalPassbandConfig, CausalResamplingConfig,
    CausalResamplingDesignSummary, CausalResponseCorrectionDesign, ComponentGroupKey,
    InstrumentSensitivityBasis, PhysicalUnit, ResamplingContinuity,
};

/// Stable identity for the first component-coherence observation boundary.
pub const COMPONENT_COHERENCE_IDENTITY: &str =
    "eew-core/causal-centered-zero-lag-component-correlation/1";
/// Exact analytical definition used by the project-authored reference cases.
pub const COMPONENT_COHERENCE_REFERENCE_IDENTITY: &str =
    "analytical-centered-pearson-correlation/1";
/// Conceptual seismic-QC comparison; the runtime deliberately is not equivalent.
pub const EARTHSCOPE_MUSTANG_CROSS_TALK_REFERENCE: &str =
    "https://service.earthscope.org/mustang/metrics/docs/1/desc/cross_talk/";
/// The observation uses no samples after its reported end time.
pub const COMPONENT_COHERENCE_LOOKAHEAD_SAMPLES: usize = 0;
/// Registered default minimum contiguous valid canonical samples.
pub const DEFAULT_COMPONENT_COHERENCE_MINIMUM_VALID_SAMPLES: usize = 32;
/// Registered default trailing analysis window.
pub const DEFAULT_COMPONENT_COHERENCE_ANALYSIS_WINDOW_SAMPLES: usize = 256;
/// Registered default number of independently tracked instrument groups.
pub const DEFAULT_COMPONENT_COHERENCE_MAX_TRACKED_GROUPS: usize = 1_024;
/// Compiled analysis-window ceiling.
pub const MAX_COMPONENT_COHERENCE_ANALYSIS_WINDOW_SAMPLES: usize = 65_536;
/// Compiled tracked-group ceiling.
pub const MAX_COMPONENT_COHERENCE_TRACKED_GROUPS: usize = 100_000;
/// Compiled input-vector ceiling inherited from canonical orientation.
pub const MAX_COMPONENT_COHERENCE_INPUT_VECTORS: usize = 1_048_576;
/// Scale-free numerical floor, not a physical signal-amplitude threshold.
pub const COMPONENT_COHERENCE_NORMALIZED_CENTERED_ENERGY_FLOOR: f64 =
    4_096.0 * f64::EPSILON * f64::EPSILON;
/// Tolerance used only to clamp roundoff just outside the correlation bounds.
pub const COMPONENT_COHERENCE_BOUND_ROUNDOFF_TOLERANCE: f64 = 1.0e-12;

/// Caller-owned engineering and resource bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ComponentCoherenceConfig {
    minimum_valid_samples: usize,
    analysis_window_samples: usize,
    maximum_tracked_groups: usize,
    maximum_input_vectors: usize,
}

impl ComponentCoherenceConfig {
    pub fn new(
        minimum_valid_samples: usize,
        analysis_window_samples: usize,
        maximum_tracked_groups: usize,
        maximum_input_vectors: usize,
    ) -> Result<Self, ComponentCoherenceError> {
        if !(2..=MAX_COMPONENT_COHERENCE_ANALYSIS_WINDOW_SAMPLES).contains(&minimum_valid_samples) {
            return Err(ComponentCoherenceError::InvalidConfig {
                reason: "minimum valid samples must be between 2 and 65,536",
            });
        }
        if !(minimum_valid_samples..=MAX_COMPONENT_COHERENCE_ANALYSIS_WINDOW_SAMPLES)
            .contains(&analysis_window_samples)
        {
            return Err(ComponentCoherenceError::InvalidConfig {
                reason: "analysis window must be at least the minimum valid samples and at most 65,536",
            });
        }
        if !(1..=MAX_COMPONENT_COHERENCE_TRACKED_GROUPS).contains(&maximum_tracked_groups) {
            return Err(ComponentCoherenceError::InvalidConfig {
                reason: "tracked-group capacity must be between 1 and 100,000",
            });
        }
        if !(1..=MAX_COMPONENT_COHERENCE_INPUT_VECTORS).contains(&maximum_input_vectors) {
            return Err(ComponentCoherenceError::InvalidConfig {
                reason: "input-vector capacity must be between 1 and 1,048,576",
            });
        }
        Ok(Self {
            minimum_valid_samples,
            analysis_window_samples,
            maximum_tracked_groups,
            maximum_input_vectors,
        })
    }

    #[must_use]
    pub const fn bounded() -> Self {
        Self {
            minimum_valid_samples: DEFAULT_COMPONENT_COHERENCE_MINIMUM_VALID_SAMPLES,
            analysis_window_samples: DEFAULT_COMPONENT_COHERENCE_ANALYSIS_WINDOW_SAMPLES,
            maximum_tracked_groups: DEFAULT_COMPONENT_COHERENCE_MAX_TRACKED_GROUPS,
            maximum_input_vectors: DEFAULT_MAX_MINISEED_SAMPLES,
        }
    }

    #[must_use]
    pub const fn minimum_valid_samples(self) -> usize {
        self.minimum_valid_samples
    }

    #[must_use]
    pub const fn analysis_window_samples(self) -> usize {
        self.analysis_window_samples
    }

    #[must_use]
    pub const fn maximum_tracked_groups(self) -> usize {
        self.maximum_tracked_groups
    }

    #[must_use]
    pub const fn maximum_input_vectors(self) -> usize {
        self.maximum_input_vectors
    }
}

impl Default for ComponentCoherenceConfig {
    fn default() -> Self {
        Self::bounded()
    }
}

/// Canonical axis used by a pairwise observation or unavailable reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentCoherenceAxis {
    ZUp,
    North,
    East,
}

impl ComponentCoherenceAxis {
    const ALL: [Self; 3] = [Self::ZUp, Self::North, Self::East];

    const fn index(self) -> usize {
        match self {
            Self::ZUp => 0,
            Self::North => 1,
            Self::East => 2,
        }
    }
}

/// One centered zero-lag pair result.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct ComponentPairCorrelation {
    pub first_axis: ComponentCoherenceAxis,
    pub second_axis: ComponentCoherenceAxis,
    pub centered_zero_lag_correlation: f64,
    pub squared_correlation: f64,
}

/// Why a current coherence observation is unavailable.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ComponentCoherenceUnavailableReason {
    CanonicalOrientationUnavailable {
        detail: CanonicalOrientationUnavailableReason,
    },
    NoValidCanonicalSamples,
    InsufficientValidSamples {
        retained: usize,
        required: usize,
    },
    NumericallyConstantAxis {
        axis: ComponentCoherenceAxis,
        normalized_centered_energy_per_sample: f64,
        maximum: f64,
    },
}

/// Availability is separate from upstream canonical-orientation availability.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ComponentCoherenceAvailability {
    Available {
        pairwise_centered_zero_lag_correlations: [ComponentPairCorrelation; 3],
        maximum_absolute_correlation: f64,
        normalized_centered_energy_per_sample_zne: [f64; 3],
    },
    Unavailable {
        reason: ComponentCoherenceUnavailableReason,
    },
}

/// This seam never converts an uncalibrated correlation into a weight change.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentCoherenceUseRecommendation {
    ObservationOnlyNoAutomaticWeightChange,
    UnavailableNoInference,
}

/// Why retained causal component history was restarted.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ComponentCoherenceResetReason {
    AnalyzerStateMissing,
    UpstreamResamplingReset {
        canonical_sources: Vec<String>,
    },
    InputBasisChanged {
        previous: ContentHash,
        current: ContentHash,
    },
    InputWindowDiscontinuity {
        expected_window_index: i64,
        observed_window_index: i64,
    },
    InputValidityDiscontinuity {
        invalid_prefix_samples: usize,
    },
    InputWindowWithoutValidSamples,
    UpstreamOrientationUnavailable,
}

/// Relation between this analysis window and retained prior component history.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ComponentCoherenceContinuity {
    FirstObserved,
    Continuous,
    Reset {
        reasons: Vec<ComponentCoherenceResetReason>,
    },
}

/// Exact bounded reference to one canonical product contributing samples.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ComponentCoherenceInputSegmentSummary {
    pub orientation_input_component_set_sha256: ContentHash,
    pub orientation_output_z_up_value_sha256: ContentHash,
    pub orientation_output_north_value_sha256: ContentHash,
    pub orientation_output_east_value_sha256: ContentHash,
    pub orientation_geometry_sha256: ContentHash,
    pub orientation_output_start_utc: UtcTimestamp,
    pub orientation_output_end_exclusive_utc: UtcTimestamp,
    pub input_window_index: i64,
    pub output_grid_phase_nanos: i64,
    pub timing_precision_basis: TimingPrecisionBasis,
    pub timing_quantum_nanos: u64,
    pub included_start_sample_index: usize,
    pub included_sample_count: usize,
}

/// Value-free summary of one causal component-coherence attempt.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ComponentCoherenceWindowSummary {
    pub schema_version: &'static str,
    pub coherence_identity: &'static str,
    pub analytical_reference_identity: &'static str,
    pub conceptual_seismic_qc_reference: &'static str,
    pub conceptual_reference_equivalent: bool,
    pub config: ComponentCoherenceConfig,
    pub orientation_window: CanonicalOrientationComponentWindowSummary,
    pub continuity: ComponentCoherenceContinuity,
    pub availability: ComponentCoherenceAvailability,
    pub recommendation: ComponentCoherenceUseRecommendation,
    pub current_window_valid_vectors: usize,
    pub retained_vectors_before_input: usize,
    pub discarded_retained_vectors_on_reset: usize,
    pub retained_vectors_after_input: usize,
    pub analysis_start_utc: Option<UtcTimestamp>,
    pub analysis_end_exclusive_utc: Option<UtcTimestamp>,
    pub target_sample_rate_hz: Option<u32>,
    pub target_sample_period_nanos: Option<u64>,
    pub analysis_duration_nanos: Option<u64>,
    pub analysis_nominal_sample_duration_nanos: Option<u64>,
    pub analysis_input_segments: Vec<ComponentCoherenceInputSegmentSummary>,
    pub analysis_basis_sha256: Option<ContentHash>,
    pub analysis_input_lineage_sha256: Option<ContentHash>,
    pub observation_sha256: Option<ContentHash>,
    pub upstream_reset_channels: usize,
    pub state_reset: bool,
    pub centered: bool,
    pub zero_lag: bool,
    pub spectral_coherence: bool,
    pub event_selected: bool,
    pub causal: bool,
    pub lookahead_samples: usize,
    pub retained_cross_window_state: bool,
    pub original_records_retained: bool,
    pub canonical_values_retained: bool,
    pub sample_values_displayed: bool,
    pub health_classification_calibrated: bool,
    pub numeric_station_weight_emitted: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

/// One observation result. Canonical values remain owned by the upstream product.
#[derive(Clone, Debug, PartialEq)]
pub struct ComponentCoherenceWindow {
    summary: ComponentCoherenceWindowSummary,
}

impl ComponentCoherenceWindow {
    #[must_use]
    pub const fn summary(&self) -> &ComponentCoherenceWindowSummary {
        &self.summary
    }
}

/// Bounded analyzer statistics.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ComponentCoherenceStatistics {
    pub schema_version: &'static str,
    pub input_windows: u64,
    pub available_windows: u64,
    pub unavailable_windows: u64,
    pub warmup_windows: u64,
    pub numerically_constant_windows: u64,
    pub upstream_unavailable_windows: u64,
    pub state_resets: u64,
    pub explicit_resets: u64,
    pub overload_rejections: u64,
    pub input_vectors: u64,
    pub input_valid_vectors: u64,
    pub analyzed_vectors: u64,
    pub retained_vectors: usize,
    pub retained_lineage_segments: usize,
    pub tracked_groups: usize,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    input_windows: u64,
    available_windows: u64,
    unavailable_windows: u64,
    warmup_windows: u64,
    numerically_constant_windows: u64,
    upstream_unavailable_windows: u64,
    state_resets: u64,
    explicit_resets: u64,
    overload_rejections: u64,
    input_vectors: u64,
    input_valid_vectors: u64,
    analyzed_vectors: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct CoherenceInputBasisIdentity {
    canonical_source: String,
    azimuth_degrees: f64,
    dip_degrees: f64,
    direction_cosines_zne: [f64; 3],
    metadata_epoch_sha256: ContentHash,
    response_sha256: ContentHash,
    resampling_method_identity: &'static str,
    resampling_config: CausalResamplingConfig,
    resampling_design: CausalResamplingDesignSummary,
    correction_method_identity: &'static str,
    correction_config: CausalPassbandConfig,
    correction_design: CausalResponseCorrectionDesign,
    correction_input_basis: InstrumentSensitivityBasis,
    retained_response_model_sha256: ContentHash,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct CoherenceBasisIdentity {
    schema_version: &'static str,
    orientation_identity: &'static str,
    orientation_config: CanonicalOrientationConfig,
    orientation_design: CanonicalOrientationDesignSummary,
    unit: PhysicalUnit,
    target_sample_rate_hz: u32,
    signal_group_delay_target_samples: usize,
    signal_group_delay_nanos: u64,
    output_grid_anchor: &'static str,
    output_timestamp_semantics: &'static str,
    inputs: Vec<CoherenceInputBasisIdentity>,
}

#[derive(Clone, Debug)]
struct GroupState {
    basis: CoherenceBasisIdentity,
    basis_sha256: ContentHash,
    samples: VecDeque<CanonicalZneVector>,
    segments: VecDeque<ComponentCoherenceInputSegmentSummary>,
    last_window_index: i64,
}

impl GroupState {
    fn new(basis: CoherenceBasisIdentity, basis_sha256: ContentHash, window_index: i64) -> Self {
        Self {
            basis,
            basis_sha256,
            samples: VecDeque::new(),
            segments: VecDeque::new(),
            last_window_index: window_index,
        }
    }
}

/// Hard failures indicate broken lineage, non-finite arithmetic, or bounds.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum ComponentCoherenceError {
    #[error("invalid component-coherence configuration: {reason}")]
    InvalidConfig { reason: &'static str },
    #[error("canonical-orientation window and retained summary disagree")]
    InputSummaryMismatch,
    #[error("component-coherence basis could not be serialized deterministically")]
    BasisSerialization,
    #[error("tracked component-coherence group capacity {capacity} is full")]
    TrackedGroupCapacityExceeded { capacity: usize },
    #[error("orientation product has {actual} vectors; coherence maximum is {maximum}")]
    InputVectorCapacityExceeded { actual: usize, maximum: usize },
    #[error("component-coherence state allocation failed for {requested} vectors")]
    StateAllocationFailed { requested: usize },
    #[error("non-finite canonical coherence input on {axis:?} at sample {sample_index}")]
    NonFiniteInput {
        axis: ComponentCoherenceAxis,
        sample_index: usize,
    },
    #[error("non-finite component-coherence arithmetic")]
    NonFiniteArithmetic,
    #[error("centered correlation {observed} exceeded [-1, 1] beyond tolerance")]
    CorrelationOutsideBounds { observed: f64 },
    #[error("component-coherence UTC arithmetic overflow")]
    TimeArithmeticOverflow,
    #[error("component-coherence sample arithmetic overflow")]
    SampleArithmeticOverflow,
    #[error("component-coherence statistics counter overflow")]
    CounterOverflow,
}

/// Bounded causal analyzer with transactional state updates.
#[derive(Clone, Debug)]
pub struct ComponentCoherenceAnalyzer {
    config: ComponentCoherenceConfig,
    groups: BTreeMap<ComponentGroupKey, GroupState>,
    counters: Counters,
}

impl ComponentCoherenceAnalyzer {
    #[must_use]
    pub fn new(config: ComponentCoherenceConfig) -> Self {
        Self {
            config,
            groups: BTreeMap::new(),
            counters: Counters::default(),
        }
    }

    #[must_use]
    pub const fn config(&self) -> ComponentCoherenceConfig {
        self.config
    }

    pub fn process_window(
        &mut self,
        input: &CanonicalOrientationComponentWindow,
    ) -> Result<ComponentCoherenceWindow, ComponentCoherenceError> {
        let key = group_key(input).clone();
        let prior_state = self.groups.get(&key).cloned();
        let prior_counters = self.counters.clone();
        match self.process_window_inner(input, key.clone()) {
            Ok(output) => Ok(output),
            Err(error) => {
                if let Some(state) = prior_state {
                    self.groups.insert(key, state);
                } else {
                    self.groups.remove(&key);
                }
                self.counters = prior_counters;
                if matches!(
                    error,
                    ComponentCoherenceError::TrackedGroupCapacityExceeded { .. }
                        | ComponentCoherenceError::InputVectorCapacityExceeded { .. }
                        | ComponentCoherenceError::StateAllocationFailed { .. }
                ) {
                    bump(&mut self.counters.overload_rejections)?;
                }
                Err(error)
            }
        }
    }

    /// Discards one component group's retained rolling window.
    ///
    /// The station-local half of the incomplete-window barrier. This analyzer
    /// keys its state by group rather than by stream, so its barrier is
    /// group-shaped where the per-stream stages take a set of sources; the
    /// effect is the same and the scope is the same station.
    pub fn reset_group(
        &mut self,
        group: &ComponentGroupKey,
    ) -> Result<bool, ComponentCoherenceError> {
        let removed = self.groups.remove(group).is_some();
        if removed {
            bump(&mut self.counters.explicit_resets)?;
        }
        Ok(removed)
    }

    /// Clears all retained rolling windows. A later continuous input reports
    /// `analyzer_state_missing`, matching the other causal analyzers.
    pub fn reset(&mut self) -> Result<(), ComponentCoherenceError> {
        self.groups.clear();
        bump(&mut self.counters.explicit_resets)
    }

    #[must_use]
    pub fn statistics(&self) -> ComponentCoherenceStatistics {
        ComponentCoherenceStatistics {
            schema_version: "eew.component-coherence.statistics/1",
            input_windows: self.counters.input_windows,
            available_windows: self.counters.available_windows,
            unavailable_windows: self.counters.unavailable_windows,
            warmup_windows: self.counters.warmup_windows,
            numerically_constant_windows: self.counters.numerically_constant_windows,
            upstream_unavailable_windows: self.counters.upstream_unavailable_windows,
            state_resets: self.counters.state_resets,
            explicit_resets: self.counters.explicit_resets,
            overload_rejections: self.counters.overload_rejections,
            input_vectors: self.counters.input_vectors,
            input_valid_vectors: self.counters.input_valid_vectors,
            analyzed_vectors: self.counters.analyzed_vectors,
            retained_vectors: self.groups.values().map(|state| state.samples.len()).sum(),
            retained_lineage_segments: self.groups.values().map(|state| state.segments.len()).sum(),
            tracked_groups: self.groups.len(),
        }
    }

    fn process_window_inner(
        &mut self,
        input: &CanonicalOrientationComponentWindow,
        key: ComponentGroupKey,
    ) -> Result<ComponentCoherenceWindow, ComponentCoherenceError> {
        validate_input(input)?;
        let summary = input.summary();
        let input_vector_count = summary.output_vector_count;
        if input_vector_count > self.config.maximum_input_vectors() {
            return Err(ComponentCoherenceError::InputVectorCapacityExceeded {
                actual: input_vector_count,
                maximum: self.config.maximum_input_vectors(),
            });
        }

        let (canonical, orientation_unavailable) = match (&summary.availability, input.canonical())
        {
            (CanonicalOrientationAvailability::Available { .. }, Some(canonical)) => {
                (Some(canonical), None)
            }
            (CanonicalOrientationAvailability::Unavailable { reason }, None) => {
                (None, Some(reason.clone()))
            }
            _ => return Err(ComponentCoherenceError::InputSummaryMismatch),
        };

        if let Some(reason) = orientation_unavailable {
            let retained_vectors_before_input =
                self.groups.get(&key).map_or(0, |state| state.samples.len());
            let state_reset = self.groups.remove(&key).is_some();
            if state_reset {
                bump(&mut self.counters.state_resets)?;
            }
            bump(&mut self.counters.input_windows)?;
            bump(&mut self.counters.unavailable_windows)?;
            bump(&mut self.counters.upstream_unavailable_windows)?;
            bump_by(&mut self.counters.input_vectors, input_vector_count)?;
            return Ok(unavailable_window(
                self.config,
                summary,
                ComponentCoherenceContinuity::Reset {
                    reasons: vec![ComponentCoherenceResetReason::UpstreamOrientationUnavailable],
                },
                ComponentCoherenceUnavailableReason::CanonicalOrientationUnavailable {
                    detail: reason,
                },
                0,
                retained_vectors_before_input,
                retained_vectors_before_input,
                0,
                None,
                None,
                Vec::new(),
                None,
                None,
                state_reset,
            ));
        }

        let canonical = canonical.ok_or(ComponentCoherenceError::InputSummaryMismatch)?;
        let Some(valid_from) = canonical.validity().valid_from_output_sample_index else {
            let retained_vectors_before_input =
                self.groups.get(&key).map_or(0, |state| state.samples.len());
            let state_reset = self.groups.remove(&key).is_some();
            if state_reset {
                bump(&mut self.counters.state_resets)?;
            }
            bump(&mut self.counters.input_windows)?;
            bump(&mut self.counters.unavailable_windows)?;
            bump(&mut self.counters.warmup_windows)?;
            bump_by(&mut self.counters.input_vectors, input_vector_count)?;
            return Ok(unavailable_window(
                self.config,
                summary,
                ComponentCoherenceContinuity::Reset {
                    reasons: vec![ComponentCoherenceResetReason::InputWindowWithoutValidSamples],
                },
                ComponentCoherenceUnavailableReason::NoValidCanonicalSamples,
                0,
                retained_vectors_before_input,
                retained_vectors_before_input,
                0,
                None,
                None,
                Vec::new(),
                None,
                None,
                state_reset,
            ));
        };
        if valid_from >= canonical.values().len()
            || canonical.validity().valid_sample_count != canonical.values().len() - valid_from
        {
            return Err(ComponentCoherenceError::InputSummaryMismatch);
        }

        let output_start = canonical
            .output_start_utc()
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?;
        let output_end = canonical
            .output_end_exclusive_utc()
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?;
        let input_window_index = canonical.basis().input_window_index;
        let target_sample_rate_hz = canonical.basis().target_sample_rate_hz;
        let target_sample_period_nanos = sample_period_nanos(target_sample_rate_hz)?;
        validate_output_span(
            output_start,
            output_end,
            canonical.values().len(),
            target_sample_period_nanos,
        )?;

        let basis = basis_identity(canonical);
        let basis_sha256 = hash_json(&basis)?;
        let upstream_reset_sources = summary
            .input_components
            .iter()
            .filter(|component| matches!(component.continuity, ResamplingContinuity::Reset { .. }))
            .map(|component| component.canonical_source.clone())
            .collect::<Vec<_>>();
        let all_upstream_first = summary
            .input_components
            .iter()
            .all(|component| matches!(component.continuity, ResamplingContinuity::FirstObserved));

        let mut reset_reasons = Vec::new();
        let had_prior_state = self.groups.contains_key(&key);
        let retained_vectors_before_input =
            self.groups.get(&key).map_or(0, |state| state.samples.len());
        if let Some(state) = self.groups.get(&key) {
            if !upstream_reset_sources.is_empty() {
                reset_reasons.push(ComponentCoherenceResetReason::UpstreamResamplingReset {
                    canonical_sources: upstream_reset_sources.clone(),
                });
            }
            if state.basis != basis {
                reset_reasons.push(ComponentCoherenceResetReason::InputBasisChanged {
                    previous: state.basis_sha256,
                    current: basis_sha256,
                });
            }
            let expected_window_index = state
                .last_window_index
                .checked_add(1)
                .ok_or(ComponentCoherenceError::TimeArithmeticOverflow)?;
            if expected_window_index != input_window_index {
                reset_reasons.push(ComponentCoherenceResetReason::InputWindowDiscontinuity {
                    expected_window_index,
                    observed_window_index: input_window_index,
                });
            }
            if valid_from > 0 {
                reset_reasons.push(ComponentCoherenceResetReason::InputValidityDiscontinuity {
                    invalid_prefix_samples: valid_from,
                });
            }
        } else if !all_upstream_first {
            reset_reasons.push(ComponentCoherenceResetReason::AnalyzerStateMissing);
            if !upstream_reset_sources.is_empty() {
                reset_reasons.push(ComponentCoherenceResetReason::UpstreamResamplingReset {
                    canonical_sources: upstream_reset_sources,
                });
            }
        }
        sort_reset_reasons(&mut reset_reasons);

        let state_reset = had_prior_state && !reset_reasons.is_empty();
        if state_reset {
            self.groups.remove(&key);
            bump(&mut self.counters.state_resets)?;
        }
        if !self.groups.contains_key(&key)
            && self.groups.len() >= self.config.maximum_tracked_groups()
        {
            return Err(ComponentCoherenceError::TrackedGroupCapacityExceeded {
                capacity: self.config.maximum_tracked_groups(),
            });
        }
        self.groups
            .entry(key.clone())
            .or_insert_with(|| GroupState::new(basis.clone(), basis_sha256, input_window_index));
        let continuity = if reset_reasons.is_empty() {
            if !had_prior_state && all_upstream_first {
                ComponentCoherenceContinuity::FirstObserved
            } else {
                ComponentCoherenceContinuity::Continuous
            }
        } else {
            ComponentCoherenceContinuity::Reset {
                reasons: reset_reasons,
            }
        };

        let state = self
            .groups
            .get_mut(&key)
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?;
        state.last_window_index = input_window_index;
        let current_window_valid_vectors = canonical.values().len() - valid_from;
        append_valid_vectors(
            state,
            canonical,
            summary,
            valid_from,
            self.config.analysis_window_samples(),
        )?;
        let retained_vectors_after_input = state.samples.len();
        let analysis_nominal_sample_duration_nanos =
            duration_nanos(retained_vectors_after_input, target_sample_period_nanos)?;
        let segments = state.segments.iter().cloned().collect::<Vec<_>>();
        let first_segment = segments
            .first()
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?;
        let first_offset_nanos = duration_nanos(
            first_segment.included_start_sample_index,
            target_sample_period_nanos,
        )?;
        let analysis_start_utc = add_nanos(
            first_segment.orientation_output_start_utc,
            first_offset_nanos,
        )?;
        let analysis_duration_nanos = output_end
            .unix_nanos()
            .checked_sub(analysis_start_utc.unix_nanos())
            .and_then(|value| u64::try_from(value).ok())
            .ok_or(ComponentCoherenceError::TimeArithmeticOverflow)?;
        let analysis_input_lineage_sha256 =
            lineage_hash(state.basis_sha256, &segments, retained_vectors_after_input)?;

        let calculation = if retained_vectors_after_input < self.config.minimum_valid_samples() {
            Calculation::Unavailable(
                ComponentCoherenceUnavailableReason::InsufficientValidSamples {
                    retained: retained_vectors_after_input,
                    required: self.config.minimum_valid_samples(),
                },
            )
        } else {
            calculate_correlations(&state.samples)?
        };

        bump(&mut self.counters.input_windows)?;
        bump_by(&mut self.counters.input_vectors, input_vector_count)?;
        bump_by(
            &mut self.counters.input_valid_vectors,
            current_window_valid_vectors,
        )?;

        let (availability, recommendation, observation_sha256) = match calculation {
            Calculation::Available(metrics) => {
                bump(&mut self.counters.available_windows)?;
                bump_by(
                    &mut self.counters.analyzed_vectors,
                    retained_vectors_after_input,
                )?;
                let observation_sha256 = observation_hash(
                    self.config,
                    analysis_input_lineage_sha256,
                    analysis_start_utc,
                    output_end,
                    &metrics,
                )?;
                (
                    ComponentCoherenceAvailability::Available {
                        pairwise_centered_zero_lag_correlations: metrics.pairs,
                        maximum_absolute_correlation: metrics.maximum_absolute_correlation,
                        normalized_centered_energy_per_sample_zne: metrics
                            .normalized_centered_energy_per_sample_zne,
                    },
                    ComponentCoherenceUseRecommendation::ObservationOnlyNoAutomaticWeightChange,
                    Some(observation_sha256),
                )
            }
            Calculation::Unavailable(reason) => {
                bump(&mut self.counters.unavailable_windows)?;
                match reason {
                    ComponentCoherenceUnavailableReason::InsufficientValidSamples { .. } => {
                        bump(&mut self.counters.warmup_windows)?;
                    }
                    ComponentCoherenceUnavailableReason::NumericallyConstantAxis { .. } => {
                        bump(&mut self.counters.numerically_constant_windows)?;
                    }
                    ComponentCoherenceUnavailableReason::CanonicalOrientationUnavailable {
                        ..
                    }
                    | ComponentCoherenceUnavailableReason::NoValidCanonicalSamples => {}
                }
                (
                    ComponentCoherenceAvailability::Unavailable { reason },
                    ComponentCoherenceUseRecommendation::UnavailableNoInference,
                    None,
                )
            }
        };

        Ok(ComponentCoherenceWindow {
            summary: ComponentCoherenceWindowSummary {
                schema_version: "eew.component-coherence-window.summary/4",
                coherence_identity: COMPONENT_COHERENCE_IDENTITY,
                analytical_reference_identity: COMPONENT_COHERENCE_REFERENCE_IDENTITY,
                conceptual_seismic_qc_reference: EARTHSCOPE_MUSTANG_CROSS_TALK_REFERENCE,
                conceptual_reference_equivalent: false,
                config: self.config,
                orientation_window: summary.clone(),
                continuity,
                availability,
                recommendation,
                current_window_valid_vectors,
                retained_vectors_before_input,
                discarded_retained_vectors_on_reset: if state_reset {
                    retained_vectors_before_input
                } else {
                    0
                },
                retained_vectors_after_input,
                analysis_start_utc: Some(analysis_start_utc),
                analysis_end_exclusive_utc: Some(output_end),
                target_sample_rate_hz: Some(target_sample_rate_hz),
                target_sample_period_nanos: Some(target_sample_period_nanos),
                analysis_duration_nanos: Some(analysis_duration_nanos),
                analysis_nominal_sample_duration_nanos: Some(
                    analysis_nominal_sample_duration_nanos,
                ),
                analysis_input_segments: segments,
                analysis_basis_sha256: Some(state.basis_sha256),
                analysis_input_lineage_sha256: Some(analysis_input_lineage_sha256),
                observation_sha256,
                upstream_reset_channels: summary.upstream_reset_channels,
                state_reset,
                centered: true,
                zero_lag: true,
                spectral_coherence: false,
                event_selected: false,
                causal: true,
                lookahead_samples: COMPONENT_COHERENCE_LOOKAHEAD_SAMPLES,
                retained_cross_window_state: true,
                original_records_retained: summary.original_records_retained,
                canonical_values_retained: summary.canonical_zne_values_retained,
                sample_values_displayed: false,
                health_classification_calibrated: false,
                numeric_station_weight_emitted: false,
                experimental: true,
                warning_capability: false,
                qualification: "causal centered zero-lag canonical-component correlation observation only; not EarthScope MUSTANG cross_talk equivalence, spectral coherence, a calibrated health classifier, numeric station weight, scientific accuracy, or operational qualification",
            },
        })
    }
}

fn group_key(input: &CanonicalOrientationComponentWindow) -> &ComponentGroupKey {
    &input
        .summary()
        .resampling_window
        .correction_window
        .health_assessed_window
        .component_window
        .group
}

fn validate_input(
    input: &CanonicalOrientationComponentWindow,
) -> Result<(), ComponentCoherenceError> {
    let summary = input.summary();
    match (&summary.availability, input.canonical()) {
        (CanonicalOrientationAvailability::Unavailable { .. }, None) => {
            if summary.output_vector_count != 0
                || summary.output_start_utc.is_some()
                || summary.output_end_exclusive_utc.is_some()
                || summary.validity.is_some()
                || summary.input_component_set_sha256.is_some()
                || summary.output_z_up_value_sha256.is_some()
                || summary.output_north_value_sha256.is_some()
                || summary.output_east_value_sha256.is_some()
                || summary.canonical_zne_values_retained
            {
                return Err(ComponentCoherenceError::InputSummaryMismatch);
            }
        }
        (
            CanonicalOrientationAvailability::Available {
                unit,
                target_sample_rate_hz,
            },
            Some(values),
        ) => {
            if values.unit() != *unit
                || values.basis().target_sample_rate_hz != *target_sample_rate_hz
                || summary.output_vector_count != values.values().len()
                || summary.output_start_utc != values.output_start_utc()
                || summary.output_end_exclusive_utc != values.output_end_exclusive_utc()
                || summary.validity.as_ref() != Some(values.validity())
                || summary.input_component_set_sha256.is_none()
                || summary.output_z_up_value_sha256.is_none()
                || summary.output_north_value_sha256.is_none()
                || summary.output_east_value_sha256.is_none()
                || summary.design.as_ref() != Some(&values.basis().design)
                || summary.config != values.basis().config
                || !summary.canonical_zne_values_retained
                || !summary.response_removed
                || !values.basis().response_removed
                || summary.sample_values_displayed
            {
                return Err(ComponentCoherenceError::InputSummaryMismatch);
            }
        }
        _ => return Err(ComponentCoherenceError::InputSummaryMismatch),
    }
    Ok(())
}

fn basis_identity(canonical: &CanonicalZneSamples) -> CoherenceBasisIdentity {
    let inputs = canonical
        .basis()
        .inputs
        .iter()
        .map(|input| {
            let resampling = &input.resampling_basis;
            let correction = &resampling.input_basis;
            CoherenceInputBasisIdentity {
                canonical_source: input.canonical_source.clone(),
                azimuth_degrees: input.azimuth_degrees,
                dip_degrees: input.dip_degrees,
                direction_cosines_zne: input.direction_cosines_zne,
                metadata_epoch_sha256: input.metadata_epoch_sha256,
                response_sha256: input.response_sha256,
                resampling_method_identity: resampling.method_identity,
                resampling_config: resampling.config,
                resampling_design: resampling.design.clone(),
                correction_method_identity: correction.method_identity,
                correction_config: correction.config,
                correction_design: correction.design.clone(),
                correction_input_basis: correction.input_basis.clone(),
                retained_response_model_sha256: correction.retained_response_model_sha256,
            }
        })
        .collect();
    CoherenceBasisIdentity {
        schema_version: "eew.component-coherence-basis-identity/2",
        orientation_identity: canonical.basis().method_identity,
        orientation_config: canonical.basis().config,
        orientation_design: canonical.basis().design.clone(),
        unit: canonical.unit(),
        target_sample_rate_hz: canonical.basis().target_sample_rate_hz,
        signal_group_delay_target_samples: canonical.basis().signal_group_delay_target_samples,
        signal_group_delay_nanos: canonical.basis().signal_group_delay_nanos,
        output_grid_anchor: canonical.basis().output_grid_anchor,
        output_timestamp_semantics: canonical.basis().output_timestamp_semantics,
        inputs,
    }
}

fn append_valid_vectors(
    state: &mut GroupState,
    canonical: &CanonicalZneSamples,
    summary: &CanonicalOrientationComponentWindowSummary,
    valid_from: usize,
    analysis_window_samples: usize,
) -> Result<(), ComponentCoherenceError> {
    let values = canonical.values();
    let current_valid = values.len() - valid_from;
    let included_start = if current_valid >= analysis_window_samples {
        state.samples.clear();
        state.segments.clear();
        values.len() - analysis_window_samples
    } else {
        valid_from
    };
    let included = &values[included_start..];
    state.samples.try_reserve(included.len()).map_err(|_| {
        ComponentCoherenceError::StateAllocationFailed {
            requested: included.len(),
        }
    })?;
    state.samples.extend(included.iter().copied());

    let segment = segment_summary(summary, included_start, included.len())?;
    state
        .segments
        .try_reserve(1)
        .map_err(|_| ComponentCoherenceError::StateAllocationFailed { requested: 1 })?;
    state.segments.push_back(segment);

    let overflow = state.samples.len().saturating_sub(analysis_window_samples);
    for _ in 0..overflow {
        state.samples.pop_front();
    }
    trim_segments(&mut state.segments, overflow)?;
    let segment_samples = state.segments.iter().try_fold(0_usize, |total, segment| {
        total
            .checked_add(segment.included_sample_count)
            .ok_or(ComponentCoherenceError::SampleArithmeticOverflow)
    })?;
    if segment_samples != state.samples.len() {
        return Err(ComponentCoherenceError::InputSummaryMismatch);
    }
    Ok(())
}

fn segment_summary(
    summary: &CanonicalOrientationComponentWindowSummary,
    included_start_sample_index: usize,
    included_sample_count: usize,
) -> Result<ComponentCoherenceInputSegmentSummary, ComponentCoherenceError> {
    Ok(ComponentCoherenceInputSegmentSummary {
        orientation_input_component_set_sha256: summary
            .input_component_set_sha256
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?,
        orientation_output_z_up_value_sha256: summary
            .output_z_up_value_sha256
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?,
        orientation_output_north_value_sha256: summary
            .output_north_value_sha256
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?,
        orientation_output_east_value_sha256: summary
            .output_east_value_sha256
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?,
        orientation_geometry_sha256: summary
            .design
            .as_ref()
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?
            .geometry_sha256,
        orientation_output_start_utc: summary
            .output_start_utc
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?,
        orientation_output_end_exclusive_utc: summary
            .output_end_exclusive_utc
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?,
        input_window_index: summary
            .resampling_window
            .channels
            .first()
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?
            .input_window_index,
        output_grid_phase_nanos: summary
            .resampling_window
            .channels
            .first()
            .and_then(|channel| channel.output_grid_phase_nanos)
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?,
        timing_precision_basis: summary
            .resampling_window
            .channels
            .first()
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?
            .timing_precision_basis,
        timing_quantum_nanos: summary
            .resampling_window
            .channels
            .first()
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?
            .timing_quantum_nanos,
        included_start_sample_index,
        included_sample_count,
    })
}

fn trim_segments(
    segments: &mut VecDeque<ComponentCoherenceInputSegmentSummary>,
    mut samples_to_drop: usize,
) -> Result<(), ComponentCoherenceError> {
    while samples_to_drop > 0 {
        let front = segments
            .front_mut()
            .ok_or(ComponentCoherenceError::InputSummaryMismatch)?;
        if samples_to_drop >= front.included_sample_count {
            samples_to_drop -= front.included_sample_count;
            segments.pop_front();
        } else {
            front.included_start_sample_index = front
                .included_start_sample_index
                .checked_add(samples_to_drop)
                .ok_or(ComponentCoherenceError::SampleArithmeticOverflow)?;
            front.included_sample_count -= samples_to_drop;
            samples_to_drop = 0;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct CorrelationMetrics {
    pairs: [ComponentPairCorrelation; 3],
    maximum_absolute_correlation: f64,
    normalized_centered_energy_per_sample_zne: [f64; 3],
}

enum Calculation {
    Available(CorrelationMetrics),
    Unavailable(ComponentCoherenceUnavailableReason),
}

fn calculate_correlations(
    samples: &VecDeque<CanonicalZneVector>,
) -> Result<Calculation, ComponentCoherenceError> {
    if samples.len() < 2 {
        return Ok(Calculation::Unavailable(
            ComponentCoherenceUnavailableReason::InsufficientValidSamples {
                retained: samples.len(),
                required: 2,
            },
        ));
    }
    let mut scales = [0.0_f64; 3];
    for (sample_index, sample) in samples.iter().enumerate() {
        let values = [sample.z_up, sample.north, sample.east];
        for axis in ComponentCoherenceAxis::ALL {
            let value = values[axis.index()];
            if !value.is_finite() {
                return Err(ComponentCoherenceError::NonFiniteInput { axis, sample_index });
            }
            scales[axis.index()] = scales[axis.index()].max(value.abs());
        }
    }

    let sample_count_u32 = u32::try_from(samples.len())
        .map_err(|_| ComponentCoherenceError::SampleArithmeticOverflow)?;
    let sample_count = f64::from(sample_count_u32);
    let mut sums = [CompensatedSum::default(); 3];
    for sample in samples {
        let values = [sample.z_up, sample.north, sample.east];
        for axis in ComponentCoherenceAxis::ALL {
            let index = axis.index();
            let normalized = if scales[index] == 0.0 {
                0.0
            } else {
                values[index] / scales[index]
            };
            sums[index].add(normalized)?;
        }
    }
    let means = sums.map(|sum| sum.value() / sample_count);
    if means.iter().any(|mean| !mean.is_finite()) {
        return Err(ComponentCoherenceError::NonFiniteArithmetic);
    }

    let mut energies = [CompensatedSum::default(); 3];
    let mut cross = [CompensatedSum::default(); 3];
    for sample in samples {
        let values = [sample.z_up, sample.north, sample.east];
        let mut centered = [0.0_f64; 3];
        for axis in ComponentCoherenceAxis::ALL {
            let index = axis.index();
            let normalized = if scales[index] == 0.0 {
                0.0
            } else {
                values[index] / scales[index]
            };
            centered[index] = normalized - means[index];
            energies[index].add(centered[index] * centered[index])?;
        }
        cross[0].add(centered[0] * centered[1])?;
        cross[1].add(centered[0] * centered[2])?;
        cross[2].add(centered[1] * centered[2])?;
    }
    let energy_sums = energies.map(CompensatedSum::value);
    let energy_per_sample = energy_sums.map(|energy| energy / sample_count);
    for axis in ComponentCoherenceAxis::ALL {
        let energy = energy_per_sample[axis.index()];
        if !energy.is_finite() {
            return Err(ComponentCoherenceError::NonFiniteArithmetic);
        }
        if energy <= COMPONENT_COHERENCE_NORMALIZED_CENTERED_ENERGY_FLOOR {
            return Ok(Calculation::Unavailable(
                ComponentCoherenceUnavailableReason::NumericallyConstantAxis {
                    axis,
                    normalized_centered_energy_per_sample: energy,
                    maximum: COMPONENT_COHERENCE_NORMALIZED_CENTERED_ENERGY_FLOOR,
                },
            ));
        }
    }

    let pair_axes = [
        (ComponentCoherenceAxis::ZUp, ComponentCoherenceAxis::North),
        (ComponentCoherenceAxis::ZUp, ComponentCoherenceAxis::East),
        (ComponentCoherenceAxis::North, ComponentCoherenceAxis::East),
    ];
    let mut pairs = [ComponentPairCorrelation {
        first_axis: ComponentCoherenceAxis::ZUp,
        second_axis: ComponentCoherenceAxis::North,
        centered_zero_lag_correlation: 0.0,
        squared_correlation: 0.0,
    }; 3];
    let mut maximum_absolute_correlation = 0.0_f64;
    for (pair_index, (first_axis, second_axis)) in pair_axes.into_iter().enumerate() {
        let denominator =
            (energy_sums[first_axis.index()] * energy_sums[second_axis.index()]).sqrt();
        let raw = cross[pair_index].value() / denominator;
        if !raw.is_finite() {
            return Err(ComponentCoherenceError::NonFiniteArithmetic);
        }
        if !(-1.0 - COMPONENT_COHERENCE_BOUND_ROUNDOFF_TOLERANCE
            ..=1.0 + COMPONENT_COHERENCE_BOUND_ROUNDOFF_TOLERANCE)
            .contains(&raw)
        {
            return Err(ComponentCoherenceError::CorrelationOutsideBounds { observed: raw });
        }
        let coefficient = raw.clamp(-1.0, 1.0);
        maximum_absolute_correlation = maximum_absolute_correlation.max(coefficient.abs());
        pairs[pair_index] = ComponentPairCorrelation {
            first_axis,
            second_axis,
            centered_zero_lag_correlation: coefficient,
            squared_correlation: coefficient * coefficient,
        };
    }
    Ok(Calculation::Available(CorrelationMetrics {
        pairs,
        maximum_absolute_correlation,
        normalized_centered_energy_per_sample_zne: energy_per_sample,
    }))
}

#[derive(Clone, Copy, Debug, Default)]
struct CompensatedSum {
    sum: f64,
    correction: f64,
}

impl CompensatedSum {
    fn add(&mut self, value: f64) -> Result<(), ComponentCoherenceError> {
        let adjusted = value - self.correction;
        let next = self.sum + adjusted;
        self.correction = (next - self.sum) - adjusted;
        self.sum = next;
        if !self.sum.is_finite() || !self.correction.is_finite() {
            return Err(ComponentCoherenceError::NonFiniteArithmetic);
        }
        Ok(())
    }

    const fn value(self) -> f64 {
        self.sum
    }
}

#[allow(clippy::too_many_arguments)]
fn unavailable_window(
    config: ComponentCoherenceConfig,
    orientation: &CanonicalOrientationComponentWindowSummary,
    continuity: ComponentCoherenceContinuity,
    reason: ComponentCoherenceUnavailableReason,
    current_window_valid_vectors: usize,
    retained_vectors_before_input: usize,
    discarded_retained_vectors_on_reset: usize,
    retained_vectors_after_input: usize,
    analysis_start_utc: Option<UtcTimestamp>,
    analysis_end_exclusive_utc: Option<UtcTimestamp>,
    analysis_input_segments: Vec<ComponentCoherenceInputSegmentSummary>,
    analysis_basis_sha256: Option<ContentHash>,
    analysis_input_lineage_sha256: Option<ContentHash>,
    state_reset: bool,
) -> ComponentCoherenceWindow {
    ComponentCoherenceWindow {
        summary: ComponentCoherenceWindowSummary {
            schema_version: "eew.component-coherence-window.summary/4",
            coherence_identity: COMPONENT_COHERENCE_IDENTITY,
            analytical_reference_identity: COMPONENT_COHERENCE_REFERENCE_IDENTITY,
            conceptual_seismic_qc_reference: EARTHSCOPE_MUSTANG_CROSS_TALK_REFERENCE,
            conceptual_reference_equivalent: false,
            config,
            orientation_window: orientation.clone(),
            continuity,
            availability: ComponentCoherenceAvailability::Unavailable { reason },
            recommendation: ComponentCoherenceUseRecommendation::UnavailableNoInference,
            current_window_valid_vectors,
            retained_vectors_before_input,
            discarded_retained_vectors_on_reset,
            retained_vectors_after_input,
            analysis_start_utc,
            analysis_end_exclusive_utc,
            target_sample_rate_hz: None,
            target_sample_period_nanos: None,
            analysis_duration_nanos: None,
            analysis_nominal_sample_duration_nanos: None,
            analysis_input_segments,
            analysis_basis_sha256,
            analysis_input_lineage_sha256,
            observation_sha256: None,
            upstream_reset_channels: orientation.upstream_reset_channels,
            state_reset,
            centered: true,
            zero_lag: true,
            spectral_coherence: false,
            event_selected: false,
            causal: true,
            lookahead_samples: COMPONENT_COHERENCE_LOOKAHEAD_SAMPLES,
            retained_cross_window_state: true,
            original_records_retained: orientation.original_records_retained,
            canonical_values_retained: orientation.canonical_zne_values_retained,
            sample_values_displayed: false,
            health_classification_calibrated: false,
            numeric_station_weight_emitted: false,
            experimental: true,
            warning_capability: false,
            qualification: "component coherence unavailable with no fallback, health classification, or numeric station weight; prior representations remain separately retained",
        },
    }
}

fn hash_json(value: &impl Serialize) -> Result<ContentHash, ComponentCoherenceError> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| ComponentCoherenceError::BasisSerialization)?;
    Ok(hash_bytes(&bytes))
}

fn lineage_hash(
    basis_sha256: ContentHash,
    segments: &[ComponentCoherenceInputSegmentSummary],
    retained_vectors: usize,
) -> Result<ContentHash, ComponentCoherenceError> {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-component-coherence-analysis-input-lineage-v2\0");
    hasher.update(basis_sha256.as_bytes());
    hasher.update(to_u64(retained_vectors)?.to_be_bytes());
    hasher.update(to_u64(segments.len())?.to_be_bytes());
    for segment in segments {
        hasher.update(segment.orientation_input_component_set_sha256.as_bytes());
        hasher.update(segment.orientation_output_z_up_value_sha256.as_bytes());
        hasher.update(segment.orientation_output_north_value_sha256.as_bytes());
        hasher.update(segment.orientation_output_east_value_sha256.as_bytes());
        hasher.update(segment.orientation_geometry_sha256.as_bytes());
        hasher.update(
            segment
                .orientation_output_start_utc
                .unix_nanos()
                .to_be_bytes(),
        );
        hasher.update(
            segment
                .orientation_output_end_exclusive_utc
                .unix_nanos()
                .to_be_bytes(),
        );
        hasher.update(segment.input_window_index.to_be_bytes());
        hasher.update(segment.output_grid_phase_nanos.to_be_bytes());
        hasher.update([timing_precision_tag(segment.timing_precision_basis)]);
        hasher.update(segment.timing_quantum_nanos.to_be_bytes());
        hasher.update(to_u64(segment.included_start_sample_index)?.to_be_bytes());
        hasher.update(to_u64(segment.included_sample_count)?.to_be_bytes());
    }
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

fn observation_hash(
    config: ComponentCoherenceConfig,
    input_lineage_sha256: ContentHash,
    start: UtcTimestamp,
    end: UtcTimestamp,
    metrics: &CorrelationMetrics,
) -> Result<ContentHash, ComponentCoherenceError> {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-component-coherence-observation-v1\0");
    hasher.update(input_lineage_sha256.as_bytes());
    hasher.update(to_u64(config.minimum_valid_samples())?.to_be_bytes());
    hasher.update(to_u64(config.analysis_window_samples())?.to_be_bytes());
    hasher.update(start.unix_nanos().to_be_bytes());
    hasher.update(end.unix_nanos().to_be_bytes());
    for pair in metrics.pairs {
        hasher.update([axis_tag(pair.first_axis), axis_tag(pair.second_axis)]);
        hasher.update(pair.centered_zero_lag_correlation.to_bits().to_be_bytes());
        hasher.update(pair.squared_correlation.to_bits().to_be_bytes());
    }
    for energy in metrics.normalized_centered_energy_per_sample_zne {
        hasher.update(energy.to_bits().to_be_bytes());
    }
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

const fn axis_tag(axis: ComponentCoherenceAxis) -> u8 {
    match axis {
        ComponentCoherenceAxis::ZUp => 0,
        ComponentCoherenceAxis::North => 1,
        ComponentCoherenceAxis::East => 2,
    }
}

const fn timing_precision_tag(basis: TimingPrecisionBasis) -> u8 {
    match basis {
        TimingPrecisionBasis::MiniSeed2FixedHeader => 0,
        TimingPrecisionBasis::MiniSeed2Blockette1001 => 1,
        TimingPrecisionBasis::MiniSeed3Nanosecond => 2,
    }
}

fn hash_bytes(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

fn sample_period_nanos(sample_rate_hz: u32) -> Result<u64, ComponentCoherenceError> {
    if sample_rate_hz == 0 || !1_000_000_000_u64.is_multiple_of(u64::from(sample_rate_hz)) {
        return Err(ComponentCoherenceError::InputSummaryMismatch);
    }
    Ok(1_000_000_000_u64 / u64::from(sample_rate_hz))
}

fn validate_output_span(
    start: UtcTimestamp,
    end: UtcTimestamp,
    sample_count: usize,
    sample_period_nanos: u64,
) -> Result<(), ComponentCoherenceError> {
    let expected = start
        .unix_nanos()
        .checked_add(
            i64::try_from(duration_nanos(sample_count, sample_period_nanos)?)
                .map_err(|_| ComponentCoherenceError::TimeArithmeticOverflow)?,
        )
        .ok_or(ComponentCoherenceError::TimeArithmeticOverflow)?;
    if expected != end.unix_nanos() {
        return Err(ComponentCoherenceError::InputSummaryMismatch);
    }
    Ok(())
}

fn duration_nanos(
    sample_count: usize,
    sample_period_nanos: u64,
) -> Result<u64, ComponentCoherenceError> {
    to_u64(sample_count)?
        .checked_mul(sample_period_nanos)
        .ok_or(ComponentCoherenceError::TimeArithmeticOverflow)
}

fn add_nanos(
    timestamp: UtcTimestamp,
    duration_nanos: u64,
) -> Result<UtcTimestamp, ComponentCoherenceError> {
    let duration = i64::try_from(duration_nanos)
        .map_err(|_| ComponentCoherenceError::TimeArithmeticOverflow)?;
    let value = timestamp
        .unix_nanos()
        .checked_add(duration)
        .ok_or(ComponentCoherenceError::TimeArithmeticOverflow)?;
    UtcTimestamp::from_unix_nanos(value)
        .map_err(|_| ComponentCoherenceError::TimeArithmeticOverflow)
}

fn sort_reset_reasons(reasons: &mut Vec<ComponentCoherenceResetReason>) {
    reasons.sort_by_key(reset_reason_order);
    reasons.dedup();
}

fn reset_reason_order(reason: &ComponentCoherenceResetReason) -> u8 {
    match reason {
        ComponentCoherenceResetReason::AnalyzerStateMissing => 0,
        ComponentCoherenceResetReason::UpstreamResamplingReset { .. } => 1,
        ComponentCoherenceResetReason::InputBasisChanged { .. } => 2,
        ComponentCoherenceResetReason::InputWindowDiscontinuity { .. } => 3,
        ComponentCoherenceResetReason::InputValidityDiscontinuity { .. } => 4,
        ComponentCoherenceResetReason::InputWindowWithoutValidSamples => 5,
        ComponentCoherenceResetReason::UpstreamOrientationUnavailable => 6,
    }
}

fn to_u64(value: usize) -> Result<u64, ComponentCoherenceError> {
    u64::try_from(value).map_err(|_| ComponentCoherenceError::SampleArithmeticOverflow)
}

fn bump(value: &mut u64) -> Result<(), ComponentCoherenceError> {
    *value = value
        .checked_add(1)
        .ok_or(ComponentCoherenceError::CounterOverflow)?;
    Ok(())
}

fn bump_by(value: &mut u64, amount: usize) -> Result<(), ComponentCoherenceError> {
    *value = value
        .checked_add(to_u64(amount)?)
        .ok_or(ComponentCoherenceError::CounterOverflow)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vector(z_up: f64, north: f64, east: f64) -> CanonicalZneVector {
        CanonicalZneVector { z_up, north, east }
    }

    #[test]
    fn component_coherence_configuration_is_bounded() {
        assert!(matches!(
            ComponentCoherenceConfig::new(1, 32, 1, 32),
            Err(ComponentCoherenceError::InvalidConfig { .. })
        ));
        assert!(matches!(
            ComponentCoherenceConfig::new(33, 32, 1, 32),
            Err(ComponentCoherenceError::InvalidConfig { .. })
        ));
        assert!(matches!(
            ComponentCoherenceConfig::new(2, 2, 0, 32),
            Err(ComponentCoherenceError::InvalidConfig { .. })
        ));
        assert!(matches!(
            ComponentCoherenceConfig::new(2, 2, 1, 0),
            Err(ComponentCoherenceError::InvalidConfig { .. })
        ));
        assert_eq!(
            ComponentCoherenceConfig::bounded().analysis_window_samples(),
            DEFAULT_COMPONENT_COHERENCE_ANALYSIS_WINDOW_SAMPLES
        );
    }

    #[test]
    fn centered_correlations_are_analytical_scale_sign_and_offset_invariant()
    -> Result<(), Box<dyn std::error::Error>> {
        let samples = (0_u32..64)
            .map(|index| {
                let x = f64::from(index) - 31.5;
                vector(x, 3.0 * x + 7.0, -2.0 * x - 11.0)
            })
            .collect::<VecDeque<_>>();
        let Calculation::Available(metrics) = calculate_correlations(&samples)? else {
            return Err("analytical correlations unavailable".into());
        };
        assert!((metrics.pairs[0].centered_zero_lag_correlation - 1.0).abs() <= 2.0e-15);
        assert!((metrics.pairs[1].centered_zero_lag_correlation + 1.0).abs() <= 2.0e-15);
        assert!((metrics.pairs[2].centered_zero_lag_correlation + 1.0).abs() <= 2.0e-15);
        assert_eq!(metrics.maximum_absolute_correlation, 1.0);

        let tiny = (0_u32..64)
            .map(|index| {
                let angle = f64::from(index) * std::f64::consts::TAU / 64.0;
                vector(
                    1.0e-200 * angle.sin(),
                    1.0e-200 * angle.cos(),
                    1.0e-200 * (2.0 * angle).sin(),
                )
            })
            .collect::<VecDeque<_>>();
        let Calculation::Available(tiny_metrics) = calculate_correlations(&tiny)? else {
            return Err("orthogonal tiny-amplitude correlations unavailable".into());
        };
        for pair in tiny_metrics.pairs {
            assert!(pair.centered_zero_lag_correlation.abs() <= 5.0e-15);
        }
        Ok(())
    }

    #[test]
    fn constant_and_nonfinite_axes_fail_closed_without_absolute_amplitude_assumptions()
    -> Result<(), Box<dyn std::error::Error>> {
        let constant = (0..32)
            .map(|index| vector(0.0, f64::from(index), -f64::from(index)))
            .collect::<VecDeque<_>>();
        assert!(matches!(
            calculate_correlations(&constant)?,
            Calculation::Unavailable(
                ComponentCoherenceUnavailableReason::NumericallyConstantAxis {
                    axis: ComponentCoherenceAxis::ZUp,
                    ..
                }
            )
        ));
        let mut nonfinite = constant;
        nonfinite[3].east = f64::NAN;
        assert!(matches!(
            calculate_correlations(&nonfinite),
            Err(ComponentCoherenceError::NonFiniteInput {
                axis: ComponentCoherenceAxis::East,
                sample_index: 3
            })
        ));
        Ok(())
    }
}
