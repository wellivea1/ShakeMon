//! Bounded causal waveform-health observations over assembled channel windows.
//!
//! This layer never changes samples. It combines exact miniSEED data-quality
//! flags, encoding-representable rail contact, exact-value runs, a causal
//! trailing Hampel-style spike check, and a bounded prior-window digital-noise
//! baseline. Every unavailable diagnostic remains explicit.

use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

use eew_domain::{EndpointId, ProviderId, UtcTimestamp};
use eew_ingest::{MiniSeedEncoding, MiniSeedSamples, MiniSeedVersion, TimingPrecision};
use serde::Serialize;
use thiserror::Error;

use crate::{
    AssembledComponentWindow, AssembledComponentWindowSummary, ComponentChannelWindow,
    ComponentEligibility, ComponentRecordSummary, ComponentSampleSlice, GridSampleRate,
    MetadataContinuity, NormalizedWaveformRecord, RateContinuity, ResponseContinuity,
    SampleContinuity, SessionContinuity, WindowIndex, components::compare_sample_times,
};

pub const WAVEFORM_HEALTH_ANALYZER_IDENTITY: &str = "eew-core/causal-waveform-health/2";
const RETAINED_SAMPLE_HEALTH_ANALYZER_IDENTITY: &str = "eew-core/causal-waveform-health/3";
const RETAINED_SPIKE_OWNER_HEALTH_ANALYZER_IDENTITY: &str = "eew-core/causal-waveform-health/4";
pub const DEFAULT_STUCK_MIN_DURATION_NANOS: u64 = 2_000_000_000;
pub const DEFAULT_CLIPPING_MIN_DURATION_NANOS: u64 = 20_000_000;
pub const DEFAULT_SPIKE_WINDOW_DURATION_NANOS: u64 = 400_000_000;
pub const DEFAULT_SPIKE_MAX_DURATION_NANOS: u64 = 50_000_000;
pub const DEFAULT_SPIKE_MAD_MULTIPLIER: f64 = 10.0;
pub const DEFAULT_NOISE_BASELINE_MIN_RECORDS: usize = 4;
pub const DEFAULT_NOISE_BASELINE_MAX_RECORDS: usize = 32;
pub const DEFAULT_NOISE_WARMUP_DURATION_NANOS: u64 = 5_000_000_000;
pub const DEFAULT_NOISE_ELEVATED_RATIO: f64 = 8.0;
pub const DEFAULT_NOISE_QUIET_RATIO: f64 = 0.125;
pub const DEFAULT_NOISE_ADAPTATION_LIMIT_RATIO: f64 = 2.0;
pub const MAX_SPIKE_WINDOW_SAMPLES: usize = 4_095;

const DQ_AMPLIFIER_SATURATION: u8 = 0b0000_0001;
const DQ_DIGITIZER_CLIPPING: u8 = 0b0000_0010;
const DQ_SPIKES: u8 = 0b0000_0100;
pub(crate) const DQ_QUESTIONABLE_TIME: u8 = 0b1000_0000;

/// Validated fixed bounds and registered thresholds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct WaveformHealthConfig {
    max_tracked_streams: usize,
    clipping_min_duration_nanos: u64,
    stuck_min_duration_nanos: u64,
    spike_window_duration_nanos: u64,
    spike_max_duration_nanos: u64,
    spike_mad_multiplier: f64,
    noise_baseline_min_records: usize,
    noise_baseline_max_records: usize,
    noise_warmup_duration_nanos: u64,
    noise_elevated_ratio: f64,
    noise_quiet_ratio: f64,
    noise_adaptation_limit_ratio: f64,
}

impl WaveformHealthConfig {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        max_tracked_streams: usize,
        clipping_min_duration_nanos: u64,
        stuck_min_duration_nanos: u64,
        spike_window_duration_nanos: u64,
        spike_max_duration_nanos: u64,
        spike_mad_multiplier: f64,
        noise_baseline_min_records: usize,
        noise_baseline_max_records: usize,
        noise_warmup_duration_nanos: u64,
        noise_elevated_ratio: f64,
        noise_quiet_ratio: f64,
        noise_adaptation_limit_ratio: f64,
    ) -> Result<Self, WaveformHealthError> {
        if !(1..=300_000).contains(&max_tracked_streams) {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "tracked-stream capacity must be between 1 and 300,000",
            });
        }
        if !(1_000_000..=5_000_000_000).contains(&clipping_min_duration_nanos) {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "clipping duration must be between 1 ms and 5 s",
            });
        }
        if !(10_000_000..=60_000_000_000).contains(&stuck_min_duration_nanos) {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "stuck duration must be between 10 ms and 60 s",
            });
        }
        if !(10_000_000..=60_000_000_000).contains(&spike_window_duration_nanos) {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "spike window duration must be between 10 ms and 60 s",
            });
        }
        if spike_max_duration_nanos == 0 || spike_max_duration_nanos >= spike_window_duration_nanos
        {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "spike maximum duration must be positive and shorter than its window",
            });
        }
        if !spike_mad_multiplier.is_finite() || !(3.0..=100.0).contains(&spike_mad_multiplier) {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "spike MAD multiplier must be finite and between 3 and 100",
            });
        }
        if !(2..=1_024).contains(&noise_baseline_min_records)
            || !(noise_baseline_min_records..=1_024).contains(&noise_baseline_max_records)
        {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "noise baseline records must satisfy 2 <= minimum <= maximum <= 1,024",
            });
        }
        if !(100_000_000..=86_400_000_000_000).contains(&noise_warmup_duration_nanos) {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "noise warmup must be between 100 ms and 24 h",
            });
        }
        if !noise_elevated_ratio.is_finite() || !(1.01..=1_000.0).contains(&noise_elevated_ratio) {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "elevated-noise ratio must be finite and greater than one",
            });
        }
        if !noise_quiet_ratio.is_finite() || !(0.001..0.99).contains(&noise_quiet_ratio) {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "quiet-noise ratio must be finite and between zero and one",
            });
        }
        if !noise_adaptation_limit_ratio.is_finite()
            || !(1.01..=16.0).contains(&noise_adaptation_limit_ratio)
        {
            return Err(WaveformHealthError::InvalidConfig {
                reason: "noise adaptation limit must be finite and between 1.01 and 16",
            });
        }
        Ok(Self {
            max_tracked_streams,
            clipping_min_duration_nanos,
            stuck_min_duration_nanos,
            spike_window_duration_nanos,
            spike_max_duration_nanos,
            spike_mad_multiplier,
            noise_baseline_min_records,
            noise_baseline_max_records,
            noise_warmup_duration_nanos,
            noise_elevated_ratio,
            noise_quiet_ratio,
            noise_adaptation_limit_ratio,
        })
    }

    #[must_use]
    pub const fn max_tracked_streams(self) -> usize {
        self.max_tracked_streams
    }
    #[must_use]
    pub const fn clipping_min_duration_nanos(self) -> u64 {
        self.clipping_min_duration_nanos
    }
    #[must_use]
    pub const fn stuck_min_duration_nanos(self) -> u64 {
        self.stuck_min_duration_nanos
    }
    #[must_use]
    pub const fn spike_window_duration_nanos(self) -> u64 {
        self.spike_window_duration_nanos
    }
    #[must_use]
    pub const fn spike_max_duration_nanos(self) -> u64 {
        self.spike_max_duration_nanos
    }
    #[must_use]
    pub const fn spike_mad_multiplier(self) -> f64 {
        self.spike_mad_multiplier
    }
    #[must_use]
    pub const fn noise_baseline_min_records(self) -> usize {
        self.noise_baseline_min_records
    }
    #[must_use]
    pub const fn noise_baseline_max_records(self) -> usize {
        self.noise_baseline_max_records
    }
    #[must_use]
    pub const fn noise_warmup_duration_nanos(self) -> u64 {
        self.noise_warmup_duration_nanos
    }
    #[must_use]
    pub const fn noise_elevated_ratio(self) -> f64 {
        self.noise_elevated_ratio
    }
    #[must_use]
    pub const fn noise_quiet_ratio(self) -> f64 {
        self.noise_quiet_ratio
    }
    #[must_use]
    pub const fn noise_adaptation_limit_ratio(self) -> f64 {
        self.noise_adaptation_limit_ratio
    }
}

