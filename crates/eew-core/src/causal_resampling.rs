//! Bounded stable causal integer downsampling over corrected physical samples.
//!
//! This first resampling boundary accepts only the separately typed causal
//! response-corrected representation. It supports identity-rate copies and
//! exact integer decimation on whole-nanosecond station-local grids whose phase
//! comes from the admitted component timing basis. Unsupported rates, spans,
//! or correction inputs remain explicit and never fall back to another
//! waveform representation. This boundary does not align unrelated stations.

use std::collections::BTreeMap;

use eew_domain::{ContentHash, UtcTimestamp};
use eew_ingest::{DEFAULT_MAX_MINISEED_SAMPLES, TimingPrecisionBasis};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    CausalResponseCorrectionAvailability, CausalResponseCorrectionBasis,
    CausalResponseCorrectionChannel, CausalResponseCorrectionComponentWindow,
    CausalResponseCorrectionComponentWindowSummary, ComponentRecordSummary, PhysicalUnit,
    ResponseCorrectionContinuity, ResponseCorrectionResetReason,
    ResponseCorrectionUnavailableReason,
};

pub const CAUSAL_RESAMPLING_IDENTITY: &str = "eew-core/causal-hamming-integer-decimator/2";
pub const CAUSAL_RESAMPLING_REFERENCE_IDENTITY: &str = "scipy.signal.firwin+lfilter+freqz/1.18.0";
pub const RESAMPLING_LOOKAHEAD_SAMPLES: usize = 0;
pub const RESAMPLING_FILTER_HALF_LENGTH_TARGET_SAMPLES: usize = 16;
pub const RESAMPLING_CUTOFF_FRACTION_OF_TARGET_NYQUIST: f64 = 0.8;
pub const MAX_RESAMPLING_TARGET_RATE_HZ: u32 = 1_000_000;
pub const MAX_RESAMPLING_DECIMATION_FACTOR: u32 = 64;
pub const MAX_RESAMPLING_SAMPLES_PER_RECORD: usize = 16_777_216;
pub const MAX_RESAMPLING_FILTER_TAPS: usize = 2_049;
const NANOS_PER_SECOND: u64 = 1_000_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct CausalResamplingConfig {
    target_sample_rate_hz: u32,
    max_decimation_factor: u32,
    max_tracked_streams: usize,
    max_input_samples_per_record: usize,
    max_output_samples_per_record: usize,
}

impl CausalResamplingConfig {
    pub fn new(
        target_sample_rate_hz: u32,
        max_decimation_factor: u32,
        max_tracked_streams: usize,
        max_input_samples_per_record: usize,
        max_output_samples_per_record: usize,
    ) -> Result<Self, CausalResamplingError> {
        if !(1..=MAX_RESAMPLING_TARGET_RATE_HZ).contains(&target_sample_rate_hz) {
            return Err(CausalResamplingError::InvalidConfig {
                reason: "target rate must be between 1 Hz and 1 MHz",
            });
        }
        if !NANOS_PER_SECOND.is_multiple_of(u64::from(target_sample_rate_hz)) {
            return Err(CausalResamplingError::InvalidConfig {
                reason: "target rate must have an exact whole-nanosecond period",
            });
        }
        if !(1..=MAX_RESAMPLING_DECIMATION_FACTOR).contains(&max_decimation_factor) {
            return Err(CausalResamplingError::InvalidConfig {
                reason: "maximum decimation factor must be between 1 and 64",
            });
        }
        if !(1..=300_000).contains(&max_tracked_streams) {
            return Err(CausalResamplingError::InvalidConfig {
                reason: "tracked-stream capacity must be between 1 and 300,000",
            });
        }
        if !(1..=MAX_RESAMPLING_SAMPLES_PER_RECORD).contains(&max_input_samples_per_record) {
            return Err(CausalResamplingError::InvalidConfig {
                reason: "input sample capacity must be between 1 and 16,777,216",
            });
        }
        if !(1..=MAX_RESAMPLING_SAMPLES_PER_RECORD).contains(&max_output_samples_per_record) {
            return Err(CausalResamplingError::InvalidConfig {
                reason: "output sample capacity must be between 1 and 16,777,216",
            });
        }
        Ok(Self {
            target_sample_rate_hz,
            max_decimation_factor,
            max_tracked_streams,
            max_input_samples_per_record,
            max_output_samples_per_record,
        })
    }

    pub fn bounded(target_sample_rate_hz: u32) -> Result<Self, CausalResamplingError> {
        Self::new(
            target_sample_rate_hz,
            16,
            3_072,
            DEFAULT_MAX_MINISEED_SAMPLES,
            DEFAULT_MAX_MINISEED_SAMPLES,
        )
    }

    #[must_use]
    pub const fn target_sample_rate_hz(self) -> u32 {
        self.target_sample_rate_hz
    }

    #[must_use]
    pub const fn max_decimation_factor(self) -> u32 {
        self.max_decimation_factor
    }

    #[must_use]
    pub const fn max_tracked_streams(self) -> usize {
        self.max_tracked_streams
    }

    #[must_use]
    pub const fn max_input_samples_per_record(self) -> usize {
        self.max_input_samples_per_record
    }

