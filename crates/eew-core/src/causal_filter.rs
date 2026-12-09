//! Stable bounded causal passband filtering over typed sensitivity-scaled samples.
//!
//! This boundary applies two explicit second-order Butterworth sections in
//! high-pass then low-pass order using direct-form II transposed state. It has
//! zero lookahead, preserves original records, and never claims instrument-
//! response removal. Cutoffs and warmup are caller supplied and versioned.

use std::{collections::BTreeMap, time::Duration};

use eew_domain::{ContentHash, EndpointId, ProviderId};
use eew_ingest::DEFAULT_MAX_MINISEED_SAMPLES;
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    AssembledComponentWindow, ComponentRecordSummary, HealthAssessedComponentWindowSummary,
    HealthUseRecommendation, InstrumentSensitivityBasis, MetadataContinuity, NonPhysicalReason,
    NormalizedWaveformRecord, PhysicalSampleState, PhysicalUnit, RateContinuity,
    ResponseContinuity, SampleContinuity, SessionContinuity, WaveformHealthLevel,
};

pub const CAUSAL_PASSBAND_FILTER_IDENTITY: &str = "eew-core/causal-butterworth-passband/1";
pub const CAUSAL_PASSBAND_REFERENCE_IDENTITY: &str = "scipy.signal.butter+sosfilt+sosfreqz/1.18.0";
pub const BUTTERWORTH_Q: f64 = core::f64::consts::FRAC_1_SQRT_2;
pub const PASSBAND_SECTION_ORDER: usize = 2;
pub const PASSBAND_TOTAL_ORDER: usize = 4;
pub const PASSBAND_LOOKAHEAD_SAMPLES: usize = 0;
pub const MAX_FILTER_CUTOFF_HZ: f64 = 1_000_000.0;
pub const MAX_FILTER_WARMUP_NANOS: u64 = 86_400_000_000_000;
pub const MAX_FILTER_SAMPLES_PER_RECORD: usize = 16_777_216;

/// Explicit caller-owned filter and resource configuration.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CausalPassbandConfig {
    high_pass_hz: f64,
    low_pass_hz: f64,
    warmup_duration_nanos: u64,
    max_tracked_streams: usize,
    max_samples_per_record: usize,
}

impl CausalPassbandConfig {
    pub fn new(
        high_pass_hz: f64,
        low_pass_hz: f64,
        warmup_duration_nanos: u64,
        max_tracked_streams: usize,
        max_samples_per_record: usize,
    ) -> Result<Self, CausalPassbandError> {
        if !high_pass_hz.is_finite()
            || !(f64::MIN_POSITIVE..=MAX_FILTER_CUTOFF_HZ).contains(&high_pass_hz)
        {
            return Err(CausalPassbandError::InvalidConfig {
                reason: "high-pass cutoff must be finite, positive, and at most 1 MHz",
            });
        }
        if !low_pass_hz.is_finite()
            || !(f64::MIN_POSITIVE..=MAX_FILTER_CUTOFF_HZ).contains(&low_pass_hz)
        {
            return Err(CausalPassbandError::InvalidConfig {
                reason: "low-pass cutoff must be finite, positive, and at most 1 MHz",
            });
        }
        if high_pass_hz >= low_pass_hz {
            return Err(CausalPassbandError::InvalidConfig {
                reason: "high-pass cutoff must be below low-pass cutoff",
            });
        }
        if !(1_000_000..=MAX_FILTER_WARMUP_NANOS).contains(&warmup_duration_nanos) {
            return Err(CausalPassbandError::InvalidConfig {
                reason: "warmup duration must be between 1 ms and 24 h",
            });
        }
        if !(1..=300_000).contains(&max_tracked_streams) {
            return Err(CausalPassbandError::InvalidConfig {
                reason: "tracked-stream capacity must be between 1 and 300,000",
            });
        }
        if !(1..=MAX_FILTER_SAMPLES_PER_RECORD).contains(&max_samples_per_record) {
            return Err(CausalPassbandError::InvalidConfig {
                reason: "per-record sample capacity must be between 1 and 16,777,216",
            });
        }
        Ok(Self {
            high_pass_hz,
            low_pass_hz,
            warmup_duration_nanos,
            max_tracked_streams,
            max_samples_per_record,
        })
    }

    /// A bounded reference configuration for callers that explicitly select
    /// their cutoffs and warmup.
    pub fn bounded(
        high_pass_hz: f64,
        low_pass_hz: f64,
        warmup_duration_nanos: u64,
    ) -> Result<Self, CausalPassbandError> {
        Self::new(
            high_pass_hz,
            low_pass_hz,
            warmup_duration_nanos,
            3_072,
            DEFAULT_MAX_MINISEED_SAMPLES,
        )
    }

    #[must_use]
    pub const fn high_pass_hz(self) -> f64 {
        self.high_pass_hz
    }

    #[must_use]
    pub const fn low_pass_hz(self) -> f64 {
        self.low_pass_hz
    }

    #[must_use]
    pub const fn warmup_duration_nanos(self) -> u64 {
        self.warmup_duration_nanos
    }

    #[must_use]
    pub const fn max_tracked_streams(self) -> usize {
        self.max_tracked_streams
    }

    #[must_use]
    pub const fn max_samples_per_record(self) -> usize {
        self.max_samples_per_record
    }
}

/// One normalized second-order-section row in SciPy SOS order.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct SecondOrderSectionCoefficients {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a0: f64,
    pub a1: f64,
    pub a2: f64,
}

impl SecondOrderSectionCoefficients {
    #[must_use]
    pub const fn as_sos_row(self) -> [f64; 6] {
        [self.b0, self.b1, self.b2, self.a0, self.a1, self.a2]
    }

    fn is_finite(self) -> bool {
        self.as_sos_row().into_iter().all(f64::is_finite)
    }

    fn is_stable(self) -> bool {
        self.a0.to_bits() == 1.0_f64.to_bits()
            && self.a2.abs() < 1.0
            && 1.0 + self.a1 + self.a2 > 0.0
            && 1.0 - self.a1 + self.a2 > 0.0
    }
}

/// Exact two-section design derived for one admitted sample rate.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CausalPassbandDesign {
    pub sample_rate_hz: f64,
    pub high_pass_hz: f64,
    pub low_pass_hz: f64,
    pub q: f64,
    pub order_per_section: usize,
    pub total_order: usize,
    pub high_pass: SecondOrderSectionCoefficients,
    pub low_pass: SecondOrderSectionCoefficients,
    pub section_order: [&'static str; 2],
    pub direct_form: &'static str,
    pub stable: bool,
    pub lookahead_samples: usize,
    pub constant_group_delay_samples: Option<usize>,
}

impl CausalPassbandDesign {
    pub fn for_sample_rate(
        config: CausalPassbandConfig,
        sample_rate_hz: f64,
    ) -> Result<Self, PassbandUnavailableReason> {
        if !sample_rate_hz.is_finite() || sample_rate_hz <= 0.0 {
            return Err(PassbandUnavailableReason::InvalidSampleRate {
                observed_hz: sample_rate_hz,
            });
        }
        let nyquist_hz = sample_rate_hz / 2.0;
        if config.low_pass_hz >= nyquist_hz {
            return Err(PassbandUnavailableReason::LowPassAtOrAboveNyquist {
                low_pass_hz: config.low_pass_hz,
                sample_rate_hz,
                nyquist_hz,
            });
        }
        let high_pass = design_section(config.high_pass_hz, sample_rate_hz, true)?;
        let low_pass = design_section(config.low_pass_hz, sample_rate_hz, false)?;
        let stable = high_pass.is_stable() && low_pass.is_stable();
        if !stable {
            return Err(PassbandUnavailableReason::UnstableDerivedCoefficients);
        }
        Ok(Self {
            sample_rate_hz,
            high_pass_hz: config.high_pass_hz,
            low_pass_hz: config.low_pass_hz,
            q: BUTTERWORTH_Q,
            order_per_section: PASSBAND_SECTION_ORDER,
            total_order: PASSBAND_TOTAL_ORDER,
            high_pass,
            low_pass,
            section_order: ["high_pass", "low_pass"],
            direct_form: "direct_form_ii_transposed",
            stable,
            lookahead_samples: PASSBAND_LOOKAHEAD_SAMPLES,
            constant_group_delay_samples: None,
        })
    }

    pub fn response_at(
        self,
        frequency_hz: f64,
    ) -> Result<CausalPassbandFrequencyResponse, CausalPassbandError> {
        if !frequency_hz.is_finite()
            || frequency_hz < 0.0
            || frequency_hz > self.sample_rate_hz / 2.0
        {
            return Err(CausalPassbandError::InvalidFrequencyResponseQuery {
                frequency_hz,
                sample_rate_hz: self.sample_rate_hz,
            });
        }
        let omega = 2.0 * core::f64::consts::PI * frequency_hz / self.sample_rate_hz;
        let z1 = Complex::new(omega.cos(), -omega.sin());
        let z2 = z1.multiply(z1);
        let high = section_response(self.high_pass, z1, z2)?;
        let low = section_response(self.low_pass, z1, z2)?;
        let response = high.multiply(low);
        Ok(CausalPassbandFrequencyResponse {
            frequency_hz,
            magnitude: response.magnitude(),
            phase_radians: response.imaginary.atan2(response.real),
        })
    }
}

/// Runs the registered two-section recurrence from rest over one contiguous
/// run of samples. It uses the same coefficients and state update as the
/// stream analyzer but keeps no state between calls, so a caller restarts it
/// at every gap. Display paths use it; it publishes no scientific product.
///
/// # Errors
///
/// Returns [`CausalPassbandError`] for a non-finite input or output.
pub fn filter_contiguous_from_rest(
    design: CausalPassbandDesign,
    values: &[f64],
) -> Result<Vec<f64>, CausalPassbandError> {
    StreamFilterState::new(design).process(values)
}

/// Incremental display-only wrapper around the registered two-section causal
/// passband filter. Callers must restart this stream after any sample gap or
/// sample-rate change. It publishes no scientific product.
#[derive(Clone, Debug)]
pub struct CausalPassbandStream(StreamFilterState);

impl CausalPassbandStream {
    #[must_use]
    pub fn new(design: CausalPassbandDesign) -> Self {
        Self(StreamFilterState::new(design))
    }

    #[must_use]
    pub const fn design(&self) -> CausalPassbandDesign {
        self.0.design()
    }

    #[must_use]
    pub const fn processed_samples(&self) -> usize {
        self.0.processed_samples()
    }