impl Default for WaveformHealthConfig {
    fn default() -> Self {
        Self {
            max_tracked_streams: 3_072,
            clipping_min_duration_nanos: DEFAULT_CLIPPING_MIN_DURATION_NANOS,
            stuck_min_duration_nanos: DEFAULT_STUCK_MIN_DURATION_NANOS,
            spike_window_duration_nanos: DEFAULT_SPIKE_WINDOW_DURATION_NANOS,
            spike_max_duration_nanos: DEFAULT_SPIKE_MAX_DURATION_NANOS,
            spike_mad_multiplier: DEFAULT_SPIKE_MAD_MULTIPLIER,
            noise_baseline_min_records: DEFAULT_NOISE_BASELINE_MIN_RECORDS,
            noise_baseline_max_records: DEFAULT_NOISE_BASELINE_MAX_RECORDS,
            noise_warmup_duration_nanos: DEFAULT_NOISE_WARMUP_DURATION_NANOS,
            noise_elevated_ratio: DEFAULT_NOISE_ELEVATED_RATIO,
            noise_quiet_ratio: DEFAULT_NOISE_QUIET_RATIO,
            noise_adaptation_limit_ratio: DEFAULT_NOISE_ADAPTATION_LIMIT_RATIO,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DataQualityFlagState {
    Set,
    Clear,
    UnavailableInMiniSeed3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct DataQualityFlagAssessment {
    pub amplifier_saturation: DataQualityFlagState,
    pub digitizer_clipping: DataQualityFlagState,
    pub spikes: DataQualityFlagState,
    pub questionable_time_tag: DataQualityFlagState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EncodingRailBasis {
    Int16,
    Int32,
    Steim1Int32,
    Steim2Int32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RailUnavailableReason {
    FloatingPointEncodingHasNoFiniteDeclaredRail,
    ContinuousComponentInputUnavailable,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EncodingRailAssessment {
    Unavailable {
        reason: RailUnavailableReason,
    },
    NoContact {
        basis: EncodingRailBasis,
    },
    Contact {
        basis: EncodingRailBasis,
        contact_samples: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RepeatedRailAssessment {
    Unavailable {
        reason: RailUnavailableReason,
    },
    NoRepeatedRun {
        basis: EncodingRailBasis,
        threshold_samples: usize,
        longest_run_samples: usize,
    },
    Detected {
        basis: EncodingRailBasis,
        threshold_samples: usize,
        longest_run_samples: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StuckAssessment {
    Unavailable {
        reason: WaveformHealthUnavailableReason,
    },
    NotDetected {
        threshold_samples: usize,
        longest_run_samples: usize,
    },
    Detected {
        threshold_samples: usize,
        longest_run_samples: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalSpikeAssessment {
    pub unavailable_reason: Option<WaveformHealthUnavailableReason>,
    pub window_samples: usize,
    pub maximum_spike_samples: usize,
    pub mad_multiplier: f64,
    pub baseline_ready: bool,
    pub retained_baseline_samples: usize,
    pub confirmed_spikes: usize,
    /// Confirmed runs whose first outlier and recovery sample have different
    /// original owners in /4, or different window representatives in /2 and /3.
    pub boundary_confirmations: usize,
    pub extended_outlier_bursts: usize,
    pub pending_outlier_samples: usize,
    pub zero_mad_comparisons: usize,
    pub discarded_pending_run_on_reset: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CausalNoiseState {
    Warmup {
        prior_records: usize,
        minimum_records: usize,
        prior_clean_exposure_nanos: u64,
        required_duration_nanos: u64,
    },
    Nominal {
        ratio_to_prior_median: f64,
    },
    Elevated {
        ratio_to_prior_median: f64,
    },
    Quiet {
        ratio_to_prior_median: f64,
    },
    Unavailable {
        reason: NoiseUnavailableReason,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoiseUnavailableReason {
    TooFewSamples,
    NonFiniteDerivedMetric,
    FaultedRecordExcludedFromBaseline,
    ContinuousComponentInputUnavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaveformHealthUnavailableReason {
    ComponentContinuousProcessingContractRejected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WaveformHealthAvailability {
    Available,
    Unavailable {
        reason: WaveformHealthUnavailableReason,
    },
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthUseRecommendation {
    NoRestriction,
    Downweight,
    Exclude,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaveformHealthLevel {
    Healthy,
    Unknown,
    Degraded,
    Ineligible,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum WaveformHealthReason {
    ContinuousComponentInputUnavailable,
    DataloggerAmplifierSaturation,
    DataloggerDigitizerClipping,
    EncodingRailContact { samples: usize },
    RepeatedEncodingRail { samples: usize },
    StuckRun { samples: usize },
    DataloggerSpike,
    CausalSpike { count: usize },
    PendingSpikeCandidate { samples: usize },
    ExtendedOutlierBurst { count: usize },
    QuestionableTimeTag,
    ElevatedDigitalNoise,
    QuietDigitalNoise,
    NoiseWarmup,
    NoiseUnavailable { detail: NoiseUnavailableReason },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum HealthResetReason {
    AssemblerFirstObservation,
    AnalyzerStateMissing,
    Gap { duration_nanos: u64 },
    Overlap { duration_nanos: u64 },
    ConflictingDuplicateSource,
    MetadataEpochChanged,
    MetadataSnapshotChanged,
    ResponseChanged,
    SampleRateChanged,
    TransportSessionChanged,
    EncodingChanged,
    ComponentProcessingBasisReset,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HealthContinuity {
    FirstObserved,
    Continuous,
    Reset { reasons: Vec<HealthResetReason> },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ChannelWaveformHealthSummary {
    pub schema_version: &'static str,
    pub analyzer_identity: &'static str,
    pub capture_record_id: String,
    pub canonical_source: String,
    pub continuity: HealthContinuity,
    /// Measured across retained sample boundaries when both windows supplied samples.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained_sample_continuity: Option<SampleContinuity>,
    pub availability: WaveformHealthAvailability,
    pub data_quality_flags: DataQualityFlagAssessment,
    pub saturation: EncodingRailAssessment,
    pub clipping: RepeatedRailAssessment,
    pub stuck: StuckAssessment,
    pub spikes: CausalSpikeAssessment,
    pub noise: CausalNoiseState,
    pub level: WaveformHealthLevel,
    pub detection_recommendation: HealthUseRecommendation,
    pub amplitude_recommendation: HealthUseRecommendation,
    pub reasons: Vec<WaveformHealthReason>,
    pub original_samples_retained: bool,
    pub sample_values_displayed: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StationWaveformHealthSummary {
    pub level: WaveformHealthLevel,
    pub detection_recommendation: HealthUseRecommendation,
    pub amplitude_recommendation: HealthUseRecommendation,
    pub healthy_channels: usize,
    pub unknown_channels: usize,
    pub degraded_channels: usize,
    pub ineligible_channels: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HealthAssessedComponentWindowSummary {
    pub schema_version: &'static str,
    pub analyzer_identity: &'static str,
    pub config: WaveformHealthConfig,
    pub component_window: AssembledComponentWindowSummary,
    pub station_health: StationWaveformHealthSummary,
    pub channels: Vec<ChannelWaveformHealthSummary>,
    pub original_records_retained: bool,
    pub sample_values_displayed: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct WaveformHealthStatistics {
    pub schema_version: &'static str,
    pub input_windows: u64,
    pub input_records: u64,
    pub state_resets: u64,
    pub explicit_resets: u64,
    pub saturation_records: u64,
    pub clipping_records: u64,
    pub stuck_records: u64,
    pub spike_records: u64,
    pub elevated_noise_records: u64,
    pub quiet_noise_records: u64,
    pub healthy_records: u64,
    pub unknown_records: u64,
    pub degraded_records: u64,
    pub ineligible_records: u64,
    pub tracked_streams: usize,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    input_windows: u64,
    input_records: u64,
    state_resets: u64,
    explicit_resets: u64,
    saturation_records: u64,
    clipping_records: u64,
    stuck_records: u64,
    spike_records: u64,
    elevated_noise_records: u64,
    quiet_noise_records: u64,
    healthy_records: u64,
    unknown_records: u64,
    degraded_records: u64,
    ineligible_records: u64,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct StreamKey {
    provider: ProviderId,
    endpoint: EndpointId,
    canonical_source: String,
}

#[derive(Clone, Copy, Debug)]
struct NoiseEntry {
    standard_deviation: f64,
    duration_nanos: u64,
}

#[derive(Clone, Copy, Debug)]
struct RetainedSampleBoundary {
    utc: UtcTimestamp,
    precision: TimingPrecision,
}

#[derive(Clone, Debug)]
struct StreamHealthState {
    encoding: MiniSeedEncoding,
    last_sample_bits: Option<u64>,
    stuck_run_samples: usize,
    rail_side: Option<i8>,
    rail_run_samples: usize,
    spike_history: VecDeque<f64>,
    spike_outlier_run_samples: usize,
    spike_outlier_started_record_id: Option<String>,
    noise_history: VecDeque<NoiseEntry>,
    noise_clean_exposure_nanos: u64,
    retained_end: Option<RetainedSampleBoundary>,
}

impl StreamHealthState {
    fn new(encoding: MiniSeedEncoding) -> Self {
        Self {
            encoding,
            last_sample_bits: None,
            stuck_run_samples: 0,
            rail_side: None,
            rail_run_samples: 0,
            spike_history: VecDeque::new(),
            spike_outlier_run_samples: 0,
            spike_outlier_started_record_id: None,
            noise_history: VecDeque::new(),
            noise_clean_exposure_nanos: 0,
            retained_end: None,
        }
    }
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum WaveformHealthError {
    #[error("invalid waveform-health configuration: {reason}")]
    InvalidConfig { reason: &'static str },
    #[error("component window record and summary counts disagree")]
    ComponentCountMismatch,
    #[error("component summary does not match retained record {capture_record_id}")]
    ComponentSummaryMismatch { capture_record_id: String },
    #[error("tracked waveform-health stream capacity {capacity} is full")]
    TrackedStreamCapacityExceeded { capacity: usize },
    #[error("spike window requires {required} samples; hard maximum is {maximum}")]
    SpikeWindowCapacityExceeded { required: usize, maximum: usize },
    #[error("miniSEED encoding and decoded sample representation disagree")]
    SampleEncodingMismatch,
    #[error("waveform-health time arithmetic overflow")]
    TimeArithmeticOverflow,
    #[error("waveform-health sample arithmetic overflow")]
    SampleArithmeticOverflow,
    #[error("waveform-health statistics counter overflow")]
    CounterOverflow,
}

#[derive(Clone, Debug)]
pub struct WaveformHealthAnalyzer {
    config: WaveformHealthConfig,
    retained_sample_continuity: bool,
    retained_spike_owners: bool,
    streams: BTreeMap<StreamKey, StreamHealthState>,
    counters: Counters,
}

impl WaveformHealthAnalyzer {
    #[must_use]
    pub fn new(config: WaveformHealthConfig) -> Self {
        Self {
            config,
            retained_sample_continuity: false,
            retained_spike_owners: false,
            streams: BTreeMap::new(),
            counters: Counters::default(),
        }
    }

    /// Measure gaps and overlaps at the actual first-owned samples rather than
    /// the enclosing window's selected timing basis.
    #[must_use]
    pub fn with_retained_sample_continuity(config: WaveformHealthConfig) -> Self {
        Self {
            retained_sample_continuity: true,
            ..Self::new(config)
        }
    }

    /// Retained-sample continuity with original ownership for spike boundary
    /// confirmations. The channel-window health recommendation is unchanged.
    #[must_use]
    pub fn with_retained_sample_spike_ownership(config: WaveformHealthConfig) -> Self {
        Self {
            retained_spike_owners: true,
            ..Self::with_retained_sample_continuity(config)
        }
    }

    const fn analyzer_identity(&self) -> &'static str {
        if self.retained_spike_owners {
            RETAINED_SPIKE_OWNER_HEALTH_ANALYZER_IDENTITY
        } else if self.retained_sample_continuity {
            RETAINED_SAMPLE_HEALTH_ANALYZER_IDENTITY
        } else {
            WAVEFORM_HEALTH_ANALYZER_IDENTITY
        }
    }

    #[must_use]
    pub const fn config(&self) -> WaveformHealthConfig {
        self.config
    }

    /// Assesses one emitted component window atomically.
    pub fn assess_window(
        &mut self,
        window: &AssembledComponentWindow,
    ) -> Result<HealthAssessedComponentWindowSummary, WaveformHealthError> {
        let mut prior_states = BTreeMap::new();
        for record in window.records() {
            let key = stream_key(record);
            prior_states
                .entry(key.clone())
                .or_insert_with(|| self.streams.get(&key).cloned());
        }
        let prior_counters = self.counters.clone();
        match self.assess_window_inner(window) {
            Ok(summary) => Ok(summary),
            Err(error) => {
                for (key, state) in prior_states {
                    if let Some(state) = state {
                        self.streams.insert(key, state);
                    } else {
                        self.streams.remove(&key);
                    }
                }
                self.counters = prior_counters;
                Err(error)
            }
        }
    }

    /// Explicitly clears causal history after prior observations were emitted.
    /// Discards the causal history of exactly these canonical sources.
    ///
    /// The station-local half of the incomplete-window barrier. Every stateful
    /// stage of the product path exposes this shape so one incomplete station
    /// window clears that station and nothing else: a global reset would make
    /// every station's science depend on the least reliable station in the
    /// network.
    ///
    /// Returns how many streams were forgotten, which is zero when none of the
    /// named sources had history yet.
    pub fn reset_sources(
        &mut self,
        sources: &std::collections::BTreeSet<String>,
    ) -> Result<usize, WaveformHealthError> {
        let matched: Vec<_> = self
            .streams
            .keys()
            .filter(|key| sources.contains(&key.canonical_source))
            .cloned()
            .collect();
        for key in &matched {
            self.streams.remove(key);
        }
        if !matched.is_empty() {
            bump(&mut self.counters.explicit_resets)?;
        }
        Ok(matched.len())
    }

    pub fn reset(&mut self) -> Result<(), WaveformHealthError> {
        self.streams.clear();
        bump(&mut self.counters.explicit_resets)
    }

    #[must_use]
    pub fn statistics(&self) -> WaveformHealthStatistics {
        WaveformHealthStatistics {
            schema_version: "eew.waveform-health.statistics/1",
            input_windows: self.counters.input_windows,
            input_records: self.counters.input_records,
            state_resets: self.counters.state_resets,
            explicit_resets: self.counters.explicit_resets,
            saturation_records: self.counters.saturation_records,
            clipping_records: self.counters.clipping_records,
            stuck_records: self.counters.stuck_records,
            spike_records: self.counters.spike_records,
            elevated_noise_records: self.counters.elevated_noise_records,
            quiet_noise_records: self.counters.quiet_noise_records,
            healthy_records: self.counters.healthy_records,
            unknown_records: self.counters.unknown_records,
            degraded_records: self.counters.degraded_records,
            ineligible_records: self.counters.ineligible_records,
            tracked_streams: self.streams.len(),
        }
    }

    fn assess_window_inner(
        &mut self,
        window: &AssembledComponentWindow,
    ) -> Result<HealthAssessedComponentWindowSummary, WaveformHealthError> {
        if window.channels().len() != window.summary().components.len() {
            return Err(WaveformHealthError::ComponentCountMismatch);
        }
        let mut channels = Vec::with_capacity(window.channels().len());
        for (channel, component) in window.channels().iter().zip(&window.summary().components) {
            // ADR-0034: assess the channel's samples for this window, which may
            // come from more than one record, rather than one record's whole
            // contents. A record spanning several windows would otherwise be
            // assessed in full once per window.
            let record = channel
                .representative()
                .ok_or(WaveformHealthError::ComponentCountMismatch)?;
            if component.normalization.capture_record_id != record.input_record_id()
                || component.normalization.canonical_source != canonical_source(record)
            {
                return Err(WaveformHealthError::ComponentSummaryMismatch {
                    capture_record_id: record.input_record_id().to_owned(),
                });
            }
            channels.push(self.assess_channel(channel, component)?);
        }
        let station_health = aggregate_station_health(window.summary().eligibility, &channels);
        bump(&mut self.counters.input_windows)?;
        Ok(HealthAssessedComponentWindowSummary {
            schema_version: "eew.health-assessed-component-window.summary/2",
            analyzer_identity: self.analyzer_identity(),
            config: self.config,
            component_window: window.summary().clone(),
            station_health,
            channels,
            original_records_retained: true,
            sample_values_displayed: false,
            experimental: true,
            warning_capability: false,
            qualification: "causal digital waveform-health component evidence only; not response removal, calibrated station weighting, scientific accuracy, or operational qualification",
        })
    }

    fn assess_channel(
        &mut self,
        channel: &crate::ComponentChannelWindow,
        component: &ComponentRecordSummary,
    ) -> Result<ChannelWaveformHealthSummary, WaveformHealthError> {
        let record = channel
            .representative()
            .ok_or(WaveformHealthError::ComponentCountMismatch)?;
        let data_quality_flags = data_quality_flags(channel);
        if !channel.continuous_processing_eligible() {
            return self.unavailable_channel(record, component, data_quality_flags);
        }
        // The channel's counts for this window, concatenated across every
        // record that contributed to it.
        let window_samples = channel
            .original_values()
            .ok_or(WaveformHealthError::ComponentCountMismatch)?;
        let key = stream_key(record);
        let encoding = record.admitted_miniseed().encoding();
        let previous = self.streams.get(&key);
        let (retained_sample_continuity, retained_end) = if self.retained_sample_continuity {
            let (start, end) = retained_sample_bounds(channel)?;
            let continuity = previous
                .and_then(|state| state.retained_end)
                .map(|previous| {
                    compare_sample_times(
                        previous.utc,
                        start.utc,
                        previous.precision,
                        start.precision,
                    )
                    .map_err(|_| WaveformHealthError::TimeArithmeticOverflow)
                })
                .transpose()?;
            (continuity, Some(end))
        } else {
            (None, None)
        };
        let (continuity, reset_existing, discarded_pending) = continuity(
            component,
            previous,
            encoding,
            retained_sample_continuity.as_ref(),
        );
        if !self.streams.contains_key(&key) && self.streams.len() >= self.config.max_tracked_streams
        {
            return Err(WaveformHealthError::TrackedStreamCapacityExceeded {
                capacity: self.config.max_tracked_streams,
            });
        }
        if reset_existing {
            self.streams
                .insert(key.clone(), StreamHealthState::new(encoding));
            bump(&mut self.counters.state_resets)?;
        } else if !self.streams.contains_key(&key) {
            self.streams
                .insert(key.clone(), StreamHealthState::new(encoding));
        }
        let state = self
            .streams
            .get_mut(&key)
            .ok_or(WaveformHealthError::ComponentCountMismatch)?;
        let sample_rate = record.admitted_miniseed().effective_sample_rate_hz();
        let clipping_threshold =
            run_threshold_samples(self.config.clipping_min_duration_nanos, sample_rate)?;
        let stuck_threshold =
            run_threshold_samples(self.config.stuck_min_duration_nanos, sample_rate)?;
        let spike_window =
            spike_window_samples(self.config.spike_window_duration_nanos, sample_rate)?;
        if spike_window > MAX_SPIKE_WINDOW_SAMPLES {
            return Err(WaveformHealthError::SpikeWindowCapacityExceeded {
                required: spike_window,
                maximum: MAX_SPIKE_WINDOW_SAMPLES,
            });
        }
        let maximum_spike_samples =
            duration_samples(self.config.spike_max_duration_nanos, sample_rate)?.max(1);
        let (saturation, clipping, stuck) = rail_and_run_assessments(
            record,
            &window_samples,
            state,
            clipping_threshold,
            stuck_threshold,
        )?;
        let sample_ids = if self.retained_spike_owners {
            Some(
                channel
                    .original_sample_record_ids()
                    .filter(|ids| ids.len() == window_samples.len())
                    .ok_or(WaveformHealthError::ComponentCountMismatch)?,
            )
        } else {
            None
        };
        let owners = sample_ids
            .iter()
            .flatten()
            .copied()
            .chain(std::iter::repeat(record.input_record_id()));
        let spikes = spike_assessment(
            digital_samples(&window_samples).zip(owners),
            state,
            spike_window,
            maximum_spike_samples,
            self.config.spike_mad_multiplier,
            discarded_pending,
        )?;
        let rate = GridSampleRate::new(component.processing.timing_basis.sample_rate_hz)
            .map_err(|_| WaveformHealthError::TimeArithmeticOverflow)?;
        let covered_nanos =
            u64::try_from(i64::from(channel.covered_samples()) * rate.period_nanos())
                .map_err(|_| WaveformHealthError::TimeArithmeticOverflow)?;
        let preliminary_fault = flag_set(data_quality_flags.amplifier_saturation)
            || flag_set(data_quality_flags.digitizer_clipping)
            || flag_set(data_quality_flags.spikes)
            || flag_set(data_quality_flags.questionable_time_tag)
            || matches!(saturation, EncodingRailAssessment::Contact { .. })
            || matches!(clipping, RepeatedRailAssessment::Detected { .. })
            || matches!(stuck, StuckAssessment::Detected { .. })
            || spikes.confirmed_spikes > 0;
        let noise = noise_assessment(
            &window_samples,
            state,
            covered_nanos,
            preliminary_fault,
            self.config,
        )?;
        state.retained_end = retained_end;
        let (level, detection_recommendation, amplitude_recommendation, reasons) =
            evaluate_record_health(
                data_quality_flags,
                &saturation,
                &clipping,
                &stuck,
                &spikes,
                &noise,
            );
        self.record_counters(
            level,
            &saturation,
            &clipping,
            &stuck,
            data_quality_flags,
            &spikes,
            &noise,
        )?;
        Ok(ChannelWaveformHealthSummary {
            schema_version: "eew.channel-waveform-health.summary/2",
            analyzer_identity: self.analyzer_identity(),
            capture_record_id: record.input_record_id().to_owned(),
            canonical_source: canonical_source(record).to_owned(),
            continuity,
            retained_sample_continuity,
            availability: WaveformHealthAvailability::Available,
            data_quality_flags,
            saturation,
            clipping,
            stuck,
            spikes,
            noise,
            level,
            detection_recommendation,
            amplitude_recommendation,
            reasons,
            original_samples_retained: true,
            sample_values_displayed: false,
            experimental: true,
            warning_capability: false,
            qualification: "bounded causal digital-health observation; absence of evidence is not proof of sensor health",
        })
    }

    fn unavailable_channel(
        &mut self,
        record: &NormalizedWaveformRecord,
        component: &ComponentRecordSummary,
        data_quality_flags: DataQualityFlagAssessment,
    ) -> Result<ChannelWaveformHealthSummary, WaveformHealthError> {
        let key = stream_key(record);
        let encoding = record.admitted_miniseed().encoding();
        let (continuity, _, discarded_pending) =
            continuity(component, self.streams.get(&key), encoding, None);
        let continuity = append_health_reset_reason(
            continuity,
            HealthResetReason::ComponentProcessingBasisReset,
        );
        if self.streams.remove(&key).is_some() {
            bump(&mut self.counters.state_resets)?;
        }
        bump(&mut self.counters.input_records)?;
        bump(&mut self.counters.ineligible_records)?;
        Ok(ChannelWaveformHealthSummary {
            schema_version: "eew.channel-waveform-health.summary/2",
            analyzer_identity: self.analyzer_identity(),
            capture_record_id: record.input_record_id().to_owned(),
            canonical_source: canonical_source(record).to_owned(),
            continuity,
            retained_sample_continuity: None,
            availability: WaveformHealthAvailability::Unavailable {
                reason:
                    WaveformHealthUnavailableReason::ComponentContinuousProcessingContractRejected,
            },
            data_quality_flags,
            saturation: EncodingRailAssessment::Unavailable {
                reason: RailUnavailableReason::ContinuousComponentInputUnavailable,
            },
            clipping: RepeatedRailAssessment::Unavailable {
                reason: RailUnavailableReason::ContinuousComponentInputUnavailable,
            },
            stuck: StuckAssessment::Unavailable {
                reason:
                    WaveformHealthUnavailableReason::ComponentContinuousProcessingContractRejected,
            },
            spikes: CausalSpikeAssessment {
                unavailable_reason: Some(
                    WaveformHealthUnavailableReason::ComponentContinuousProcessingContractRejected,
                ),
                window_samples: 0,
                maximum_spike_samples: 0,
                mad_multiplier: self.config.spike_mad_multiplier,
                baseline_ready: false,
                retained_baseline_samples: 0,
                confirmed_spikes: 0,
                boundary_confirmations: 0,
                extended_outlier_bursts: 0,
                pending_outlier_samples: 0,
                zero_mad_comparisons: 0,
                discarded_pending_run_on_reset: discarded_pending,
            },
            noise: CausalNoiseState::Unavailable {
                reason: NoiseUnavailableReason::ContinuousComponentInputUnavailable,
            },
            level: WaveformHealthLevel::Ineligible,
            detection_recommendation: HealthUseRecommendation::Exclude,
            amplitude_recommendation: HealthUseRecommendation::Exclude,
            reasons: vec![WaveformHealthReason::ContinuousComponentInputUnavailable],
            original_samples_retained: true,
            sample_values_displayed: false,
            experimental: true,
            warning_capability: false,
            qualification: "digital health unavailable because component slices cannot be treated as one continuous processing interval; raw records retained",
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn record_counters(
        &mut self,
        level: WaveformHealthLevel,
        saturation: &EncodingRailAssessment,
        clipping: &RepeatedRailAssessment,
        stuck: &StuckAssessment,
        flags: DataQualityFlagAssessment,
        spikes: &CausalSpikeAssessment,
        noise: &CausalNoiseState,
    ) -> Result<(), WaveformHealthError> {
        bump(&mut self.counters.input_records)?;
        if flag_set(flags.amplifier_saturation)
            || matches!(saturation, EncodingRailAssessment::Contact { .. })
        {
            bump(&mut self.counters.saturation_records)?;
        }
        if flag_set(flags.digitizer_clipping)
            || matches!(clipping, RepeatedRailAssessment::Detected { .. })
        {
            bump(&mut self.counters.clipping_records)?;
        }
        if matches!(stuck, StuckAssessment::Detected { .. }) {
            bump(&mut self.counters.stuck_records)?;
        }
        if flag_set(flags.spikes) || spikes.confirmed_spikes > 0 {
            bump(&mut self.counters.spike_records)?;
        }
        match noise {
            CausalNoiseState::Elevated { .. } => {
                bump(&mut self.counters.elevated_noise_records)?;
            }
            CausalNoiseState::Quiet { .. } => {
                bump(&mut self.counters.quiet_noise_records)?;
            }
            CausalNoiseState::Warmup { .. }
            | CausalNoiseState::Nominal { .. }
            | CausalNoiseState::Unavailable { .. } => {}
        }
        match level {
            WaveformHealthLevel::Healthy => bump(&mut self.counters.healthy_records),
            WaveformHealthLevel::Unknown => bump(&mut self.counters.unknown_records),
            WaveformHealthLevel::Degraded => bump(&mut self.counters.degraded_records),
            WaveformHealthLevel::Ineligible => bump(&mut self.counters.ineligible_records),
        }
    }
}

fn append_health_reset_reason(
    continuity: HealthContinuity,
    reason: HealthResetReason,
) -> HealthContinuity {
    match continuity {
        HealthContinuity::Reset { mut reasons } => {
            reasons.push(reason);
            reasons.sort_by_key(reset_reason_order);
            reasons.dedup();
            HealthContinuity::Reset { reasons }
        }
        HealthContinuity::FirstObserved | HealthContinuity::Continuous => HealthContinuity::Reset {
            reasons: vec![reason],
        },
    }
}

fn stream_key(record: &NormalizedWaveformRecord) -> StreamKey {
    let identity = record.raw_transport().identity();
    StreamKey {
        provider: identity.provider().clone(),
        endpoint: identity.endpoint().clone(),
        canonical_source: canonical_source(record).to_owned(),
    }
}

fn canonical_source(record: &NormalizedWaveformRecord) -> &str {
    record.admitted_miniseed().source().source().canonical()
}

fn retained_sample_bounds(
    channel: &ComponentChannelWindow,
) -> Result<(RetainedSampleBoundary, RetainedSampleBoundary), WaveformHealthError> {
    let (first, following) = channel
        .slices()
        .split_first()
        .ok_or(WaveformHealthError::ComponentCountMismatch)?;
    let end_index = |slice: &ComponentSampleSlice| {
        slice
            .window_first_index()
            .checked_add(slice.count())
            .ok_or(WaveformHealthError::SampleArithmeticOverflow)
    };
    let (mut last, mut end) = (first, end_index(first)?);
    // Slices are in window-sample order. Only a slice extending the tail owns
    // any later sample; a later slice sharing the tail cannot replace its owner.
    for slice in following {
        let index = end_index(slice)?;
        if index > end {
            (last, end) = (slice, index);
        }
    }
    let window = WindowIndex::from_index(channel.processing().timing_basis.window_index);
    let boundary = |slice: &ComponentSampleSlice, index| {
        Ok(RetainedSampleBoundary {
            utc: slice
                .observed_grid()
                .sample_start(window, index)
                .map_err(|_| WaveformHealthError::TimeArithmeticOverflow)?,
            precision: slice.record().admitted_miniseed().timing_precision(),
        })
    };
    Ok((
        boundary(first, first.window_first_index())?,
        boundary(last, end)?,
    ))
}

fn continuity(
    component: &ComponentRecordSummary,
    state: Option<&StreamHealthState>,
    encoding: MiniSeedEncoding,
    retained_sample_continuity: Option<&SampleContinuity>,
) -> (HealthContinuity, bool, bool) {
    let Some(previous) = state else {
        let assembler_first =
            matches!(component.sample_continuity, SampleContinuity::FirstObserved)
                && matches!(
                    component.metadata_continuity,
                    MetadataContinuity::FirstObserved
                )
                && matches!(component.rate_continuity, RateContinuity::FirstObserved)
                && matches!(
                    component.response_continuity,
                    ResponseContinuity::FirstObserved
                )
                && matches!(
                    component.session_continuity,
                    SessionContinuity::FirstObserved
                );
        return if assembler_first {
            (HealthContinuity::FirstObserved, false, false)
        } else {
            (
                HealthContinuity::Reset {
                    reasons: vec![HealthResetReason::AnalyzerStateMissing],
                },
                false,
                false,
            )
        };
    };
    let mut reasons = Vec::new();
    let sample_continuity = match &component.sample_continuity {
        boundary @ (SampleContinuity::FirstObserved
        | SampleContinuity::ConflictingDuplicateSource) => boundary,
        boundary => retained_sample_continuity.unwrap_or(boundary),
    };
    match *sample_continuity {
        SampleContinuity::FirstObserved => {
            reasons.push(HealthResetReason::AssemblerFirstObservation);
        }
        SampleContinuity::Contiguous => {}
        // Within representable precision the stream is continuous, so the
        // health window is not reset. The residual stays in evidence.
        SampleContinuity::ContiguousWithinPrecision { .. } => {}
        SampleContinuity::Gap { duration_nanos, .. } => {
            reasons.push(HealthResetReason::Gap { duration_nanos });
        }
        SampleContinuity::Overlap { duration_nanos, .. } => {
            reasons.push(HealthResetReason::Overlap { duration_nanos });
        }
        SampleContinuity::ConflictingDuplicateSource => {
            reasons.push(HealthResetReason::ConflictingDuplicateSource);
        }
    }
    match component.metadata_continuity {
        MetadataContinuity::FirstObserved => {
            reasons.push(HealthResetReason::AssemblerFirstObservation);
        }
        MetadataContinuity::Unchanged => {}
        MetadataContinuity::EpochChanged { .. } => {
            reasons.push(HealthResetReason::MetadataEpochChanged);
        }
        MetadataContinuity::SnapshotChanged { .. } => {
            reasons.push(HealthResetReason::MetadataSnapshotChanged);
        }
    }
    match component.rate_continuity {
        RateContinuity::FirstObserved => {
            reasons.push(HealthResetReason::AssemblerFirstObservation);
        }
        RateContinuity::Unchanged => {}
        RateContinuity::Changed { .. } => {
            reasons.push(HealthResetReason::SampleRateChanged);
        }
    }
    match component.response_continuity {
        ResponseContinuity::FirstObserved => {
            reasons.push(HealthResetReason::AssemblerFirstObservation);
        }
        ResponseContinuity::Unchanged => {}
        ResponseContinuity::Changed { .. } => {
            reasons.push(HealthResetReason::ResponseChanged);
        }
    }
    match component.session_continuity {
        SessionContinuity::FirstObserved => {
            reasons.push(HealthResetReason::AssemblerFirstObservation);
        }
        SessionContinuity::Changed { .. } if component.verified_capture_handoff.is_none() => {
            reasons.push(HealthResetReason::TransportSessionChanged);
        }
        SessionContinuity::Unchanged | SessionContinuity::Changed { .. } => {}
    }
    if previous.encoding != encoding {
        reasons.push(HealthResetReason::EncodingChanged);
    }
    reasons.sort_by_key(reset_reason_order);
    reasons.dedup();
    if reasons.is_empty() {
        (HealthContinuity::Continuous, false, false)
    } else {
        (
            HealthContinuity::Reset { reasons },
            true,
            previous.spike_outlier_run_samples > 0,
        )
    }
}

fn reset_reason_order(reason: &HealthResetReason) -> u8 {
    match reason {
        HealthResetReason::AssemblerFirstObservation => 0,
        HealthResetReason::AnalyzerStateMissing => 1,
        HealthResetReason::Gap { .. } => 2,
        HealthResetReason::Overlap { .. } => 3,
        HealthResetReason::ConflictingDuplicateSource => 4,
        HealthResetReason::MetadataEpochChanged => 5,
        HealthResetReason::MetadataSnapshotChanged => 6,
        HealthResetReason::ResponseChanged => 7,
        HealthResetReason::SampleRateChanged => 8,
        HealthResetReason::TransportSessionChanged => 9,
        HealthResetReason::EncodingChanged => 10,
        HealthResetReason::ComponentProcessingBasisReset => 11,
    }
}

fn data_quality_flags(channel: &ComponentChannelWindow) -> DataQualityFlagAssessment {
    let mut flags = 0;
    let mut contains_miniseed3 = false;
    let mut covered_end = 0;
    for slice in channel.slices() {
        // Slices are ordered by window index and use first-owner sample placement.
        let end = u64::from(slice.window_first_index()) + u64::from(slice.count());
        if end <= covered_end {
            continue;
        }
        covered_end = end;
        let record = slice.record().admitted_miniseed();
        match record.version() {
            MiniSeedVersion::V2 => flags |= record.timing_quality().data_quality_flags,
            MiniSeedVersion::V3 => contains_miniseed3 = true,
        }
    }
    let flag_state = |mask| {
        if flags & mask != 0 {
            DataQualityFlagState::Set
        } else if contains_miniseed3 {
            DataQualityFlagState::UnavailableInMiniSeed3
        } else {
            DataQualityFlagState::Clear
        }
    };
    DataQualityFlagAssessment {
        amplifier_saturation: flag_state(DQ_AMPLIFIER_SATURATION),
        digitizer_clipping: flag_state(DQ_DIGITIZER_CLIPPING),
        spikes: flag_state(DQ_SPIKES),
        questionable_time_tag: flag_state(DQ_QUESTIONABLE_TIME),
    }
}

const fn flag_set(flag: DataQualityFlagState) -> bool {
    matches!(flag, DataQualityFlagState::Set)
}

fn rail_and_run_assessments(
    record: &NormalizedWaveformRecord,
    samples: &MiniSeedSamples,
    state: &mut StreamHealthState,
    clipping_threshold: usize,
    stuck_threshold: usize,
) -> Result<
    (
        EncodingRailAssessment,
        RepeatedRailAssessment,
        StuckAssessment,
    ),
    WaveformHealthError,
> {
    let rail = rail(record.admitted_miniseed().encoding());
    ensure_sample_encoding(record)?;
    let mut contact_samples = 0_usize;
    let mut longest_rail_run = 0_usize;
    let mut longest_stuck_run = 0_usize;
    for sample in digital_samples(samples) {
        let bits = sample.to_bits();
        if state.last_sample_bits == Some(bits) {
            state.stuck_run_samples = state
                .stuck_run_samples
                .checked_add(1)
                .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
        } else {
            state.stuck_run_samples = 1;
        }
        state.last_sample_bits = Some(bits);
        longest_stuck_run = longest_stuck_run.max(state.stuck_run_samples);

        let side = rail.and_then(|(_, minimum, maximum)| {
            if bits == minimum.to_bits() {
                Some(-1)
            } else if bits == maximum.to_bits() {
                Some(1)
            } else {
                None
            }
        });
        if let Some(side) = side {
            contact_samples = contact_samples
                .checked_add(1)
                .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
            if state.rail_side == Some(side) {
                state.rail_run_samples = state
                    .rail_run_samples
                    .checked_add(1)
                    .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
            } else {
                state.rail_run_samples = 1;
                state.rail_side = Some(side);
            }
        } else {
            state.rail_run_samples = 0;
            state.rail_side = None;
        }
        longest_rail_run = longest_rail_run.max(state.rail_run_samples);
    }
    let (saturation, clipping) = if let Some((basis, _, _)) = rail {
        let saturation = if contact_samples == 0 {
            EncodingRailAssessment::NoContact { basis }
        } else {
            EncodingRailAssessment::Contact {
                basis,
                contact_samples,
            }
        };
        let clipping = if longest_rail_run >= clipping_threshold {
            RepeatedRailAssessment::Detected {
                basis,
                threshold_samples: clipping_threshold,
                longest_run_samples: longest_rail_run,
            }
        } else {
            RepeatedRailAssessment::NoRepeatedRun {
                basis,
                threshold_samples: clipping_threshold,
                longest_run_samples: longest_rail_run,
            }
        };
        (saturation, clipping)
    } else {
        let reason = RailUnavailableReason::FloatingPointEncodingHasNoFiniteDeclaredRail;
        (
            EncodingRailAssessment::Unavailable { reason },
            RepeatedRailAssessment::Unavailable { reason },
        )
    };
    let stuck = if longest_stuck_run >= stuck_threshold {
        StuckAssessment::Detected {
            threshold_samples: stuck_threshold,
            longest_run_samples: longest_stuck_run,
        }
    } else {
        StuckAssessment::NotDetected {
            threshold_samples: stuck_threshold,
            longest_run_samples: longest_stuck_run,
        }
    };
    Ok((saturation, clipping, stuck))
}

fn rail(encoding: MiniSeedEncoding) -> Option<(EncodingRailBasis, f64, f64)> {
    match encoding {
        MiniSeedEncoding::Int16 => Some((
            EncodingRailBasis::Int16,
            f64::from(i16::MIN),
            f64::from(i16::MAX),
        )),
        MiniSeedEncoding::Int32 => Some((
            EncodingRailBasis::Int32,
            f64::from(i32::MIN),
            f64::from(i32::MAX),
        )),
        MiniSeedEncoding::Steim1 => Some((
            EncodingRailBasis::Steim1Int32,
            f64::from(i32::MIN),
            f64::from(i32::MAX),
        )),
        MiniSeedEncoding::Steim2 => Some((
            EncodingRailBasis::Steim2Int32,
            f64::from(i32::MIN),
            f64::from(i32::MAX),
        )),
        MiniSeedEncoding::Float32 | MiniSeedEncoding::Float64 => None,
    }
}

fn ensure_sample_encoding(record: &NormalizedWaveformRecord) -> Result<(), WaveformHealthError> {
    let compatible = matches!(
        (
            record.admitted_miniseed().encoding(),
            record.original_samples()
        ),
        (
            MiniSeedEncoding::Int16
                | MiniSeedEncoding::Int32
                | MiniSeedEncoding::Steim1
                | MiniSeedEncoding::Steim2,
            MiniSeedSamples::Integer(_)
        ) | (MiniSeedEncoding::Float32, MiniSeedSamples::Float32(_))
            | (MiniSeedEncoding::Float64, MiniSeedSamples::Float64(_))
    );
    if compatible {
        Ok(())
    } else {
        Err(WaveformHealthError::SampleEncodingMismatch)
    }
}

enum DigitalSamples<'a> {
    Integer(std::slice::Iter<'a, i32>),
    Float32(std::slice::Iter<'a, f32>),
    Float64(std::slice::Iter<'a, f64>),
}

impl Iterator for DigitalSamples<'_> {
    type Item = f64;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Integer(values) => values.next().map(|value| f64::from(*value)),
            Self::Float32(values) => values.next().map(|value| f64::from(*value)),
            Self::Float64(values) => values.next().copied(),
        }
    }
}

fn digital_samples(samples: &MiniSeedSamples) -> DigitalSamples<'_> {
    match samples {
        MiniSeedSamples::Integer(values) => DigitalSamples::Integer(values.iter()),
        MiniSeedSamples::Float32(values) => DigitalSamples::Float32(values.iter()),
        MiniSeedSamples::Float64(values) => DigitalSamples::Float64(values.iter()),
    }
}

fn spike_assessment<'a>(
    samples: impl Iterator<Item = (f64, &'a str)>,
    state: &mut StreamHealthState,
    window_samples: usize,
    maximum_spike_samples: usize,
    mad_multiplier: f64,
    discarded_pending_run_on_reset: bool,
) -> Result<CausalSpikeAssessment, WaveformHealthError> {
    while state.spike_history.len() > window_samples {
        state.spike_history.pop_front();
    }
    let mut confirmed_spikes = 0_usize;
    let mut boundary_confirmations = 0_usize;
    let mut extended_outlier_bursts = 0_usize;
    let mut zero_mad_comparisons = 0_usize;
    let mut scratch = Vec::with_capacity(window_samples);
    let mut deviations = Vec::with_capacity(window_samples);
    for (sample, owner_id) in samples {
        let is_outlier = if state.spike_history.len() < window_samples {
            false
        } else {
            match trailing_mad_ratio(&state.spike_history, sample, &mut scratch, &mut deviations) {
                Some(ratio) => ratio >= mad_multiplier,
                None => {
                    zero_mad_comparisons = zero_mad_comparisons
                        .checked_add(1)
                        .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
                    false
                }
            }
        };
        if is_outlier {
            state.spike_outlier_run_samples = state
                .spike_outlier_run_samples
                .checked_add(1)
                .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
            if state.spike_outlier_started_record_id.is_none() {
                state.spike_outlier_started_record_id = Some(owner_id.to_owned());
            }
            continue;
        }
        if state.spike_outlier_run_samples > 0 {
            if state.spike_outlier_run_samples <= maximum_spike_samples {
                confirmed_spikes = confirmed_spikes
                    .checked_add(1)
                    .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
                if state.spike_outlier_started_record_id.as_deref() != Some(owner_id) {
                    boundary_confirmations = boundary_confirmations
                        .checked_add(1)
                        .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
                }
            } else {
                extended_outlier_bursts = extended_outlier_bursts
                    .checked_add(1)
                    .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
            }
            state.spike_outlier_run_samples = 0;
            state.spike_outlier_started_record_id = None;
        }
        state.spike_history.push_back(sample);
        while state.spike_history.len() > window_samples {
            state.spike_history.pop_front();
        }
    }
    Ok(CausalSpikeAssessment {
        unavailable_reason: None,
        window_samples,
        maximum_spike_samples,
        mad_multiplier,
        baseline_ready: state.spike_history.len() >= window_samples,
        retained_baseline_samples: state.spike_history.len(),
        confirmed_spikes,
        boundary_confirmations,
        extended_outlier_bursts,
        pending_outlier_samples: state.spike_outlier_run_samples,
        zero_mad_comparisons,
        discarded_pending_run_on_reset,
    })
}

fn trailing_mad_ratio(
    history: &VecDeque<f64>,
    current: f64,
    scratch: &mut Vec<f64>,
    deviations: &mut Vec<f64>,
) -> Option<f64> {
    let scale = history
        .iter()
        .copied()
        .chain(std::iter::once(current))
        .map(f64::abs)
        .fold(0.0, f64::max);
    if !scale.is_finite() || scale.to_bits() == 0.0_f64.to_bits() {
        return None;
    }
    scratch.clear();
    scratch.extend(history.iter().map(|value| *value / scale));
    scratch.sort_by(f64::total_cmp);
    let median = scratch[scratch.len() / 2];
    deviations.clear();
    deviations.extend(scratch.iter().map(|value| (*value - median).abs()));
    deviations.sort_by(f64::total_cmp);
    let mad = deviations[deviations.len() / 2];
    if mad.to_bits() == 0.0_f64.to_bits() {
        None
    } else {
        Some(((current / scale) - median).abs() / mad)
    }
}

fn noise_assessment(
    samples: &MiniSeedSamples,
    state: &mut StreamHealthState,
    covered_nanos: u64,
    faulted_window: bool,
    config: WaveformHealthConfig,
) -> Result<CausalNoiseState, WaveformHealthError> {
    let feature = sample_standard_deviation(samples)?;
    if faulted_window {
        return Ok(CausalNoiseState::Unavailable {
            reason: NoiseUnavailableReason::FaultedRecordExcludedFromBaseline,
        });
    }
    let Some(current) = feature else {
        return Ok(CausalNoiseState::Unavailable {
            reason: NoiseUnavailableReason::TooFewSamples,
        });
    };
    if !current.is_finite() {
        return Ok(CausalNoiseState::Unavailable {
            reason: NoiseUnavailableReason::NonFiniteDerivedMetric,
        });
    }
    let mature = state.noise_history.len() >= config.noise_baseline_min_records
        && state.noise_clean_exposure_nanos >= config.noise_warmup_duration_nanos;
    let prior = if mature {
        median_noise(&state.noise_history)
    } else {
        None
    };
    let assessment = if let Some(prior) = prior {
        if prior.to_bits() == 0.0_f64.to_bits() {
            CausalNoiseState::Warmup {
                prior_records: state.noise_history.len(),
                minimum_records: config.noise_baseline_min_records,
                prior_clean_exposure_nanos: state.noise_clean_exposure_nanos,
                required_duration_nanos: config.noise_warmup_duration_nanos,
            }
        } else {
            let ratio = current / prior;
            if !ratio.is_finite() {
                return Ok(CausalNoiseState::Unavailable {
                    reason: NoiseUnavailableReason::NonFiniteDerivedMetric,
                });
            }
            if ratio >= config.noise_elevated_ratio {
                CausalNoiseState::Elevated {
                    ratio_to_prior_median: ratio,
                }
            } else if ratio <= config.noise_quiet_ratio {
                CausalNoiseState::Quiet {
                    ratio_to_prior_median: ratio,
                }
            } else {
                CausalNoiseState::Nominal {
                    ratio_to_prior_median: ratio,
                }
            }
        }
    } else {
        CausalNoiseState::Warmup {
            prior_records: state.noise_history.len(),
            minimum_records: config.noise_baseline_min_records,
            prior_clean_exposure_nanos: state.noise_clean_exposure_nanos,
            required_duration_nanos: config.noise_warmup_duration_nanos,
        }
    };
    if current.to_bits() != 0.0_f64.to_bits() {
        let stored = prior.map_or(current, |baseline| {
            let lower = baseline / config.noise_adaptation_limit_ratio;
            let upper = baseline * config.noise_adaptation_limit_ratio;
            current.clamp(lower, upper)
        });
        push_noise(
            state,
            NoiseEntry {
                standard_deviation: stored,
                duration_nanos: covered_nanos,
            },
            config.noise_baseline_max_records,
        )?;
    }
    Ok(assessment)
}

fn push_noise(
    state: &mut StreamHealthState,
    entry: NoiseEntry,
    maximum: usize,
) -> Result<(), WaveformHealthError> {
    state.noise_history.push_back(entry);
    state.noise_clean_exposure_nanos = state
        .noise_clean_exposure_nanos
        .checked_add(entry.duration_nanos)
        .ok_or(WaveformHealthError::TimeArithmeticOverflow)?;
    while state.noise_history.len() > maximum {
        let _expired = state
            .noise_history
            .pop_front()
            .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
    }
    Ok(())
}

fn median_noise(history: &VecDeque<NoiseEntry>) -> Option<f64> {
    if history.is_empty() {
        return None;
    }
    let mut values = history
        .iter()
        .map(|entry| entry.standard_deviation)
        .collect::<Vec<_>>();
    values.sort_by(f64::total_cmp);
    Some(values[values.len() / 2])
}

fn sample_standard_deviation(
    samples: &MiniSeedSamples,
) -> Result<Option<f64>, WaveformHealthError> {
    if samples.len() < 2 {
        return Ok(None);
    }
    let scale = digital_samples(samples).map(f64::abs).fold(0.0, f64::max);
    if !scale.is_finite() {
        return Ok(Some(f64::NAN));
    }
    if scale.to_bits() == 0.0_f64.to_bits() {
        return Ok(Some(0.0));
    }
    let mut mean = 0.0;
    let mut sum_squared_deviation = 0.0;
    let mut observed = 0_u32;
    for sample in digital_samples(samples) {
        observed = observed
            .checked_add(1)
            .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
        let value = sample / scale;
        let delta = value - mean;
        mean += delta / f64::from(observed);
        let delta_after = value - mean;
        sum_squared_deviation += delta * delta_after;
    }
    let variance = sum_squared_deviation / f64::from(observed);
    Ok(Some(variance.max(0.0).sqrt() * scale))
}

fn evaluate_record_health(
    flags: DataQualityFlagAssessment,
    saturation: &EncodingRailAssessment,
    clipping: &RepeatedRailAssessment,
    stuck: &StuckAssessment,
    spikes: &CausalSpikeAssessment,
    noise: &CausalNoiseState,
) -> (
    WaveformHealthLevel,
    HealthUseRecommendation,
    HealthUseRecommendation,
    Vec<WaveformHealthReason>,
) {
    let mut reasons = Vec::new();
    let mut level = WaveformHealthLevel::Healthy;
    let mut detection = HealthUseRecommendation::NoRestriction;
    let mut amplitude = HealthUseRecommendation::NoRestriction;
    if flag_set(flags.amplifier_saturation) {
        reasons.push(WaveformHealthReason::DataloggerAmplifierSaturation);
        degrade(&mut level);
        downweight(&mut detection);
        amplitude = HealthUseRecommendation::Exclude;
    }
    if flag_set(flags.digitizer_clipping) {
        reasons.push(WaveformHealthReason::DataloggerDigitizerClipping);
        degrade(&mut level);
        downweight(&mut detection);
        amplitude = HealthUseRecommendation::Exclude;
    }
    if let EncodingRailAssessment::Contact {
        contact_samples, ..
    } = saturation
    {
        reasons.push(WaveformHealthReason::EncodingRailContact {
            samples: *contact_samples,
        });
        degrade(&mut level);
        downweight(&mut detection);
        amplitude = HealthUseRecommendation::Exclude;
    }
    if let RepeatedRailAssessment::Detected {
        longest_run_samples,
        ..
    } = clipping
    {
        reasons.push(WaveformHealthReason::RepeatedEncodingRail {
            samples: *longest_run_samples,
        });
        degrade(&mut level);
        downweight(&mut detection);
        amplitude = HealthUseRecommendation::Exclude;
    }
    if let StuckAssessment::Detected {
        longest_run_samples,
        ..
    } = stuck
    {
        reasons.push(WaveformHealthReason::StuckRun {
            samples: *longest_run_samples,
        });
        level = WaveformHealthLevel::Ineligible;
        detection = HealthUseRecommendation::Exclude;
        amplitude = HealthUseRecommendation::Exclude;
    }
    if flag_set(flags.spikes) {
        reasons.push(WaveformHealthReason::DataloggerSpike);
        degrade(&mut level);
        detection = HealthUseRecommendation::Exclude;
        amplitude = HealthUseRecommendation::Exclude;
    }
    if spikes.confirmed_spikes > 0 {
        reasons.push(WaveformHealthReason::CausalSpike {
            count: spikes.confirmed_spikes,
        });
        degrade(&mut level);
        detection = HealthUseRecommendation::Exclude;
        amplitude = HealthUseRecommendation::Exclude;
    }
    if spikes.pending_outlier_samples > 0 {
        reasons.push(WaveformHealthReason::PendingSpikeCandidate {
            samples: spikes.pending_outlier_samples,
        });
        degrade(&mut level);
        downweight(&mut detection);
        downweight(&mut amplitude);
    }
    if spikes.extended_outlier_bursts > 0 {
        reasons.push(WaveformHealthReason::ExtendedOutlierBurst {
            count: spikes.extended_outlier_bursts,
        });
        degrade(&mut level);
        downweight(&mut detection);
        downweight(&mut amplitude);
    }
    if flag_set(flags.questionable_time_tag) {
        reasons.push(WaveformHealthReason::QuestionableTimeTag);
        level = WaveformHealthLevel::Ineligible;
        detection = HealthUseRecommendation::Exclude;
        amplitude = HealthUseRecommendation::Exclude;
    }
    match noise {
        CausalNoiseState::Warmup { .. } => {
            reasons.push(WaveformHealthReason::NoiseWarmup);
            if level == WaveformHealthLevel::Healthy {
                level = WaveformHealthLevel::Unknown;
            }
        }
        CausalNoiseState::Nominal { .. } => {}
        CausalNoiseState::Elevated { .. } => {
            reasons.push(WaveformHealthReason::ElevatedDigitalNoise);
            degrade(&mut level);
            downweight(&mut detection);
            downweight(&mut amplitude);
        }
        CausalNoiseState::Quiet { .. } => {
            reasons.push(WaveformHealthReason::QuietDigitalNoise);
            degrade(&mut level);
            downweight(&mut detection);
            downweight(&mut amplitude);
        }
        CausalNoiseState::Unavailable { reason } => {
            reasons.push(WaveformHealthReason::NoiseUnavailable { detail: *reason });
            if level == WaveformHealthLevel::Healthy {
                level = WaveformHealthLevel::Unknown;
            }
        }
    }
    (level, detection, amplitude, reasons)
}

fn degrade(level: &mut WaveformHealthLevel) {
    if matches!(
        *level,
        WaveformHealthLevel::Healthy | WaveformHealthLevel::Unknown
    ) {
        *level = WaveformHealthLevel::Degraded;
    }
}

fn downweight(recommendation: &mut HealthUseRecommendation) {
    if *recommendation == HealthUseRecommendation::NoRestriction {
        *recommendation = HealthUseRecommendation::Downweight;
    }
}

fn aggregate_station_health(
    component: ComponentEligibility,
    channels: &[ChannelWaveformHealthSummary],
) -> StationWaveformHealthSummary {
    let mut summary = StationWaveformHealthSummary {
        level: match component {
            ComponentEligibility::Eligible => WaveformHealthLevel::Healthy,
            ComponentEligibility::Degraded => WaveformHealthLevel::Degraded,
            ComponentEligibility::Ineligible => WaveformHealthLevel::Ineligible,
        },
        detection_recommendation: match component {
            ComponentEligibility::Eligible => HealthUseRecommendation::NoRestriction,
            ComponentEligibility::Degraded => HealthUseRecommendation::Downweight,
            ComponentEligibility::Ineligible => HealthUseRecommendation::Exclude,
        },
        amplitude_recommendation: match component {
            ComponentEligibility::Eligible => HealthUseRecommendation::NoRestriction,
            ComponentEligibility::Degraded => HealthUseRecommendation::Downweight,
            ComponentEligibility::Ineligible => HealthUseRecommendation::Exclude,
        },
        healthy_channels: 0,
        unknown_channels: 0,
        degraded_channels: 0,
        ineligible_channels: 0,
    };
    for channel in channels {
        match channel.level {
            WaveformHealthLevel::Healthy => summary.healthy_channels += 1,
            WaveformHealthLevel::Unknown => summary.unknown_channels += 1,
            WaveformHealthLevel::Degraded => summary.degraded_channels += 1,
            WaveformHealthLevel::Ineligible => summary.ineligible_channels += 1,
        }
        summary.level = worse_level(summary.level, channel.level);
        summary.detection_recommendation = summary
            .detection_recommendation
            .max(channel.detection_recommendation);
        summary.amplitude_recommendation = summary
            .amplitude_recommendation
            .max(channel.amplitude_recommendation);
    }
    summary
}

fn worse_level(left: WaveformHealthLevel, right: WaveformHealthLevel) -> WaveformHealthLevel {
    if level_rank(left) >= level_rank(right) {
        left
    } else {
        right
    }
}

const fn level_rank(level: WaveformHealthLevel) -> u8 {
    match level {
        WaveformHealthLevel::Healthy => 0,
        WaveformHealthLevel::Unknown => 1,
        WaveformHealthLevel::Degraded => 2,
        WaveformHealthLevel::Ineligible => 3,
    }
}

fn duration_samples(duration_nanos: u64, rate_hz: f64) -> Result<usize, WaveformHealthError> {
    let samples = Duration::from_nanos(duration_nanos).as_secs_f64() * rate_hz;
    if !samples.is_finite() || samples < 0.0 {
        return Err(WaveformHealthError::SampleArithmeticOverflow);
    }
    let rounded = samples.ceil();
    let text = format!("{rounded:.0}");
    text.parse::<usize>()
        .map_err(|_| WaveformHealthError::SampleArithmeticOverflow)
}

fn run_threshold_samples(duration_nanos: u64, rate_hz: f64) -> Result<usize, WaveformHealthError> {
    duration_samples(duration_nanos, rate_hz)?
        .checked_add(1)
        .ok_or(WaveformHealthError::SampleArithmeticOverflow)
}

fn spike_window_samples(duration_nanos: u64, rate_hz: f64) -> Result<usize, WaveformHealthError> {
    let mut samples = duration_samples(duration_nanos, rate_hz)?.max(9);
    if samples % 2 == 0 {
        samples = samples
            .checked_add(1)
            .ok_or(WaveformHealthError::SampleArithmeticOverflow)?;
    }
    Ok(samples)
}

fn bump(value: &mut u64) -> Result<(), WaveformHealthError> {
    *value = value
        .checked_add(1)
        .ok_or(WaveformHealthError::CounterOverflow)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use std::error::Error;

    use eew_capture::CaptureReceipt;
    use eew_domain::{
        EvidenceClass, MonotonicTimestamp, RawRecordMetadata, RecordIdentity, RecordSequence,
        ServerReceiptTimestamp, SourceIdentity, TransportSessionId, UtcTimestamp,
    };
    use eew_ingest::{
        MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance, admit_miniseed,
        admit_stationxml,
    };
    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};

    use super::*;
    use crate::{
        ComponentAssembler, ComponentAssemblyConfig, normalization::normalize_admitted_waveform,
    };

    #[derive(Clone, Debug)]
    enum TestSamples {
        Integer {
            encoding: EncodingFormat,
            values: Vec<i32>,
        },
        Float32(Vec<f32>),
    }

    fn test_config(
        max_tracked_streams: usize,
    ) -> Result<WaveformHealthConfig, WaveformHealthError> {
        WaveformHealthConfig::new(
            max_tracked_streams,
            10_000_000,
            20_000_000,
            100_000_000,
            20_000_000,
            6.0,
            2,
            4,
            100_000_000,
            4.0,
            0.25,
            2.0,
        )
    }

    fn channel_xml(channel: &str, sample_rate_hz: f64) -> String {
        let (azimuth, dip) = match channel {
            "HHZ" => (0.0, -90.0),
            "HHN" => (0.0, 0.0),
            "HHE" => (90.0, 0.0),
            _ => (0.0, 0.0),
        };
        format!(
            r#"<Channel code="{channel}" locationCode="00" startDate="2026-08-14T01:02:03Z">
  <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip>
  <SampleRate>{sample_rate_hz}</SampleRate>
  <Response><InstrumentSensitivity><Value>2000</Value><Frequency>1</Frequency>
    <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity></Response>
</Channel>"#
        )
    }

    fn snapshot(
        station: &str,
        channels: &[(&str, f64)],
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        let channels = channels
            .iter()
            .map(|(channel, rate)| channel_xml(channel, *rate))
            .collect::<Vec<_>>()
            .join("");
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>health-fixture</Source><Created>2026-08-14T02:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="{station}" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>{channels}
    </Station>
  </Network>
</FDSNStationXML>"#
        );
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("metadata-endpoint")?,
            TransportSessionId::new(format!("metadata-{station}"))?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            format!("https://metadata.invalid/{station}.xml"),
        )?;
        Ok(admit_stationxml(
            document.as_bytes(),
            provenance,
            StationXmlLimits::default(),
        )?)
    }

    #[allow(clippy::too_many_arguments)]
    fn normalized_record(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        station: &str,
        channel: &str,
        second: u8,
        nanosecond: u32,
        sample_rate_hz: f64,
        samples: TestSamples,
        sequence: u64,
        session: &str,
        version: MiniSeedVersion,
        data_quality_flags: u8,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        let record = match version {
            MiniSeedVersion::V2 => MseedRecord::new(),
            MiniSeedVersion::V3 => MseedRecord::new_v3(),
        }
        .with_nslc("XF", station, "00", channel)
        .with_start_time(NanoTime {
            year: 2026,
            day: 226,
            hour: 1,
            minute: 2,
            second,
            nanosecond,
        })
        .with_sample_rate(sample_rate_hz);
        let record = match samples {
            TestSamples::Integer { encoding, values } => record
                .with_encoding(encoding)
                .with_samples(Samples::Int(values)),
            TestSamples::Float32(values) => record
                .with_encoding(EncodingFormat::Float32)
                .with_samples(Samples::Float(values)),
        };
        let mut bytes = encode(&record)?;
        if version == MiniSeedVersion::V2 {
            bytes[38] = data_quality_flags;
        }
        let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())?;
        let subscription = format!("SEEDLINK:XF_{station}:00HH?.D");
        let raw_transport = RawRecordMetadata::new(
            RecordIdentity::new(
                ProviderId::new("waveform-provider")?,
                EndpointId::new("waveform-endpoint")?,
                TransportSessionId::new(session)?,
                SourceIdentity::new(&subscription, &subscription)?,
                RecordSequence::new(sequence)?,
            ),
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                1_786_669_324_000_000_000 + i64::try_from(sequence)?,
            )?),
            MonotonicTimestamp::from_nanos(sequence),
            EvidenceClass::SyntheticFaultInjection,
        );
        let receipt = CaptureReceipt {
            result_schema_version: "eew.capture.result/1",
            evidence_class: "synthetic_fault_injection",
            record_id: format!("{sequence:064x}"),
            chunk_id: format!("{:064x}", sequence + 10_000),
            payload_sha256: format!("{:064x}", sequence + 20_000),
            manifest_sha256: format!("{:064x}", sequence + 30_000),
            chunk_file: format!("{sequence}.eewc"),
            manifest_file: format!("{sequence}.eewm.json"),
            payload_size_bytes: u64::try_from(bytes.len())?,
        };
        Ok(Arc::new(normalize_admitted_waveform(
            admitted,
            raw_transport,
            receipt,
            &[metadata],
        )?))
    }

    fn integer_samples(values: Vec<i32>) -> TestSamples {
        TestSamples::Integer {
            encoding: EncodingFormat::Int32,
            values,
        }
    }

    fn int16_samples(values: Vec<i32>) -> TestSamples {
        TestSamples::Integer {
            encoding: EncodingFormat::Int16,
            values,
        }
    }

    fn assembler(reorder_window_nanos: u64) -> Result<ComponentAssembler, Box<dyn Error>> {
        Ok(ComponentAssembler::new(ComponentAssemblyConfig::new(
            reorder_window_nanos,
            24,
            64,
            16,
            16,
            48,
            128,
        )?))
    }

    fn assess_one(
        analyzer: &mut WaveformHealthAnalyzer,
        assembler: &mut ComponentAssembler,
        record: &Arc<NormalizedWaveformRecord>,
        clock_nanos: u64,
    ) -> Result<HealthAssessedComponentWindowSummary, Box<dyn Error>> {
        let mut emitted = assembler
            .ingest(record, MonotonicTimestamp::from_nanos(clock_nanos))?
            .into_emitted();
        assert_eq!(emitted.len(), 1);
        Ok(analyzer.assess_window(&emitted.remove(0))?)
    }

    fn alternating(low: i32, high: i32, count: usize) -> Vec<i32> {
        (0..count)
            .map(|index| if index % 2 == 0 { low } else { high })
            .collect()
    }

    fn baseline_pattern(count: usize) -> Vec<i32> {
        const VALUES: [i32; 5] = [-3, -1, 0, 1, 3];
        (0..count)
            .map(|index| VALUES[index % VALUES.len()])
            .collect()
    }

    #[test]
    fn configuration_and_sample_window_bounds_fail_closed() -> Result<(), Box<dyn Error>> {
        assert!(matches!(
            WaveformHealthConfig::new(
                0,
                10_000_000,
                20_000_000,
                100_000_000,
                20_000_000,
                6.0,
                2,
                4,
                100_000_000,
                4.0,
                0.25,
                2.0,
            ),
            Err(WaveformHealthError::InvalidConfig { .. })
        ));
        assert_eq!(run_threshold_samples(20_000_000, 100.0)?, 3);
        assert_eq!(spike_window_samples(100_000_000, 100.0)?, 11);
        Ok(())
    }

    #[test]
    fn miniseed2_quality_flags_are_interpreted_without_hiding_datalogger_scope()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("FLAGS", &[("HHZ", 100.0)])?;
        let record = normalized_record(
            &metadata,
            "FLAGS",
            "HHZ",
            3,
            400_000_000,
            100.0,
            integer_samples(baseline_pattern(20)),
            1,
            "session-a",
            MiniSeedVersion::V2,
            DQ_AMPLIFIER_SATURATION | DQ_DIGITIZER_CLIPPING | DQ_SPIKES | DQ_QUESTIONABLE_TIME,
        )?;
        let mut analyzer = WaveformHealthAnalyzer::new(test_config(8)?);
        let mut assembler = assembler(0)?;
        let summary = assess_one(&mut analyzer, &mut assembler, &record, 1)?;
        let channel = &summary.channels[0];
        assert_eq!(
            channel.data_quality_flags,
            DataQualityFlagAssessment {
                amplifier_saturation: DataQualityFlagState::Set,
                digitizer_clipping: DataQualityFlagState::Set,
                spikes: DataQualityFlagState::Set,
                questionable_time_tag: DataQualityFlagState::Set,
            }
        );
        assert_eq!(channel.level, WaveformHealthLevel::Ineligible);
        assert_eq!(
            channel.detection_recommendation,
            HealthUseRecommendation::Exclude
        );
        assert_eq!(
            channel.amplitude_recommendation,
            HealthUseRecommendation::Exclude
        );
        assert!(
            channel
                .reasons
                .contains(&WaveformHealthReason::DataloggerAmplifierSaturation)
        );
        assert!(
            channel
                .reasons
                .contains(&WaveformHealthReason::QuestionableTimeTag)
        );
        Ok(())
    }

    #[test]
    fn waveform_health_includes_flags_from_later_sample_owners() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("FLAGS", &[("HHZ", 100.0)])?;
        for (first_version, first_flags, saturation, spike_flag) in [
            (
                MiniSeedVersion::V2,
                DQ_AMPLIFIER_SATURATION,
                DataQualityFlagState::Set,
                DataQualityFlagState::Clear,
            ),
            (
                MiniSeedVersion::V3,
                0,
                DataQualityFlagState::UnavailableInMiniSeed3,
                DataQualityFlagState::UnavailableInMiniSeed3,
            ),
        ] {
            let first = normalized_record(
                &metadata,
                "FLAGS",
                "HHZ",
                3,
                0,
                100.0,
                integer_samples(baseline_pattern(50)),
                1,
                "session-a",
                first_version,
                first_flags,
            )?;
            let later = normalized_record(
                &metadata,
                "FLAGS",
                "HHZ",
                3,
                500_000_000,
                100.0,
                integer_samples(baseline_pattern(50)),
                2,
                "session-a",
                MiniSeedVersion::V2,
                DQ_DIGITIZER_CLIPPING | DQ_QUESTIONABLE_TIME,
            )?;
            let mut assembler = assembler(10)?;
            assert!(
                assembler
                    .ingest(&later, MonotonicTimestamp::from_nanos(1))?
                    .into_emitted()
                    .is_empty()
            );
            assert!(
                assembler
                    .ingest(&first, MonotonicTimestamp::from_nanos(2))?
                    .into_emitted()
                    .is_empty()
            );
            let windows = assembler.finish()?;
            assert_eq!(windows.len(), 1);
            let input = &windows[0];
            assert!(input.channels()[0].is_complete());
            assert_eq!(input.channels()[0].slices().len(), 2);
            assert_eq!(input.channels()[0].representative(), Some(first.as_ref()));
            let mut analyzer = WaveformHealthAnalyzer::new(test_config(8)?);
            let summary = analyzer.assess_window(input)?;
            let channel = &summary.channels[0];
            assert_eq!(
                channel.data_quality_flags,
                DataQualityFlagAssessment {
                    amplifier_saturation: saturation,
                    digitizer_clipping: DataQualityFlagState::Set,
                    spikes: spike_flag,
                    questionable_time_tag: DataQualityFlagState::Set,
                }
            );
            assert_eq!(
                channel.detection_recommendation,
                HealthUseRecommendation::Exclude
            );
            assert_eq!(
                channel.amplitude_recommendation,
                HealthUseRecommendation::Exclude
            );
            assert!(matches!(
                channel.noise,
                CausalNoiseState::Unavailable {
                    reason: NoiseUnavailableReason::FaultedRecordExcludedFromBaseline
                }
            ));
        }
        Ok(())
    }

    #[test]
    fn waveform_health_credits_only_covered_sample_time_to_noise_warmup()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("COVER", &[("HHZ", 100.0)])?;
        let record = normalized_record(
            &metadata,
            "COVER",
            "HHZ",
            3,
            500_000_000,
            100.0,
            integer_samples(baseline_pattern(200)),
            1,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let mut assembler = assembler(10)?;
        let mut windows = assembler
            .ingest(&record, MonotonicTimestamp::from_nanos(1))?
            .into_emitted();
        windows.extend(assembler.finish()?);
        let mut analyzer = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut covered = Vec::new();
        let mut prior = Vec::new();
        for window in &windows {
            covered.push(window.channels()[0].covered_samples());
            let summary = analyzer.assess_window(window)?;
            let CausalNoiseState::Warmup {
                prior_clean_exposure_nanos,
                ..
            } = summary.channels[0].noise
            else {
                return Err("expected prior clean exposure during noise warmup".into());
            };
            prior.push(prior_clean_exposure_nanos);
        }
        assert_eq!(covered, [50, 100, 50]);
        assert_eq!(prior, [0, 500_000_000, 1_500_000_000]);
        Ok(())
    }

    #[test]
    fn exact_int16_rail_contact_repeated_clipping_and_stuck_are_separate()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("RAILS", &[("HHZ", 100.0)])?;
        let rail_record = normalized_record(
            &metadata,
            "RAILS",
            "HHZ",
            3,
            0,
            100.0,
            // The rail pattern, then ascending filler that neither touches a
            // rail nor repeats a value, so it adds no assessment of its own.
            int16_samples({
                let mut values = vec![i32::from(i16::MAX), i32::from(i16::MAX), 2, -2];
                values.extend(10..106);
                values
            }),
            10,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let mut analyzer = WaveformHealthAnalyzer::new(test_config(8)?);
        let mut assembler = assembler(0)?;
        let rail = assess_one(&mut analyzer, &mut assembler, &rail_record, 10)?;
        assert!(matches!(
            rail.channels[0].saturation,
            EncodingRailAssessment::Contact {
                basis: EncodingRailBasis::Int16,
                contact_samples: 2
            }
        ));
        assert!(matches!(
            rail.channels[0].clipping,
            RepeatedRailAssessment::Detected {
                basis: EncodingRailBasis::Int16,
                ..
            }
        ));
        assert!(matches!(
            rail.channels[0].stuck,
            StuckAssessment::NotDetected { .. }
        ));

        let stuck_record = normalized_record(
            &metadata,
            "RAILS",
            "HHZ",
            4,
            0,
            100.0,
            int16_samples({
                let mut values = vec![7, 7, 7, 8];
                values.extend(10..106);
                values
            }),
            11,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let stuck = assess_one(&mut analyzer, &mut assembler, &stuck_record, 11)?;
        assert!(matches!(
            stuck.channels[0].stuck,
            StuckAssessment::Detected {
                threshold_samples: 3,
                longest_run_samples: 3
            }
        ));
        assert_eq!(stuck.channels[0].level, WaveformHealthLevel::Ineligible);
        Ok(())
    }

    #[test]
    fn floating_encoding_keeps_rail_test_unavailable_and_samples_unchanged()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("FLOAT", &[("HHZ", 100.0)])?;
        let record = normalized_record(
            &metadata,
            "FLOAT",
            "HHZ",
            3,
            400_000_000,
            100.0,
            TestSamples::Float32(vec![1.25, -2.5, 3.75, -4.0]),
            20,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let original = record.original_samples().clone();
        let mut analyzer = WaveformHealthAnalyzer::new(test_config(8)?);
        let mut assembler = assembler(0)?;
        let summary = assess_one(&mut analyzer, &mut assembler, &record, 20)?;
        assert!(matches!(
            summary.channels[0].saturation,
            EncodingRailAssessment::Unavailable {
                reason: RailUnavailableReason::FloatingPointEncodingHasNoFiniteDeclaredRail
            }
        ));
        assert_eq!(record.original_samples(), &original);
        let json = serde_json::to_string(&summary)?;
        assert!(!json.contains("\"values\""));
        assert!(!json.contains("1.25"));
        Ok(())
    }

    #[test]
    fn stuck_run_crosses_contiguous_records_but_gap_resets_it() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("STUCK", &[("HHZ", 100.0)])?;
        // ADR-0034: a window is one second, so records that must land in
        // *different* windows are placed in different seconds. The property
        // under test is unchanged -- a stuck run continues across a record
        // boundary and a gap resets it -- but a boundary between windows is now
        // where a run has to survive, which is the harder case and the one a
        // real stream presents.
        //
        // Filler counts up, so it contributes no run of its own; the runs in
        // this test are only the deliberate 7s.
        let filler = |count: i32| (0..count).collect::<Vec<i32>>();

        // Ends with a run of two 7s.
        let mut first_samples = filler(98);
        first_samples.extend_from_slice(&[7, 7]);
        let first = normalized_record(
            &metadata,
            "STUCK",
            "HHZ",
            3,
            0,
            100.0,
            integer_samples(first_samples),
            30,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;

        // Starts exactly where the first ended, so its leading 7 extends the
        // run to three across the window boundary.
        let mut second_samples = vec![7, 8];
        second_samples.extend(filler(98));
        let second = normalized_record(
            &metadata,
            "STUCK",
            "HHZ",
            4,
            0,
            100.0,
            integer_samples(second_samples),
            31,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;

        // A whole window is skipped. Continuity is measured between windows
        // now, so a gap that resets a stream is one that leaves a window
        // undelivered; a shortfall *inside* a window is incomplete coverage,
        // which is a different fact and is reported separately.
        let mut gap_samples = vec![7, 7];
        gap_samples.extend(filler(98));
        let after_gap = normalized_record(
            &metadata,
            "STUCK",
            "HHZ",
            6,
            0,
            100.0,
            integer_samples(gap_samples),
            32,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let mut analyzer = WaveformHealthAnalyzer::new(test_config(8)?);
        let mut assembler = assembler(0)?;
        let first_summary = assess_one(&mut analyzer, &mut assembler, &first, 30)?;
        assert!(matches!(
            first_summary.channels[0].stuck,
            StuckAssessment::NotDetected {
                longest_run_samples: 2,
                ..
            }
        ));
        let second_summary = assess_one(&mut analyzer, &mut assembler, &second, 31)?;
        assert!(matches!(
            second_summary.channels[0].stuck,
            StuckAssessment::Detected {
                longest_run_samples: 3,
                ..
            }
        ));
        let gap_summary = assess_one(&mut analyzer, &mut assembler, &after_gap, 32)?;
        assert!(matches!(
            gap_summary.channels[0].continuity,
            HealthContinuity::Reset { ref reasons }
                if reasons.iter().any(|reason| matches!(
                    reason,
                    HealthResetReason::Gap { duration_nanos: 1_000_000_000 }
                ))
        ));
        assert!(matches!(
            gap_summary.channels[0].stuck,
            StuckAssessment::NotDetected {
                longest_run_samples: 2,
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn causal_spike_at_record_boundary_is_confirmed_one_sample_later() -> Result<(), Box<dyn Error>>
    {
        let metadata = snapshot("SPIKE", &[("HHZ", 100.0)])?;
        let warm = normalized_record(
            &metadata,
            "SPIKE",
            "HHZ",
            3,
            0,
            100.0,
            integer_samples(baseline_pattern(100)),
            40,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        // The spike sits on the window's last sample, so confirming it requires
        // the next window -- which is the causality this test exists to hold.
        let mut pending_values = baseline_pattern(100);
        pending_values[99] = 10_000;
        let pending = normalized_record(
            &metadata,
            "SPIKE",
            "HHZ",
            4,
            0,
            100.0,
            integer_samples(pending_values),
            41,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let recovery = normalized_record(
            &metadata,
            "SPIKE",
            "HHZ",
            5,
            0,
            100.0,
            integer_samples(baseline_pattern(100)),
            42,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let mut analyzer = WaveformHealthAnalyzer::new(test_config(8)?);
        let mut assembler = assembler(0)?;
        let warm_summary = assess_one(&mut analyzer, &mut assembler, &warm, 40)?;
        assert!(warm_summary.channels[0].spikes.baseline_ready);
        let pending_summary = assess_one(&mut analyzer, &mut assembler, &pending, 41)?;
        assert_eq!(
            pending_summary.channels[0].spikes.pending_outlier_samples,
            1
        );
        assert_eq!(pending_summary.channels[0].spikes.confirmed_spikes, 0);
        let recovery_summary = assess_one(&mut analyzer, &mut assembler, &recovery, 42)?;
        assert_eq!(recovery_summary.channels[0].spikes.confirmed_spikes, 1);
        assert_eq!(
            recovery_summary.channels[0].spikes.boundary_confirmations,
            1
        );
        assert_eq!(
            recovery_summary.channels[0].detection_recommendation,
            HealthUseRecommendation::Exclude
        );
        Ok(())
    }

    #[test]
    fn spike_boundaries_follow_sample_owners_instead_of_window_representatives()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("OWNQC", &[("HHZ", 100.0)])?;
        for (spike_index, confirming_window, old_boundaries, original_boundaries) in
            [(99, 1, 1, 0), (69, 0, 0, 1)]
        {
            let mut values = baseline_pattern(200);
            values[spike_index] = 10_000;
            let record = |nanos, values, sequence| {
                normalized_record(
                    &metadata,
                    "OWNQC",
                    "HHZ",
                    3,
                    nanos,
                    100.0,
                    integer_samples(values),
                    sequence,
                    "session-a",
                    MiniSeedVersion::V3,
                    0,
                )
            };
            let first = record(0, values[..70].to_vec(), 1)?;
            let second = record(700_000_000, values[70..].to_vec(), 2)?;
            let mut assembler = assembler(10)?;
            assert!(
                assembler
                    .ingest(&first, MonotonicTimestamp::from_nanos(0))?
                    .emitted()
                    .is_empty()
            );
            assert!(
                assembler
                    .ingest(&second, MonotonicTimestamp::from_nanos(1))?
                    .emitted()
                    .is_empty()
            );
            let windows = assembler.finish()?;
            let [first_window, second_window] = windows.as_slice() else {
                return Err("expected two complete assembly windows".into());
            };
            assert_eq!(first_window.channels()[0].slices().len(), 2);
            assert_eq!(second_window.channels()[0].slices().len(), 1);
            assert!(first_window.channels()[0].is_complete());
            assert!(second_window.channels()[0].is_complete());
            let config = test_config(8)?;
            let mut historical = WaveformHealthAnalyzer::with_retained_sample_continuity(config);
            let mut verified = WaveformHealthAnalyzer::with_retained_sample_spike_ownership(config);
            for (index, window) in windows.iter().enumerate() {
                let mut expected = historical.assess_window(window)?;
                let corrected = verified.assess_window(window)?;
                let confirms = index == confirming_window;
                let channel = &mut expected.channels[0];
                assert_eq!(channel.spikes.confirmed_spikes, usize::from(confirms));
                assert_eq!(
                    channel.spikes.boundary_confirmations,
                    if confirms { old_boundaries } else { 0 }
                );
                if confirms {
                    assert_eq!(
                        channel.detection_recommendation,
                        HealthUseRecommendation::Exclude
                    );
                }
                channel.spikes.boundary_confirmations =
                    if confirms { original_boundaries } else { 0 };
                channel.analyzer_identity = RETAINED_SPIKE_OWNER_HEALTH_ANALYZER_IDENTITY;
                expected.analyzer_identity = RETAINED_SPIKE_OWNER_HEALTH_ANALYZER_IDENTITY;
                assert_eq!(corrected, expected);
            }
            assert_eq!(verified.statistics(), historical.statistics());
        }
        Ok(())
    }

    #[test]
    fn retained_sample_gap_discards_pending_spike_after_a_late_closed_prefix()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("GAPQC", &[("HHZ", 100.0)])?;
        let record = |second, nanos, values, sequence| {
            normalized_record(
                &metadata,
                "GAPQC",
                "HHZ",
                second,
                nanos,
                100.0,
                integer_samples(values),
                sequence,
                "session-a",
                MiniSeedVersion::V3,
                0,
            )
        };
        let mut pending_values = baseline_pattern(80);
        pending_values[79] = 10_000;
        let pending = record(3, 0, pending_values, 1)?;
        let late = record(3, 800_000_000, baseline_pattern(120), 2)?;
        let mut assembler = assembler(0)?;
        let t = MonotonicTimestamp::from_nanos;
        let first = assembler.ingest(&pending, t(1))?.into_emitted();
        let update = assembler.ingest(&late, t(2))?;
        let withheld = update
            .observation()
            .closed_prefix
            .as_ref()
            .ok_or("closed prefix")?;
        assert_eq!(withheld.sample_count, 20);
        let second = update.into_emitted();
        let [first] = first.as_slice() else {
            return Err("expected one prefix window".into());
        };
        let [second] = second.as_slice() else {
            return Err("expected one successor window".into());
        };
        assert_eq!(
            second.summary().components[0].sample_continuity,
            SampleContinuity::Contiguous
        );
        assert_eq!(second.channels()[0].slices()[0].source_first_index(), 20);

        let mut analyzer = WaveformHealthAnalyzer::with_retained_sample_continuity(test_config(8)?);
        let pending_health = analyzer.assess_window(first)?;
        assert_eq!(pending_health.channels[0].spikes.pending_outlier_samples, 1);
        let health = analyzer.assess_window(second)?;
        assert_eq!(
            health.analyzer_identity,
            RETAINED_SAMPLE_HEALTH_ANALYZER_IDENTITY
        );
        let channel = &health.channels[0];
        assert_eq!(
            channel.continuity,
            HealthContinuity::Reset {
                reasons: vec![HealthResetReason::Gap {
                    duration_nanos: 200_000_000
                }],
            }
        );
        assert!(matches!(
            channel.retained_sample_continuity,
            Some(SampleContinuity::Gap {
                duration_nanos: 200_000_000,
                ..
            })
        ));
        assert!(channel.spikes.discarded_pending_run_on_reset);
        assert_eq!(channel.spikes.confirmed_spikes, 0);
        assert_eq!(analyzer.statistics().state_resets, 1);

        let mut frozen = WaveformHealthAnalyzer::new(test_config(8)?);
        frozen.assess_window(first)?;
        let frozen = frozen.assess_window(second)?;
        assert_eq!(frozen.analyzer_identity, WAVEFORM_HEALTH_ANALYZER_IDENTITY);
        assert_eq!(frozen.channels[0].continuity, HealthContinuity::Continuous);
        assert_eq!(frozen.channels[0].retained_sample_continuity, None);
        assert_eq!(frozen.channels[0].spikes.confirmed_spikes, 1);
        Ok(())
    }

    #[test]
    fn retained_sample_continuity_preserves_exact_and_precision_aligned_partial_windows()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("PREQC", &[("HHZ", 100.0)])?;
        let record = |second, nanos, values, sequence| {
            normalized_record(
                &metadata,
                "PREQC",
                "HHZ",
                second,
                nanos,
                100.0,
                integer_samples(values),
                sequence,
                "session-a",
                MiniSeedVersion::V3,
                0,
            )
        };
        let first = record(3, 200_000_000, baseline_pattern(40), 1)?;
        let next = record(4, 0, baseline_pattern(100), 3)?;
        let t = MonotonicTimestamp::from_nanos;
        for shift in [0, 2] {
            let mut values = baseline_pattern(40);
            values[39] = 10_000;
            let tail = record(3, 600_000_000 + shift, values, 2)?;
            let mut assembler = assembler(10)?;
            assert!(assembler.ingest(&first, t(0))?.emitted().is_empty());
            assert!(assembler.ingest(&tail, t(1))?.emitted().is_empty());
            let first_window = assembler.advance_to(t(10))?;
            let [first_window] = first_window.as_slice() else {
                return Err("expected one partial window".into());
            };
            assert_eq!(first_window.channels()[0].covered_samples(), 80);
            assert!(assembler.ingest(&next, t(11))?.emitted().is_empty());
            let next_window = assembler.advance_to(t(21))?;
            let [next_window] = next_window.as_slice() else {
                return Err("expected one successor window".into());
            };
            assert_eq!(
                next_window.summary().components[0].sample_continuity,
                SampleContinuity::Contiguous
            );

            let mut analyzer =
                WaveformHealthAnalyzer::with_retained_sample_continuity(test_config(8)?);
            let pending = analyzer.assess_window(first_window)?;
            assert_eq!(pending.channels[0].spikes.pending_outlier_samples, 1);
            let continued = analyzer.assess_window(next_window)?;
            let channel = &continued.channels[0];
            assert_eq!(channel.continuity, HealthContinuity::Continuous);
            assert_eq!(channel.spikes.confirmed_spikes, 1);
            assert!(!channel.spikes.discarded_pending_run_on_reset);
            assert_eq!(analyzer.statistics().state_resets, 0);
            if shift == 0 {
                assert_eq!(
                    channel.retained_sample_continuity,
                    Some(SampleContinuity::Contiguous)
                );
            } else {
                assert!(matches!(
                    channel.retained_sample_continuity,
                    Some(SampleContinuity::ContiguousWithinPrecision {
                        residual_nanos: -2,
                        allowed_nanos: 3,
                        ..
                    })
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn prior_record_noise_baseline_is_causal_bounded_and_adaptive() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("NOISE", &[("HHZ", 100.0)])?;
        // One record per window, contiguous. The baseline is built from prior
        // *records*, and under ADR-0034 a record that is to be assessed on its
        // own must fill a window of its own.
        let specs = [
            (3, alternating(-10, 10, 100)),
            (4, alternating(-10, 10, 100)),
            (5, alternating(-10, 10, 100)),
            (6, alternating(-1_000, 1_000, 100)),
            (7, alternating(-1, 1, 100)),
        ];
        let records = specs
            .into_iter()
            .enumerate()
            .map(|(index, (second, values))| {
                normalized_record(
                    &metadata,
                    "NOISE",
                    "HHZ",
                    second,
                    0,
                    100.0,
                    integer_samples(values),
                    50 + u64::try_from(index)?,
                    "session-a",
                    MiniSeedVersion::V3,
                    0,
                )
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        let mut analyzer = WaveformHealthAnalyzer::new(test_config(8)?);
        let mut assembler = assembler(0)?;
        let mut summaries = Vec::new();
        for (index, record) in records.iter().enumerate() {
            summaries.push(assess_one(
                &mut analyzer,
                &mut assembler,
                record,
                50 + u64::try_from(index)?,
            )?);
        }
        assert!(matches!(
            summaries[0].channels[0].noise,
            CausalNoiseState::Warmup {
                prior_records: 0,
                ..
            }
        ));
        assert!(matches!(
            summaries[1].channels[0].noise,
            CausalNoiseState::Warmup {
                prior_records: 1,
                ..
            }
        ));
        assert!(matches!(
            summaries[2].channels[0].noise,
            CausalNoiseState::Nominal { .. }
        ));
        assert!(matches!(
            summaries[3].channels[0].noise,
            CausalNoiseState::Elevated { .. }
        ));
        assert!(matches!(
            summaries[4].channels[0].noise,
            CausalNoiseState::Quiet { .. }
        ));
        assert_eq!(analyzer.statistics().elevated_noise_records, 1);
        assert_eq!(analyzer.statistics().quiet_noise_records, 1);
        assert_eq!(
            analyzer.streams[&stream_key(&records[0])]
                .noise_history
                .len(),
            4
        );
        Ok(())
    }

    #[test]
    fn tracked_stream_overload_is_atomic_and_explicit_reset_recovers() -> Result<(), Box<dyn Error>>
    {
        let metadata_a = snapshot("BOUND1", &[("HHZ", 100.0)])?;
        let metadata_b = snapshot("BOUND2", &[("HHZ", 100.0)])?;
        let first = normalized_record(
            &metadata_a,
            "BOUND1",
            "HHZ",
            3,
            400_000_000,
            100.0,
            integer_samples(baseline_pattern(20)),
            60,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let second = normalized_record(
            &metadata_b,
            "BOUND2",
            "HHZ",
            3,
            400_000_000,
            100.0,
            integer_samples(baseline_pattern(20)),
            61,
            "session-b",
            MiniSeedVersion::V3,
            0,
        )?;
        let mut analyzer = WaveformHealthAnalyzer::new(test_config(1)?);
        let mut first_assembler = assembler(0)?;
        let _ = assess_one(&mut analyzer, &mut first_assembler, &first, 60)?;
        let before = analyzer.statistics();
        let mut second_assembler = assembler(0)?;
        let mut emitted = second_assembler
            .ingest(&second, MonotonicTimestamp::from_nanos(61))?
            .into_emitted();
        let window = emitted.remove(0);
        assert_eq!(
            analyzer.assess_window(&window),
            Err(WaveformHealthError::TrackedStreamCapacityExceeded { capacity: 1 })
        );
        assert_eq!(analyzer.statistics(), before);
        analyzer.reset()?;
        assert_eq!(analyzer.statistics().tracked_streams, 0);
        assert_eq!(analyzer.statistics().explicit_resets, 1);
        let recovered = analyzer.assess_window(&window)?;
        assert_eq!(recovered.channels.len(), 1);
        assert_eq!(analyzer.statistics().tracked_streams, 1);
        Ok(())
    }

    #[test]
    fn complete_component_health_summary_is_deterministic_and_value_free()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("GROUP", &[("HHZ", 100.0), ("HHN", 100.0), ("HHE", 100.0)])?;
        let records = ["HHZ", "HHN", "HHE"]
            .into_iter()
            .enumerate()
            .map(|(index, channel)| {
                normalized_record(
                    &metadata,
                    "GROUP",
                    channel,
                    3,
                    0,
                    100.0,
                    // A complete window: the test asserts the window is
                    // eligible, and eligibility now requires every component to
                    // cover every sample of it.
                    integer_samples(baseline_pattern(100)),
                    70 + u64::try_from(index)?,
                    "session-a",
                    MiniSeedVersion::V3,
                    0,
                )
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        let originals = records
            .iter()
            .map(|record| record.original_samples().clone())
            .collect::<Vec<_>>();
        let mut component_assembler = assembler(10)?;
        for (index, record) in records.iter().enumerate() {
            assert!(
                component_assembler
                    .ingest(
                        record,
                        MonotonicTimestamp::from_nanos(100 + u64::try_from(index)?),
                    )?
                    .emitted()
                    .is_empty()
            );
        }
        let mut emitted = component_assembler.advance_to(MonotonicTimestamp::from_nanos(110))?;
        assert_eq!(emitted.len(), 1);
        assert_eq!(
            emitted[0].summary().eligibility,
            ComponentEligibility::Eligible
        );
        let mut analyzer = WaveformHealthAnalyzer::new(test_config(8)?);
        let summary = analyzer.assess_window(&emitted.remove(0))?;
        assert_eq!(summary.channels.len(), 3);
        assert_eq!(summary.station_health.unknown_channels, 3);
        assert_eq!(summary.station_health.level, WaveformHealthLevel::Unknown);
        let first = serde_json::to_vec(&summary)?;
        let second = serde_json::to_vec(&summary)?;
        assert_eq!(first, second);
        let text = String::from_utf8(first)?;
        assert!(!text.contains("\"values\""));
        for (record, original) in records.iter().zip(originals) {
            assert_eq!(record.original_samples(), &original);
        }
        Ok(())
    }

    #[test]
    fn spike_history_capacity_failure_leaves_analyzer_unchanged() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("FAST", &[("HHZ", 50_000.0)])?;
        let record = normalized_record(
            &metadata,
            "FAST",
            "HHZ",
            3,
            400_000_000,
            50_000.0,
            integer_samples(vec![1, -1, 2, -2]),
            80,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let mut component_assembler = assembler(0)?;
        let mut emitted = component_assembler
            .ingest(&record, MonotonicTimestamp::from_nanos(80))?
            .into_emitted();
        let mut analyzer = WaveformHealthAnalyzer::new(test_config(8)?);
        assert_eq!(
            analyzer.assess_window(&emitted.remove(0)),
            Err(WaveformHealthError::SpikeWindowCapacityExceeded {
                required: 5_001,
                maximum: MAX_SPIKE_WINDOW_SAMPLES,
            })
        );
        assert_eq!(analyzer.statistics().input_windows, 0);
        assert_eq!(analyzer.statistics().tracked_streams, 0);
        Ok(())
    }

    #[test]
    fn explicit_analyzer_reset_is_visible_on_the_next_contiguous_record()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("RESET", &[("HHZ", 100.0)])?;
        let first = normalized_record(
            &metadata,
            "RESET",
            "HHZ",
            3,
            0,
            100.0,
            integer_samples(baseline_pattern(100)),
            90,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let second = normalized_record(
            &metadata,
            "RESET",
            "HHZ",
            4,
            0,
            100.0,
            integer_samples(baseline_pattern(100)),
            91,
            "session-a",
            MiniSeedVersion::V3,
            0,
        )?;
        let mut analyzer = WaveformHealthAnalyzer::new(test_config(8)?);
        let mut component_assembler = assembler(0)?;
        let _ = assess_one(&mut analyzer, &mut component_assembler, &first, 90)?;
        analyzer.reset()?;
        let summary = assess_one(&mut analyzer, &mut component_assembler, &second, 91)?;
        assert!(matches!(
            summary.channels[0].continuity,
            HealthContinuity::Reset { ref reasons }
                if reasons == &[HealthResetReason::AnalyzerStateMissing]
        ));
        assert_eq!(analyzer.statistics().explicit_resets, 1);
        assert_eq!(analyzer.statistics().tracked_streams, 1);
        Ok(())
    }
}