    #[must_use]
    pub const fn max_output_samples_per_record(self) -> usize {
        self.max_output_samples_per_record
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalResamplingDesignSummary {
    pub schema_version: &'static str,
    pub input_sample_rate_hz: f64,
    pub input_integer_rate_hz: u32,
    pub target_sample_rate_hz: u32,
    pub decimation_factor: u32,
    pub input_period_nanos: u64,
    pub target_period_nanos: u64,
    pub anti_alias_filter_applied: bool,
    pub filter_kind: &'static str,
    pub filter_window: &'static str,
    pub filter_tap_count: usize,
    pub fir_taps_sha256: ContentHash,
    pub cutoff_hz: Option<f64>,
    pub cutoff_fraction_of_target_nyquist: Option<f64>,
    pub dc_gain: f64,
    pub linear_phase: bool,
    pub stable: bool,
    pub causal: bool,
    pub lookahead_samples: usize,
    pub signal_group_delay_input_samples: usize,
    pub signal_group_delay_target_samples: usize,
    pub signal_group_delay_nanos: u64,
    pub required_consecutive_valid_input_samples: usize,
    pub output_grid_anchor: &'static str,
    pub output_timestamp_semantics: &'static str,
    pub decimation_phase_semantics: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CausalResamplingDesign {
    summary: CausalResamplingDesignSummary,
    taps: Vec<f64>,
}

impl CausalResamplingDesign {
    pub fn for_input_rate(
        config: CausalResamplingConfig,
        input_sample_rate_hz: f64,
    ) -> Result<Self, ResamplingUnavailableReason> {
        if !input_sample_rate_hz.is_finite()
            || input_sample_rate_hz <= 0.0
            || input_sample_rate_hz > f64::from(u32::MAX)
        {
            return Err(ResamplingUnavailableReason::InvalidInputSampleRate {
                observed_hz: input_sample_rate_hz,
            });
        }
        if input_sample_rate_hz.fract() != 0.0 {
            return Err(ResamplingUnavailableReason::NonIntegerInputSampleRate {
                observed_hz: input_sample_rate_hz,
            });
        }
        let input_integer_rate_hz =
            input_sample_rate_hz
                .to_string()
                .parse::<u32>()
                .map_err(|_| ResamplingUnavailableReason::InvalidInputSampleRate {
                    observed_hz: input_sample_rate_hz,
                })?;
        if f64::from(input_integer_rate_hz).to_bits() != input_sample_rate_hz.to_bits() {
            return Err(ResamplingUnavailableReason::NonIntegerInputSampleRate {
                observed_hz: input_sample_rate_hz,
            });
        }
        if !NANOS_PER_SECOND.is_multiple_of(u64::from(input_integer_rate_hz)) {
            return Err(
                ResamplingUnavailableReason::InputPeriodNotWholeNanoseconds {
                    input_rate_hz: input_integer_rate_hz,
                },
            );
        }
        let target_sample_rate_hz = config.target_sample_rate_hz();
        if input_integer_rate_hz < target_sample_rate_hz {
            return Err(ResamplingUnavailableReason::UpsamplingUnsupported {
                input_rate_hz: input_integer_rate_hz,
                target_rate_hz: target_sample_rate_hz,
            });
        }
        if !input_integer_rate_hz.is_multiple_of(target_sample_rate_hz) {
            return Err(ResamplingUnavailableReason::NonIntegerDecimationRatio {
                input_rate_hz: input_integer_rate_hz,
                target_rate_hz: target_sample_rate_hz,
            });
        }
        let decimation_factor = input_integer_rate_hz / target_sample_rate_hz;
        if decimation_factor > config.max_decimation_factor() {
            return Err(ResamplingUnavailableReason::DecimationFactorExceedsLimit {
                observed: decimation_factor,
                maximum: config.max_decimation_factor(),
            });
        }
        let input_period_nanos = NANOS_PER_SECOND / u64::from(input_integer_rate_hz);
        let target_period_nanos = NANOS_PER_SECOND / u64::from(target_sample_rate_hz);
        let (taps, cutoff_hz, cutoff_fraction, delay_input, delay_target) =
            if decimation_factor == 1 {
                (vec![1.0], None, None, 0, 0)
            } else {
                let factor = usize::try_from(decimation_factor).map_err(|_| {
                    ResamplingUnavailableReason::FilterTapBoundExceeded {
                        observed: usize::MAX,
                        maximum: MAX_RESAMPLING_FILTER_TAPS,
                    }
                })?;
                let half_length = RESAMPLING_FILTER_HALF_LENGTH_TARGET_SAMPLES
                    .checked_mul(factor)
                    .ok_or(ResamplingUnavailableReason::FilterTapBoundExceeded {
                        observed: usize::MAX,
                        maximum: MAX_RESAMPLING_FILTER_TAPS,
                    })?;
                let tap_count = half_length
                    .checked_mul(2)
                    .and_then(|v| v.checked_add(1))
                    .ok_or(ResamplingUnavailableReason::FilterTapBoundExceeded {
                        observed: usize::MAX,
                        maximum: MAX_RESAMPLING_FILTER_TAPS,
                    })?;
                if tap_count > MAX_RESAMPLING_FILTER_TAPS {
                    return Err(ResamplingUnavailableReason::FilterTapBoundExceeded {
                        observed: tap_count,
                        maximum: MAX_RESAMPLING_FILTER_TAPS,
                    });
                }
                let cutoff = RESAMPLING_CUTOFF_FRACTION_OF_TARGET_NYQUIST
                    * f64::from(target_sample_rate_hz)
                    / 2.0;
                let taps =
                    design_hamming_low_pass(tap_count, cutoff, f64::from(input_integer_rate_hz))?;
                (
                    taps,
                    Some(cutoff),
                    Some(RESAMPLING_CUTOFF_FRACTION_OF_TARGET_NYQUIST),
                    half_length,
                    RESAMPLING_FILTER_HALF_LENGTH_TARGET_SAMPLES,
                )
            };
        let dc_gain = taps.iter().sum::<f64>();
        if !dc_gain.is_finite() || (dc_gain - 1.0).abs() > 1.0e-12 {
            return Err(ResamplingUnavailableReason::InvalidDerivedDcGain { observed: dc_gain });
        }
        let signal_group_delay_nanos = u64::try_from(delay_target)
            .ok()
            .and_then(|delay| delay.checked_mul(target_period_nanos))
            .ok_or(ResamplingUnavailableReason::TimeArithmeticOverflow)?;
        let fir_taps_sha256 = tap_hash(
            input_integer_rate_hz,
            target_sample_rate_hz,
            decimation_factor,
            &taps,
        );
        let summary = CausalResamplingDesignSummary {
            schema_version: "eew.causal-resampling.design/2",
            input_sample_rate_hz,
            input_integer_rate_hz,
            target_sample_rate_hz,
            decimation_factor,
            input_period_nanos,
            target_period_nanos,
            anti_alias_filter_applied: decimation_factor > 1,
            filter_kind: if decimation_factor == 1 {
                "exact_identity_rate_copy"
            } else {
                "odd_length_linear_phase_low_pass_fir"
            },
            filter_window: if decimation_factor == 1 {
                "none"
            } else {
                "hamming_symmetric"
            },
            filter_tap_count: taps.len(),
            fir_taps_sha256,
            cutoff_hz,
            cutoff_fraction_of_target_nyquist: cutoff_fraction,
            dc_gain,
            linear_phase: true,
            stable: true,
            causal: true,
            lookahead_samples: RESAMPLING_LOOKAHEAD_SAMPLES,
            signal_group_delay_input_samples: delay_input,
            signal_group_delay_target_samples: delay_target,
            signal_group_delay_nanos,
            required_consecutive_valid_input_samples: taps.len(),
            output_grid_anchor: "selected_component_window_timing_basis_phase",
            output_timestamp_semantics: "selected_component_window_phase_at_causal_computation_with_reported_signal_group_delay",
            decimation_phase_semantics: "semantic_window_sample_zero_then_exact_integer_factor",
        };
        Ok(Self { summary, taps })
    }

    #[must_use]
    pub const fn summary(&self) -> &CausalResamplingDesignSummary {
        &self.summary
    }

    #[must_use]
    pub fn coefficients(&self) -> &[f64] {
        &self.taps
    }

    pub fn response_at(
        &self,
        frequency_hz: f64,
    ) -> Result<CausalResamplingFrequencyResponse, CausalResamplingError> {
        let input_rate = self.summary.input_sample_rate_hz;
        if !frequency_hz.is_finite() || frequency_hz < 0.0 || frequency_hz > input_rate / 2.0 {
            return Err(CausalResamplingError::InvalidFrequencyResponseQuery {
                frequency_hz,
                input_sample_rate_hz: input_rate,
            });
        }
        let omega = 2.0 * core::f64::consts::PI * frequency_hz / input_rate;
        let mut real = 0.0_f64;
        let mut imaginary = 0.0_f64;
        for (index, tap) in self.taps.iter().copied().enumerate() {
            let index = u32::try_from(index)
                .map_err(|_| CausalResamplingError::NonFiniteFrequencyResponse)?;
            let phase = omega * f64::from(index);
            real += tap * phase.cos();
            imaginary -= tap * phase.sin();
        }
        if !real.is_finite() || !imaginary.is_finite() {
            return Err(CausalResamplingError::NonFiniteFrequencyResponse);
        }
        Ok(CausalResamplingFrequencyResponse {
            frequency_hz,
            magnitude: real.hypot(imaginary),
            phase_radians: imaginary.atan2(real),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CausalResamplingFrequencyResponse {
    pub frequency_hz: f64,
    pub magnitude: f64,
    pub phase_radians: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ResamplingUnavailableReason {
    InputCorrectionUnavailable {
        detail: ResponseCorrectionUnavailableReason,
    },
    InputCorrectionNotResponseRemoved,
    InvalidInputSampleRate {
        observed_hz: f64,
    },
    NonIntegerInputSampleRate {
        observed_hz: f64,
    },
    InputPeriodNotWholeNanoseconds {
        input_rate_hz: u32,
    },
    UpsamplingUnsupported {
        input_rate_hz: u32,
        target_rate_hz: u32,
    },
    NonIntegerDecimationRatio {
        input_rate_hz: u32,
        target_rate_hz: u32,
    },
    DecimationFactorExceedsLimit {
        observed: u32,
        maximum: u32,
    },
    FilterTapBoundExceeded {
        observed: usize,
        maximum: usize,
    },
    NonFiniteDerivedTaps,
    InvalidDerivedDcGain {
        observed: f64,
    },
    ComponentTimingBasisMismatch {
        detail: &'static str,
    },
    RecordSpanOffInputGrid {
        expected_end_unix_nanos: i64,
        observed_end_unix_nanos: i64,
    },
    TimeArithmeticOverflow,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ResamplingResetReason {
    InputCorrectionFirstObservation,
    ResamplerStateMissing,
    InputCorrectionReset {
        reasons: Vec<ResponseCorrectionResetReason>,
    },
    ExactDesignChanged,
    InputCorrectionBasisChanged,
    InputWindowDiscontinuity {
        expected_window_index: i64,
        observed_window_index: i64,
    },
    InputCorrectionUnavailable,
    ResamplingUnavailable,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ResamplingContinuity {
    FirstObserved,
    Continuous,
    Reset { reasons: Vec<ResamplingResetReason> },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CausalResamplingValidity {
    pub input_valid_from_sample_index: Option<usize>,
    pub required_consecutive_valid_input_samples: usize,
    pub consecutive_valid_input_samples_before_record: usize,
    pub consecutive_valid_input_samples_after_record: usize,
    pub valid_from_output_sample_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalResamplingBasis {
    pub method_identity: &'static str,
    pub independent_reference_identity: &'static str,
    pub config: CausalResamplingConfig,
    pub design: CausalResamplingDesignSummary,
    pub input_basis: CausalResponseCorrectionBasis,
    pub input_response_corrected_value_sha256: ContentHash,
    pub input_window_index: i64,
    pub input_window_start_utc: UtcTimestamp,
    pub input_grid_phase_nanos: i64,
    pub output_grid_phase_nanos: i64,
    pub timing_precision_basis: TimingPrecisionBasis,
    pub timing_quantum_nanos: u64,
    pub timing_basis_selection_identity: &'static str,
    pub response_removed: bool,
    pub passband_limited: bool,
    pub causal: bool,
    pub lookahead_samples: usize,
    pub output_grid_anchor: &'static str,
    pub output_timestamp_semantics: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CausalResampledSamples {
    unit: PhysicalUnit,
    values: Vec<f64>,
    output_start_utc: Option<UtcTimestamp>,
    output_end_exclusive_utc: Option<UtcTimestamp>,
    basis: CausalResamplingBasis,
}

impl CausalResampledSamples {
    #[must_use]
    pub const fn unit(&self) -> PhysicalUnit {
        self.unit
    }

    #[must_use]
    pub fn values(&self) -> &[f64] {
        &self.values
    }

    #[must_use]
    pub const fn output_start_utc(&self) -> Option<UtcTimestamp> {
        self.output_start_utc
    }

    #[must_use]
    pub const fn output_end_exclusive_utc(&self) -> Option<UtcTimestamp> {
        self.output_end_exclusive_utc
    }

    #[must_use]
    pub const fn basis(&self) -> &CausalResamplingBasis {
        &self.basis
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CausalResamplingAvailability {
    Available {
        unit: PhysicalUnit,
        target_sample_rate_hz: u32,
    },
    Unavailable {
        reason: ResamplingUnavailableReason,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalResamplingChannelSummary {
    pub schema_version: &'static str,
    pub resampling_identity: &'static str,
    pub capture_record_id: String,
    pub canonical_source: String,
    pub continuity: ResamplingContinuity,
    pub availability: CausalResamplingAvailability,
    pub design: Option<CausalResamplingDesignSummary>,
    pub validity: Option<CausalResamplingValidity>,
    pub input_record_start_utc: UtcTimestamp,
    pub input_record_end_exclusive_utc: UtcTimestamp,
    pub output_start_utc: Option<UtcTimestamp>,
    pub output_end_exclusive_utc: Option<UtcTimestamp>,
    pub input_window_index: i64,
    pub input_grid_phase_nanos: i64,
    pub output_grid_phase_nanos: Option<i64>,
    pub timing_precision_basis: TimingPrecisionBasis,
    pub timing_quantum_nanos: u64,
    pub timing_basis_selection_identity: &'static str,
    pub input_sample_count: usize,
    pub output_sample_count: usize,
    pub input_response_corrected_value_sha256: Option<ContentHash>,
    pub resampler_input_value_sha256: Option<ContentHash>,
    pub output_resampled_value_sha256: Option<ContentHash>,
    pub original_record_retained: bool,
    pub scalar_sensitivity_values_retained: bool,
    pub corrected_values_retained: bool,
    pub resampled_values_retained: bool,
    pub sample_values_displayed: bool,
    pub response_removed: bool,
    pub passband_limited: bool,
    pub causal: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CausalResamplingChannel {
    summary: CausalResamplingChannelSummary,
    resampled: Option<CausalResampledSamples>,
}

impl CausalResamplingChannel {
    #[must_use]
    pub const fn summary(&self) -> &CausalResamplingChannelSummary {
        &self.summary
    }

    #[must_use]
    pub const fn resampled(&self) -> Option<&CausalResampledSamples> {
        self.resampled.as_ref()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalResamplingComponentWindowSummary {
    pub schema_version: &'static str,
    pub resampling_identity: &'static str,
    pub config: CausalResamplingConfig,
    pub correction_window: CausalResponseCorrectionComponentWindowSummary,
    pub channels: Vec<CausalResamplingChannelSummary>,
    pub available_channels: usize,
    pub unavailable_channels: usize,
    pub channels_without_valid_samples: usize,
    pub channels_with_valid_samples: usize,
    pub input_samples: usize,
    pub output_samples: usize,
    pub original_records_retained: bool,
    pub scalar_sensitivity_values_retained: bool,
    pub corrected_values_retained: bool,
    pub resampled_values_retained: bool,
    pub sample_values_displayed: bool,
    pub all_available_channels_response_removed: bool,
    pub all_available_channels_on_declared_target_grid: bool,
    pub passband_limited: bool,
    pub causal: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CausalResamplingComponentWindow {
    channels: Vec<CausalResamplingChannel>,
    summary: CausalResamplingComponentWindowSummary,
}

impl CausalResamplingComponentWindow {
    #[must_use]
    pub fn channels(&self) -> &[CausalResamplingChannel] {
        &self.channels
    }

    #[must_use]
    pub const fn summary(&self) -> &CausalResamplingComponentWindowSummary {
        &self.summary
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CausalResamplingStatistics {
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
    pub input_samples: u64,
    pub output_samples: u64,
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
    input_samples: u64,
    output_samples: u64,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct StreamKey {
    provider_id: String,
    endpoint_id: String,
    canonical_source: String,
}

#[derive(Clone, Debug)]
struct FirHistory {
    values: Vec<f64>,
    next_index: usize,
}

impl FirHistory {
    fn new(length: usize) -> Self {
        Self {
            values: vec![0.0; length],
            next_index: 0,
        }
    }

    fn push(&mut self, value: f64) {
        self.values[self.next_index] = value;
        self.next_index = (self.next_index + 1) % self.values.len();
    }

    fn filtered(&self, taps: &[f64]) -> f64 {
        debug_assert_eq!(self.values.len(), taps.len());
        let current = (self.next_index + self.values.len() - 1) % self.values.len();
        taps.iter()
            .enumerate()
            .map(|(lag, tap)| {
                let index = (current + self.values.len() - lag) % self.values.len();
                *tap * self.values[index]
            })
            .sum()
    }
}

#[derive(Clone, Debug)]
struct StreamResamplingState {
    design: CausalResamplingDesign,
    input_basis: CausalResponseCorrectionBasis,
    history: FirHistory,
    consecutive_valid_input_samples: usize,
    last_window_index: i64,
}

impl StreamResamplingState {
    fn new(
        design: CausalResamplingDesign,
        input_basis: CausalResponseCorrectionBasis,
        window_index: i64,
    ) -> Self {
        let history = FirHistory::new(design.coefficients().len());
        Self {
            design,
            input_basis,
            history,
            consecutive_valid_input_samples: 0,
            last_window_index: window_index,
        }
    }
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum CausalResamplingError {
    #[error("invalid causal resampling configuration: {reason}")]
    InvalidConfig { reason: &'static str },
    #[error("response-correction window and retained summaries disagree")]
    WindowSummaryMismatch,
    #[error("tracked causal-resampling stream capacity {capacity} is full")]
    TrackedStreamCapacityExceeded { capacity: usize },
    #[error("record has {actual} input samples; causal-resampling maximum is {maximum}")]
    InputSampleCapacityExceeded { actual: usize, maximum: usize },
    #[error("record produced more than causal-resampling output capacity {maximum}")]
    OutputSampleCapacityExceeded { maximum: usize },
    #[error("non-finite causal-resampling input at sample {sample_index}")]
    NonFiniteInput { sample_index: usize },
    #[error("non-finite causal-resampling output at input sample {sample_index}")]
    NonFiniteOutput { sample_index: usize },
    #[error("causal-resampling sample arithmetic overflow")]
    SampleArithmeticOverflow,
    #[error("causal-resampling UTC arithmetic overflow")]
    TimeArithmeticOverflow,
    #[error("causal-resampling statistics counter overflow")]
    CounterOverflow,
    #[error(
        "invalid resampling frequency query {frequency_hz} Hz for {input_sample_rate_hz} Hz sampling"
    )]
    InvalidFrequencyResponseQuery {
        frequency_hz: f64,
        input_sample_rate_hz: f64,
    },
    #[error("non-finite causal-resampling frequency response")]
    NonFiniteFrequencyResponse,
}

#[derive(Clone, Debug)]
pub struct CausalResamplingAnalyzer {
    config: CausalResamplingConfig,
    streams: BTreeMap<StreamKey, StreamResamplingState>,
    counters: Counters,
}

impl CausalResamplingAnalyzer {
    #[must_use]
    pub fn new(config: CausalResamplingConfig) -> Self {
        Self {
            config,
            streams: BTreeMap::new(),
            counters: Counters::default(),
        }
    }

    #[must_use]
    pub const fn config(&self) -> CausalResamplingConfig {
        self.config
    }

    pub fn process_window(
        &mut self,
        correction: &CausalResponseCorrectionComponentWindow,
    ) -> Result<CausalResamplingComponentWindow, CausalResamplingError> {
        let mut prior_states = BTreeMap::new();
        for component in &correction
            .summary()
            .health_assessed_window
            .component_window
            .components
        {
            let key = stream_key(component);
            prior_states
                .entry(key.clone())
                .or_insert_with(|| self.streams.get(&key).cloned());
        }
        let prior_counters = self.counters.clone();
        match self.process_window_inner(correction) {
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
                    CausalResamplingError::TrackedStreamCapacityExceeded { .. }
                        | CausalResamplingError::InputSampleCapacityExceeded { .. }
                        | CausalResamplingError::OutputSampleCapacityExceeded { .. }
                ) {
                    bump(&mut self.counters.overload_rejections)?;
                }
                Err(error)
            }
        }
    }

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
    ) -> Result<usize, CausalResamplingError> {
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

    pub fn reset(&mut self) -> Result<(), CausalResamplingError> {
        let next = self
            .counters
            .explicit_resets
            .checked_add(1)
            .ok_or(CausalResamplingError::CounterOverflow)?;
        self.streams.clear();
        self.counters.explicit_resets = next;
        Ok(())
    }

    #[must_use]
    pub fn statistics(&self) -> CausalResamplingStatistics {
        CausalResamplingStatistics {
            schema_version: "eew.causal-resampling.statistics/2",
            input_windows: self.counters.input_windows,
            input_records: self.counters.input_records,
            available_records: self.counters.available_records,
            unavailable_records: self.counters.unavailable_records,
            records_without_valid_samples: self.counters.records_without_valid_samples,
            records_with_valid_samples: self.counters.records_with_valid_samples,
            state_resets: self.counters.state_resets,
            explicit_resets: self.counters.explicit_resets,
            overload_rejections: self.counters.overload_rejections,
            input_samples: self.counters.input_samples,
            output_samples: self.counters.output_samples,
            tracked_streams: self.streams.len(),
        }
    }

    fn process_window_inner(
        &mut self,
        correction: &CausalResponseCorrectionComponentWindow,
    ) -> Result<CausalResamplingComponentWindow, CausalResamplingError> {
        let correction_summary = correction.summary();
        let components = &correction_summary
            .health_assessed_window
            .component_window
            .components;
        if correction.channels().len() != correction_summary.channels.len()
            || correction.channels().len() != components.len()
        {
            return Err(CausalResamplingError::WindowSummaryMismatch);
        }
        let mut channels = Vec::with_capacity(correction.channels().len());
        for ((channel, channel_summary), component) in correction
            .channels()
            .iter()
            .zip(&correction_summary.channels)
            .zip(components)
        {
            if channel.summary() != channel_summary
                || channel_summary.capture_record_id != component.normalization.capture_record_id
                || channel_summary.canonical_source != component.normalization.canonical_source
            {
                return Err(CausalResamplingError::WindowSummaryMismatch);
            }
            channels.push(self.process_channel(channel, component)?);
        }
        let available_channels = channels
            .iter()
            .filter(|channel| channel.resampled.is_some())
            .count();
        let unavailable_channels = channels.len().saturating_sub(available_channels);
        let channels_with_valid_samples = channels
            .iter()
            .filter(|channel| {
                channel
                    .summary
                    .validity
                    .as_ref()
                    .is_some_and(|validity| validity.valid_from_output_sample_index.is_some())
            })
            .count();
        let channels_without_valid_samples =
            available_channels.saturating_sub(channels_with_valid_samples);
        let input_samples = channels
            .iter()
            .map(|channel| channel.summary.input_sample_count)
            .sum();
        let output_samples = channels
            .iter()
            .map(|channel| channel.summary.output_sample_count)
            .sum();
        let channel_summaries = channels
            .iter()
            .map(|channel| channel.summary.clone())
            .collect();
        let target_period_nanos =
            i64::try_from(NANOS_PER_SECOND / u64::from(self.config.target_sample_rate_hz()))
                .map_err(|_| CausalResamplingError::TimeArithmeticOverflow)?;
        bump(&mut self.counters.input_windows)?;
        let summary = CausalResamplingComponentWindowSummary {
            schema_version: "eew.causal-resampling-component-window.summary/4",
            resampling_identity: CAUSAL_RESAMPLING_IDENTITY,
            config: self.config,
            correction_window: correction_summary.clone(),
            channels: channel_summaries,
            available_channels,
            unavailable_channels,
            channels_without_valid_samples,
            channels_with_valid_samples,
            input_samples,
            output_samples,
            original_records_retained: true,
            scalar_sensitivity_values_retained: correction_summary
                .scalar_sensitivity_values_retained,
            corrected_values_retained: correction_summary.corrected_values_retained,
            resampled_values_retained: available_channels > 0,
            sample_values_displayed: false,
            all_available_channels_response_removed: available_channels > 0
                && channels
                    .iter()
                    .filter(|channel| channel.resampled.is_some())
                    .all(|channel| channel.summary.response_removed),
            all_available_channels_on_declared_target_grid: available_channels > 0
                && channels_share_declared_target_grid(&channels, target_period_nanos),
            passband_limited: true,
            causal: true,
            experimental: true,
            warning_capability: false,
            qualification: "bounded causal integer downsampling of supported corrected values only; not arbitrary-rate resampling, calibrated passband selection, scientific accuracy, or operational qualification",
        };
        Ok(CausalResamplingComponentWindow { channels, summary })
    }

    fn process_channel(
        &mut self,
        input: &CausalResponseCorrectionChannel,
        component: &ComponentRecordSummary,
    ) -> Result<CausalResamplingChannel, CausalResamplingError> {
        let key = stream_key(component);
        let had_state = self.streams.contains_key(&key);
        let mut continuity = base_continuity(&input.summary().continuity, had_state);
        let corrected = match (&input.summary().availability, input.corrected()) {
            (CausalResponseCorrectionAvailability::Unavailable { reason }, None) => {
                self.clear_unavailable_state(
                    &key,
                    had_state,
                    &mut continuity,
                    ResamplingResetReason::InputCorrectionUnavailable,
                )?;
                bump(&mut self.counters.input_records)?;
                bump(&mut self.counters.unavailable_records)?;
                return Ok(unavailable_channel(
                    input,
                    component,
                    continuity,
                    ResamplingUnavailableReason::InputCorrectionUnavailable {
                        detail: reason.clone(),
                    },
                    None,
                    None,
                ));
            }
            (CausalResponseCorrectionAvailability::Available { unit }, Some(corrected))
                if *unit == corrected.unit() =>
            {
                corrected
            }
            _ => return Err(CausalResamplingError::WindowSummaryMismatch),
        };
        if !input.summary().response_removed
            || !corrected.basis().response_removed
            || !input.summary().passband_limited
            || !corrected.basis().passband_limited
        {
            self.clear_unavailable_state(
                &key,
                had_state,
                &mut continuity,
                ResamplingResetReason::ResamplingUnavailable,
            )?;
            bump(&mut self.counters.input_records)?;
            bump(&mut self.counters.unavailable_records)?;
            return Ok(unavailable_channel(
                input,
                component,
                continuity,
                ResamplingUnavailableReason::InputCorrectionNotResponseRemoved,
                None,
                input.summary().output_response_corrected_value_sha256,
            ));
        }
        let input_values = corrected.values();
        if input_values.len() != input.summary().output_sample_count
            || input_values.len() != input.summary().input_sample_count
        {
            return Err(CausalResamplingError::WindowSummaryMismatch);
        }
        if input_values.len() > self.config.max_input_samples_per_record() {
            return Err(CausalResamplingError::InputSampleCapacityExceeded {
                actual: input_values.len(),
                maximum: self.config.max_input_samples_per_record(),
            });
        }
        let design = match CausalResamplingDesign::for_input_rate(
            self.config,
            corrected.basis().design.sample_rate_hz,
        ) {
            Ok(design) => design,
            Err(reason) => {
                self.clear_unavailable_state(
                    &key,
                    had_state,
                    &mut continuity,
                    ResamplingResetReason::ResamplingUnavailable,
                )?;
                bump(&mut self.counters.input_records)?;
                bump(&mut self.counters.unavailable_records)?;
                return Ok(unavailable_channel(
                    input,
                    component,
                    continuity,
                    reason,
                    None,
                    input.summary().output_response_corrected_value_sha256,
                ));
            }
        };
        // ADR-0034: the grid check is on the *window* this stage was handed,
        // not on the record the samples were carried in. A record covering two
        // windows ends a window later than the samples in front of us, and
        // checking the record's end here rejected every such record.
        let record_start = component.window_start_utc;
        let record_end = component.window_end_exclusive_utc;
        let timing_basis = &component.processing.timing_basis;
        if let Err(reason) = validate_window_grid(design.summary(), component, input_values.len()) {
            self.clear_unavailable_state(
                &key,
                had_state,
                &mut continuity,
                ResamplingResetReason::ResamplingUnavailable,
            )?;
            bump(&mut self.counters.input_records)?;
            bump(&mut self.counters.unavailable_records)?;
            return Ok(unavailable_channel(
                input,
                component,
                continuity,
                reason,
                Some(design.summary().clone()),
                input.summary().output_response_corrected_value_sha256,
            ));
        }
        let input_hash = value_hash(
            b"eew-causal-resampling-input-corrected-sample-bits-v1\0",
            corrected.unit(),
            input_values,
            design.summary(),
            record_start,
        );
        let input_correction_hash = input
            .summary()
            .output_response_corrected_value_sha256
            .ok_or(CausalResamplingError::WindowSummaryMismatch)?;
        let reset_existing = extend_continuity(
            &mut continuity,
            self.streams.get(&key),
            &design,
            corrected.basis(),
            timing_basis.window_index,
        )?;
        if !had_state && self.streams.len() >= self.config.max_tracked_streams() {
            return Err(CausalResamplingError::TrackedStreamCapacityExceeded {
                capacity: self.config.max_tracked_streams(),
            });
        }
        if reset_existing || !had_state {
            self.streams.insert(
                key.clone(),
                StreamResamplingState::new(
                    design.clone(),
                    corrected.basis().clone(),
                    timing_basis.window_index,
                ),
            );
            if reset_existing {
                bump(&mut self.counters.state_resets)?;
            }
        }
        let state = self
            .streams
            .get_mut(&key)
            .ok_or(CausalResamplingError::WindowSummaryMismatch)?;
        if state.design != design || state.input_basis != *corrected.basis() {
            return Err(CausalResamplingError::WindowSummaryMismatch);
        }
        let validity = input
            .summary()
            .validity
            .as_ref()
            .ok_or(CausalResamplingError::WindowSummaryMismatch)?;
        if validity
            .valid_from_sample_index
            .is_some_and(|index| index > input_values.len())
        {
            return Err(CausalResamplingError::WindowSummaryMismatch);
        }
        let valid_before = state.consecutive_valid_input_samples;
        let mut output = Vec::new();
        let mut output_start = None;
        let mut output_end = None;
        let mut valid_from_output_sample_index = None;
        let input_period = design.summary().input_period_nanos;
        let target_period = design.summary().target_period_nanos;
        let decimation_factor = usize::try_from(design.summary().decimation_factor)
            .map_err(|_| CausalResamplingError::SampleArithmeticOverflow)?;
        for (sample_index, value) in input_values.iter().copied().enumerate() {
            if !value.is_finite() {
                return Err(CausalResamplingError::NonFiniteInput { sample_index });
            }
            state.history.push(value);
            let correction_valid = validity
                .valid_from_sample_index
                .is_some_and(|index| sample_index >= index);
            if correction_valid {
                state.consecutive_valid_input_samples = state
                    .consecutive_valid_input_samples
                    .checked_add(1)
                    .ok_or(CausalResamplingError::SampleArithmeticOverflow)?
                    .min(design.summary().required_consecutive_valid_input_samples);
            } else {
                state.consecutive_valid_input_samples = 0;
            }
            let sample_offset = u64::try_from(sample_index)
                .ok()
                .and_then(|index| index.checked_mul(input_period))
                .ok_or(CausalResamplingError::TimeArithmeticOverflow)?;
            let sample_time = add_utc_nanos(record_start, sample_offset)?;
            if !sample_index.is_multiple_of(decimation_factor) {
                continue;
            }
            if output.len() >= self.config.max_output_samples_per_record() {
                return Err(CausalResamplingError::OutputSampleCapacityExceeded {
                    maximum: self.config.max_output_samples_per_record(),
                });
            }
            let filtered = state.history.filtered(design.coefficients());
            if !filtered.is_finite() {
                return Err(CausalResamplingError::NonFiniteOutput { sample_index });
            }
            if output_start.is_none() {
                output_start = Some(sample_time);
            }
            output_end = Some(add_utc_nanos(sample_time, target_period)?);
            if valid_from_output_sample_index.is_none()
                && state.consecutive_valid_input_samples
                    >= design.summary().required_consecutive_valid_input_samples
            {
                valid_from_output_sample_index = Some(output.len());
            }
            output.push(filtered);
        }
        state.last_window_index = timing_basis.window_index;
        let resampling_validity = CausalResamplingValidity {
            input_valid_from_sample_index: validity.valid_from_sample_index,
            required_consecutive_valid_input_samples: design
                .summary()
                .required_consecutive_valid_input_samples,
            consecutive_valid_input_samples_before_record: valid_before,
            consecutive_valid_input_samples_after_record: state.consecutive_valid_input_samples,
            valid_from_output_sample_index,
        };
        let output_hash = value_hash(
            b"eew-causal-resampling-output-sample-bits-v1\0",
            corrected.unit(),
            &output,
            design.summary(),
            output_start.unwrap_or(record_start),
        );
        let resampled = CausalResampledSamples {
            unit: corrected.unit(),
            values: output,
            output_start_utc: output_start,
            output_end_exclusive_utc: output_end,
            basis: CausalResamplingBasis {
                method_identity: CAUSAL_RESAMPLING_IDENTITY,
                independent_reference_identity: CAUSAL_RESAMPLING_REFERENCE_IDENTITY,
                config: self.config,
                design: design.summary().clone(),
                input_basis: corrected.basis().clone(),
                input_response_corrected_value_sha256: input_correction_hash,
                input_window_index: timing_basis.window_index,
                input_window_start_utc: timing_basis.window_start_utc,
                input_grid_phase_nanos: timing_basis.phase_nanos,
                output_grid_phase_nanos: phase_nanos(record_start, target_period)?,
                timing_precision_basis: timing_basis.timing_precision_basis,
                timing_quantum_nanos: timing_basis.timing_quantum_nanos,
                timing_basis_selection_identity: timing_basis.selection_identity,
                response_removed: true,
                passband_limited: true,
                causal: true,
                lookahead_samples: RESAMPLING_LOOKAHEAD_SAMPLES,
                output_grid_anchor: "selected_component_window_timing_basis_phase",
                output_timestamp_semantics: "selected_component_window_phase_at_causal_computation_with_reported_signal_group_delay",
            },
        };
        let output_count = resampled.values.len();
        bump(&mut self.counters.input_records)?;
        bump(&mut self.counters.available_records)?;
        if valid_from_output_sample_index.is_some() {
            bump(&mut self.counters.records_with_valid_samples)?;
        } else {
            bump(&mut self.counters.records_without_valid_samples)?;
        }
        bump_by(&mut self.counters.input_samples, input_values.len())?;
        bump_by(&mut self.counters.output_samples, output_count)?;
        let summary = CausalResamplingChannelSummary {
            schema_version: "eew.causal-resampling-channel.summary/2",
            resampling_identity: CAUSAL_RESAMPLING_IDENTITY,
            capture_record_id: input.summary().capture_record_id.clone(),
            canonical_source: input.summary().canonical_source.clone(),
            continuity,
            availability: CausalResamplingAvailability::Available {
                unit: corrected.unit(),
                target_sample_rate_hz: self.config.target_sample_rate_hz(),
            },
            design: Some(design.summary().clone()),
            validity: Some(resampling_validity),
            input_record_start_utc: record_start,
            input_record_end_exclusive_utc: record_end,
            output_start_utc: resampled.output_start_utc,
            output_end_exclusive_utc: resampled.output_end_exclusive_utc,
            input_window_index: timing_basis.window_index,
            input_grid_phase_nanos: timing_basis.phase_nanos,
            output_grid_phase_nanos: Some(resampled.basis.output_grid_phase_nanos),
            timing_precision_basis: timing_basis.timing_precision_basis,
            timing_quantum_nanos: timing_basis.timing_quantum_nanos,
            timing_basis_selection_identity: timing_basis.selection_identity,
            input_sample_count: input_values.len(),
            output_sample_count: output_count,
            input_response_corrected_value_sha256: Some(input_correction_hash),
            resampler_input_value_sha256: Some(input_hash),
            output_resampled_value_sha256: Some(output_hash),
            original_record_retained: true,
            scalar_sensitivity_values_retained: input.summary().scalar_sensitivity_values_retained,
            corrected_values_retained: true,
            resampled_values_retained: true,
            sample_values_displayed: false,
            response_removed: true,
            passband_limited: true,
            causal: true,
            experimental: true,
            warning_capability: false,
            qualification: "bounded causal integer downsampling of a supported corrected channel only; not arbitrary-rate resampling, scientific accuracy, or operational qualification",
        };
        Ok(CausalResamplingChannel {
            summary,
            resampled: Some(resampled),
        })
    }

    fn clear_unavailable_state(
        &mut self,
        key: &StreamKey,
        had_state: bool,
        continuity: &mut ResamplingContinuity,
        reason: ResamplingResetReason,
    ) -> Result<(), CausalResamplingError> {
        if had_state {
            self.streams.remove(key);
            add_reset_reason(continuity, reason);
            bump(&mut self.counters.state_resets)?;
        }
        Ok(())
    }
}

fn design_hamming_low_pass(
    tap_count: usize,
    cutoff_hz: f64,
    input_rate_hz: f64,
) -> Result<Vec<f64>, ResamplingUnavailableReason> {
    if tap_count == 0
        || tap_count.is_multiple_of(2)
        || !cutoff_hz.is_finite()
        || !input_rate_hz.is_finite()
    {
        return Err(ResamplingUnavailableReason::NonFiniteDerivedTaps);
    }
    let normalized_cutoff = 2.0 * cutoff_hz / input_rate_hz;
    if !normalized_cutoff.is_finite() || !(0.0..1.0).contains(&normalized_cutoff) {
        return Err(ResamplingUnavailableReason::NonFiniteDerivedTaps);
    }
    let tap_extent = u32::try_from(tap_count - 1)
        .map_err(|_| ResamplingUnavailableReason::NonFiniteDerivedTaps)?;
    let center = f64::from(tap_extent) / 2.0;
    let denominator = f64::from(tap_extent);
    let mut taps = Vec::with_capacity(tap_count);
    for index in 0..tap_count {
        let index =
            u32::try_from(index).map_err(|_| ResamplingUnavailableReason::NonFiniteDerivedTaps)?;
        let index = f64::from(index);
        let offset = index - center;
        let ideal = if offset == 0.0 {
            normalized_cutoff
        } else {
            (core::f64::consts::PI * normalized_cutoff * offset).sin()
                / (core::f64::consts::PI * offset)
        };
        let window = 0.54 - 0.46 * (2.0 * core::f64::consts::PI * index / denominator).cos();
        taps.push(ideal * window);
    }
    let sum = taps.iter().sum::<f64>();
    if !sum.is_finite() || sum.abs() < f64::MIN_POSITIVE {
        return Err(ResamplingUnavailableReason::InvalidDerivedDcGain { observed: sum });
    }
    for tap in &mut taps {
        *tap /= sum;
    }
    if taps.iter().any(|tap| !tap.is_finite()) {
        return Err(ResamplingUnavailableReason::NonFiniteDerivedTaps);
    }
    Ok(taps)
}

fn validate_window_grid(
    design: &CausalResamplingDesignSummary,
    component: &ComponentRecordSummary,
    sample_count: usize,
) -> Result<(), ResamplingUnavailableReason> {
    let timing = &component.processing.timing_basis;
    let start = component.window_start_utc;
    let end = component.window_end_exclusive_utc;
    let input_period = i64::try_from(design.input_period_nanos)
        .map_err(|_| ResamplingUnavailableReason::TimeArithmeticOverflow)?;
    if timing.window_start_utc != start || timing.window_end_exclusive_utc != end {
        return Err(ResamplingUnavailableReason::ComponentTimingBasisMismatch {
            detail: "component window extent differs from its selected timing basis",
        });
    }
    if timing.sample_rate_hz != design.input_integer_rate_hz
        || timing.sample_period_nanos != design.input_period_nanos
    {
        return Err(ResamplingUnavailableReason::ComponentTimingBasisMismatch {
            detail: "component timing rate or period differs from the resampling input design",
        });
    }
    if timing.phase_nanos != start.unix_nanos().rem_euclid(input_period) {
        return Err(ResamplingUnavailableReason::ComponentTimingBasisMismatch {
            detail: "component timing phase differs from its selected window start",
        });
    }
    let duration = u64::try_from(sample_count)
        .ok()
        .and_then(|count| count.checked_mul(design.input_period_nanos))
        .ok_or(ResamplingUnavailableReason::TimeArithmeticOverflow)?;
    let expected = start
        .unix_nanos()
        .checked_add(
            i64::try_from(duration)
                .map_err(|_| ResamplingUnavailableReason::TimeArithmeticOverflow)?,
        )
        .ok_or(ResamplingUnavailableReason::TimeArithmeticOverflow)?;
    if expected != end.unix_nanos() {
        return Err(ResamplingUnavailableReason::RecordSpanOffInputGrid {
            expected_end_unix_nanos: expected,
            observed_end_unix_nanos: end.unix_nanos(),
        });
    }
    Ok(())
}

fn phase_nanos(timestamp: UtcTimestamp, period_nanos: u64) -> Result<i64, CausalResamplingError> {
    let period =
        i64::try_from(period_nanos).map_err(|_| CausalResamplingError::TimeArithmeticOverflow)?;
    if period <= 0 {
        return Err(CausalResamplingError::TimeArithmeticOverflow);
    }
    Ok(timestamp.unix_nanos().rem_euclid(period))
}

fn channels_share_declared_target_grid(
    channels: &[CausalResamplingChannel],
    target_period_nanos: i64,
) -> bool {
    if target_period_nanos <= 0 {
        return false;
    }
    let mut reference = None;
    for channel in channels
        .iter()
        .filter(|channel| channel.resampled.is_some())
    {
        let summary = channel.summary();
        let (Some(start), Some(end), Some(phase)) = (
            summary.output_start_utc,
            summary.output_end_exclusive_utc,
            summary.output_grid_phase_nanos,
        ) else {
            return false;
        };
        if start.unix_nanos().rem_euclid(target_period_nanos) != phase {
            return false;
        }
        let Some(expected_span) = i64::try_from(summary.output_sample_count)
            .ok()
            .and_then(|count| count.checked_mul(target_period_nanos))
        else {
            return false;
        };
        if end.unix_nanos().checked_sub(start.unix_nanos()) != Some(expected_span) {
            return false;
        }
        let identity = (
            start,
            end,
            phase,
            summary.output_sample_count,
            summary.input_window_index,
        );
        match reference {
            Some(expected) if expected != identity => return false,
            None => reference = Some(identity),
            _ => {}
        }
    }
    reference.is_some()
}

fn base_continuity(input: &ResponseCorrectionContinuity, had_state: bool) -> ResamplingContinuity {
    match input {
        ResponseCorrectionContinuity::FirstObserved if !had_state => {
            ResamplingContinuity::FirstObserved
        }
        ResponseCorrectionContinuity::FirstObserved => ResamplingContinuity::Reset {
            reasons: vec![ResamplingResetReason::InputCorrectionFirstObservation],
        },
        ResponseCorrectionContinuity::Continuous if had_state => ResamplingContinuity::Continuous,
        ResponseCorrectionContinuity::Continuous => ResamplingContinuity::Reset {
            reasons: vec![ResamplingResetReason::ResamplerStateMissing],
        },
        ResponseCorrectionContinuity::Reset { reasons } => ResamplingContinuity::Reset {
            reasons: vec![ResamplingResetReason::InputCorrectionReset {
                reasons: reasons.clone(),
            }],
        },
    }
}

fn extend_continuity(
    continuity: &mut ResamplingContinuity,
    previous: Option<&StreamResamplingState>,
    design: &CausalResamplingDesign,
    input_basis: &CausalResponseCorrectionBasis,
    window_index: i64,
) -> Result<bool, CausalResamplingError> {
    let mut reasons = match continuity {
        ResamplingContinuity::Reset { reasons } => reasons.clone(),
        _ => Vec::new(),
    };
    if let Some(previous) = previous {
        if previous.design != *design {
            reasons.push(ResamplingResetReason::ExactDesignChanged);
        }
        if previous.input_basis != *input_basis {
            reasons.push(ResamplingResetReason::InputCorrectionBasisChanged);
        }
        let expected_window_index = previous
            .last_window_index
            .checked_add(1)
            .ok_or(CausalResamplingError::TimeArithmeticOverflow)?;
        if expected_window_index != window_index {
            reasons.push(ResamplingResetReason::InputWindowDiscontinuity {
                expected_window_index,
                observed_window_index: window_index,
            });
        }
    }
    deduplicate_reasons(&mut reasons);
    if reasons.is_empty() {
        Ok(false)
    } else {
        *continuity = ResamplingContinuity::Reset { reasons };
        Ok(true)
    }
}

fn add_reset_reason(continuity: &mut ResamplingContinuity, reason: ResamplingResetReason) {
    let mut reasons = match continuity {
        ResamplingContinuity::Reset { reasons } => reasons.clone(),
        ResamplingContinuity::FirstObserved | ResamplingContinuity::Continuous => Vec::new(),
    };
    reasons.push(reason);
    deduplicate_reasons(&mut reasons);
    *continuity = ResamplingContinuity::Reset { reasons };
}

fn deduplicate_reasons(reasons: &mut Vec<ResamplingResetReason>) {
    let mut unique = Vec::with_capacity(reasons.len());
    for reason in reasons.drain(..) {
        if !unique.contains(&reason) {
            unique.push(reason);
        }
    }
    *reasons = unique;
}

fn unavailable_channel(
    input: &CausalResponseCorrectionChannel,
    component: &ComponentRecordSummary,
    continuity: ResamplingContinuity,
    reason: ResamplingUnavailableReason,
    design: Option<CausalResamplingDesignSummary>,
    input_correction_hash: Option<ContentHash>,
) -> CausalResamplingChannel {
    let timing_basis = &component.processing.timing_basis;
    CausalResamplingChannel {
        summary: CausalResamplingChannelSummary {
            schema_version: "eew.causal-resampling-channel.summary/2",
            resampling_identity: CAUSAL_RESAMPLING_IDENTITY,
            capture_record_id: input.summary().capture_record_id.clone(),
            canonical_source: input.summary().canonical_source.clone(),
            continuity,
            availability: CausalResamplingAvailability::Unavailable { reason },
            design,
            validity: None,
            input_record_start_utc: component.window_start_utc,
            input_record_end_exclusive_utc: component.window_end_exclusive_utc,
            output_start_utc: None,
            output_end_exclusive_utc: None,
            input_window_index: timing_basis.window_index,
            input_grid_phase_nanos: timing_basis.phase_nanos,
            output_grid_phase_nanos: None,
            timing_precision_basis: timing_basis.timing_precision_basis,
            timing_quantum_nanos: timing_basis.timing_quantum_nanos,
            timing_basis_selection_identity: timing_basis.selection_identity,
            input_sample_count: input.summary().input_sample_count,
            output_sample_count: 0,
            input_response_corrected_value_sha256: input_correction_hash,
            resampler_input_value_sha256: None,
            output_resampled_value_sha256: None,
            original_record_retained: true,
            scalar_sensitivity_values_retained: input.summary().scalar_sensitivity_values_retained,
            corrected_values_retained: input.corrected().is_some(),
            resampled_values_retained: false,
            sample_values_displayed: false,
            response_removed: false,
            passband_limited: input.summary().passband_limited,
            causal: true,
            experimental: true,
            warning_capability: false,
            qualification: "causal resampling unavailable with no fallback to counts, scalar-sensitivity, or passband-only values; not scientific accuracy or operational qualification",
        },
        resampled: None,
    }
}

fn stream_key(component: &ComponentRecordSummary) -> StreamKey {
    StreamKey {
        provider_id: component.normalization.provider_id.clone(),
        endpoint_id: component.normalization.endpoint_id.clone(),
        canonical_source: component.normalization.canonical_source.clone(),
    }
}

fn add_utc_nanos(
    timestamp: UtcTimestamp,
    nanos: u64,
) -> Result<UtcTimestamp, CausalResamplingError> {
    let nanos = i64::try_from(nanos).map_err(|_| CausalResamplingError::TimeArithmeticOverflow)?;
    let value = timestamp
        .unix_nanos()
        .checked_add(nanos)
        .ok_or(CausalResamplingError::TimeArithmeticOverflow)?;
    UtcTimestamp::from_unix_nanos(value).map_err(|_| CausalResamplingError::TimeArithmeticOverflow)
}

fn tap_hash(
    input_rate_hz: u32,
    target_rate_hz: u32,
    decimation_factor: u32,
    taps: &[f64],
) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-causal-resampling-fir-taps-v1\0");
    hasher.update(input_rate_hz.to_be_bytes());
    hasher.update(target_rate_hz.to_be_bytes());
    hasher.update(decimation_factor.to_be_bytes());
    hasher.update(u64::try_from(taps.len()).unwrap_or(u64::MAX).to_be_bytes());
    for (index, tap) in taps.iter().copied().enumerate() {
        hasher.update(u64::try_from(index).unwrap_or(u64::MAX).to_be_bytes());
        hasher.update(tap.to_bits().to_be_bytes());
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

fn value_hash(
    domain: &[u8],
    unit: PhysicalUnit,
    values: &[f64],
    design: &CausalResamplingDesignSummary,
    start: UtcTimestamp,
) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(unit.stationxml_symbol().as_bytes());
    hasher.update(design.fir_taps_sha256.to_hex().as_bytes());
    hasher.update(design.input_integer_rate_hz.to_be_bytes());
    hasher.update(design.target_sample_rate_hz.to_be_bytes());
    hasher.update(start.unix_nanos().to_be_bytes());
    hasher.update(
        u64::try_from(values.len())
            .unwrap_or(u64::MAX)
            .to_be_bytes(),
    );
    for (index, value) in values.iter().copied().enumerate() {
        hasher.update(u64::try_from(index).unwrap_or(u64::MAX).to_be_bytes());
        hasher.update(value.to_bits().to_be_bytes());
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

fn bump(counter: &mut u64) -> Result<(), CausalResamplingError> {
    *counter = counter
        .checked_add(1)
        .ok_or(CausalResamplingError::CounterOverflow)?;
    Ok(())
}

fn bump_by(counter: &mut u64, amount: usize) -> Result<(), CausalResamplingError> {
    let amount = u64::try_from(amount).map_err(|_| CausalResamplingError::CounterOverflow)?;
    *counter = counter
        .checked_add(amount)
        .ok_or(CausalResamplingError::CounterOverflow)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use std::{error::Error, f64::consts::PI};

    use eew_capture::CaptureReceipt;
    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity, TransportSessionId,
    };
    use eew_ingest::{
        MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance, admit_miniseed,
        admit_stationxml,
    };
    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
    use serde::Deserialize;

    use super::*;
    use crate::{
        AssembledComponentWindow, CausalPassbandConfig, CausalResponseCorrectionAnalyzer,
        ComponentAssembler, ComponentAssemblyConfig, NormalizedWaveformRecord, PhysicalSampleState,
        WaveformHealthAnalyzer, WaveformHealthConfig, normalization::normalize_admitted_waveform,
    };

    const LEGACY_SCIPY_REFERENCE: &str =
        include_str!("../../../tests/fixtures/scipy-causal-resampling/v1/reference.json");
    const SCIPY_REFERENCE: &str =
        include_str!("../../../tests/fixtures/scipy-causal-resampling/v2/reference.json");

    #[derive(Debug, Deserialize)]
    struct ReferenceCorpus {
        schema: String,
        reference: ReferenceIdentity,
        configuration: ReferenceConfiguration,
        taps: Vec<f64>,
        input: Vec<f64>,
        filtered_at_input_rate: Vec<f64>,
        resampled_output: Vec<f64>,
        output_input_indices: Vec<usize>,
        output_timestamps_unix_nanos: Vec<i64>,
        #[serde(default)]
        registered_phases_nanos: Vec<i64>,
        #[serde(default)]
        phase_cases: Vec<ReferencePhaseCase>,
        split: ReferenceSplit,
        validity: ReferenceValidity,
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
        window: String,
        scaling: String,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceConfiguration {
        input_sample_rate_hz: u32,
        target_sample_rate_hz: u32,
        decimation_factor: u32,
        filter_half_length_target_samples: usize,
        filter_tap_count: usize,
        cutoff_fraction_of_target_nyquist: f64,
        cutoff_hz: f64,
        input_start_unix_nanos: i64,
        input_period_nanos: u64,
        target_period_nanos: u64,
        signal_group_delay_input_samples: usize,
        signal_group_delay_target_samples: usize,
        signal_group_delay_nanos: u64,
        lookahead_samples: usize,
        grid_anchor: String,
        #[serde(default)]
        decimation_phase_semantics: Option<String>,
    }

    #[derive(Debug, Deserialize)]
    struct ReferencePhaseCase {
        phase_nanos: i64,
        input_start_unix_nanos: i64,
        output_timestamps_unix_nanos: Vec<i64>,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceSplit {
        index: usize,
        maximum_absolute_error: f64,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceValidity {
        input_valid_from_index: usize,
        required_consecutive_valid_input_samples: usize,
        valid_from_output_index: usize,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceFrequencyResponse {
        frequency_hz: f64,
        magnitude: f64,
        phase_radians: f64,
    }

    fn resampling_config() -> Result<CausalResamplingConfig, Box<dyn Error>> {
        Ok(CausalResamplingConfig::new(50, 16, 8, 512, 512)?)
    }

    fn correction_config() -> Result<CausalPassbandConfig, Box<dyn Error>> {
        Ok(CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 8, 512)?)
    }

    fn provenance() -> Result<StationXmlSnapshotProvenance, Box<dyn Error>> {
        Ok(StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("metadata-endpoint")?,
            TransportSessionId::new("metadata-session")?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            "https://metadata.invalid/resampling.xml",
        )?)
    }

    fn supported_stationxml() -> String {
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>causal-resampling-fixture</Source><Created>2026-08-14T02:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="DIF01" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2026-08-14T01:02:00Z">
        <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
        <Depth>1</Depth><Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response>
          <InstrumentSensitivity><Value>2000</Value><Frequency>10</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
          <Stage number="1"><PolesZeros>
            <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits>
            <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
            <NormalizationFactor>1.0007860909905932</NormalizationFactor>
            <NormalizationFrequency>10</NormalizationFrequency>
            <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
            <Zero number="1"><Real>0</Real><Imaginary>0</Imaginary></Zero>
            <Pole number="2"><Real>-8.884</Real><Imaginary>-8.887</Imaginary></Pole>
            <Pole number="3"><Real>-8.884</Real><Imaginary>8.887</Imaginary></Pole>
          </PolesZeros><StageGain><Value>2</Value><Frequency>10</Frequency></StageGain></Stage>
          <Stage number="2"><PolesZeros>
            <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
            <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
            <NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency>
          </PolesZeros><StageGain><Value>1000</Value><Frequency>10</Frequency></StageGain></Stage>
        </Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#
            .to_owned()
    }

    fn sensitivity_only_stationxml() -> String {
        let mut document = supported_stationxml();
        let start = document.find("<Stage number=\"1\">").expect("stage one");
        let end = document.rfind("</Stage>").expect("last stage") + "</Stage>".len();
        document.replace_range(start..end, "");
        document
    }

    fn admitted_snapshot(
        document: &str,
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        Ok(admit_stationxml(
            document.as_bytes(),
            provenance()?,
            StationXmlLimits::default(),
        )?)
    }

    fn normalized_record(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        second: u8,
        nanosecond: u32,
        samples: Vec<f64>,
        sequence: u64,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        let record = MseedRecord::new_v3()
            .with_nslc("XF", "DIF01", "00", "HHZ")
            .with_start_time(NanoTime {
                year: 2026,
                day: 226,
                hour: 1,
                minute: 2,
                second,
                nanosecond,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Float64)
            .with_samples(Samples::Double(samples));
        let bytes = encode(&record)?;
        normalized_record_bytes(metadata, bytes, sequence)
    }

    fn normalized_v2_blockette_1001_record(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        second: u8,
        fixed_header_nanosecond: u32,
        microsecond_correction: i8,
        samples: Vec<f64>,
        sequence: u64,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        let record = MseedRecord::new()
            .with_nslc("XF", "DIF01", "00", "HHZ")
            .with_start_time(NanoTime {
                year: 2026,
                day: 226,
                hour: 1,
                minute: 2,
                second,
                nanosecond: fixed_header_nanosecond,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Float64)
            .with_samples(Samples::Double(samples))
            .with_record_length(1_024)
            .with_timing_quality(100);
        let mut bytes = encode(&record)?;
        let microsecond_byte = bytes
            .get_mut(61)
            .ok_or("encoded miniSEED 2 Blockette 1001 is truncated")?;
        *microsecond_byte = microsecond_correction.to_be_bytes()[0];
        normalized_record_bytes(metadata, bytes, sequence)
    }

    fn normalized_record_bytes(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        bytes: Vec<u8>,
        sequence: u64,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())?;
        let subscription = "SEEDLINK:XF_DIF01:00HH?.D";
        let raw_transport = RawRecordMetadata::new(
            RecordIdentity::new(
                ProviderId::new("waveform-provider")?,
                EndpointId::new("waveform-endpoint")?,
                TransportSessionId::new("waveform-session")?,
                SourceIdentity::new(subscription, subscription)?,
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

    fn assembler() -> Result<ComponentAssembler, Box<dyn Error>> {
        Ok(ComponentAssembler::new(ComponentAssemblyConfig::new(
            0, 24, 64, 16, 16, 48, 128,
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

    fn correction_window(
        assembler: &mut ComponentAssembler,
        health: &mut WaveformHealthAnalyzer,
        correction: &mut CausalResponseCorrectionAnalyzer,
        record: &Arc<NormalizedWaveformRecord>,
        clock_nanos: u64,
    ) -> Result<CausalResponseCorrectionComponentWindow, Box<dyn Error>> {
        let window = emit_one(assembler, record, clock_nanos)?;
        let health_summary = health.assess_window(&window)?;
        Ok(correction.process_window(&window, &health_summary)?)
    }

    fn assert_close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "actual {actual:.17e}, expected {expected:.17e}, tolerance {tolerance:.3e}"
        );
    }

    fn phase_error(actual: f64, expected: f64) -> f64 {
        let mut difference = actual - expected;
        while difference > PI {
            difference -= 2.0 * PI;
        }
        while difference < -PI {
            difference += 2.0 * PI;
        }
        difference.abs()
    }

    #[test]
    fn configuration_and_rate_contract_fail_closed() -> Result<(), Box<dyn Error>> {
        assert_eq!(
            CausalResamplingConfig::bounded(3),
            Err(CausalResamplingError::InvalidConfig {
                reason: "target rate must have an exact whole-nanosecond period"
            })
        );
        let config = resampling_config()?;
        assert!(matches!(
            CausalResamplingDesign::for_input_rate(config, f64::NAN),
            Err(ResamplingUnavailableReason::InvalidInputSampleRate { .. })
        ));
        assert!(matches!(
            CausalResamplingDesign::for_input_rate(config, 100.5),
            Err(ResamplingUnavailableReason::NonIntegerInputSampleRate { .. })
        ));
        assert_eq!(
            CausalResamplingDesign::for_input_rate(config, 25.0),
            Err(ResamplingUnavailableReason::UpsamplingUnsupported {
                input_rate_hz: 25,
                target_rate_hz: 50,
            })
        );
        assert_eq!(
            CausalResamplingDesign::for_input_rate(config, 125.0),
            Err(ResamplingUnavailableReason::NonIntegerDecimationRatio {
                input_rate_hz: 125,
                target_rate_hz: 50,
            })
        );
        let one_factor = CausalResamplingConfig::new(50, 1, 8, 512, 512)?;
        assert_eq!(
            CausalResamplingDesign::for_input_rate(one_factor, 100.0),
            Err(ResamplingUnavailableReason::DecimationFactorExceedsLimit {
                observed: 2,
                maximum: 1,
            })
        );
        let no_nanosecond_period = CausalResamplingConfig::new(1, 16, 8, 512, 512)?;
        assert_eq!(
            CausalResamplingDesign::for_input_rate(no_nanosecond_period, 3.0),
            Err(ResamplingUnavailableReason::InputPeriodNotWholeNanoseconds { input_rate_hz: 3 })
        );
        Ok(())
    }

    #[test]
    fn coefficients_streaming_output_and_response_match_scipy_1_18() -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let legacy: ReferenceCorpus = serde_json::from_str(LEGACY_SCIPY_REFERENCE)?;
        assert_eq!(reference.schema, "eew.scipy-causal-resampling-reference/2");
        assert_eq!(legacy.schema, "eew.scipy-causal-resampling-reference/1");
        assert_eq!(
            reference.reference.implementation,
            "scipy.signal.firwin+lfilter+freqz"
        );
        assert_eq!(reference.reference.scipy_version, "1.18.0");
        assert_eq!(reference.reference.numpy_version, "2.5.2");
        assert_eq!(reference.reference.generator, "generate_reference.py/2");
        assert_eq!(
            reference.reference.input_definition,
            "three_tones+impulse+step/1"
        );
        assert_eq!(reference.reference.initial_state, "zeros");
        assert_eq!(reference.reference.window, "hamming");
        assert_eq!(reference.reference.scaling, "unity_dc");
        assert!(reference.split.maximum_absolute_error <= 2.0e-14);

        let config = CausalResamplingConfig::new(
            reference.configuration.target_sample_rate_hz,
            16,
            8,
            512,
            512,
        )?;
        let design = CausalResamplingDesign::for_input_rate(
            config,
            f64::from(reference.configuration.input_sample_rate_hz),
        )
        .map_err(|error| format!("unexpected design rejection: {error:?}"))?;
        let summary = design.summary();
        assert_eq!(
            summary.decimation_factor,
            reference.configuration.decimation_factor
        );
        assert_eq!(
            summary.filter_tap_count,
            reference.configuration.filter_tap_count
        );
        assert_eq!(
            RESAMPLING_FILTER_HALF_LENGTH_TARGET_SAMPLES,
            reference.configuration.filter_half_length_target_samples
        );
        assert_eq!(
            summary.cutoff_fraction_of_target_nyquist,
            Some(reference.configuration.cutoff_fraction_of_target_nyquist)
        );
        assert_eq!(summary.cutoff_hz, Some(reference.configuration.cutoff_hz));
        assert_eq!(
            summary.input_period_nanos,
            reference.configuration.input_period_nanos
        );
        assert_eq!(
            summary.target_period_nanos,
            reference.configuration.target_period_nanos
        );
        assert_eq!(
            summary.signal_group_delay_input_samples,
            reference.configuration.signal_group_delay_input_samples
        );
        assert_eq!(
            summary.signal_group_delay_target_samples,
            reference.configuration.signal_group_delay_target_samples
        );
        assert_eq!(
            summary.signal_group_delay_nanos,
            reference.configuration.signal_group_delay_nanos
        );
        assert_eq!(
            summary.lookahead_samples,
            reference.configuration.lookahead_samples
        );
        assert_eq!(
            reference.configuration.grid_anchor,
            "selected_component_window_timing_basis_phase"
        );
        assert_eq!(
            reference
                .configuration
                .decimation_phase_semantics
                .as_deref(),
            Some("semantic_window_sample_zero_then_exact_integer_factor")
        );
        assert_eq!(
            summary.output_grid_anchor,
            "selected_component_window_timing_basis_phase"
        );
        assert_eq!(
            summary.decimation_phase_semantics,
            "semantic_window_sample_zero_then_exact_integer_factor"
        );
        assert_eq!(
            summary.required_consecutive_valid_input_samples,
            reference.validity.required_consecutive_valid_input_samples
        );

        assert_eq!(design.coefficients().len(), reference.taps.len());
        let coefficient_maximum_absolute_error = design
            .coefficients()
            .iter()
            .zip(&reference.taps)
            .map(|(actual, expected)| (*actual - *expected).abs())
            .fold(0.0_f64, f64::max);
        assert_close(coefficient_maximum_absolute_error, 0.0, 5.0e-14);

        let mut history = FirHistory::new(design.coefficients().len());
        let mut filtered = Vec::with_capacity(reference.input.len());
        for value in &reference.input[..reference.split.index] {
            history.push(*value);
            filtered.push(history.filtered(design.coefficients()));
        }
        for value in &reference.input[reference.split.index..] {
            history.push(*value);
            filtered.push(history.filtered(design.coefficients()));
        }
        let filtered_maximum_absolute_error = filtered
            .iter()
            .zip(&reference.filtered_at_input_rate)
            .map(|(actual, expected)| (*actual - *expected).abs())
            .fold(0.0_f64, f64::max);
        assert_close(filtered_maximum_absolute_error, 0.0, 2.0e-12);

        let decimation_factor = usize::try_from(reference.configuration.decimation_factor)?;
        let selected_indices = (0..reference.input.len())
            .step_by(decimation_factor)
            .collect::<Vec<_>>();
        assert_eq!(selected_indices, reference.output_input_indices);
        let selected = selected_indices
            .iter()
            .map(|index| filtered[*index])
            .collect::<Vec<_>>();
        let output_maximum_absolute_error = selected
            .iter()
            .zip(&reference.resampled_output)
            .map(|(actual, expected)| (*actual - *expected).abs())
            .fold(0.0_f64, f64::max);
        assert_close(output_maximum_absolute_error, 0.0, 2.0e-12);
        assert_eq!(
            reference.resampled_output.len(),
            legacy.resampled_output.len()
        );
        for (version_two, version_one) in reference
            .resampled_output
            .iter()
            .zip(&legacy.resampled_output)
        {
            assert_eq!(version_two.to_bits(), version_one.to_bits());
        }
        let output_timestamps = selected_indices
            .iter()
            .map(|index| {
                reference.configuration.input_start_unix_nanos
                    + i64::try_from(*index).expect("fixture index fits i64")
                        * i64::try_from(reference.configuration.input_period_nanos)
                            .expect("fixture period fits i64")
            })
            .collect::<Vec<_>>();
        assert_eq!(output_timestamps, reference.output_timestamps_unix_nanos);
        assert_eq!(
            reference.registered_phases_nanos,
            [0, 8_300_000, 8_391_000, 8_393_000, 8_394_000]
        );
        assert_eq!(
            reference.phase_cases.len(),
            reference.registered_phases_nanos.len()
        );
        for phase_case in &reference.phase_cases {
            assert_eq!(
                phase_case.input_start_unix_nanos,
                reference.configuration.input_start_unix_nanos + phase_case.phase_nanos
            );
            let expected_timestamps = selected_indices
                .iter()
                .map(|index| {
                    phase_case.input_start_unix_nanos
                        + i64::try_from(*index).expect("fixture index fits i64")
                            * i64::try_from(reference.configuration.input_period_nanos)
                                .expect("fixture period fits i64")
                })
                .collect::<Vec<_>>();
            assert_eq!(phase_case.output_timestamps_unix_nanos, expected_timestamps);
        }

        let first_valid_input = reference.validity.input_valid_from_index;
        let first_valid_filtered_input =
            first_valid_input + reference.validity.required_consecutive_valid_input_samples - 1;
        let valid_from_output = selected_indices
            .iter()
            .position(|index| *index >= first_valid_filtered_input);
        assert_eq!(
            valid_from_output,
            Some(reference.validity.valid_from_output_index)
        );

        let mut magnitude_error = 0.0_f64;
        let mut phase_maximum_error = 0.0_f64;
        for expected in &reference.frequency_response {
            let actual = design.response_at(expected.frequency_hz)?;
            magnitude_error = magnitude_error.max((actual.magnitude - expected.magnitude).abs());
            phase_maximum_error =
                phase_maximum_error.max(phase_error(actual.phase_radians, expected.phase_radians));
        }
        assert_close(magnitude_error, 0.0, 3.0e-12);
        assert_close(phase_maximum_error, 0.0, 5.0e-11);
        assert_close(design.response_at(0.0)?.magnitude, 1.0, 1.0e-12);
        assert!(design.response_at(25.0)?.magnitude <= 0.01);
        Ok(())
    }

    #[test]
    fn identity_rate_copy_is_bit_exact_with_zero_delay() -> Result<(), Box<dyn Error>> {
        let design = CausalResamplingDesign::for_input_rate(resampling_config()?, 50.0)
            .map_err(|error| format!("unexpected identity rejection: {error:?}"))?;
        assert_eq!(design.coefficients(), &[1.0]);
        assert!(!design.summary().anti_alias_filter_applied);
        assert_eq!(design.summary().signal_group_delay_nanos, 0);
        assert_eq!(design.summary().required_consecutive_valid_input_samples, 1);
        let input = [1.0, -2.5, 0.0, 7.25];
        let mut history = FirHistory::new(1);
        let output = input
            .into_iter()
            .map(|value| {
                history.push(value);
                history.filtered(design.coefficients())
            })
            .collect::<Vec<_>>();
        assert_eq!(output, input);
        Ok(())
    }

    #[test]
    fn fir_impulse_constant_ramp_and_repeatability_invariants_hold() -> Result<(), Box<dyn Error>> {
        let design = CausalResamplingDesign::for_input_rate(resampling_config()?, 100.0)
            .map_err(|error| format!("unexpected design rejection: {error:?}"))?;
        let run = |input: &[f64]| {
            let mut history = FirHistory::new(design.coefficients().len());
            input
                .iter()
                .copied()
                .map(|value| {
                    history.push(value);
                    history.filtered(design.coefficients())
                })
                .collect::<Vec<_>>()
        };

        let mut impulse = vec![0.0; design.coefficients().len() + 3];
        impulse[0] = 1.0;
        let impulse_output = run(&impulse);
        assert_eq!(
            &impulse_output[..design.coefficients().len()],
            design.coefficients()
        );
        assert!(
            impulse_output[design.coefficients().len()..]
                .iter()
                .all(|value| *value == 0.0)
        );

        let sample_count = design.coefficients().len() + 8;
        let constant_output = run(&vec![1.0; sample_count]);
        for value in &constant_output[design.coefficients().len() - 1..] {
            assert_close(*value, 1.0, 1.0e-12);
        }

        let sample_count_u32 = u32::try_from(sample_count)?;
        let ramp = (0..sample_count_u32).map(f64::from).collect::<Vec<_>>();
        let ramp_output = run(&ramp);
        let delay = f64::from(u32::try_from(
            design.summary().signal_group_delay_input_samples,
        )?);
        for (index, value) in ramp_output
            .iter()
            .copied()
            .enumerate()
            .skip(design.coefficients().len() - 1)
        {
            assert_close(value, f64::from(u32::try_from(index)?) - delay, 1.0e-10);
        }
        assert_eq!(run(&ramp), ramp_output);
        Ok(())
    }

    #[test]
    fn window_grid_accepts_arbitrary_phase_and_rejects_a_wrong_span() -> Result<(), Box<dyn Error>>
    {
        let snapshot = admitted_snapshot(&supported_stationxml())?;
        let record = normalized_record(&snapshot, 3, 1, vec![1.0; 100], 30)?;
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut correction = CausalResponseCorrectionAnalyzer::new(correction_config()?);
        let corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &record, 1)?;
        let component = &corrected
            .summary()
            .health_assessed_window
            .component_window
            .components[0];
        let design = CausalResamplingDesign::for_input_rate(resampling_config()?, 100.0)
            .map_err(|error| format!("unexpected design rejection: {error:?}"))?;
        validate_window_grid(design.summary(), component, 100)
            .map_err(|error| format!("unexpected phase rejection: {error:?}"))?;
        let mut wrong = component.clone();
        wrong.window_end_exclusive_utc =
            UtcTimestamp::from_unix_nanos(component.window_end_exclusive_utc.unix_nanos() - 1)?;
        wrong.processing.timing_basis.window_end_exclusive_utc = wrong.window_end_exclusive_utc;
        assert_eq!(
            validate_window_grid(design.summary(), &wrong, 100),
            Err(ResamplingUnavailableReason::RecordSpanOffInputGrid {
                expected_end_unix_nanos: component.window_end_exclusive_utc.unix_nanos(),
                observed_end_unix_nanos: component.window_end_exclusive_utc.unix_nanos() - 1,
            })
        );
        assert!(UtcTimestamp::from_unix_nanos(-1).is_err());
        assert_eq!(
            phase_nanos(UtcTimestamp::from_unix_nanos(1)?, 10_000_000)?,
            1
        );
        Ok(())
    }

    #[test]
    fn contiguous_corrected_records_keep_state_grid_and_validity() -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_snapshot(&supported_stationxml())?;
        // One window each, contiguous across the boundary. A window is one
        // second (ADR-0034), so records that must be resampled as separate
        // windows are a second apart and a hundred samples long.
        let first_values = (0..100).map(f64::from).collect::<Vec<_>>();
        let second_values = (100..200).map(f64::from).collect::<Vec<_>>();
        let first = normalized_record(&snapshot, 3, 0, first_values, 1)?;
        let second = normalized_record(&snapshot, 4, 0, second_values, 2)?;
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut correction = CausalResponseCorrectionAnalyzer::new(correction_config()?);
        let first_corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &first, 1)?;
        let second_corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &second, 2)?;
        let mut resampler = CausalResamplingAnalyzer::new(resampling_config()?);
        let first_resampled = resampler.process_window(&first_corrected)?;
        let second_resampled = resampler.process_window(&second_corrected)?;
        let first_channel = &first_resampled.channels()[0];
        let second_channel = &second_resampled.channels()[0];
        assert_eq!(
            first_channel
                .resampled()
                .ok_or("first output")?
                .values()
                .len(),
            50
        );
        assert_eq!(
            second_channel
                .resampled()
                .ok_or("second output")?
                .values()
                .len(),
            50
        );
        assert_eq!(
            first_channel
                .resampled()
                .ok_or("first output")?
                .output_start_utc()
                .ok_or("first start")?
                .unix_nanos(),
            1_786_669_323_000_000_000
        );
        assert_eq!(
            second_channel
                .resampled()
                .ok_or("second output")?
                .output_start_utc()
                .ok_or("second start")?
                .unix_nanos(),
            1_786_669_324_000_000_000
        );
        assert_eq!(
            first_channel
                .resampled()
                .ok_or("first output")?
                .output_end_exclusive_utc()
                .ok_or("first end")?
                .unix_nanos(),
            1_786_669_324_000_000_000
        );
        assert_eq!(
            second_channel
                .resampled()
                .ok_or("second output")?
                .output_end_exclusive_utc()
                .ok_or("second end")?
                .unix_nanos(),
            1_786_669_325_000_000_000
        );
        assert_eq!(
            first_channel.summary().continuity,
            ResamplingContinuity::FirstObserved
        );
        assert_eq!(
            second_channel.summary().continuity,
            ResamplingContinuity::Continuous
        );
        // The correction design settles in about sixty-six input samples,
        // which is shorter than the hundred a window holds, so validity is now
        // reached inside the first window and every later window is valid
        // throughout. Warmup that spans windows is held by the filter's own
        // `contiguous_records_carry_filter_state_and_explicit_warmup`, which
        // configures a warmup longer than a window for exactly that reason.
        assert_eq!(
            first_channel
                .summary()
                .validity
                .as_ref()
                .ok_or("first validity")?
                .valid_from_output_sample_index,
            Some(33)
        );
        assert_eq!(
            second_channel
                .summary()
                .validity
                .as_ref()
                .ok_or("second validity")?
                .valid_from_output_sample_index,
            Some(0)
        );
        assert!(first_channel.summary().response_removed);
        assert!(second_channel.summary().response_removed);
        assert!(!second_channel.summary().sample_values_displayed);
        assert_ne!(
            second_channel.summary().resampler_input_value_sha256,
            second_channel.summary().output_resampled_value_sha256
        );
        assert_eq!(
            second_resampled.summary().schema_version,
            "eew.causal-resampling-component-window.summary/4"
        );
        assert!(
            second_resampled
                .summary()
                .all_available_channels_on_declared_target_grid
        );
        let statistics = resampler.statistics();
        assert_eq!(statistics.input_windows, 2);
        assert_eq!(statistics.available_records, 2);
        // Two windows of a hundred input samples each, halved by the 50 Hz
        // target.
        assert_eq!(statistics.input_samples, 200);
        assert_eq!(statistics.output_samples, 100);
        assert_eq!(statistics.tracked_streams, 1);

        let mut repeated = CausalResamplingAnalyzer::new(resampling_config()?);
        assert_eq!(repeated.process_window(&first_corrected)?, first_resampled);
        assert_eq!(
            repeated.process_window(&second_corrected)?,
            second_resampled
        );
        assert_eq!(repeated.statistics(), statistics);
        Ok(())
    }

    #[test]
    fn blockette_1001_microsecond_phase_jitter_retains_contiguous_state()
    -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_snapshot(&supported_stationxml())?;
        let first = normalized_v2_blockette_1001_record(
            &snapshot,
            3,
            8_300_000,
            93,
            (0..100).map(f64::from).collect(),
            41,
        )?;
        let second = normalized_v2_blockette_1001_record(
            &snapshot,
            4,
            8_300_000,
            94,
            (100..200).map(f64::from).collect(),
            42,
        )?;
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut correction = CausalResponseCorrectionAnalyzer::new(correction_config()?);
        let first_corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &first, 1)?;
        let second_corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &second, 2)?;
        assert_eq!(
            second_corrected.channels()[0].summary().continuity,
            ResponseCorrectionContinuity::Continuous
        );

        let corrected_inputs = [
            first_corrected.channels()[0]
                .corrected()
                .ok_or("first corrected values")?
                .values(),
            second_corrected.channels()[0]
                .corrected()
                .ok_or("second corrected values")?
                .values(),
        ];
        let design = CausalResamplingDesign::for_input_rate(resampling_config()?, 100.0)
            .map_err(|error| format!("unexpected design rejection: {error:?}"))?;
        let mut reference_history = FirHistory::new(design.coefficients().len());
        let mut expected_windows = Vec::new();
        for values in corrected_inputs {
            let mut expected = Vec::new();
            for (sample_index, value) in values.iter().copied().enumerate() {
                reference_history.push(value);
                let filtered = reference_history.filtered(design.coefficients());
                if sample_index.is_multiple_of(2) {
                    expected.push(filtered);
                }
            }
            expected_windows.push(expected);
        }

        let mut resampler = CausalResamplingAnalyzer::new(resampling_config()?);
        let first_resampled = resampler.process_window(&first_corrected)?;
        let second_resampled = resampler.process_window(&second_corrected)?;
        let first_channel = &first_resampled.channels()[0];
        let second_channel = &second_resampled.channels()[0];
        assert_eq!(
            first_channel.summary().timing_precision_basis,
            TimingPrecisionBasis::MiniSeed2Blockette1001
        );
        assert_eq!(first_channel.summary().timing_quantum_nanos, 1_000);
        assert_eq!(
            first_channel.summary().output_grid_phase_nanos,
            Some(8_393_000)
        );
        assert_eq!(
            second_channel.summary().output_grid_phase_nanos,
            Some(8_394_000)
        );
        assert_eq!(
            second_channel.summary().continuity,
            ResamplingContinuity::Continuous
        );
        assert_eq!(
            first_channel.resampled().ok_or("first output")?.values(),
            expected_windows[0]
        );
        assert_eq!(
            second_channel.resampled().ok_or("second output")?.values(),
            expected_windows[1]
        );
        assert_eq!(resampler.statistics().state_resets, 0);
        assert_eq!(resampler.statistics().tracked_streams, 1);
        Ok(())
    }

    #[test]
    fn explicit_and_input_gap_resets_restart_history_with_exact_reasons()
    -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_snapshot(&supported_stationxml())?;
        // One window each. The gap skips a whole window, because continuity is
        // measured between windows now and a shortfall inside one is incomplete
        // coverage rather than a gap.
        let first = normalized_record(&snapshot, 3, 0, (0..100).map(f64::from).collect(), 101)?;
        let second = normalized_record(&snapshot, 4, 0, (100..200).map(f64::from).collect(), 102)?;
        let after_gap =
            normalized_record(&snapshot, 6, 0, (200..300).map(f64::from).collect(), 103)?;
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut correction = CausalResponseCorrectionAnalyzer::new(correction_config()?);
        let first_corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &first, 1)?;
        let second_corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &second, 2)?;
        let gap_corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &after_gap, 3)?;
        assert!(matches!(
            gap_corrected.channels()[0].summary().continuity,
            ResponseCorrectionContinuity::Reset { ref reasons }
                if reasons == &[ResponseCorrectionResetReason::Gap {
                    duration_nanos: 1_000_000_000,
                }]
        ));

        let mut resampler = CausalResamplingAnalyzer::new(resampling_config()?);
        let _ = resampler.process_window(&first_corrected)?;
        resampler.reset()?;
        let after_explicit_reset = resampler.process_window(&second_corrected)?;
        assert_eq!(
            after_explicit_reset.channels()[0].summary().continuity,
            ResamplingContinuity::Reset {
                reasons: vec![ResamplingResetReason::ResamplerStateMissing],
            }
        );
        let explicit_validity = after_explicit_reset.channels()[0]
            .summary()
            .validity
            .as_ref()
            .ok_or("explicit-reset validity")?;
        assert_eq!(
            explicit_validity.consecutive_valid_input_samples_before_record,
            0
        );
        // Sixty-five of the window's hundred input samples are valid: the
        // correction design's settling consumes the first thirty-five.
        assert_eq!(
            explicit_validity.consecutive_valid_input_samples_after_record,
            65
        );
        // The correction design settles in fewer samples than a window holds,
        // so an explicit reset is recovered from inside the same window.
        assert_eq!(explicit_validity.valid_from_output_sample_index, Some(32));

        let after_gap = resampler.process_window(&gap_corrected)?;
        assert_eq!(
            after_gap.channels()[0].summary().continuity,
            ResamplingContinuity::Reset {
                reasons: vec![
                    ResamplingResetReason::InputCorrectionReset {
                        reasons: vec![ResponseCorrectionResetReason::Gap {
                            duration_nanos: 1_000_000_000,
                        }],
                    },
                    ResamplingResetReason::InputWindowDiscontinuity {
                        expected_window_index: 1_786_669_325,
                        observed_window_index: 1_786_669_326,
                    },
                ],
            }
        );
        let gap_validity = after_gap.channels()[0]
            .summary()
            .validity
            .as_ref()
            .ok_or("gap validity")?;
        assert_eq!(
            gap_validity.consecutive_valid_input_samples_before_record,
            0
        );
        // Same settling after the gap-driven reset: sixty-five of the window's
        // hundred input samples are valid, and validity is reached inside the
        // window rather than not at all.
        assert_eq!(
            gap_validity.consecutive_valid_input_samples_after_record,
            65
        );
        assert_eq!(gap_validity.valid_from_output_sample_index, Some(33));
        let statistics = resampler.statistics();
        assert_eq!(statistics.input_windows, 3);
        assert_eq!(statistics.available_records, 3);
        assert_eq!(statistics.state_resets, 2);
        assert_eq!(statistics.explicit_resets, 1);
        assert_eq!(statistics.tracked_streams, 1);
        Ok(())
    }

    #[test]
    fn repeated_semantic_window_is_an_explicit_reset() -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_snapshot(&supported_stationxml())?;
        let record = normalized_record(
            &snapshot,
            3,
            8_393_000,
            (0..100).map(f64::from).collect(),
            104,
        )?;
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut correction = CausalResponseCorrectionAnalyzer::new(correction_config()?);
        let corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &record, 1)?;
        let window_index = corrected
            .summary()
            .health_assessed_window
            .component_window
            .components[0]
            .processing
            .timing_basis
            .window_index;
        let mut resampler = CausalResamplingAnalyzer::new(resampling_config()?);
        let _ = resampler.process_window(&corrected)?;
        let repeated = resampler.process_window(&corrected)?;
        assert_eq!(
            repeated.channels()[0].summary().continuity,
            ResamplingContinuity::Reset {
                reasons: vec![
                    ResamplingResetReason::InputCorrectionFirstObservation,
                    ResamplingResetReason::InputWindowDiscontinuity {
                        expected_window_index: window_index + 1,
                        observed_window_index: window_index,
                    },
                ],
            }
        );
        assert_eq!(resampler.statistics().state_resets, 1);
        assert_eq!(resampler.statistics().tracked_streams, 1);
        Ok(())
    }

    #[test]
    fn correction_unavailable_clears_state_without_fallback() -> Result<(), Box<dyn Error>> {
        let supported = admitted_snapshot(&supported_stationxml())?;
        let sensitivity_only = admitted_snapshot(&sensitivity_only_stationxml())?;
        // Two complete windows, one per second. A forty-sample record covers
        // forty of a hundred window samples under ADR-0034 and never reaches
        // the resampler, so there would be no state to clear.
        let first = normalized_record(&supported, 3, 0, vec![1.0; 100], 11)?;
        let unavailable = normalized_record(&sensitivity_only, 4, 0, vec![1.0; 100], 12)?;
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut correction = CausalResponseCorrectionAnalyzer::new(correction_config()?);
        let first_corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &first, 1)?;
        let unavailable_corrected = correction_window(
            &mut assembler,
            &mut health,
            &mut correction,
            &unavailable,
            2,
        )?;
        let mut resampler = CausalResamplingAnalyzer::new(resampling_config()?);
        let _ = resampler.process_window(&first_corrected)?;
        let unavailable_resampled = resampler.process_window(&unavailable_corrected)?;
        let channel = &unavailable_resampled.channels()[0];
        assert!(channel.resampled().is_none());
        assert!(matches!(
            channel.summary().availability,
            CausalResamplingAvailability::Unavailable {
                reason: ResamplingUnavailableReason::InputCorrectionUnavailable { .. }
            }
        ));
        assert!(!channel.summary().response_removed);
        assert!(
            channel.summary().corrected_values_retained
                == input_has_corrected(&unavailable_corrected)
        );
        let statistics = resampler.statistics();
        assert_eq!(statistics.available_records, 1);
        assert_eq!(statistics.unavailable_records, 1);
        assert_eq!(statistics.state_resets, 1);
        assert_eq!(statistics.tracked_streams, 0);
        Ok(())
    }

    fn input_has_corrected(window: &CausalResponseCorrectionComponentWindow) -> bool {
        window.channels()[0].corrected().is_some()
    }

    #[test]
    fn sample_overload_is_atomic_and_counted() -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_snapshot(&supported_stationxml())?;
        let record = normalized_record(&snapshot, 3, 0, vec![1.0; 32], 21)?;
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut correction = CausalResponseCorrectionAnalyzer::new(correction_config()?);
        let corrected =
            correction_window(&mut assembler, &mut health, &mut correction, &record, 1)?;
        let config = CausalResamplingConfig::new(50, 16, 1, 16, 16)?;
        let mut resampler = CausalResamplingAnalyzer::new(config);
        assert_eq!(
            resampler.process_window(&corrected),
            Err(CausalResamplingError::InputSampleCapacityExceeded {
                actual: 32,
                maximum: 16,
            })
        );
        let statistics = resampler.statistics();
        assert_eq!(statistics.overload_rejections, 1);
        assert_eq!(statistics.input_windows, 0);
        assert_eq!(statistics.input_records, 0);
        assert_eq!(statistics.tracked_streams, 0);
        Ok(())
    }

    #[test]
    fn registered_nonzero_instrument_phases_preserve_values_and_shift_only_time()
    -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_snapshot(&supported_stationxml())?;
        let phases = [0, 8_300_000, 8_391_000, 8_393_000, 8_394_000];
        let values = (0..100).map(f64::from).collect::<Vec<_>>();
        let mut reference_values = None;
        for (case, phase) in phases.into_iter().enumerate() {
            let record = normalized_record(
                &snapshot,
                3,
                phase,
                values.clone(),
                u64::try_from(31 + case)?,
            )?;
            assert!(matches!(
                record.physical(),
                PhysicalSampleState::Available(_)
            ));
            let mut assembler = assembler()?;
            let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
            let mut correction = CausalResponseCorrectionAnalyzer::new(correction_config()?);
            let corrected =
                correction_window(&mut assembler, &mut health, &mut correction, &record, 1)?;
            let mut resampler = CausalResamplingAnalyzer::new(resampling_config()?);
            let output = resampler.process_window(&corrected)?;
            let channel = &output.channels()[0];
            let samples = channel.resampled().ok_or("nonzero-phase output")?;
            assert_eq!(samples.values().len(), 50);
            assert_eq!(
                samples
                    .output_start_utc()
                    .ok_or("output start")?
                    .unix_nanos(),
                1_786_669_323_000_000_000 + i64::from(phase)
            );
            assert_eq!(channel.summary().input_grid_phase_nanos, i64::from(phase));
            assert_eq!(
                channel.summary().output_grid_phase_nanos,
                Some(i64::from(phase))
            );
            assert_eq!(
                samples.basis().output_grid_anchor,
                "selected_component_window_timing_basis_phase"
            );
            if let Some(reference) = &reference_values {
                assert_eq!(samples.values(), reference);
            } else {
                reference_values = Some(samples.values().to_vec());
            }
            assert_eq!(resampler.statistics().tracked_streams, 1);
        }
        Ok(())
    }
}