    /// Processes a contiguous slice of samples through the two-section filter.
    ///
    /// # Errors
    ///
    /// Returns [`CausalPassbandError`] on non-finite input/output or sample count overflow.
    pub fn process(&mut self, values: &[f64]) -> Result<Vec<f64>, CausalPassbandError> {
        self.0.process(values)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CausalPassbandFrequencyResponse {
    pub frequency_hz: f64,
    pub magnitude: f64,
    pub phase_radians: f64,
}

#[derive(Clone, Copy, Debug)]
struct Complex {
    real: f64,
    imaginary: f64,
}

impl Complex {
    const fn new(real: f64, imaginary: f64) -> Self {
        Self { real, imaginary }
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.real + other.real, self.imaginary + other.imaginary)
    }

    fn multiply(self, other: Self) -> Self {
        Self::new(
            self.real * other.real - self.imaginary * other.imaginary,
            self.real * other.imaginary + self.imaginary * other.real,
        )
    }

    fn scale(self, value: f64) -> Self {
        Self::new(self.real * value, self.imaginary * value)
    }

    fn divide(self, denominator: Self) -> Option<Self> {
        let norm =
            denominator.real * denominator.real + denominator.imaginary * denominator.imaginary;
        if !norm.is_finite() || norm.to_bits() == 0.0_f64.to_bits() {
            return None;
        }
        Some(Self::new(
            (self.real * denominator.real + self.imaginary * denominator.imaginary) / norm,
            (self.imaginary * denominator.real - self.real * denominator.imaginary) / norm,
        ))
    }

    fn magnitude(self) -> f64 {
        self.real.hypot(self.imaginary)
    }
}

fn design_section(
    cutoff_hz: f64,
    sample_rate_hz: f64,
    high_pass: bool,
) -> Result<SecondOrderSectionCoefficients, PassbandUnavailableReason> {
    let omega = 2.0 * core::f64::consts::PI * cutoff_hz / sample_rate_hz;
    let sine = omega.sin();
    let cosine = omega.cos();
    let alpha = sine / (2.0 * BUTTERWORTH_Q);
    let a0 = 1.0 + alpha;
    let inverse_a0 = 1.0 / a0;
    let (b0, b1, b2) = if high_pass {
        let base = (1.0 + cosine) / 2.0;
        (base, -(1.0 + cosine), base)
    } else {
        let base = (1.0 - cosine) / 2.0;
        (base, 1.0 - cosine, base)
    };
    let coefficients = SecondOrderSectionCoefficients {
        b0: b0 * inverse_a0,
        b1: b1 * inverse_a0,
        b2: b2 * inverse_a0,
        a0: 1.0,
        a1: -2.0 * cosine * inverse_a0,
        a2: (1.0 - alpha) * inverse_a0,
    };
    if !coefficients.is_finite() {
        return Err(PassbandUnavailableReason::NonFiniteDerivedCoefficients);
    }
    Ok(coefficients)
}

fn section_response(
    coefficients: SecondOrderSectionCoefficients,
    z1: Complex,
    z2: Complex,
) -> Result<Complex, CausalPassbandError> {
    let numerator = Complex::new(coefficients.b0, 0.0)
        .add(z1.scale(coefficients.b1))
        .add(z2.scale(coefficients.b2));
    let denominator = Complex::new(coefficients.a0, 0.0)
        .add(z1.scale(coefficients.a1))
        .add(z2.scale(coefficients.a2));
    numerator
        .divide(denominator)
        .filter(|value| value.real.is_finite() && value.imaginary.is_finite())
        .ok_or(CausalPassbandError::NonFiniteFrequencyResponse)
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum PassbandUnavailableReason {
    ComponentProcessingBasisUnavailable {
        reset_count: usize,
    },
    /// Some of the channel's contributing records carry no physical samples.
    ///
    /// A channel reaches a window through one or more records (ADR-0034). If
    /// any of them is non-physical the channel's window cannot be assembled,
    /// and a partly physical window must not be filtered as though it were
    /// whole.
    PartialPhysicalCoverage,
    PhysicalInputUnavailable {
        detail: NonPhysicalReason,
    },
    InvalidSampleRate {
        observed_hz: f64,
    },
    LowPassAtOrAboveNyquist {
        low_pass_hz: f64,
        sample_rate_hz: f64,
        nyquist_hz: f64,
    },
    NonFiniteDerivedCoefficients,
    UnstableDerivedCoefficients,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum PassbandResetReason {
    AssemblerFirstObservation,
    FilterStateMissing,
    Gap { duration_nanos: u64 },
    Overlap { duration_nanos: u64 },
    ConflictingDuplicateSource,
    MetadataEpochChanged,
    MetadataSnapshotChanged,
    ResponseChanged,
    SampleRateChanged,
    ExactCoefficientRateChanged,
    TransportSessionChanged,
    PhysicalInputUnavailable,
    PassbandUnavailable,
    ComponentProcessingBasisReset,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PassbandContinuity {
    FirstObserved,
    Continuous,
    Reset { reasons: Vec<PassbandResetReason> },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PassbandValidity {
    pub required_warmup_samples: usize,
    pub samples_before_record: usize,
    pub samples_after_record: usize,
    pub valid_from_sample_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalPassbandBasis {
    pub method_identity: &'static str,
    pub independent_reference_identity: &'static str,
    pub config: CausalPassbandConfig,
    pub design: CausalPassbandDesign,
    pub input_basis: InstrumentSensitivityBasis,
    pub metadata_epoch_sha256: ContentHash,
    pub response_sha256: Option<ContentHash>,
    pub response_removed: bool,
    pub causal: bool,
    pub lookahead_samples: usize,
    pub constant_group_delay_samples: Option<usize>,
    pub phase_semantics: &'static str,
    pub initialization: &'static str,
}

/// Derived values are retained separately from every unchanged source record.
#[derive(Clone, Debug, PartialEq)]
pub struct CausalPassbandSamples {
    unit: PhysicalUnit,
    values: Vec<f64>,
    basis: CausalPassbandBasis,
}

impl CausalPassbandSamples {
    #[must_use]
    pub const fn unit(&self) -> PhysicalUnit {
        self.unit
    }

    #[must_use]
    pub fn values(&self) -> &[f64] {
        &self.values
    }

    #[must_use]
    pub const fn basis(&self) -> &CausalPassbandBasis {
        &self.basis
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CausalPassbandAvailability {
    Available { unit: PhysicalUnit },
    Unavailable { reason: PassbandUnavailableReason },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalPassbandChannelSummary {
    pub schema_version: &'static str,
    pub filter_identity: &'static str,
    pub capture_record_id: String,
    pub canonical_source: String,
    pub continuity: PassbandContinuity,
    pub health_level: WaveformHealthLevel,
    pub detection_recommendation: HealthUseRecommendation,
    pub amplitude_recommendation: HealthUseRecommendation,
    pub availability: CausalPassbandAvailability,
    pub design: Option<CausalPassbandDesign>,
    pub validity: Option<PassbandValidity>,
    pub input_sample_count: usize,
    pub output_sample_count: usize,
    pub input_physical_value_sha256: Option<ContentHash>,
    pub output_value_sha256: Option<ContentHash>,
    pub original_record_retained: bool,
    pub filtered_values_retained: bool,
    pub sample_values_displayed: bool,
    pub response_removed: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CausalPassbandChannel {
    summary: CausalPassbandChannelSummary,
    filtered: Option<CausalPassbandSamples>,
}

impl CausalPassbandChannel {
    #[must_use]
    pub const fn summary(&self) -> &CausalPassbandChannelSummary {
        &self.summary
    }

    #[must_use]
    pub const fn filtered(&self) -> Option<&CausalPassbandSamples> {
        self.filtered.as_ref()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalPassbandComponentWindowSummary {
    pub schema_version: &'static str,
    pub filter_identity: &'static str,
    pub config: CausalPassbandConfig,
    pub health_assessed_window: HealthAssessedComponentWindowSummary,
    pub channels: Vec<CausalPassbandChannelSummary>,
    pub available_channels: usize,
    pub unavailable_channels: usize,
    pub channels_without_valid_samples: usize,
    pub channels_with_valid_samples: usize,
    pub original_records_retained: bool,
    pub filtered_values_retained: bool,
    pub sample_values_displayed: bool,
    pub response_removed: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CausalPassbandComponentWindow {
    channels: Vec<CausalPassbandChannel>,
    summary: CausalPassbandComponentWindowSummary,
}

impl CausalPassbandComponentWindow {
    #[must_use]
    pub fn channels(&self) -> &[CausalPassbandChannel] {
        &self.channels
    }

    #[must_use]
    pub const fn summary(&self) -> &CausalPassbandComponentWindowSummary {
        &self.summary
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CausalPassbandStatistics {
    pub schema_version: &'static str,
    pub input_windows: u64,
    pub input_records: u64,
    pub available_records: u64,
    pub unavailable_records: u64,
    pub records_without_valid_samples: u64,
    pub records_with_valid_samples: u64,
    pub state_resets: u64,
    pub explicit_resets: u64,
    pub overload_rejections: u64,
    pub filtered_samples: u64,
    pub tracked_streams: usize,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    input_windows: u64,
    input_records: u64,
    available_records: u64,
    unavailable_records: u64,
    records_without_valid_samples: u64,
    records_with_valid_samples: u64,
    state_resets: u64,
    explicit_resets: u64,
    overload_rejections: u64,
    filtered_samples: u64,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct StreamKey {
    provider: ProviderId,
    endpoint: EndpointId,
    canonical_source: String,
}

#[derive(Clone, Copy, Debug, Default)]
struct SectionState {
    s1: f64,
    s2: f64,
}

impl SectionState {
    fn run(&mut self, coefficients: SecondOrderSectionCoefficients, input: f64) -> f64 {
        let output = self.s1 + coefficients.b0 * input;
        self.s1 = self.s2 + coefficients.b1 * input - coefficients.a1 * output;
        self.s2 = coefficients.b2 * input - coefficients.a2 * output;
        output
    }
}

#[derive(Clone, Debug)]
pub(crate) struct StreamFilterState {
    design: CausalPassbandDesign,
    high_pass: SectionState,
    low_pass: SectionState,
    processed_samples: usize,
}

impl StreamFilterState {
    pub(crate) fn new(design: CausalPassbandDesign) -> Self {
        Self {
            design,
            high_pass: SectionState::default(),
            low_pass: SectionState::default(),
            processed_samples: 0,
        }
    }

    pub(crate) const fn design(&self) -> CausalPassbandDesign {
        self.design
    }

    pub(crate) const fn processed_samples(&self) -> usize {
        self.processed_samples
    }

    /// Runs the exact registered two-section recurrence over one causal
    /// interval. Callers own rollback of this state when a larger product
    /// operation fails after invoking it.
    pub(crate) fn process(&mut self, values: &[f64]) -> Result<Vec<f64>, CausalPassbandError> {
        let mut output = Vec::with_capacity(values.len());
        for (sample_index, input) in values.iter().copied().enumerate() {
            if !input.is_finite() {
                return Err(CausalPassbandError::NonFiniteInput { sample_index });
            }
            let high = self.high_pass.run(self.design.high_pass, input);
            if !high.is_finite() {
                return Err(CausalPassbandError::NonFiniteOutput {
                    stage: "high_pass",
                    sample_index,
                });
            }
            let filtered = self.low_pass.run(self.design.low_pass, high);
            if !filtered.is_finite() {
                return Err(CausalPassbandError::NonFiniteOutput {
                    stage: "low_pass",
                    sample_index,
                });
            }
            output.push(filtered);
        }
        self.processed_samples = self
            .processed_samples
            .checked_add(values.len())
            .ok_or(CausalPassbandError::SampleArithmeticOverflow)?;
        Ok(output)
    }
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum CausalPassbandError {
    #[error("invalid causal passband configuration: {reason}")]
    InvalidConfig { reason: &'static str },
    #[error("component, health, and retained-record summaries disagree")]
    WindowSummaryMismatch,
    #[error("tracked causal-filter stream capacity {capacity} is full")]
    TrackedStreamCapacityExceeded { capacity: usize },
    #[error("record has {actual} samples; causal-filter maximum is {maximum}")]
    SampleCapacityExceeded { actual: usize, maximum: usize },
    #[error("non-finite causal-filter input at sample {sample_index}")]
    NonFiniteInput { sample_index: usize },
    #[error("non-finite causal-filter {stage} output at sample {sample_index}")]
    NonFiniteOutput {
        stage: &'static str,
        sample_index: usize,
    },
    #[error("causal-filter sample arithmetic overflow")]
    SampleArithmeticOverflow,
    #[error("causal-filter time arithmetic overflow")]
    TimeArithmeticOverflow,
    #[error("causal-filter statistics counter overflow")]
    CounterOverflow,
    #[error("invalid frequency-response query {frequency_hz} Hz for {sample_rate_hz} Hz sampling")]
    InvalidFrequencyResponseQuery {
        frequency_hz: f64,
        sample_rate_hz: f64,
    },
    #[error("non-finite causal-filter frequency response")]
    NonFiniteFrequencyResponse,
}

/// Bounded per-stream causal passband state.
#[derive(Clone, Debug)]
pub struct CausalPassbandAnalyzer {
    config: CausalPassbandConfig,
    streams: BTreeMap<StreamKey, StreamFilterState>,
    counters: Counters,
}

impl CausalPassbandAnalyzer {
    #[must_use]
    pub fn new(config: CausalPassbandConfig) -> Self {
        Self {
            config,
            streams: BTreeMap::new(),
            counters: Counters::default(),
        }
    }

    #[must_use]
    pub const fn config(&self) -> CausalPassbandConfig {
        self.config
    }

    /// Filters one health-assessed component window atomically. The source
    /// window is borrowed, so every original record remains caller-owned even
    /// when processing fails.
    pub fn process_window(
        &mut self,
        window: &AssembledComponentWindow,
        health: &HealthAssessedComponentWindowSummary,
    ) -> Result<CausalPassbandComponentWindow, CausalPassbandError> {
        let mut prior_states = BTreeMap::new();
        for record in window.records() {
            let key = stream_key(record);
            prior_states
                .entry(key.clone())
                .or_insert_with(|| self.streams.get(&key).cloned());
        }
        let prior_counters = self.counters.clone();
        match self.process_window_inner(window, health) {
            Ok(processed) => Ok(processed),
            Err(error) => {
                for (key, state) in prior_states {
                    if let Some(state) = state {
                        self.streams.insert(key, state);
                    } else {
                        self.streams.remove(&key);
                    }
                }
                self.counters = prior_counters;
                if matches!(
                    error,
                    CausalPassbandError::TrackedStreamCapacityExceeded { .. }
                        | CausalPassbandError::SampleCapacityExceeded { .. }
                ) {
                    bump(&mut self.counters.overload_rejections)?;
                }
                Err(error)
            }
        }
    }

    /// Clears every causal filter delay and warmup counter.
    pub fn reset(&mut self) -> Result<(), CausalPassbandError> {
        let next = self
            .counters
            .explicit_resets
            .checked_add(1)
            .ok_or(CausalPassbandError::CounterOverflow)?;
        self.streams.clear();
        self.counters.explicit_resets = next;
        Ok(())
    }

    #[must_use]
    pub fn statistics(&self) -> CausalPassbandStatistics {
        CausalPassbandStatistics {
            schema_version: "eew.causal-passband.statistics/1",
            input_windows: self.counters.input_windows,
            input_records: self.counters.input_records,
            available_records: self.counters.available_records,
            unavailable_records: self.counters.unavailable_records,
            records_without_valid_samples: self.counters.records_without_valid_samples,
            records_with_valid_samples: self.counters.records_with_valid_samples,
            state_resets: self.counters.state_resets,
            explicit_resets: self.counters.explicit_resets,
            overload_rejections: self.counters.overload_rejections,
            filtered_samples: self.counters.filtered_samples,
            tracked_streams: self.streams.len(),
        }
    }

    fn process_window_inner(
        &mut self,
        window: &AssembledComponentWindow,
        health: &HealthAssessedComponentWindowSummary,
    ) -> Result<CausalPassbandComponentWindow, CausalPassbandError> {
        if window.summary() != &health.component_window
            || window.channels().len() != window.summary().components.len()
            || window.channels().len() != health.channels.len()
        {
            return Err(CausalPassbandError::WindowSummaryMismatch);
        }
        let mut channels = Vec::with_capacity(window.channels().len());
        for ((channel, component), channel_health) in window
            .channels()
            .iter()
            .zip(&window.summary().components)
            .zip(&health.channels)
        {
            // ADR-0034: iterate channels, not records. A record spanning
            // several windows contributes to each of them, so processing it
            // whole once per window would run its samples once per window --
            // which produced three times the samples on a 300-sample record
            // across three windows.
            let record = channel
                .representative()
                .ok_or(CausalPassbandError::WindowSummaryMismatch)?;
            if component.normalization.capture_record_id != record.input_record_id()
                || channel_health.capture_record_id != record.input_record_id()
                || component.normalization.canonical_source != canonical_source(record)
                || channel_health.canonical_source != canonical_source(record)
            {
                return Err(CausalPassbandError::WindowSummaryMismatch);
            }
            channels.push(self.process_channel(channel, component, channel_health)?);
        }
        let available_channels = channels
            .iter()
            .filter(|channel| channel.filtered.is_some())
            .count();
        let unavailable_channels = channels.len().saturating_sub(available_channels);
        let channels_without_valid_samples = channels
            .iter()
            .filter(|channel| {
                channel
                    .summary
                    .validity
                    .as_ref()
                    .is_some_and(|validity| validity.valid_from_sample_index.is_none())
            })
            .count();
        let channels_with_valid_samples = channels
            .iter()
            .filter(|channel| {
                channel
                    .summary
                    .validity
                    .as_ref()
                    .is_some_and(|validity| validity.valid_from_sample_index.is_some())
            })
            .count();
        let channel_summaries = channels
            .iter()
            .map(|channel| channel.summary.clone())
            .collect();
        bump(&mut self.counters.input_windows)?;
        let summary = CausalPassbandComponentWindowSummary {
            schema_version: "eew.causal-passband-component-window.summary/1",
            filter_identity: CAUSAL_PASSBAND_FILTER_IDENTITY,
            config: self.config,
            health_assessed_window: health.clone(),
            channels: channel_summaries,
            available_channels,
            unavailable_channels,
            channels_without_valid_samples,
            channels_with_valid_samples,
            original_records_retained: true,
            filtered_values_retained: available_channels > 0,
            sample_values_displayed: false,
            response_removed: false,
            experimental: true,
            warning_capability: false,
            qualification: "causal passband filtering of sensitivity-scaled samples only; not instrument-response removal, physical accuracy, scientific calibration, or operational qualification",
        };
        Ok(CausalPassbandComponentWindow { channels, summary })
    }

    fn process_channel(
        &mut self,
        channel: &crate::ComponentChannelWindow,
        component: &ComponentRecordSummary,
        health: &crate::ChannelWaveformHealthSummary,
    ) -> Result<CausalPassbandChannel, CausalPassbandError> {
        let record = channel
            .representative()
            .ok_or(CausalPassbandError::WindowSummaryMismatch)?;
        let key = stream_key(record);
        let sample_rate_hz = record.admitted_miniseed().effective_sample_rate_hz();
        let had_state = self.streams.contains_key(&key);
        let (mut continuity, mut reset_existing) =
            filter_continuity(component, self.streams.get(&key), sample_rate_hz);

        if !channel.continuous_processing_eligible() {
            if had_state {
                self.streams.remove(&key);
                continuity = append_reset_reason(
                    continuity,
                    PassbandResetReason::ComponentProcessingBasisReset,
                );
                bump(&mut self.counters.state_resets)?;
            } else {
                continuity = append_reset_reason(
                    continuity,
                    PassbandResetReason::ComponentProcessingBasisReset,
                );
            }
            bump(&mut self.counters.input_records)?;
            bump(&mut self.counters.unavailable_records)?;
            return Ok(unavailable_channel(
                record,
                health,
                continuity,
                PassbandUnavailableReason::ComponentProcessingBasisUnavailable {
                    reset_count: channel.processing().reset_reasons.len(),
                },
                None,
                None,
            ));
        }

        let first_owned_index = channel
            .slices()
            .iter()
            .map(crate::ComponentSampleSlice::window_first_index)
            .min()
            .ok_or(CausalPassbandError::WindowSummaryMismatch)?;
        let last_owned_exclusive = channel
            .slices()
            .iter()
            .map(|slice| {
                slice
                    .window_first_index()
                    .checked_add(slice.count())
                    .ok_or(CausalPassbandError::SampleArithmeticOverflow)
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .max()
            .ok_or(CausalPassbandError::WindowSummaryMismatch)?;
        if last_owned_exclusive > channel.expected_samples() {
            return Err(CausalPassbandError::WindowSummaryMismatch);
        }
        // A missing edge is not an internal processing-basis fault: the owned
        // samples can still be one causal interval. It is nevertheless a real
        // discontinuity at the adjoining window boundary. A leading shortfall
        // cannot inherit prior state, while a trailing shortfall may finish
        // the current interval but must not leave state for the next window.
        let leading_edge_missing = first_owned_index > 0;
        let trailing_edge_missing = last_owned_exclusive < channel.expected_samples();
        if leading_edge_missing && had_state {
            continuity =
                append_reset_reason(continuity, PassbandResetReason::PhysicalInputUnavailable);
            reset_existing = true;
        }

        // The channel's samples for *this window*, concatenated across however
        // many records contributed to it. Component assembly has already
        // proven that no timing, metadata, response, rate, session, or encoding
        // reset lies inside the materialized interval.
        let window_values = channel.physical_values();
        let physical = match (record.physical(), &window_values) {
            (PhysicalSampleState::Available(samples), Some(_)) => samples,
            (PhysicalSampleState::Available(_), None) => {
                if had_state {
                    self.streams.remove(&key);
                    continuity = append_reset_reason(
                        continuity,
                        PassbandResetReason::PhysicalInputUnavailable,
                    );
                    bump(&mut self.counters.state_resets)?;
                }
                bump(&mut self.counters.input_records)?;
                bump(&mut self.counters.unavailable_records)?;
                return Ok(unavailable_channel(
                    record,
                    health,
                    continuity,
                    PassbandUnavailableReason::PartialPhysicalCoverage,
                    None,
                    None,
                ));
            }
            (PhysicalSampleState::Unavailable { reason }, _) => {
                if had_state {
                    self.streams.remove(&key);
                    continuity = append_reset_reason(
                        continuity,
                        PassbandResetReason::PhysicalInputUnavailable,
                    );
                    bump(&mut self.counters.state_resets)?;
                }
                bump(&mut self.counters.input_records)?;
                bump(&mut self.counters.unavailable_records)?;
                return Ok(unavailable_channel(
                    record,
                    health,
                    continuity,
                    PassbandUnavailableReason::PhysicalInputUnavailable {
                        detail: reason.clone(),
                    },
                    None,
                    None,
                ));
            }
        };
        let values: &[f64] = window_values
            .as_deref()
            .ok_or(CausalPassbandError::WindowSummaryMismatch)?;

        let sample_count = values.len();
        if sample_count > self.config.max_samples_per_record {
            return Err(CausalPassbandError::SampleCapacityExceeded {
                actual: sample_count,
                maximum: self.config.max_samples_per_record,
            });
        }
        let input_hash = physical_value_hash(
            b"eew-causal-passband-input-sample-bits-v1\0",
            physical.unit(),
            values,
            None,
        );
        let design = match CausalPassbandDesign::for_sample_rate(self.config, sample_rate_hz) {
            Ok(design) => design,
            Err(reason) => {
                if had_state {
                    self.streams.remove(&key);
                    continuity =
                        append_reset_reason(continuity, PassbandResetReason::PassbandUnavailable);
                    bump(&mut self.counters.state_resets)?;
                }
                bump(&mut self.counters.input_records)?;
                bump(&mut self.counters.unavailable_records)?;
                return Ok(unavailable_channel(
                    record,
                    health,
                    continuity,
                    reason,
                    Some(input_hash),
                    None,
                ));
            }
        };

        if !had_state && self.streams.len() >= self.config.max_tracked_streams {
            return Err(CausalPassbandError::TrackedStreamCapacityExceeded {
                capacity: self.config.max_tracked_streams,
            });
        }
        if reset_existing {
            self.streams
                .insert(key.clone(), StreamFilterState::new(design));
            bump(&mut self.counters.state_resets)?;
        } else if !had_state {
            self.streams
                .insert(key.clone(), StreamFilterState::new(design));
        }
        let state = self
            .streams
            .get_mut(&key)
            .ok_or(CausalPassbandError::WindowSummaryMismatch)?;
        if state.design != design {
            return Err(CausalPassbandError::WindowSummaryMismatch);
        }
        let samples_before_record = state.processed_samples();
        let output = state.process(values)?;
        let samples_after_record = state.processed_samples();
        let required_warmup_samples =
            duration_samples(self.config.warmup_duration_nanos, sample_rate_hz)?;
        let valid_from_sample_index =
            valid_from_sample_index(required_warmup_samples, samples_before_record, sample_count);
        let validity = PassbandValidity {
            required_warmup_samples,
            samples_before_record,
            samples_after_record,
            valid_from_sample_index,
        };
        let output_hash = physical_value_hash(
            b"eew-causal-passband-output-sample-bits-v1\0",
            physical.unit(),
            &output,
            Some(design),
        );
        let basis = CausalPassbandBasis {
            method_identity: CAUSAL_PASSBAND_FILTER_IDENTITY,
            independent_reference_identity: CAUSAL_PASSBAND_REFERENCE_IDENTITY,
            config: self.config,
            design,
            input_basis: physical.basis().clone(),
            metadata_epoch_sha256: record.metadata().epoch().epoch_sha256(),
            response_sha256: record.metadata().epoch().response_sha256(),
            response_removed: false,
            causal: true,
            lookahead_samples: PASSBAND_LOOKAHEAD_SAMPLES,
            constant_group_delay_samples: None,
            phase_semantics: "frequency_dependent_causal_iir",
            initialization: "zero_state_after_visible_reset",
        };
        let filtered = CausalPassbandSamples {
            unit: physical.unit(),
            values: output,
            basis,
        };
        bump(&mut self.counters.input_records)?;
        bump(&mut self.counters.available_records)?;
        if valid_from_sample_index.is_some() {
            bump(&mut self.counters.records_with_valid_samples)?;
        } else {
            bump(&mut self.counters.records_without_valid_samples)?;
        }
        bump_by(
            &mut self.counters.filtered_samples,
            u64::try_from(sample_count)
                .map_err(|_| CausalPassbandError::SampleArithmeticOverflow)?,
        )?;
        let summary = CausalPassbandChannelSummary {
            schema_version: "eew.causal-passband-channel.summary/1",
            filter_identity: CAUSAL_PASSBAND_FILTER_IDENTITY,
            capture_record_id: record.input_record_id().to_owned(),
            canonical_source: canonical_source(record).to_owned(),
            continuity,
            health_level: health.level,
            detection_recommendation: health.detection_recommendation,
            amplitude_recommendation: health.amplitude_recommendation,
            availability: CausalPassbandAvailability::Available {
                unit: physical.unit(),
            },
            design: Some(design),
            validity: Some(validity),
            input_sample_count: sample_count,
            output_sample_count: filtered.values.len(),
            input_physical_value_sha256: Some(input_hash),
            output_value_sha256: Some(output_hash),
            original_record_retained: true,
            filtered_values_retained: true,
            sample_values_displayed: false,
            response_removed: false,
            experimental: true,
            warning_capability: false,
            qualification: "causal Butterworth passband over scalar sensitivity samples; full response is not removed",
        };
        if trailing_edge_missing && self.streams.remove(&key).is_some() {
            bump(&mut self.counters.state_resets)?;
        }
        Ok(CausalPassbandChannel {
            summary,
            filtered: Some(filtered),
        })
    }
}

fn unavailable_channel(
    record: &NormalizedWaveformRecord,
    health: &crate::ChannelWaveformHealthSummary,
    continuity: PassbandContinuity,
    reason: PassbandUnavailableReason,
    input_hash: Option<ContentHash>,
    design: Option<CausalPassbandDesign>,
) -> CausalPassbandChannel {
    CausalPassbandChannel {
        summary: CausalPassbandChannelSummary {
            schema_version: "eew.causal-passband-channel.summary/1",
            filter_identity: CAUSAL_PASSBAND_FILTER_IDENTITY,
            capture_record_id: record.input_record_id().to_owned(),
            canonical_source: canonical_source(record).to_owned(),
            continuity,
            health_level: health.level,
            detection_recommendation: health.detection_recommendation,
            amplitude_recommendation: health.amplitude_recommendation,
            availability: CausalPassbandAvailability::Unavailable { reason },
            design,
            validity: None,
            input_sample_count: record.original_samples().len(),
            output_sample_count: 0,
            input_physical_value_sha256: input_hash,
            output_value_sha256: None,
            original_record_retained: true,
            filtered_values_retained: false,
            sample_values_displayed: false,
            response_removed: false,
            experimental: true,
            warning_capability: false,
            qualification: "causal passband unavailable; original record retained without fallback",
        },
        filtered: None,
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

fn filter_continuity(
    component: &ComponentRecordSummary,
    state: Option<&StreamFilterState>,
    current_rate_hz: f64,
) -> (PassbandContinuity, bool) {
    let Some(previous) = state else {
        let first = matches!(component.sample_continuity, SampleContinuity::FirstObserved)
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
        return if first {
            (PassbandContinuity::FirstObserved, false)
        } else {
            (
                PassbandContinuity::Reset {
                    reasons: vec![PassbandResetReason::FilterStateMissing],
                },
                false,
            )
        };
    };
    let mut reasons = Vec::new();
    match component.sample_continuity {
        SampleContinuity::FirstObserved => {
            reasons.push(PassbandResetReason::AssemblerFirstObservation);
        }
        SampleContinuity::Contiguous => {}
        // A residual the two records cannot even express is not a
        // discontinuity, so it does not reset the passband. The measured
        // residual is retained on the continuity observation itself.
        SampleContinuity::ContiguousWithinPrecision { .. } => {}
        SampleContinuity::Gap { duration_nanos, .. } => {
            reasons.push(PassbandResetReason::Gap { duration_nanos });
        }
        SampleContinuity::Overlap { duration_nanos, .. } => {
            reasons.push(PassbandResetReason::Overlap { duration_nanos });
        }
        SampleContinuity::ConflictingDuplicateSource => {
            reasons.push(PassbandResetReason::ConflictingDuplicateSource);
        }
    }
    match component.metadata_continuity {
        MetadataContinuity::FirstObserved => {
            reasons.push(PassbandResetReason::AssemblerFirstObservation);
        }
        MetadataContinuity::Unchanged => {}
        MetadataContinuity::EpochChanged { .. } => {
            reasons.push(PassbandResetReason::MetadataEpochChanged);
        }
        MetadataContinuity::SnapshotChanged { .. } => {
            reasons.push(PassbandResetReason::MetadataSnapshotChanged);
        }
    }
    match component.rate_continuity {
        RateContinuity::FirstObserved => {
            reasons.push(PassbandResetReason::AssemblerFirstObservation);
        }
        RateContinuity::Unchanged => {}
        RateContinuity::Changed { .. } => {
            reasons.push(PassbandResetReason::SampleRateChanged);
        }
    }
    match component.response_continuity {
        ResponseContinuity::FirstObserved => {
            reasons.push(PassbandResetReason::AssemblerFirstObservation);
        }
        ResponseContinuity::Unchanged => {}
        ResponseContinuity::Changed { .. } => {
            reasons.push(PassbandResetReason::ResponseChanged);
        }
    }
    if previous.design.sample_rate_hz.to_bits() != current_rate_hz.to_bits() {
        reasons.push(PassbandResetReason::ExactCoefficientRateChanged);
    }
    match component.session_continuity {
        SessionContinuity::FirstObserved => {
            reasons.push(PassbandResetReason::AssemblerFirstObservation);
        }
        SessionContinuity::Changed { .. } if component.verified_capture_handoff.is_none() => {
            reasons.push(PassbandResetReason::TransportSessionChanged);
        }
        SessionContinuity::Unchanged | SessionContinuity::Changed { .. } => {}
    }
    reasons.sort_by_key(reset_reason_order);
    reasons.dedup();
    if reasons.is_empty() {
        (PassbandContinuity::Continuous, false)
    } else {
        (PassbandContinuity::Reset { reasons }, true)
    }
}

fn append_reset_reason(
    continuity: PassbandContinuity,
    reason: PassbandResetReason,
) -> PassbandContinuity {
    match continuity {
        PassbandContinuity::Reset { mut reasons } => {
            reasons.push(reason);
            reasons.sort_by_key(reset_reason_order);
            reasons.dedup();
            PassbandContinuity::Reset { reasons }
        }
        PassbandContinuity::FirstObserved | PassbandContinuity::Continuous => {
            PassbandContinuity::Reset {
                reasons: vec![reason],
            }
        }
    }
}

fn reset_reason_order(reason: &PassbandResetReason) -> u8 {
    match reason {
        PassbandResetReason::AssemblerFirstObservation => 0,
        PassbandResetReason::FilterStateMissing => 1,
        PassbandResetReason::Gap { .. } => 2,
        PassbandResetReason::Overlap { .. } => 3,
        PassbandResetReason::ConflictingDuplicateSource => 4,
        PassbandResetReason::MetadataEpochChanged => 5,
        PassbandResetReason::MetadataSnapshotChanged => 6,
        PassbandResetReason::ResponseChanged => 7,
        PassbandResetReason::SampleRateChanged => 8,
        PassbandResetReason::ExactCoefficientRateChanged => 9,
        PassbandResetReason::TransportSessionChanged => 10,
        PassbandResetReason::PhysicalInputUnavailable => 11,
        PassbandResetReason::PassbandUnavailable => 12,
        PassbandResetReason::ComponentProcessingBasisReset => 13,
    }
}

pub(crate) fn duration_samples(
    duration_nanos: u64,
    sample_rate_hz: f64,
) -> Result<usize, CausalPassbandError> {
    let samples = Duration::from_nanos(duration_nanos).as_secs_f64() * sample_rate_hz;
    if !samples.is_finite() || samples < 0.0 {
        return Err(CausalPassbandError::TimeArithmeticOverflow);
    }
    format!("{:.0}", samples.ceil())
        .parse::<usize>()
        .map_err(|_| CausalPassbandError::TimeArithmeticOverflow)
}

pub(crate) fn valid_from_sample_index(
    required_warmup_samples: usize,
    samples_before_record: usize,
    record_samples: usize,
) -> Option<usize> {
    if samples_before_record >= required_warmup_samples {
        return (record_samples > 0).then_some(0);
    }
    let remaining = required_warmup_samples - samples_before_record;
    (remaining < record_samples).then_some(remaining)
}

fn physical_value_hash(
    domain: &[u8],
    unit: PhysicalUnit,
    values: &[f64],
    design: Option<CausalPassbandDesign>,
) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(unit.stationxml_symbol().as_bytes());
    hasher.update([0]);
    if let Some(design) = design {
        hasher.update(design.sample_rate_hz.to_bits().to_be_bytes());
        hasher.update(design.high_pass_hz.to_bits().to_be_bytes());
        hasher.update(design.low_pass_hz.to_bits().to_be_bytes());
    }
    for value in values {
        hasher.update(value.to_bits().to_be_bytes());
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

fn bump(value: &mut u64) -> Result<(), CausalPassbandError> {
    bump_by(value, 1)
}

fn bump_by(value: &mut u64, amount: u64) -> Result<(), CausalPassbandError> {
    *value = value
        .checked_add(amount)
        .ok_or(CausalPassbandError::CounterOverflow)?;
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
    use serde::Deserialize;

    use super::*;
    use crate::{
        ComponentAssembler, ComponentAssemblyConfig, WaveformHealthAnalyzer,
        normalization::normalize_admitted_waveform,
    };

    const SCIPY_REFERENCE: &str =
        include_str!("../../../tests/fixtures/scipy-causal-passband/v1/reference.json");
    const SCIPY_END_TO_END_REFERENCE: &str =
        include_str!("../../../tests/fixtures/scipy-causal-passband/v1/end_to_end_reference.json");
    const SCIPY_TYPED_END_TO_END_REFERENCE: &str = include_str!(
        "../../../tests/fixtures/scipy-typed-native-passband/v1/end_to_end_reference.json"
    );

    #[derive(Debug, Deserialize)]
    struct ReferenceCorpus {
        schema: String,
        reference: ReferenceIdentity,
        configuration: ReferenceConfiguration,
        sos: Vec<[f64; 6]>,
        input: Vec<f64>,
        output: Vec<f64>,
        split: ReferenceSplit,
        frequency_response: Vec<ReferenceFrequencyResponse>,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceIdentity {
        implementation: String,
        scipy_version: String,
        numpy_version: String,
        generator: String,
        input_definition: String,
        initial_state: String,
        section_order: Vec<String>,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceConfiguration {
        sample_rate_hz: f64,
        high_pass_hz: f64,
        low_pass_hz: f64,
        order_per_section: usize,
        q: f64,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceSplit {
        index: usize,
        first_final_state: Vec<[f64; 2]>,
        second_final_state: Vec<[f64; 2]>,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceFrequencyResponse {
        frequency_hz: f64,
        magnitude: f64,
        phase_radians: f64,
    }

    #[derive(Debug, Deserialize)]
    struct EndToEndReference {
        schema: String,
        reference: EndToEndReferenceIdentity,
        representation: EndToEndRepresentation,
        configuration: EndToEndConfiguration,
        sos: Vec<[f64; 6]>,
        continuous: EndToEndContinuous,
        after_gap: EndToEndAfterGap,
        claim_boundary: EndToEndClaimBoundary,
    }

    #[derive(Debug, Deserialize)]
    struct EndToEndReferenceIdentity {
        implementation: String,
        numpy_version: String,
        scipy_version: String,
        generator: String,
        input_definition: String,
        initial_state: String,
        section_order: Vec<String>,
    }

    #[derive(Debug, Deserialize)]
    struct EndToEndRepresentation {
        raw_encoding: String,
        stationxml_input_unit: String,
        stationxml_output_unit: String,
        instrument_sensitivity_value: f64,
        sensitivity_frequency_hz: f64,
        scalar_physical_unit: String,
        response_removed: bool,
        resampled: bool,
        orientation_applied: bool,
        causal: bool,
        lookahead_samples: usize,
    }

    #[derive(Debug, Deserialize)]
    struct EndToEndConfiguration {
        sample_rate_hz: f64,
        high_pass_hz: f64,
        low_pass_hz: f64,
        order_per_section: usize,
        warmup_samples: usize,
        window_samples: usize,
        contiguous_windows: usize,
        skipped_windows_before_reset_segment: usize,
    }

    #[derive(Debug, Deserialize)]
    struct EndToEndContinuous {
        raw_counts: Vec<i32>,
        scalar_values: Vec<f64>,
        output: Vec<f64>,
        first_final_state: Vec<[f64; 2]>,
        second_final_state: Vec<[f64; 2]>,
        first_valid_sample_index_in_second_window: usize,
    }

    #[derive(Debug, Deserialize)]
    struct EndToEndAfterGap {
        raw_counts: Vec<i32>,
        scalar_values: Vec<f64>,
        output_from_zero_state: Vec<f64>,
        final_state: Vec<[f64; 2]>,
        valid_sample_index: Option<usize>,
    }

    #[derive(Debug, Deserialize)]
    struct EndToEndClaimBoundary {
        natural_waveform_suitability: bool,
        response_removal: bool,
        detector_accuracy: bool,
        phase_pick_accuracy: bool,
        latency: bool,
        warning_capability: bool,
    }

    #[derive(Debug, Deserialize)]
    struct TypedEndToEndReference {
        schema: String,
        reference: EndToEndReferenceIdentity,
        configuration: EndToEndConfiguration,
        sos: Vec<[f64; 6]>,
        stations: Vec<TypedEndToEndStation>,
        unit_contract: TypedUnitContract,
        claim_boundary: TypedClaimBoundary,
    }

    #[derive(Debug, Deserialize)]
    struct TypedEndToEndStation {
        station_id: String,
        fdsn: String,
        instrument_role: String,
        representation: EndToEndRepresentation,
        continuous: EndToEndContinuous,
        after_gap: EndToEndAfterGap,
    }

    #[derive(Debug, Deserialize)]
    struct TypedUnitContract {
        #[serde(rename = "GSC_like")]
        gsc_like: String,
        #[serde(rename = "PASC_like")]
        pasc_like: String,
        implicit_integration_or_differentiation: bool,
        cross_unit_amplitude_pooling: bool,
        shared_cross_unit_state: bool,
    }

    #[derive(Debug, Deserialize)]
    struct TypedClaimBoundary {
        natural_waveform_suitability: bool,
        acceleration_velocity_equivalence: bool,
        cross_unit_amplitude_comparison: bool,
        response_removal: bool,
        detector_accuracy: bool,
        phase_pick_accuracy: bool,
        latency: bool,
        warning_capability: bool,
    }

    enum TestSamples {
        Integer(Vec<i32>),
        Float64(Vec<f64>),
    }

    fn assert_close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "actual {actual:.17e}, expected {expected:.17e}, tolerance {tolerance:.3e}"
        );
    }

    fn test_config(
        maximum_streams: usize,
        maximum_samples: usize,
        warmup_nanos: u64,
    ) -> Result<CausalPassbandConfig, CausalPassbandError> {
        CausalPassbandConfig::new(0.5, 20.0, warmup_nanos, maximum_streams, maximum_samples)
    }

    fn channel_xml_with_sensitivity_and_unit(
        channel: &str,
        sample_rate_hz: f64,
        calibrated: bool,
        sensitivity_counts_per_unit: f64,
        input_unit: &str,
    ) -> String {
        let (azimuth, dip) = match channel.chars().last() {
            Some('Z') => (0.0, -90.0),
            Some('N') => (0.0, 0.0),
            Some('E') => (90.0, 0.0),
            _ => (0.0, 0.0),
        };
        let response = if calibrated {
            format!(
                r#"<Response><InstrumentSensitivity><Value>{sensitivity_counts_per_unit}</Value><Frequency>1</Frequency>
    <InputUnits><Name>{input_unit}</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity></Response>"#
            )
        } else {
            String::new()
        };
        format!(
            r#"<Channel code="{channel}" locationCode="00" startDate="2026-08-14T01:02:03Z">
  <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip>
  <SampleRate>{sample_rate_hz}</SampleRate>{response}
</Channel>"#
        )
    }

    fn snapshot(
        station: &str,
        channels: &[(&str, f64)],
        calibrated: bool,
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        snapshot_with_sensitivity(station, channels, calibrated, 1.0)
    }

    fn snapshot_with_sensitivity(
        station: &str,
        channels: &[(&str, f64)],
        calibrated: bool,
        sensitivity_counts_per_unit: f64,
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        snapshot_with_sensitivity_and_unit(
            station,
            channels,
            calibrated,
            sensitivity_counts_per_unit,
            "M/S",
        )
    }

    fn snapshot_with_sensitivity_and_unit(
        station: &str,
        channels: &[(&str, f64)],
        calibrated: bool,
        sensitivity_counts_per_unit: f64,
        input_unit: &str,
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        let channels = channels
            .iter()
            .map(|(channel, rate)| {
                channel_xml_with_sensitivity_and_unit(
                    channel,
                    *rate,
                    calibrated,
                    sensitivity_counts_per_unit,
                    input_unit,
                )
            })
            .collect::<Vec<_>>()
            .join("");
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>causal-filter-fixture</Source><Created>2026-08-14T02:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="{station}" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>{channels}
    </Station>
  </Network>
</FDSNStationXML>"#
        );
        let calibration = if calibrated { "calibrated" } else { "missing" };
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("metadata-endpoint")?,
            TransportSessionId::new(format!("metadata-{station}-{calibration}"))?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            format!("https://metadata.invalid/{station}-{calibration}.xml"),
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
        nanosecond: u32,
        sample_rate_hz: f64,
        samples: TestSamples,
        sequence: u64,
        session: &str,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        normalized_record_in_second(
            metadata,
            station,
            channel,
            3,
            nanosecond,
            sample_rate_hz,
            samples,
            sequence,
            session,
        )
    }

    /// A record in a chosen second.
    ///
    /// Windows are one second (ADR-0034), so a test needing records in
    /// different windows moves the second; varying only the nanosecond keeps
    /// them inside one window.
    #[allow(clippy::too_many_arguments)]
    fn normalized_record_in_second(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        station: &str,
        channel: &str,
        second: u8,
        nanosecond: u32,
        sample_rate_hz: f64,
        samples: TestSamples,
        sequence: u64,
        session: &str,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        let record = MseedRecord::new_v3()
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
            TestSamples::Integer(values) => record
                .with_encoding(EncodingFormat::Int32)
                .with_samples(Samples::Int(values)),
            TestSamples::Float64(values) => record
                .with_encoding(EncodingFormat::Float64)
                .with_samples(Samples::Double(values)),
        };
        let bytes = encode(&record)?;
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

    fn emit_one(
        assembler: &mut ComponentAssembler,
        record: &Arc<NormalizedWaveformRecord>,
        clock_nanos: u64,
    ) -> Result<AssembledComponentWindow, Box<dyn Error>> {
        let mut emitted = assembler
            .ingest(record, MonotonicTimestamp::from_nanos(clock_nanos))?
            .into_emitted();
        assert_eq!(emitted.len(), 1);
        Ok(emitted.remove(0))
    }

    fn health_for(
        health: &mut WaveformHealthAnalyzer,
        window: &AssembledComponentWindow,
    ) -> Result<HealthAssessedComponentWindowSummary, Box<dyn Error>> {
        Ok(health.assess_window(window)?)
    }

    fn physical_values(record: &NormalizedWaveformRecord) -> Result<&[f64], Box<dyn Error>> {
        match record.physical() {
            PhysicalSampleState::Available(samples) => Ok(samples.values()),
            PhysicalSampleState::Unavailable { .. } => Err("missing physical values".into()),
        }
    }

    fn pattern(count: usize, offset: i32) -> Vec<i32> {
        const VALUES: [i32; 8] = [0, 3, 7, 4, -2, -6, -3, 2];
        (0..count)
            .map(|index| VALUES[index % VALUES.len()] + offset)
            .collect()
    }

    fn process_reference(
        design: CausalPassbandDesign,
        input: &[f64],
    ) -> (Vec<f64>, [SectionState; 2]) {
        let mut high = SectionState::default();
        let mut low = SectionState::default();
        let mut output = Vec::with_capacity(input.len());
        for value in input {
            let high_value = high.run(design.high_pass, *value);
            output.push(low.run(design.low_pass, high_value));
        }
        (output, [high, low])
    }

    fn design_for_test(
        config: CausalPassbandConfig,
        sample_rate_hz: f64,
    ) -> Result<CausalPassbandDesign, Box<dyn Error>> {
        CausalPassbandDesign::for_sample_rate(config, sample_rate_hz)
            .map_err(|reason| format!("filter design unexpectedly unavailable: {reason:?}").into())
    }

    #[test]
    fn coefficients_streaming_state_and_response_match_scipy_1_18() -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        assert_eq!(reference.schema, "eew.scipy-causal-passband-reference/1");
        assert_eq!(
            reference.reference.implementation,
            "scipy.signal.butter+sosfilt+sosfreqz"
        );
        assert_eq!(reference.reference.scipy_version, "1.18.0");
        assert_eq!(reference.reference.numpy_version, "2.5.2");
        assert_eq!(reference.reference.generator, "generate_reference.py/1");
        assert_eq!(
            reference.reference.input_definition,
            "three_tones+impulse+step/1"
        );
        assert_eq!(reference.reference.initial_state, "zeros");
        assert_eq!(
            reference.reference.section_order,
            vec!["highpass".to_owned(), "lowpass".to_owned()]
        );
        let config = CausalPassbandConfig::bounded(
            reference.configuration.high_pass_hz,
            reference.configuration.low_pass_hz,
            1_000_000_000,
        )?;
        let design = design_for_test(config, reference.configuration.sample_rate_hz)?;
        assert_eq!(
            reference.configuration.order_per_section,
            PASSBAND_SECTION_ORDER
        );
        assert_close(reference.configuration.q, BUTTERWORTH_Q, 1.0e-16);
        assert!(design.stable);
        assert_eq!(design.lookahead_samples, 0);
        assert_eq!(design.constant_group_delay_samples, None);
        let mut coefficient_max_abs_error = 0.0_f64;
        for (actual, expected) in [design.high_pass, design.low_pass]
            .into_iter()
            .zip(&reference.sos)
        {
            for (actual, expected) in actual.as_sos_row().into_iter().zip(expected) {
                coefficient_max_abs_error =
                    coefficient_max_abs_error.max((actual - *expected).abs());
            }
        }
        assert_close(coefficient_max_abs_error, 0.0, 5.0e-15);

        let (output, final_state) = process_reference(design, &reference.input);
        assert_eq!(output.len(), reference.output.len());
        let output_max_abs_error = output
            .iter()
            .zip(&reference.output)
            .map(|(actual, expected)| (*actual - *expected).abs())
            .fold(0.0_f64, f64::max);
        assert_close(output_max_abs_error, 0.0, 2.0e-14);
        let mut state_max_abs_error = 0.0_f64;
        for (actual, expected) in final_state.iter().zip(&reference.split.second_final_state) {
            state_max_abs_error = state_max_abs_error
                .max((actual.s1 - expected[0]).abs())
                .max((actual.s2 - expected[1]).abs());
        }
        let (_, first_state) = process_reference(design, &reference.input[..reference.split.index]);
        for (actual, expected) in first_state.iter().zip(&reference.split.first_final_state) {
            state_max_abs_error = state_max_abs_error
                .max((actual.s1 - expected[0]).abs())
                .max((actual.s2 - expected[1]).abs());
        }
        assert_close(state_max_abs_error, 0.0, 2.0e-14);
        let mut response_magnitude_max_abs_error = 0.0_f64;
        let mut response_phase_max_abs_error = 0.0_f64;
        for expected in reference.frequency_response {
            let actual = design.response_at(expected.frequency_hz)?;
            response_magnitude_max_abs_error =
                response_magnitude_max_abs_error.max((actual.magnitude - expected.magnitude).abs());
            response_phase_max_abs_error = response_phase_max_abs_error
                .max((actual.phase_radians - expected.phase_radians).abs());
        }
        assert_close(response_magnitude_max_abs_error, 0.0, 5.0e-13);
        assert_close(response_phase_max_abs_error, 0.0, 5.0e-13);
        Ok(())
    }

    #[test]
    fn sensitivity_scaled_native_rate_path_matches_end_to_end_scipy_contract()
    -> Result<(), Box<dyn Error>> {
        let reference: EndToEndReference = serde_json::from_str(SCIPY_END_TO_END_REFERENCE)?;
        assert_eq!(
            reference.schema,
            "eew.scipy-sensitivity-passband-contract/1"
        );
        assert_eq!(
            reference.reference.implementation,
            "numpy-int32-to-float64-division+scipy.signal.butter+sosfilt"
        );
        assert_eq!(reference.reference.numpy_version, "2.5.2");
        assert_eq!(reference.reference.scipy_version, "1.18.0");
        assert_eq!(
            reference.reference.generator,
            "generate_end_to_end_reference.py/1"
        );
        assert_eq!(
            reference.reference.input_definition,
            "project-authored-int32-mixed-band-impulse-step/1"
        );
        assert_eq!(
            reference.reference.initial_state,
            "zeros_after_first_observation_or_visible-reset"
        );
        assert_eq!(
            reference.reference.section_order.as_slice(),
            ["highpass", "lowpass"]
        );

        assert_eq!(reference.representation.raw_encoding, "int32");
        assert_eq!(reference.representation.stationxml_input_unit, "M/S");
        assert_eq!(reference.representation.stationxml_output_unit, "COUNTS");
        assert_eq!(
            reference.representation.scalar_physical_unit,
            "metres_per_second"
        );
        assert_close(reference.representation.sensitivity_frequency_hz, 1.0, 0.0);
        assert!(!reference.representation.response_removed);
        assert!(!reference.representation.resampled);
        assert!(!reference.representation.orientation_applied);
        assert!(reference.representation.causal);
        assert_eq!(reference.representation.lookahead_samples, 0);
        assert!(!reference.claim_boundary.natural_waveform_suitability);
        assert!(!reference.claim_boundary.response_removal);
        assert!(!reference.claim_boundary.detector_accuracy);
        assert!(!reference.claim_boundary.phase_pick_accuracy);
        assert!(!reference.claim_boundary.latency);
        assert!(!reference.claim_boundary.warning_capability);

        assert_eq!(reference.configuration.sample_rate_hz, 100.0);
        assert_eq!(reference.configuration.order_per_section, 2);
        assert_eq!(reference.configuration.window_samples, 100);
        assert_eq!(reference.configuration.contiguous_windows, 2);
        assert_eq!(
            reference.configuration.skipped_windows_before_reset_segment,
            1
        );
        assert_eq!(reference.continuous.raw_counts.len(), 200);
        assert_eq!(reference.continuous.scalar_values.len(), 200);
        assert_eq!(reference.continuous.output.len(), 200);
        assert_eq!(reference.after_gap.raw_counts.len(), 100);
        assert_eq!(reference.after_gap.scalar_values.len(), 100);
        assert_eq!(reference.after_gap.output_from_zero_state.len(), 100);
        assert_eq!(reference.after_gap.valid_sample_index, None);

        let warmup_nanos = u64::try_from(reference.configuration.warmup_samples)?
            .checked_mul(10_000_000)
            .ok_or("warmup conversion overflow")?;
        let config = CausalPassbandConfig::new(
            reference.configuration.high_pass_hz,
            reference.configuration.low_pass_hz,
            warmup_nanos,
            8,
            reference.configuration.window_samples,
        )?;
        let design = design_for_test(config, reference.configuration.sample_rate_hz)?;
        assert_eq!(reference.sos.len(), 2);
        for (actual, expected) in [design.high_pass, design.low_pass]
            .into_iter()
            .zip(&reference.sos)
        {
            for (actual, expected) in actual.as_sos_row().into_iter().zip(expected) {
                assert_close(actual, *expected, 5.0e-15);
            }
        }

        let metadata = snapshot_with_sensitivity(
            "E2E",
            &[("HHZ", reference.configuration.sample_rate_hz)],
            true,
            reference.representation.instrument_sensitivity_value,
        )?;
        let first = normalized_record_in_second(
            &metadata,
            "E2E",
            "HHZ",
            3,
            0,
            reference.configuration.sample_rate_hz,
            TestSamples::Integer(
                reference.continuous.raw_counts[..reference.configuration.window_samples].to_vec(),
            ),
            1,
            "session-e2e",
        )?;
        let second = normalized_record_in_second(
            &metadata,
            "E2E",
            "HHZ",
            4,
            0,
            reference.configuration.sample_rate_hz,
            TestSamples::Integer(
                reference.continuous.raw_counts[reference.configuration.window_samples..].to_vec(),
            ),
            2,
            "session-e2e",
        )?;
        let after_gap = normalized_record_in_second(
            &metadata,
            "E2E",
            "HHZ",
            6,
            0,
            reference.configuration.sample_rate_hz,
            TestSamples::Integer(reference.after_gap.raw_counts.clone()),
            3,
            "session-e2e",
        )?;

        let actual_scalar = physical_values(&first)?
            .iter()
            .chain(physical_values(&second)?)
            .copied()
            .collect::<Vec<_>>();
        assert_eq!(
            actual_scalar.len(),
            reference.continuous.scalar_values.len()
        );
        for (actual, expected) in actual_scalar
            .iter()
            .zip(&reference.continuous.scalar_values)
        {
            assert_close(*actual, *expected, 0.0);
        }

        let mut components = assembler(0)?;
        let mut health = WaveformHealthAnalyzer::new(Default::default());
        let mut filter = CausalPassbandAnalyzer::new(config);
        let first_window = emit_one(&mut components, &first, 1)?;
        let first_health = health_for(&mut health, &first_window)?;
        let first_filtered = filter.process_window(&first_window, &first_health)?;
        let second_window = emit_one(&mut components, &second, 2)?;
        let second_health = health_for(&mut health, &second_window)?;
        let second_filtered = filter.process_window(&second_window, &second_health)?;

        let first_channel = &first_filtered.channels()[0];
        let second_channel = &second_filtered.channels()[0];
        assert_eq!(
            first_channel.summary().continuity,
            PassbandContinuity::FirstObserved
        );
        assert_eq!(
            first_channel.summary().validity,
            Some(PassbandValidity {
                required_warmup_samples: reference.configuration.warmup_samples,
                samples_before_record: 0,
                samples_after_record: reference.configuration.window_samples,
                valid_from_sample_index: None,
            })
        );
        assert_eq!(
            second_channel.summary().continuity,
            PassbandContinuity::Continuous
        );
        assert_eq!(
            second_channel.summary().validity,
            Some(PassbandValidity {
                required_warmup_samples: reference.configuration.warmup_samples,
                samples_before_record: reference.configuration.window_samples,
                samples_after_record: reference.configuration.window_samples * 2,
                valid_from_sample_index: Some(
                    reference
                        .continuous
                        .first_valid_sample_index_in_second_window,
                ),
            })
        );

        let first_samples = first_channel.filtered().ok_or("missing first output")?;
        assert_eq!(first_samples.unit(), PhysicalUnit::MetresPerSecond);
        assert_close(
            first_samples
                .basis()
                .input_basis
                .sensitivity_counts_per_unit(),
            reference.representation.instrument_sensitivity_value,
            0.0,
        );
        assert_close(
            first_samples.basis().input_basis.sensitivity_frequency_hz(),
            reference.representation.sensitivity_frequency_hz,
            0.0,
        );
        assert!(!first_samples.basis().input_basis.response_removed());
        assert!(!first_samples.basis().response_removed);
        assert!(first_samples.basis().causal);
        assert_eq!(first_samples.basis().lookahead_samples, 0);

        let actual_output = first_samples
            .values()
            .iter()
            .chain(
                second_channel
                    .filtered()
                    .ok_or("missing second output")?
                    .values(),
            )
            .copied()
            .collect::<Vec<_>>();
        for (actual, expected) in actual_output.iter().zip(&reference.continuous.output) {
            assert_close(*actual, *expected, 5.0e-13);
        }

        let (_, first_state) = process_reference(
            design,
            &reference.continuous.scalar_values[..reference.configuration.window_samples],
        );
        let (_, second_state) = process_reference(design, &reference.continuous.scalar_values);
        for (actual, expected) in first_state
            .iter()
            .zip(&reference.continuous.first_final_state)
        {
            assert_close(actual.s1, expected[0], 5.0e-13);
            assert_close(actual.s2, expected[1], 5.0e-13);
        }
        for (actual, expected) in second_state
            .iter()
            .zip(&reference.continuous.second_final_state)
        {
            assert_close(actual.s1, expected[0], 5.0e-13);
            assert_close(actual.s2, expected[1], 5.0e-13);
        }

        let actual_gap_scalar = physical_values(&after_gap)?;
        for (actual, expected) in actual_gap_scalar
            .iter()
            .zip(&reference.after_gap.scalar_values)
        {
            assert_close(*actual, *expected, 0.0);
        }
        let gap_window = emit_one(&mut components, &after_gap, 3)?;
        let gap_health = health_for(&mut health, &gap_window)?;
        let gap_filtered = filter.process_window(&gap_window, &gap_health)?;
        let gap_channel = &gap_filtered.channels()[0];
        assert_eq!(
            gap_channel.summary().continuity,
            PassbandContinuity::Reset {
                reasons: vec![PassbandResetReason::Gap {
                    duration_nanos: 1_000_000_000,
                }],
            }
        );
        assert_eq!(
            gap_channel.summary().validity,
            Some(PassbandValidity {
                required_warmup_samples: reference.configuration.warmup_samples,
                samples_before_record: 0,
                samples_after_record: reference.configuration.window_samples,
                valid_from_sample_index: reference.after_gap.valid_sample_index,
            })
        );
        let actual_gap_output = gap_channel
            .filtered()
            .ok_or("missing post-gap output")?
            .values();
        for (actual, expected) in actual_gap_output
            .iter()
            .zip(&reference.after_gap.output_from_zero_state)
        {
            assert_close(*actual, *expected, 5.0e-13);
        }
        let (_, gap_state) = process_reference(design, &reference.after_gap.scalar_values);
        for (actual, expected) in gap_state.iter().zip(&reference.after_gap.final_state) {
            assert_close(actual.s1, expected[0], 5.0e-13);
            assert_close(actual.s2, expected[1], 5.0e-13);
        }
        assert_eq!(filter.statistics().filtered_samples, 300);
        assert_eq!(filter.statistics().state_resets, 1);
        Ok(())
    }

    #[test]
    fn typed_acceleration_and_velocity_paths_match_the_dual_unit_scipy_contract()
    -> Result<(), Box<dyn Error>> {
        let reference: TypedEndToEndReference =
            serde_json::from_str(SCIPY_TYPED_END_TO_END_REFERENCE)?;
        assert_eq!(
            reference.schema,
            "eew.scipy-typed-native-passband-contract/1"
        );
        assert_eq!(
            reference.reference.implementation,
            "numpy-int32-to-typed-float64-division+scipy.signal.butter+sosfilt"
        );
        assert_eq!(reference.reference.numpy_version, "2.5.2");
        assert_eq!(reference.reference.scipy_version, "1.18.0");
        assert_eq!(
            reference.reference.generator,
            "generate_end_to_end_reference.py/1"
        );
        assert_eq!(
            reference.reference.input_definition,
            "two-station-project-authored-int32-mixed-band-impulse-step/1"
        );
        assert_eq!(
            reference.reference.initial_state,
            "zeros_after_first_observation_or_visible-reset"
        );
        assert_eq!(
            reference.reference.section_order.as_slice(),
            ["highpass", "lowpass"]
        );
        assert_eq!(reference.configuration.sample_rate_hz, 100.0);
        assert_eq!(reference.configuration.high_pass_hz, 0.5);
        assert_eq!(reference.configuration.low_pass_hz, 20.0);
        assert_eq!(reference.configuration.order_per_section, 2);
        assert_eq!(reference.configuration.warmup_samples, 150);
        assert_eq!(reference.configuration.window_samples, 100);
        assert_eq!(reference.configuration.contiguous_windows, 2);
        assert_eq!(
            reference.configuration.skipped_windows_before_reset_segment,
            1
        );
        assert_eq!(reference.stations.len(), 2);
        assert_eq!(
            reference.unit_contract.gsc_like,
            "M/S**2_to_COUNTS_acceleration"
        );
        assert_eq!(reference.unit_contract.pasc_like, "M/S_to_COUNTS_velocity");
        assert!(
            !reference
                .unit_contract
                .implicit_integration_or_differentiation
        );
        assert!(!reference.unit_contract.cross_unit_amplitude_pooling);
        assert!(!reference.unit_contract.shared_cross_unit_state);
        assert!(!reference.claim_boundary.natural_waveform_suitability);
        assert!(!reference.claim_boundary.acceleration_velocity_equivalence);
        assert!(!reference.claim_boundary.cross_unit_amplitude_comparison);
        assert!(!reference.claim_boundary.response_removal);
        assert!(!reference.claim_boundary.detector_accuracy);
        assert!(!reference.claim_boundary.phase_pick_accuracy);
        assert!(!reference.claim_boundary.latency);
        assert!(!reference.claim_boundary.warning_capability);

        let warmup_nanos = u64::try_from(reference.configuration.warmup_samples)?
            .checked_mul(10_000_000)
            .ok_or("typed warmup conversion overflow")?;
        let config = CausalPassbandConfig::new(
            reference.configuration.high_pass_hz,
            reference.configuration.low_pass_hz,
            warmup_nanos,
            8,
            reference.configuration.window_samples,
        )?;
        let design = design_for_test(config, reference.configuration.sample_rate_hz)?;
        assert_eq!(reference.sos.len(), 2);
        for (actual, expected) in [design.high_pass, design.low_pass]
            .into_iter()
            .zip(&reference.sos)
        {
            for (actual, expected) in actual.as_sos_row().into_iter().zip(expected) {
                assert_close(actual, *expected, 5.0e-15);
            }
        }

        let mut observed_units = BTreeMap::new();
        for (ordinal, station) in reference.stations.iter().enumerate() {
            let (channel, expected_unit, expected_role) =
                match station.representation.stationxml_input_unit.as_str() {
                    "M/S**2" => (
                        "HNZ",
                        PhysicalUnit::MetresPerSecondSquared,
                        "strong_motion_vertical",
                    ),
                    "M/S" => ("HHZ", PhysicalUnit::MetresPerSecond, "broadband_vertical"),
                    other => return Err(format!("unexpected typed unit {other}").into()),
                };
            assert_eq!(station.instrument_role, expected_role);
            assert!(station.fdsn.ends_with(channel));
            assert_eq!(station.representation.raw_encoding, "int32");
            assert_eq!(station.representation.stationxml_output_unit, "COUNTS");
            assert_eq!(station.representation.sensitivity_frequency_hz, 1.0);
            assert!(!station.representation.response_removed);
            assert!(!station.representation.resampled);
            assert!(!station.representation.orientation_applied);
            assert!(station.representation.causal);
            assert_eq!(station.representation.lookahead_samples, 0);
            assert_eq!(station.continuous.raw_counts.len(), 200);
            assert_eq!(station.continuous.scalar_values.len(), 200);
            assert_eq!(station.continuous.output.len(), 200);
            assert_eq!(station.after_gap.raw_counts.len(), 100);
            assert_eq!(station.after_gap.scalar_values.len(), 100);
            assert_eq!(station.after_gap.output_from_zero_state.len(), 100);
            assert_eq!(station.after_gap.valid_sample_index, None);

            let metadata = snapshot_with_sensitivity_and_unit(
                &station.station_id,
                &[(channel, reference.configuration.sample_rate_hz)],
                true,
                station.representation.instrument_sensitivity_value,
                &station.representation.stationxml_input_unit,
            )?;
            let sequence = u64::try_from(ordinal)? * 10;
            let first = normalized_record_in_second(
                &metadata,
                &station.station_id,
                channel,
                3,
                0,
                reference.configuration.sample_rate_hz,
                TestSamples::Integer(
                    station.continuous.raw_counts[..reference.configuration.window_samples]
                        .to_vec(),
                ),
                sequence + 1,
                &format!("typed-{}", station.station_id),
            )?;
            let second = normalized_record_in_second(
                &metadata,
                &station.station_id,
                channel,
                4,
                0,
                reference.configuration.sample_rate_hz,
                TestSamples::Integer(
                    station.continuous.raw_counts[reference.configuration.window_samples..]
                        .to_vec(),
                ),
                sequence + 2,
                &format!("typed-{}", station.station_id),
            )?;
            let after_gap = normalized_record_in_second(
                &metadata,
                &station.station_id,
                channel,
                6,
                0,
                reference.configuration.sample_rate_hz,
                TestSamples::Integer(station.after_gap.raw_counts.clone()),
                sequence + 3,
                &format!("typed-{}", station.station_id),
            )?;

            let first_physical = match first.physical() {
                PhysicalSampleState::Available(samples) => samples,
                PhysicalSampleState::Unavailable { .. } => {
                    return Err("typed first record is not physically available".into());
                }
            };
            assert_eq!(first_physical.unit(), expected_unit);
            assert_eq!(
                first_physical.unit().stationxml_symbol(),
                station.representation.stationxml_input_unit
            );
            observed_units.insert(station.station_id.clone(), first_physical.unit());
            let actual_scalar = first_physical
                .values()
                .iter()
                .chain(physical_values(&second)?)
                .copied()
                .collect::<Vec<_>>();
            for (actual, expected) in actual_scalar.iter().zip(&station.continuous.scalar_values) {
                assert_close(*actual, *expected, 0.0);
            }

            let mut components = assembler(0)?;
            let mut health = WaveformHealthAnalyzer::new(Default::default());
            let mut filter = CausalPassbandAnalyzer::new(config);
            let first_window = emit_one(&mut components, &first, sequence + 1)?;
            let first_health = health_for(&mut health, &first_window)?;
            let first_filtered = filter.process_window(&first_window, &first_health)?;
            let second_window = emit_one(&mut components, &second, sequence + 2)?;
            let second_health = health_for(&mut health, &second_window)?;
            let second_filtered = filter.process_window(&second_window, &second_health)?;
            let first_samples = first_filtered.channels()[0]
                .filtered()
                .ok_or("missing typed first output")?;
            let second_samples = second_filtered.channels()[0]
                .filtered()
                .ok_or("missing typed second output")?;
            assert_eq!(first_samples.unit(), expected_unit);
            let actual_output = first_samples
                .values()
                .iter()
                .chain(second_samples.values())
                .copied()
                .collect::<Vec<_>>();
            for (actual, expected) in actual_output.iter().zip(&station.continuous.output) {
                assert_close(*actual, *expected, 5.0e-13);
            }
            let gap_window = emit_one(&mut components, &after_gap, sequence + 3)?;
            let gap_health = health_for(&mut health, &gap_window)?;
            let gap_filtered = filter.process_window(&gap_window, &gap_health)?;
            let gap_channel = &gap_filtered.channels()[0];
            assert!(matches!(
                gap_channel.summary().continuity,
                PassbandContinuity::Reset { .. }
            ));
            let gap_samples = gap_channel.filtered().ok_or("missing typed gap output")?;
            assert_eq!(gap_samples.unit(), expected_unit);
            for (actual, expected) in gap_samples
                .values()
                .iter()
                .zip(&station.after_gap.output_from_zero_state)
            {
                assert_close(*actual, *expected, 5.0e-13);
            }
            assert_eq!(filter.statistics().filtered_samples, 300);
            assert_eq!(filter.statistics().state_resets, 1);
            assert_eq!(
                station.continuous.first_valid_sample_index_in_second_window,
                50
            );
            assert_eq!(
                station.representation.scalar_physical_unit,
                match expected_unit {
                    PhysicalUnit::MetresPerSecondSquared => "metres_per_second_squared",
                    PhysicalUnit::MetresPerSecond => "metres_per_second",
                    PhysicalUnit::Metres => "metres",
                }
            );
        }
        assert_eq!(
            observed_units.get("AAA"),
            Some(&PhysicalUnit::MetresPerSecondSquared)
        );
        assert_eq!(
            observed_units.get("BBB"),
            Some(&PhysicalUnit::MetresPerSecond)
        );
        Ok(())
    }

    #[test]
    fn configuration_nyquist_and_frequency_queries_fail_closed() -> Result<(), Box<dyn Error>> {
        assert!(matches!(
            CausalPassbandConfig::bounded(f64::NAN, 20.0, 1_000_000),
            Err(CausalPassbandError::InvalidConfig { .. })
        ));
        assert!(matches!(
            CausalPassbandConfig::bounded(20.0, 20.0, 1_000_000),
            Err(CausalPassbandError::InvalidConfig { .. })
        ));
        assert!(matches!(
            CausalPassbandConfig::bounded(0.5, 20.0, 0),
            Err(CausalPassbandError::InvalidConfig { .. })
        ));
        assert!(matches!(
            CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 0, 1),
            Err(CausalPassbandError::InvalidConfig { .. })
        ));
        let config = test_config(8, 128, 100_000_000)?;
        assert!(matches!(
            CausalPassbandDesign::for_sample_rate(config, 40.0),
            Err(PassbandUnavailableReason::LowPassAtOrAboveNyquist { .. })
        ));
        let design = design_for_test(config, 100.0)?;
        assert!(matches!(
            design.response_at(50.1),
            Err(CausalPassbandError::InvalidFrequencyResponseQuery { .. })
        ));
        Ok(())
    }

    #[test]
    fn zero_lookahead_and_record_split_are_exact() -> Result<(), Box<dyn Error>> {
        let design = design_for_test(test_config(8, 128, 100_000_000)?, 100.0)?;
        let mut input = vec![0.0; 48];
        input[17] = 1.0;
        let (whole, _) = process_reference(design, &input);
        assert!(whole[..17].iter().all(|value| value.to_bits() == 0));

        let mut high = SectionState::default();
        let mut low = SectionState::default();
        let mut split = Vec::new();
        for chunk in [&input[..23], &input[23..]] {
            for value in chunk {
                split.push(low.run(design.low_pass, high.run(design.high_pass, *value)));
            }
        }
        assert_eq!(whole, split);
        Ok(())
    }

    #[test]
    fn contiguous_records_carry_filter_state_and_explicit_warmup() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("CARRY", &[("HHZ", 100.0)], true)?;
        // Two contiguous records, one window each. A window is one second
        // (ADR-0034), so records that must be assessed separately are a second
        // apart and a hundred samples long.
        let first = normalized_record(
            &metadata,
            "CARRY",
            "HHZ",
            0,
            100.0,
            TestSamples::Integer(pattern(100, 0)),
            1,
            "session-a",
        )?;
        let second = normalized_record_in_second(
            &metadata,
            "CARRY",
            "HHZ",
            4,
            0,
            100.0,
            TestSamples::Integer(pattern(100, 1)),
            2,
            "session-a",
        )?;
        let mut components = assembler(0)?;
        let mut health = WaveformHealthAnalyzer::new(Default::default());
        // Warmup of 1.5 s, which is longer than one window. The property under
        // test is that warmup carries across records, and a warmup shorter than
        // a window would now complete inside the first one and stop testing it.
        let mut filter = CausalPassbandAnalyzer::new(test_config(8, 128, 1_500_000_000)?);

        let first_window = emit_one(&mut components, &first, 1)?;
        let first_health = health_for(&mut health, &first_window)?;
        let first_filtered = filter.process_window(&first_window, &first_health)?;
        let first_summary = first_filtered.channels()[0].summary();
        assert_eq!(first_summary.continuity, PassbandContinuity::FirstObserved);
        assert_eq!(
            first_summary.validity,
            Some(PassbandValidity {
                required_warmup_samples: 150,
                samples_before_record: 0,
                samples_after_record: 100,
                valid_from_sample_index: None,
            })
        );

        let second_window = emit_one(&mut components, &second, 2)?;
        let second_health = health_for(&mut health, &second_window)?;
        let second_filtered = filter.process_window(&second_window, &second_health)?;
        let second_summary = second_filtered.channels()[0].summary();
        assert_eq!(second_summary.continuity, PassbandContinuity::Continuous);
        assert_eq!(
            second_summary.validity,
            Some(PassbandValidity {
                required_warmup_samples: 150,
                samples_before_record: 100,
                samples_after_record: 200,
                valid_from_sample_index: Some(50),
            })
        );
        let design = second_summary.design.ok_or("missing design")?;
        let inputs = physical_values(&first)?
            .iter()
            .chain(physical_values(&second)?)
            .copied()
            .collect::<Vec<_>>();
        let (expected, _) = process_reference(design, &inputs);
        let actual = first_filtered.channels()[0]
            .filtered()
            .ok_or("missing first filtered values")?
            .values()
            .iter()
            .chain(
                second_filtered.channels()[0]
                    .filtered()
                    .ok_or("missing second filtered values")?
                    .values(),
            )
            .copied()
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
        assert!(
            !second_filtered.channels()[0]
                .filtered()
                .ok_or("missing filtered values")?
                .basis()
                .response_removed
        );
        // Two hundred: a hundred samples in each of the two windows.
        assert_eq!(filter.statistics().filtered_samples, 200);
        filter.reset()?;
        assert_eq!(filter.statistics().tracked_streams, 0);
        assert_eq!(filter.statistics().explicit_resets, 1);
        Ok(())
    }

    #[test]
    fn gap_discards_state_and_restarts_zero_state_warmup() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("GAPF", &[("HHZ", 100.0)], true)?;
        let first = normalized_record(
            &metadata,
            "GAPF",
            "HHZ",
            0,
            100.0,
            TestSamples::Integer(pattern(100, 0)),
            10,
            "session-a",
        )?;
        // A whole window is skipped. Continuity is measured between windows
        // now, so the gap that discards state is an undelivered window.
        let after_gap = normalized_record_in_second(
            &metadata,
            "GAPF",
            "HHZ",
            5,
            0,
            100.0,
            TestSamples::Integer(pattern(100, 4)),
            11,
            "session-a",
        )?;
        let mut components = assembler(0)?;
        let mut health = WaveformHealthAnalyzer::new(Default::default());
        let mut filter = CausalPassbandAnalyzer::new(test_config(8, 128, 100_000_000)?);
        let first_window = emit_one(&mut components, &first, 10)?;
        let first_health = health_for(&mut health, &first_window)?;
        let _ = filter.process_window(&first_window, &first_health)?;

        let gap_window = emit_one(&mut components, &after_gap, 11)?;
        let gap_health = health_for(&mut health, &gap_window)?;
        let filtered = filter.process_window(&gap_window, &gap_health)?;
        assert_eq!(
            filtered.channels()[0].summary().continuity,
            PassbandContinuity::Reset {
                reasons: vec![PassbandResetReason::Gap {
                    duration_nanos: 1_000_000_000,
                }],
            }
        );
        let validity = filtered.channels()[0]
            .summary()
            .validity
            .as_ref()
            .ok_or("missing validity")?;
        assert_eq!(validity.samples_before_record, 0);
        let input = physical_values(&after_gap)?;
        let design = filtered.channels()[0]
            .summary()
            .design
            .ok_or("missing design")?;
        let (expected, _) = process_reference(design, input);
        assert_eq!(
            filtered.channels()[0]
                .filtered()
                .ok_or("missing filtered values")?
                .values(),
            expected
        );
        assert_eq!(filter.statistics().state_resets, 1);
        Ok(())
    }

    #[test]
    fn unavailable_physical_input_clears_state_without_scalar_fallback()
    -> Result<(), Box<dyn Error>> {
        let good_metadata = snapshot("NOCAL", &[("HHZ", 100.0)], true)?;
        let bad_metadata = snapshot("NOCAL", &[("HHZ", 100.0)], false)?;
        // Good, then uncalibrated, then good again -- one window each, so each
        // is assessed on its own.
        let records = [
            normalized_record_in_second(
                &good_metadata,
                "NOCAL",
                "HHZ",
                3,
                0,
                100.0,
                TestSamples::Integer(pattern(100, 0)),
                20,
                "session-a",
            )?,
            normalized_record_in_second(
                &bad_metadata,
                "NOCAL",
                "HHZ",
                4,
                0,
                100.0,
                TestSamples::Integer(pattern(100, 0)),
                21,
                "session-a",
            )?,
            normalized_record_in_second(
                &good_metadata,
                "NOCAL",
                "HHZ",
                5,
                0,
                100.0,
                TestSamples::Integer(pattern(100, 0)),
                22,
                "session-a",
            )?,
        ];
        let mut components = assembler(0)?;
        let mut health = WaveformHealthAnalyzer::new(Default::default());
        let mut filter = CausalPassbandAnalyzer::new(test_config(8, 128, 100_000_000)?);
        let first_window = emit_one(&mut components, &records[0], 20)?;
        let first_health = health_for(&mut health, &first_window)?;
        let _ = filter.process_window(&first_window, &first_health)?;
        assert_eq!(filter.statistics().tracked_streams, 1);

        let bad_window = emit_one(&mut components, &records[1], 21)?;
        let bad_health = health_for(&mut health, &bad_window)?;
        let bad = filter.process_window(&bad_window, &bad_health)?;
        assert!(matches!(
            bad.channels()[0].summary().availability,
            CausalPassbandAvailability::Unavailable {
                reason: PassbandUnavailableReason::PhysicalInputUnavailable { .. }
            }
        ));
        assert!(bad.channels()[0].filtered().is_none());
        assert_eq!(bad.summary().available_channels, 0);
        assert_eq!(bad.summary().unavailable_channels, 1);
        assert!(!bad.summary().filtered_values_retained);
        assert_eq!(filter.statistics().tracked_streams, 0);

        let recovered_window = emit_one(&mut components, &records[2], 22)?;
        let recovered_health = health_for(&mut health, &recovered_window)?;
        let recovered = filter.process_window(&recovered_window, &recovered_health)?;
        let PassbandContinuity::Reset { reasons } = &recovered.channels()[0].summary().continuity
        else {
            return Err("expected reset after unavailable physical input".into());
        };
        assert!(reasons.contains(&PassbandResetReason::FilterStateMissing));
        assert_eq!(
            recovered.channels()[0]
                .summary()
                .validity
                .as_ref()
                .ok_or("missing validity")?
                .samples_before_record,
            0
        );
        Ok(())
    }

    #[test]
    fn trailing_partial_window_filters_only_owned_samples_and_clears_state()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("EDGEF", &[("HHZ", 100.0)], true)?;
        let records = [
            normalized_record_in_second(
                &metadata,
                "EDGEF",
                "HHZ",
                3,
                0,
                100.0,
                TestSamples::Integer(pattern(100, 0)),
                30,
                "session-a",
            )?,
            normalized_record_in_second(
                &metadata,
                "EDGEF",
                "HHZ",
                4,
                0,
                100.0,
                TestSamples::Integer(pattern(99, 1)),
                31,
                "session-a",
            )?,
            normalized_record_in_second(
                &metadata,
                "EDGEF",
                "HHZ",
                5,
                0,
                100.0,
                TestSamples::Integer(pattern(100, 2)),
                32,
                "session-a",
            )?,
        ];
        let mut components = assembler(0)?;
        let mut health = WaveformHealthAnalyzer::new(Default::default());
        let mut filter = CausalPassbandAnalyzer::new(test_config(8, 128, 100_000_000)?);

        let first_window = emit_one(&mut components, &records[0], 30)?;
        let first_health = health_for(&mut health, &first_window)?;
        let _ = filter.process_window(&first_window, &first_health)?;
        assert_eq!(filter.statistics().tracked_streams, 1);

        let partial_window = emit_one(&mut components, &records[1], 31)?;
        assert!(!partial_window.channels()[0].is_complete());
        assert_eq!(partial_window.channels()[0].covered_samples(), 99);
        let partial_health = health_for(&mut health, &partial_window)?;
        let partial = filter.process_window(&partial_window, &partial_health)?;
        assert_eq!(
            partial.channels()[0]
                .filtered()
                .ok_or("missing partial-edge output")?
                .values()
                .len(),
            99
        );
        assert_eq!(filter.statistics().tracked_streams, 0);
        assert_eq!(filter.statistics().state_resets, 1);

        let recovered_window = emit_one(&mut components, &records[2], 32)?;
        let recovered_health = health_for(&mut health, &recovered_window)?;
        let recovered = filter.process_window(&recovered_window, &recovered_health)?;
        assert_eq!(
            recovered.channels()[0].summary().continuity,
            PassbandContinuity::Reset {
                reasons: vec![PassbandResetReason::FilterStateMissing],
            }
        );
        let recovered_output = recovered.channels()[0]
            .filtered()
            .ok_or("missing recovered partial-edge output")?;
        let (expected, _) = process_reference(
            recovered_output.basis().design,
            physical_values(&records[2])?,
        );
        assert_eq!(recovered_output.values(), expected);
        assert_eq!(
            recovered.channels()[0]
                .summary()
                .validity
                .as_ref()
                .ok_or("missing recovered partial-edge validity")?
                .samples_before_record,
            0
        );
        Ok(())
    }

    #[test]
    fn complete_window_is_value_free_and_capacity_failure_is_atomic() -> Result<(), Box<dyn Error>>
    {
        let metadata = snapshot(
            "GROUPF",
            &[("HHZ", 100.0), ("HHN", 100.0), ("HHE", 100.0)],
            true,
        )?;
        let records = ["HHZ", "HHN", "HHE"]
            .into_iter()
            .enumerate()
            .map(|(index, channel)| {
                normalized_record(
                    &metadata,
                    "GROUPF",
                    channel,
                    0,
                    100.0,
                    TestSamples::Integer(pattern(100, i32::try_from(index)?)),
                    30 + u64::try_from(index)?,
                    "session-a",
                )
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        let originals = records
            .iter()
            .map(|record| record.original_samples().clone())
            .collect::<Vec<_>>();
        let mut components = assembler(10)?;
        for (index, record) in records.iter().enumerate() {
            assert!(
                components
                    .ingest(
                        record,
                        MonotonicTimestamp::from_nanos(100 + u64::try_from(index)?),
                    )?
                    .emitted()
                    .is_empty()
            );
        }
        let mut windows = components.advance_to(MonotonicTimestamp::from_nanos(110))?;
        assert_eq!(windows.len(), 1);
        let window = windows.remove(0);
        let mut health = WaveformHealthAnalyzer::new(Default::default());
        let health_summary = health_for(&mut health, &window)?;

        let mut bounded = CausalPassbandAnalyzer::new(test_config(2, 128, 100_000_000)?);
        assert_eq!(
            bounded.process_window(&window, &health_summary),
            Err(CausalPassbandError::TrackedStreamCapacityExceeded { capacity: 2 })
        );
        assert_eq!(bounded.statistics().tracked_streams, 0);
        assert_eq!(bounded.statistics().input_records, 0);
        assert_eq!(bounded.statistics().overload_rejections, 1);

        let mut filter = CausalPassbandAnalyzer::new(test_config(3, 128, 100_000_000)?);
        let filtered = filter.process_window(&window, &health_summary)?;
        assert_eq!(filtered.channels().len(), 3);
        assert_eq!(filtered.summary().available_channels, 3);
        let first = serde_json::to_vec(filtered.summary())?;
        let second = serde_json::to_vec(filtered.summary())?;
        assert_eq!(first, second);
        let text = String::from_utf8(first)?;
        assert!(!text.contains("\"values\":"));
        assert!(text.contains("\"response_removed\":false"));
        for (record, original) in records.iter().zip(originals) {
            assert_eq!(record.original_samples(), &original);
        }
        Ok(())
    }

    #[test]
    fn numeric_overflow_rolls_back_stream_and_counters() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("OVERF", &[("HHZ", 100.0)], true)?;
        let record = normalized_record(
            &metadata,
            "OVERF",
            "HHZ",
            0,
            100.0,
            TestSamples::Float64(vec![f64::MAX, f64::MAX, f64::MAX]),
            40,
            "session-a",
        )?;
        let mut components = assembler(0)?;
        let window = emit_one(&mut components, &record, 40)?;
        let mut health = WaveformHealthAnalyzer::new(Default::default());
        let health_summary = health_for(&mut health, &window)?;
        let mut filter = CausalPassbandAnalyzer::new(test_config(8, 128, 100_000_000)?);
        assert!(matches!(
            filter.process_window(&window, &health_summary),
            Err(CausalPassbandError::NonFiniteOutput { .. })
        ));
        assert_eq!(
            filter.statistics(),
            CausalPassbandStatistics {
                schema_version: "eew.causal-passband.statistics/1",
                input_windows: 0,
                input_records: 0,
                available_records: 0,
                unavailable_records: 0,
                records_without_valid_samples: 0,
                records_with_valid_samples: 0,
                state_resets: 0,
                explicit_resets: 0,
                overload_rejections: 0,
                filtered_samples: 0,
                tracked_streams: 0,
            }
        );
        Ok(())
    }
}
