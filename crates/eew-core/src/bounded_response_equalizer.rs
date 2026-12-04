//! Deterministic bounded causal equalizer selected by ADR-0038.
//!
//! This module derives coefficients only from an already admitted response. It
//! has no waveform, network, clock, or provider-specific table access. The
//! resulting SOS plus FIR design is applied by `response_correction`.

use std::ops::RangeInclusive;

use eew_domain::ContentHash;
use eew_ingest::{AdmittedInstrumentResponse, AdmittedPoleZero};
use serde::Serialize;
use sha2::{Digest, Sha256};

mod pdr_fixed;
mod rpv_phase_slope_system;

pub(crate) use pdr_fixed::validate_pdr_fixed_response;
pub use pdr_fixed::{
    PdrFixedResponseCorrectionDesign, PdrResponseCoefficientError, PdrResponseCoefficients,
};

use crate::{
    CausalPassbandConfig, DigitalChainRejection, ResponseRoot, SecondOrderSectionCoefficients,
    digital_chain_profile::digital_chain_response_model,
};

pub const BOUNDED_FULL_RESPONSE_IDENTITY: &str =
    "eew-core/bounded-rational-fir-full-response-correction/1";
pub const BOUNDED_FULL_RESPONSE_COMPLETE_ANCHOR_IDENTITY: &str =
    "eew-core/bounded-rational-fir-full-response-correction/2";
pub const BOUNDED_FULL_RESPONSE_COMPENSATED_IDENTITY: &str =
    "eew-core/bounded-rational-fir-full-response-correction/3";
pub const BOUNDED_FULL_RESPONSE_NYQUIST_REGULARIZED_IDENTITY: &str =
    "eew-core/bounded-rational-fir-full-response-correction/4";
pub const BOUNDED_FULL_RESPONSE_DELAY_SEARCH_IDENTITY: &str =
    "eew-core/bounded-rational-fir-full-response-correction/5";
pub const BOUNDED_FULL_RESPONSE_REFERENCE_IDENTITY: &str =
    "scipy.signal.butter+bilinear_zpk+zpk2sos+sosfilt+lfilter/1.18.0";
pub const BOUNDED_FULL_RESPONSE_EVALUATION_IDENTITY: &str =
    "eew.bounded-full-response-dense-trapezoid-nested/1";
pub const BOUNDED_FULL_RESPONSE_EXTREMA_SEMANTICS: &str =
    "dense_uniform_sampled_estimate_with_nested_grid_delta_no_exact_continuous_extremum_claim";
pub const FULL_RESPONSE_TARGET_HIGH_PASS_ORDER: usize = 4;
pub const FULL_RESPONSE_TARGET_LOW_PASS_ORDER: usize = 4;
pub const FULL_RESPONSE_TARGET_DELAY_SAMPLES: usize = 7;
/// Registered equalization delays for generation /5, tried in order from the
/// first to the ceiling. The first is the fixed delay of generations /1
/// through /4, so a response that passes there keeps the same design. Each
/// later delay gives the causal residual one more sample to equalize a longer
/// digital filter, such as a linear-phase datalogger FIR; every accuracy, gain,
/// L1 and transient limit is unchanged. The ceiling bounds the added latency at
/// half a second for 100 Hz channels.
pub const FULL_RESPONSE_DELAY_SEARCH_SAMPLES: RangeInclusive<usize> = 7..=50;
pub const FULL_RESPONSE_DESIGN_POINTS: usize = 4_097;
pub const FULL_RESPONSE_VALIDATION_POINTS: usize = 16_385;
pub const FULL_RESPONSE_MAX_TAPS: usize = 65;
/// Bound for bounded-design generations /1 through /3; the Nyquist path is separate.
pub const FULL_RESPONSE_MAX_SOS: usize = 5;
/// Only the explicit two-origin-zero, six-zero/eleven-pole initializer uses this bound.
pub const FULL_RESPONSE_NYQUIST_REGULARIZED_MAX_SOS: usize = 7;
pub const FULL_RESPONSE_TRANSIENT_SAMPLES: usize = 262_144;
pub const FULL_RESPONSE_TRANSIENT_GUARD_SAMPLES: usize = 4_096;
pub const FULL_RESPONSE_MINIMUM_STARTUP_SECONDS: f64 = 30.0;
pub const FULL_RESPONSE_MAX_MAGNITUDE_ERROR: f64 = 0.01;
pub const FULL_RESPONSE_RMS_MAGNITUDE_ERROR: f64 = 0.005;
pub const FULL_RESPONSE_MAX_DELAY_ERROR_SECONDS: f64 = 0.0005;
pub const FULL_RESPONSE_MAX_DELAY_SPREAD_SECONDS: f64 = 0.00025;
pub const FULL_RESPONSE_MAX_RESOLUTION_MAGNITUDE_DELTA: f64 = 1.0e-6;
pub const FULL_RESPONSE_MAX_RESOLUTION_DELAY_DELTA_SECONDS: f64 = 1.0e-6;
pub const FULL_RESPONSE_MAX_FIR_GAIN: f64 = 4.0;
pub const FULL_RESPONSE_MAX_FIR_L1: f64 = 8.0;
pub const FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION: f64 = 1.0e-6;
pub const FULL_RESPONSE_MAX_TRANSIENT_GUARD_FRACTION: f64 = 1.0e-10;

const ROOT_ZERO_RELATIVE_TOLERANCE: f64 = 1.0e-12;
const ROOT_PAIR_RELATIVE_TOLERANCE: f64 = 1.0e-10;
const CHOLESKY_MINIMUM_RELATIVE_PIVOT: f64 = 9.094_947_017_729_282e-13; // 2^-40
const TAP_COUNTS: [usize; 4] = [9, 17, 33, 65];
const RIDGE_EXPONENTS: [u32; 7] = [14, 16, 18, 20, 22, 24, 26];
const FOURTH_ORDER_Q: [f64; 2] = [0.541_196_100_146_197, 1.306_562_964_876_376_6];
const FULL_RESPONSE_TARGET_DELAY_SAMPLES_F64: f64 = 7.0;

pub(crate) struct BoundedResponseDesignRequest<'a> {
    pub config: CausalPassbandConfig,
    pub sample_rate_hz: f64,
    pub sensitivity_frequency_hz: f64,
    pub response: &'a AdmittedInstrumentResponse,
    pub shaped_stage_number: u32,
    pub zeros: &'a [AdmittedPoleZero],
    pub poles: &'a [AdmittedPoleZero],
    pub normalization_factor: f64,
    pub declared_correction_seconds: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseRootKind {
    Zero,
    Pole,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "rejection", rename_all = "snake_case")]
pub enum BoundedResponseCorrectionRejection {
    UnsupportedRootCardinality {
        zero_count: usize,
        pole_count: usize,
    },
    UnsupportedRegularizedRootShape {
        zero_count: usize,
        pole_count: usize,
        origin_zero_count: usize,
    },
    InvalidRoot {
        kind: ResponseRootKind,
        index: usize,
        root: ResponseRoot,
    },
    NonConjugateRoots {
        kind: ResponseRootKind,
    },
    InvalidNormalizationResponse,
    DigitalChain {
        detail: DigitalChainRejection,
    },
    NonFiniteDerivedResponse,
    FixedPdrBoundsExceeded,
    ResolutionDidNotConverge {
        quantity: &'static str,
        check_value: f64,
        fine_value: f64,
        difference: f64,
        allowed_difference: f64,
    },
    NonRealDerivedSection,
    UnstableDerivedSection,
    SectionCapacityExceeded {
        observed: usize,
        maximum: usize,
    },
    LinearSystemNotPositiveDefinite,
    LinearSystemPivotTooSmall,
    NoRegisteredCandidate,
    TransientHorizonTooShort {
        startup_samples: usize,
        horizon_samples: usize,
    },
    TransientValidationFailed {
        tail_fraction: f64,
        maximum_tail_fraction: f64,
        guard_fraction: f64,
        maximum_guard_fraction: f64,
    },
    ArithmeticOverflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct BoundedResponseResolutionCheck {
    pub check_points: usize,
    pub fine_points: usize,
    pub maximum_magnitude_error_delta: f64,
    pub rms_magnitude_error_delta: f64,
    pub mean_delay_seconds_delta: f64,
    pub delay_spread_seconds_delta: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BoundedResponseValidation {
    pub evaluation_identity: &'static str,
    pub extrema_semantics: &'static str,
    pub design_points: usize,
    pub validation_points: usize,
    pub maximum_magnitude_error: f64,
    pub rms_magnitude_error: f64,
    pub mean_delay_seconds: f64,
    pub target_delay_seconds: f64,
    pub mean_delay_error_seconds: f64,
    pub delay_spread_seconds: f64,
    pub residual_fir_maximum_gain: f64,
    pub residual_fir_l1_norm: f64,
    pub resolution: BoundedResponseResolutionCheck,
    pub transient_horizon_samples: usize,
    pub transient_startup_samples: usize,
    pub transient_tail_mass_fraction: f64,
    pub transient_guard_samples: usize,
    pub transient_guard_mass_fraction: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BoundedFullResponseCorrectionDesign {
    pub identity: &'static str,
    pub reference_identity: &'static str,
    pub target_identity: &'static str,
    pub target_high_pass_order: usize,
    pub target_low_pass_order: usize,
    pub target_delay_samples: usize,
    pub analog_zeros: Vec<ResponseRoot>,
    pub analog_poles: Vec<ResponseRoot>,
    pub sos_sections: Vec<SecondOrderSectionCoefficients>,
    pub residual_fir_taps: Vec<f64>,
    pub selected_tap_count: usize,
    pub selected_ridge_exponent: u32,
    pub selected_ridge: f64,
    pub sos_sha256: ContentHash,
    pub residual_fir_sha256: ContentHash,
    pub coefficient_sha256: ContentHash,
    pub declared_correction_seconds: f64,
    pub equalization_delay_seconds: f64,
    pub known_residual_delay_seconds: f64,
    pub minimum_startup_samples: usize,
    pub validation: BoundedResponseValidation,
}

#[derive(Clone, Copy, Debug)]
struct Complex {
    real: f64,
    imaginary: f64,
}

impl Complex {
    const ONE: Self = Self::new(1.0, 0.0);

    const fn new(real: f64, imaginary: f64) -> Self {
        Self { real, imaginary }
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.real + other.real, self.imaginary + other.imaginary)
    }

    fn subtract(self, other: Self) -> Self {
        Self::new(self.real - other.real, self.imaginary - other.imaginary)
    }

    fn multiply(self, other: Self) -> Self {
        Self::new(
            self.real
                .mul_add(other.real, -(self.imaginary * other.imaginary)),
            self.real
                .mul_add(other.imaginary, self.imaginary * other.real),
        )
    }

    fn divide(self, denominator: Self) -> Option<Self> {
        let norm = denominator.real.mul_add(
            denominator.real,
            denominator.imaginary * denominator.imaginary,
        );
        if !norm.is_finite() || norm == 0.0 {
            return None;
        }
        let value = Self::new(
            self.real
                .mul_add(denominator.real, self.imaginary * denominator.imaginary)
                / norm,
            self.imaginary
                .mul_add(denominator.real, -(self.real * denominator.imaginary))
                / norm,
        );
        value.is_finite().then_some(value)
    }

    fn scale(self, value: f64) -> Self {
        Self::new(self.real * value, self.imaginary * value)
    }

    fn conjugate(self) -> Self {
        Self::new(self.real, -self.imaginary)
    }

    fn magnitude(self) -> f64 {
        self.real.hypot(self.imaginary)
    }

    fn phase(self) -> f64 {
        self.imaginary.atan2(self.real)
    }

    fn is_finite(self) -> bool {
        self.real.is_finite() && self.imaginary.is_finite()
    }
}

impl From<ResponseRoot> for Complex {
    fn from(value: ResponseRoot) -> Self {
        Self::new(value.real, value.imaginary)
    }
}

#[derive(Clone, Copy, Debug)]
struct RootPair {
    first: Complex,
    second: Complex,
}

impl RootPair {
    const fn repeated(root: Complex) -> Self {
        Self {
            first: root,
            second: root,
        }
    }

    fn maximum_radius(self) -> f64 {
        self.first.magnitude().max(self.second.magnitude())
    }

    fn is_origin(self) -> bool {
        self.first.real == 0.0
            && self.first.imaginary == 0.0
            && self.second.real == 0.0
            && self.second.imaginary == 0.0
    }
}

#[derive(Clone, Copy)]
struct SweepMetrics {
    maximum_magnitude_error: f64,
    rms_magnitude_error: f64,
    mean_delay_seconds: f64,
    delay_spread_seconds: f64,
    residual_fir_maximum_gain: f64,
}

struct ResponseContext<'a> {
    sample_rate_hz: f64,
    passband_low_hz: f64,
    passband_high_hz: f64,
    anchor_magnitude: f64,
    normalization_factor: f64,
    zeros: &'a [ResponseRoot],
    poles: &'a [ResponseRoot],
    digital: crate::digital_chain_profile::DigitalChainResponseModel,
    base_sections: &'a [SecondOrderSectionCoefficients],
    target_sections: &'a [SecondOrderSectionCoefficients],
}

impl ResponseContext<'_> {
    fn actual_response(&self, frequency_hz: f64) -> Option<Complex> {
        let analog = analog_response(
            self.zeros,
            self.poles,
            self.normalization_factor,
            frequency_hz,
        )?;
        let digital = self.digital.response_at(frequency_hz)?;
        let response = analog
            .multiply(Complex::new(digital.0, digital.1))
            .scale(1.0 / self.anchor_magnitude);
        response.is_finite().then_some(response)
    }

    fn base_response(&self, frequency_hz: f64) -> Option<Complex> {
        cascade_response(self.base_sections, frequency_hz, self.sample_rate_hz)
    }

    fn target_response(&self, frequency_hz: f64) -> Option<Complex> {
        cascade_response(self.target_sections, frequency_hz, self.sample_rate_hz)
    }
}

pub(crate) fn design_bounded_full_response(
    request: BoundedResponseDesignRequest<'_>,
) -> Result<BoundedFullResponseCorrectionDesign, BoundedResponseCorrectionRejection> {
    design_bounded_full_response_scoped(request, DesignGeneration::Original)
}

pub(crate) fn design_bounded_full_response_v2(
    request: BoundedResponseDesignRequest<'_>,
) -> Result<BoundedFullResponseCorrectionDesign, BoundedResponseCorrectionRejection> {
    design_bounded_full_response_scoped(request, DesignGeneration::CompleteAnchor)
}

pub(crate) fn design_bounded_full_response_v3(
    request: BoundedResponseDesignRequest<'_>,
) -> Result<BoundedFullResponseCorrectionDesign, BoundedResponseCorrectionRejection> {
    design_bounded_full_response_scoped(request, DesignGeneration::Compensated)
}

pub(crate) fn design_bounded_full_response_v4(
    request: BoundedResponseDesignRequest<'_>,
) -> Result<BoundedFullResponseCorrectionDesign, BoundedResponseCorrectionRejection> {
    design_bounded_full_response_scoped(request, DesignGeneration::NyquistRegularized)
}

pub(crate) fn design_bounded_full_response_v5(
    request: BoundedResponseDesignRequest<'_>,
) -> Result<BoundedFullResponseCorrectionDesign, BoundedResponseCorrectionRejection> {
    design_bounded_full_response_scoped(request, DesignGeneration::DelaySearch)
}

pub(crate) fn design_bounded_full_response_rpv_phase_slope(
    request: BoundedResponseDesignRequest<'_>,
) -> Result<BoundedFullResponseCorrectionDesign, BoundedResponseCorrectionRejection> {
    design_bounded_full_response_scoped(request, DesignGeneration::RpvPhaseSlope)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum DesignGeneration {
    Original,
    CompleteAnchor,
    Compensated,
    NyquistRegularized,
    RpvPhaseSlope,
    /// Compensated complete-anchor fitting over the registered delay ladder.
    DelaySearch,
}

fn design_bounded_full_response_scoped(
    request: BoundedResponseDesignRequest<'_>,
    generation: DesignGeneration,
) -> Result<BoundedFullResponseCorrectionDesign, BoundedResponseCorrectionRejection> {
    let regularized = generation == DesignGeneration::NyquistRegularized;
    let complete_anchor = generation != DesignGeneration::Original;
    let rpv_phase_slope = generation == DesignGeneration::RpvPhaseSlope;
    let compensated = rpv_phase_slope
        || matches!(
            generation,
            DesignGeneration::Compensated
                | DesignGeneration::NyquistRegularized
                | DesignGeneration::DelaySearch
        );
    let delay_search = generation == DesignGeneration::DelaySearch;
    let BoundedResponseDesignRequest {
        config,
        sample_rate_hz,
        sensitivity_frequency_hz,
        response,
        shaped_stage_number,
        zeros,
        poles,
        normalization_factor,
        declared_correction_seconds,
    } = request;
    let supported = if regularized {
        zeros.len() == 6 && poles.len() == 11
    } else {
        matches!((zeros.len(), poles.len()), (0, 4) | (2, 4) | (4, 6))
            || (complete_anchor && zeros.len() == 2 && poles.len() == 5)
    };
    if !supported {
        return Err(
            BoundedResponseCorrectionRejection::UnsupportedRootCardinality {
                zero_count: zeros.len(),
                pole_count: poles.len(),
            },
        );
    }
    let analog_zeros = canonical_roots(zeros, ResponseRootKind::Zero)?;
    let analog_poles = canonical_roots(poles, ResponseRootKind::Pole)?;
    let target_sections = fourth_order_target(config, sample_rate_hz)?;
    let mut base_sections = if regularized && analog_poles.len() == 11 {
        nyquist_regularized_rational_base(
            &analog_zeros,
            &analog_poles,
            &target_sections,
            sample_rate_hz,
        )?
    } else if complete_anchor && analog_poles.len() == 5 {
        odd_rational_base(
            &analog_zeros,
            &analog_poles,
            &target_sections,
            sample_rate_hz,
        )?
    } else {
        let zero_pairs = pair_roots(&analog_zeros, ResponseRootKind::Zero)?;
        let pole_pairs = pair_roots(&analog_poles, ResponseRootKind::Pole)?;
        let mut high_pass_zero_pairs = vec![
            RootPair::repeated(Complex::new(1.0, 0.0)),
            RootPair::repeated(Complex::new(1.0, 0.0)),
        ];
        let mut low_pass_zero_pairs = vec![
            RootPair::repeated(Complex::new(-1.0, 0.0)),
            RootPair::repeated(Complex::new(-1.0, 0.0)),
        ];
        let mut correction_pole_pairs = target_sections
            .iter()
            .map(|section| denominator_root_pair(*section))
            .collect::<Result<Vec<_>, _>>()?;
        let mut correction_zero_pairs = Vec::new();
        for pair in pole_pairs {
            correction_zero_pairs.push(map_pair_bilinear(pair, sample_rate_hz)?);
        }
        for pair in zero_pairs {
            if pair.is_origin() {
                high_pass_zero_pairs.pop().ok_or(
                    BoundedResponseCorrectionRejection::UnsupportedRootCardinality {
                        zero_count: zeros.len(),
                        pole_count: poles.len(),
                    },
                )?;
            } else {
                correction_pole_pairs.push(map_pair_bilinear(pair, sample_rate_hz)?);
            }
        }
        let degree_fill = poles.len().checked_sub(zeros.len()).ok_or(
            BoundedResponseCorrectionRejection::UnsupportedRootCardinality {
                zero_count: zeros.len(),
                pole_count: poles.len(),
            },
        )?;
        if degree_fill % 2 != 0 {
            return Err(
                BoundedResponseCorrectionRejection::UnsupportedRootCardinality {
                    zero_count: zeros.len(),
                    pole_count: poles.len(),
                },
            );
        }
        for _ in 0..degree_fill / 2 {
            low_pass_zero_pairs.pop().ok_or(
                BoundedResponseCorrectionRejection::UnsupportedRootCardinality {
                    zero_count: zeros.len(),
                    pole_count: poles.len(),
                },
            )?;
        }
        correction_zero_pairs.extend(high_pass_zero_pairs);
        correction_zero_pairs.extend(low_pass_zero_pairs);
        if correction_zero_pairs.len() != correction_pole_pairs.len() {
            return Err(
                BoundedResponseCorrectionRejection::UnsupportedRootCardinality {
                    zero_count: zeros.len(),
                    pole_count: poles.len(),
                },
            );
        }
        if correction_pole_pairs.len() > FULL_RESPONSE_MAX_SOS {
            return Err(
                BoundedResponseCorrectionRejection::SectionCapacityExceeded {
                    observed: correction_pole_pairs.len(),
                    maximum: FULL_RESPONSE_MAX_SOS,
                },
            );
        }
        pair_into_sections(correction_zero_pairs, correction_pole_pairs)?
    };
    let digital = digital_chain_response_model(response, shaped_stage_number, sample_rate_hz)
        .map_err(|detail| BoundedResponseCorrectionRejection::DigitalChain { detail })?;
    let anchor_analog = analog_response(
        &analog_zeros,
        &analog_poles,
        normalization_factor,
        sensitivity_frequency_hz,
    )
    .ok_or(BoundedResponseCorrectionRejection::InvalidNormalizationResponse)?;
    let anchor_digital = digital
        .response_at(sensitivity_frequency_hz)
        .map(|value| Complex::new(value.0, value.1))
        .ok_or(BoundedResponseCorrectionRejection::InvalidNormalizationResponse)?;
    let anchor_magnitude = anchor_analog.multiply(anchor_digital).magnitude();
    if !anchor_magnitude.is_finite() || anchor_magnitude <= f64::MIN_POSITIVE {
        return Err(BoundedResponseCorrectionRejection::InvalidNormalizationResponse);
    }
    let base_anchor = cascade_response(&base_sections, sensitivity_frequency_hz, sample_rate_hz)
        .ok_or(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse)?;
    let target_anchor =
        cascade_response(&target_sections, sensitivity_frequency_hz, sample_rate_hz)
            .ok_or(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse)?;
    let scale = target_anchor.magnitude() / base_anchor.magnitude();
    if !scale.is_finite() || scale <= 0.0 {
        return Err(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse);
    }
    base_sections[0].b0 *= scale;
    base_sections[0].b1 *= scale;
    base_sections[0].b2 *= scale;
    let context = ResponseContext {
        sample_rate_hz,
        passband_low_hz: config.high_pass_hz(),
        passband_high_hz: config.low_pass_hz(),
        anchor_magnitude,
        normalization_factor,
        zeros: &analog_zeros,
        poles: &analog_poles,
        digital,
        base_sections: &base_sections,
        target_sections: &target_sections,
    };
    let (tap_counts, ridge_exponents): (&[usize], &[u32]) = if rpv_phase_slope {
        (&[33], &[24])
    } else {
        (&TAP_COUNTS, &RIDGE_EXPONENTS)
    };
    let delays = if delay_search {
        FULL_RESPONSE_DELAY_SEARCH_SAMPLES
    } else {
        FULL_RESPONSE_TARGET_DELAY_SAMPLES..=FULL_RESPONSE_TARGET_DELAY_SAMPLES
    };
    let design_grid = SweepGrid::new(&context, FULL_RESPONSE_DESIGN_POINTS);
    let validation_grid = SweepGrid::new(&context, FULL_RESPONSE_VALIDATION_POINTS);
    let mut selected = None;
    'delays: for target_delay_samples in delays {
        let target_delay = bounded_index_as_f64(target_delay_samples);
        let (gram, vector) = if rpv_phase_slope {
            rpv_phase_slope_system::build_phase_slope_system(&context, &design_grid)?
        } else {
            build_normal_system(&context, &design_grid, compensated, target_delay)?
        };
        let target_delay_seconds = target_delay / sample_rate_hz;
        for &tap_count in tap_counts {
            for &ridge_exponent in ridge_exponents {
                let ridge = 2.0_f64.powi(-i32::try_from(ridge_exponent).unwrap_or(i32::MAX));
                let taps = match solve_candidate(&gram, &vector, tap_count, ridge) {
                    Ok(value) => value,
                    Err(
                        BoundedResponseCorrectionRejection::LinearSystemNotPositiveDefinite
                        | BoundedResponseCorrectionRejection::LinearSystemPivotTooSmall,
                    ) => continue,
                    Err(error) => return Err(error),
                };
                let check = evaluate_sweep_on(&context, &design_grid, &taps)?;
                let fine = evaluate_sweep_on(&context, &validation_grid, &taps)?;
                let resolution = match resolution_check(check, fine) {
                    Ok(value) => value,
                    Err(BoundedResponseCorrectionRejection::ResolutionDidNotConverge {
                        ..
                    }) => {
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let l1 = taps.iter().map(|value| value.abs()).sum::<f64>();
                if passes_sweep_limits(
                    fine,
                    resolution,
                    (fine.mean_delay_seconds - target_delay_seconds).abs(),
                    l1,
                ) {
                    selected = Some((
                        target_delay_samples,
                        taps,
                        ridge_exponent,
                        ridge,
                        fine,
                        resolution,
                        l1,
                    ));
                    break 'delays;
                }
            }
        }
    }
    let Some((
        target_delay_samples,
        residual_fir_taps,
        selected_ridge_exponent,
        selected_ridge,
        fine,
        resolution,
        residual_fir_l1_norm,
    )) = selected
    else {
        return Err(BoundedResponseCorrectionRejection::NoRegisteredCandidate);
    };
    let minimum_startup_samples =
        seconds_to_samples(FULL_RESPONSE_MINIMUM_STARTUP_SECONDS, sample_rate_hz)?
            .max(residual_fir_taps.len().saturating_sub(1));
    let requested_startup_samples =
        crate::causal_filter::duration_samples(config.warmup_duration_nanos(), sample_rate_hz)
            .map_err(|_| BoundedResponseCorrectionRejection::ArithmeticOverflow)?;
    let (startup_samples, tail_fraction, guard_fraction) = validate_transient(
        &base_sections,
        &residual_fir_taps,
        minimum_startup_samples,
        requested_startup_samples,
    )?;
    let sos_sha256 = section_hash(&base_sections);
    let residual_fir_sha256 = tap_hash(&residual_fir_taps);
    let coefficient_sha256 = combined_hash(sos_sha256, residual_fir_sha256);
    let equalization_delay_seconds = bounded_index_as_f64(target_delay_samples) / sample_rate_hz;
    let known_residual_delay_seconds = equalization_delay_seconds - declared_correction_seconds;
    if !known_residual_delay_seconds.is_finite() {
        return Err(BoundedResponseCorrectionRejection::ArithmeticOverflow);
    }
    Ok(BoundedFullResponseCorrectionDesign {
        identity: if rpv_phase_slope {
            "eew-core/rpv-phase-slope-development-fit/1"
        } else if delay_search {
            BOUNDED_FULL_RESPONSE_DELAY_SEARCH_IDENTITY
        } else if regularized {
            BOUNDED_FULL_RESPONSE_NYQUIST_REGULARIZED_IDENTITY
        } else if compensated {
            BOUNDED_FULL_RESPONSE_COMPENSATED_IDENTITY
        } else if complete_anchor {
            BOUNDED_FULL_RESPONSE_COMPLETE_ANCHOR_IDENTITY
        } else {
            BOUNDED_FULL_RESPONSE_IDENTITY
        },
        reference_identity: BOUNDED_FULL_RESPONSE_REFERENCE_IDENTITY,
        target_identity: "digital-butterworth-highpass4+lowpass4/1",
        target_high_pass_order: FULL_RESPONSE_TARGET_HIGH_PASS_ORDER,
        target_low_pass_order: FULL_RESPONSE_TARGET_LOW_PASS_ORDER,
        target_delay_samples,
        analog_zeros,
        analog_poles,
        sos_sections: base_sections,
        selected_tap_count: residual_fir_taps.len(),
        residual_fir_taps,
        selected_ridge_exponent,
        selected_ridge,
        sos_sha256,
        residual_fir_sha256,
        coefficient_sha256,
        declared_correction_seconds,
        equalization_delay_seconds,
        known_residual_delay_seconds,
        minimum_startup_samples: startup_samples,
        validation: BoundedResponseValidation {
            evaluation_identity: BOUNDED_FULL_RESPONSE_EVALUATION_IDENTITY,
            extrema_semantics: BOUNDED_FULL_RESPONSE_EXTREMA_SEMANTICS,
            design_points: FULL_RESPONSE_DESIGN_POINTS,
            validation_points: FULL_RESPONSE_VALIDATION_POINTS,
            maximum_magnitude_error: fine.maximum_magnitude_error,
            rms_magnitude_error: fine.rms_magnitude_error,
            mean_delay_seconds: fine.mean_delay_seconds,
            target_delay_seconds: equalization_delay_seconds,
            mean_delay_error_seconds: (fine.mean_delay_seconds - equalization_delay_seconds).abs(),
            delay_spread_seconds: fine.delay_spread_seconds,
            residual_fir_maximum_gain: fine.residual_fir_maximum_gain,
            residual_fir_l1_norm,
            resolution,
            transient_horizon_samples: FULL_RESPONSE_TRANSIENT_SAMPLES,
            transient_startup_samples: startup_samples,
            transient_tail_mass_fraction: tail_fraction,
            transient_guard_samples: FULL_RESPONSE_TRANSIENT_GUARD_SAMPLES,
            transient_guard_mass_fraction: guard_fraction,
        },
    })
}

/// Initialize `target / Tustin(sensor) * (1 + z^-1) / 2` for relative degree five.
/// The averager cancels the one Nyquist pole that the HP4/LP4 target cannot
/// cancel. Its pole at z=0 is retained; omitting it would advance the response.
/// The fitted target and direct analog/digital evidence response are unchanged.
/// The positive sensitivity-anchor normalization supplies the constant scale.
fn nyquist_regularized_rational_base(
    zeros: &[ResponseRoot],
    poles: &[ResponseRoot],
    target: &[SecondOrderSectionCoefficients],
    sample_rate_hz: f64,
) -> Result<Vec<SecondOrderSectionCoefficients>, BoundedResponseCorrectionRejection> {
    let origin_zero_count = zeros
        .iter()
        .filter(|root| root.real == 0.0 && root.imaginary == 0.0)
        .count();
    if zeros.len() != 6 || poles.len() != 11 || origin_zero_count != 2 {
        return Err(
            BoundedResponseCorrectionRejection::UnsupportedRegularizedRootShape {
                zero_count: zeros.len(),
                pole_count: poles.len(),
                origin_zero_count,
            },
        );
    }
    pair_roots(zeros, ResponseRootKind::Zero)?;
    let singleton = poles.iter().position(|root| root.imaginary == 0.0).ok_or(
        BoundedResponseCorrectionRejection::NonConjugateRoots {
            kind: ResponseRootKind::Pole,
        },
    )?;
    let paired_poles = poles
        .iter()
        .enumerate()
        .filter_map(|(index, root)| (index != singleton).then_some(*root))
        .collect::<Vec<_>>();
    pair_roots(&paired_poles, ResponseRootKind::Pole)?;
    // Both exact origin poles cancel two target +1 zeros. Four target -1 zeros
    // and the averager's -1 zero cancel all five sensor degree-fill poles.
    let mut numerator = poles
        .iter()
        .map(|root| {
            bilinear_root(Complex::from(*root), sample_rate_hz).map(|mapped| ResponseRoot {
                real: mapped.real,
                imaginary: mapped.imaginary,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    numerator.extend(
        [ResponseRoot {
            real: 1.0,
            imaginary: 0.0,
        }; 2],
    );
    let mut denominator = Vec::new();
    for section in target {
        let pair = denominator_root_pair(*section)?;
        denominator.extend([pair.first, pair.second].map(|root| ResponseRoot {
            real: root.real,
            imaginary: root.imaginary,
        }));
    }
    for zero in zeros
        .iter()
        .filter(|root| root.real != 0.0 || root.imaginary != 0.0)
    {
        let mapped = bilinear_root(Complex::from(*zero), sample_rate_hz)?;
        denominator.push(ResponseRoot {
            real: mapped.real,
            imaginary: mapped.imaginary,
        });
    }
    denominator.push(ResponseRoot {
        real: 0.0,
        imaginary: 0.0,
    });
    // The balanced polynomial has thirteen roots on each side. Exact z/z
    // padding allows the existing even pairing code to represent its first-
    // order section without changing the transfer or adding/removing delay.
    for roots in [&mut numerator, &mut denominator] {
        roots.push(ResponseRoot {
            real: 0.0,
            imaginary: 0.0,
        });
        roots.sort_by(|left, right| {
            left.real
                .total_cmp(&right.real)
                .then_with(|| left.imaginary.total_cmp(&right.imaginary))
        });
    }
    let numerator = pair_roots(&numerator, ResponseRootKind::Zero)?;
    let denominator = pair_roots(&denominator, ResponseRootKind::Pole)?;
    if numerator.len() != denominator.len()
        || denominator.len() > FULL_RESPONSE_NYQUIST_REGULARIZED_MAX_SOS
    {
        return Err(
            BoundedResponseCorrectionRejection::SectionCapacityExceeded {
                observed: denominator.len(),
                maximum: FULL_RESPONSE_NYQUIST_REGULARIZED_MAX_SOS,
            },
        );
    }
    pair_into_sections(numerator, denominator)
}

/// Complete the proper target/inverse polynomial before pairing odd roots.
/// A real sensor pole pairs with an uncancelled target zero; no dummy root,
/// approximate cancellation, root reflection or changed target is introduced.
fn odd_rational_base(
    zeros: &[ResponseRoot],
    poles: &[ResponseRoot],
    target: &[SecondOrderSectionCoefficients],
    sample_rate_hz: f64,
) -> Result<Vec<SecondOrderSectionCoefficients>, BoundedResponseCorrectionRejection> {
    pair_roots(zeros, ResponseRootKind::Zero)?;
    let singleton = poles.iter().position(|root| root.imaginary == 0.0).ok_or(
        BoundedResponseCorrectionRejection::NonConjugateRoots {
            kind: ResponseRootKind::Pole,
        },
    )?;
    let paired_poles = poles
        .iter()
        .enumerate()
        .filter_map(|(index, root)| (index != singleton).then_some(*root))
        .collect::<Vec<_>>();
    pair_roots(&paired_poles, ResponseRootKind::Pole)?;
    let mut high_pass_zeros = vec![
        ResponseRoot {
            real: 1.0,
            imaginary: 0.0
        };
        FULL_RESPONSE_TARGET_HIGH_PASS_ORDER
    ];
    let mut low_pass_zeros = vec![
        ResponseRoot {
            real: -1.0,
            imaginary: 0.0
        };
        FULL_RESPONSE_TARGET_LOW_PASS_ORDER
    ];
    let mut numerator = poles
        .iter()
        .map(|root| {
            bilinear_root(Complex::from(*root), sample_rate_hz).map(|mapped| ResponseRoot {
                real: mapped.real,
                imaginary: mapped.imaginary,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut denominator = Vec::new();
    for section in target {
        let pair = denominator_root_pair(*section)?;
        for root in [pair.first, pair.second] {
            denominator.push(ResponseRoot {
                real: root.real,
                imaginary: root.imaginary,
            });
        }
    }
    for zero in zeros {
        if zero.real == 0.0 && zero.imaginary == 0.0 {
            high_pass_zeros.pop().ok_or(
                BoundedResponseCorrectionRejection::UnsupportedRootCardinality {
                    zero_count: zeros.len(),
                    pole_count: poles.len(),
                },
            )?;
        } else {
            let mapped = bilinear_root(Complex::from(*zero), sample_rate_hz)?;
            denominator.push(ResponseRoot {
                real: mapped.real,
                imaginary: mapped.imaginary,
            });
        }
    }
    let degree_fill = poles
        .len()
        .checked_sub(zeros.len())
        .ok_or(BoundedResponseCorrectionRejection::ArithmeticOverflow)?;
    for _ in 0..degree_fill {
        low_pass_zeros.pop().ok_or(
            BoundedResponseCorrectionRejection::UnsupportedRootCardinality {
                zero_count: zeros.len(),
                pole_count: poles.len(),
            },
        )?;
    }
    numerator.extend(high_pass_zeros);
    numerator.extend(low_pass_zeros);
    if numerator.len() != denominator.len() || numerator.len() % 2 != 0 {
        return Err(BoundedResponseCorrectionRejection::NonRealDerivedSection);
    }
    for roots in [&mut numerator, &mut denominator] {
        roots.sort_by(|left, right| {
            left.real
                .total_cmp(&right.real)
                .then_with(|| left.imaginary.total_cmp(&right.imaginary))
        });
    }
    let zeros = pair_roots(&numerator, ResponseRootKind::Zero)?;
    let poles = pair_roots(&denominator, ResponseRootKind::Pole)?;
    if poles.len() > FULL_RESPONSE_MAX_SOS {
        return Err(
            BoundedResponseCorrectionRejection::SectionCapacityExceeded {
                observed: poles.len(),
                maximum: FULL_RESPONSE_MAX_SOS,
            },
        );
    }
    pair_into_sections(zeros, poles)
}

fn canonical_roots(
    roots: &[AdmittedPoleZero],
    kind: ResponseRootKind,
) -> Result<Vec<ResponseRoot>, BoundedResponseCorrectionRejection> {
    let mut output = Vec::with_capacity(roots.len());
    for (index, root) in roots.iter().enumerate() {
        let magnitude = root.real().hypot(root.imaginary());
        let tolerance = ROOT_ZERO_RELATIVE_TOLERANCE * magnitude.max(1.0);
        let real = if root.real().abs() <= tolerance {
            0.0
        } else {
            root.real()
        };
        let imaginary = if root.imaginary().abs() <= tolerance {
            0.0
        } else {
            root.imaginary()
        };
        let value = ResponseRoot { real, imaginary };
        let invalid = !real.is_finite()
            || !imaginary.is_finite()
            || match kind {
                ResponseRootKind::Pole => real >= 0.0,
                ResponseRootKind::Zero => real > 0.0 || (real == 0.0 && imaginary != 0.0),
            };
        if invalid {
            return Err(BoundedResponseCorrectionRejection::InvalidRoot {
                kind,
                index,
                root: value,
            });
        }
        output.push(value);
    }
    output.sort_by(|left, right| {
        left.real
            .total_cmp(&right.real)
            .then_with(|| left.imaginary.total_cmp(&right.imaginary))
    });
    Ok(output)
}

fn pair_roots(
    roots: &[ResponseRoot],
    kind: ResponseRootKind,
) -> Result<Vec<RootPair>, BoundedResponseCorrectionRejection> {
    let mut used = vec![false; roots.len()];
    let mut pairs = Vec::with_capacity(roots.len() / 2);
    for index in 0..roots.len() {
        if used[index] {
            continue;
        }
        let root = roots[index];
        if root.imaginary == 0.0 {
            let Some(partner) = ((index + 1)..roots.len())
                .find(|candidate| !used[*candidate] && roots[*candidate].imaginary == 0.0)
            else {
                return Err(BoundedResponseCorrectionRejection::NonConjugateRoots { kind });
            };
            used[index] = true;
            used[partner] = true;
            pairs.push(RootPair {
                first: Complex::from(root),
                second: Complex::from(roots[partner]),
            });
            continue;
        }
        let Some(partner) = ((index + 1)..roots.len()).find(|candidate| {
            !used[*candidate]
                && approximately_equal(roots[*candidate].real, root.real)
                && approximately_equal(roots[*candidate].imaginary, -root.imaginary)
        }) else {
            return Err(BoundedResponseCorrectionRejection::NonConjugateRoots { kind });
        };
        used[index] = true;
        used[partner] = true;
        let average_real = (root.real + roots[partner].real) / 2.0;
        let average_imaginary = (root.imaginary.abs() + roots[partner].imaginary.abs()) / 2.0;
        pairs.push(RootPair {
            first: Complex::new(average_real, average_imaginary),
            second: Complex::new(average_real, -average_imaginary),
        });
    }
    pairs.sort_by(|left, right| {
        left.first
            .real
            .total_cmp(&right.first.real)
            .then_with(|| left.first.imaginary.total_cmp(&right.first.imaginary))
            .then_with(|| left.second.real.total_cmp(&right.second.real))
    });
    Ok(pairs)
}

fn approximately_equal(left: f64, right: f64) -> bool {
    (left - right).abs() <= ROOT_PAIR_RELATIVE_TOLERANCE * left.abs().max(right.abs()).max(1.0)
}

fn map_pair_bilinear(
    pair: RootPair,
    sample_rate_hz: f64,
) -> Result<RootPair, BoundedResponseCorrectionRejection> {
    Ok(RootPair {
        first: bilinear_root(pair.first, sample_rate_hz)?,
        second: bilinear_root(pair.second, sample_rate_hz)?,
    })
}

fn bilinear_root(
    root: Complex,
    sample_rate_hz: f64,
) -> Result<Complex, BoundedResponseCorrectionRejection> {
    let scale = 2.0 * sample_rate_hz;
    Complex::new(scale + root.real, root.imaginary)
        .divide(Complex::new(scale - root.real, -root.imaginary))
        .ok_or(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse)
}

fn fourth_order_target(
    config: CausalPassbandConfig,
    sample_rate_hz: f64,
) -> Result<Vec<SecondOrderSectionCoefficients>, BoundedResponseCorrectionRejection> {
    let mut sections = Vec::with_capacity(4);
    for q in FOURTH_ORDER_Q {
        sections.push(design_section(
            config.high_pass_hz(),
            sample_rate_hz,
            q,
            true,
        )?);
    }
    for q in FOURTH_ORDER_Q {
        sections.push(design_section(
            config.low_pass_hz(),
            sample_rate_hz,
            q,
            false,
        )?);
    }
    Ok(sections)
}

fn design_section(
    cutoff_hz: f64,
    sample_rate_hz: f64,
    q: f64,
    high_pass: bool,
) -> Result<SecondOrderSectionCoefficients, BoundedResponseCorrectionRejection> {
    let omega = std::f64::consts::TAU * cutoff_hz / sample_rate_hz;
    let (sine, cosine) = omega.sin_cos();
    let alpha = sine / (2.0 * q);
    let inverse_a0 = 1.0 / (1.0 + alpha);
    let (b0, b1, b2) = if high_pass {
        let base = (1.0 + cosine) / 2.0;
        (base, -(1.0 + cosine), base)
    } else {
        let base = (1.0 - cosine) / 2.0;
        (base, 1.0 - cosine, base)
    };
    let section = SecondOrderSectionCoefficients {
        b0: b0 * inverse_a0,
        b1: b1 * inverse_a0,
        b2: b2 * inverse_a0,
        a0: 1.0,
        a1: -2.0 * cosine * inverse_a0,
        a2: (1.0 - alpha) * inverse_a0,
    };
    validate_section(section)?;
    Ok(section)
}

fn denominator_root_pair(
    section: SecondOrderSectionCoefficients,
) -> Result<RootPair, BoundedResponseCorrectionRejection> {
    quadratic_roots(1.0, section.a1, section.a2)
}

fn quadratic_roots(a: f64, b: f64, c: f64) -> Result<RootPair, BoundedResponseCorrectionRejection> {
    let discriminant = b.mul_add(b, -4.0 * a * c);
    if !discriminant.is_finite() || a == 0.0 {
        return Err(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse);
    }
    if discriminant >= 0.0 {
        let root = discriminant.sqrt();
        Ok(RootPair {
            first: Complex::new((-b + root) / (2.0 * a), 0.0),
            second: Complex::new((-b - root) / (2.0 * a), 0.0),
        })
    } else {
        let imaginary = (-discriminant).sqrt() / (2.0 * a.abs());
        let real = -b / (2.0 * a);
        Ok(RootPair {
            first: Complex::new(real, imaginary),
            second: Complex::new(real, -imaginary),
        })
    }
}

fn pair_into_sections(
    mut zeros: Vec<RootPair>,
    mut poles: Vec<RootPair>,
) -> Result<Vec<SecondOrderSectionCoefficients>, BoundedResponseCorrectionRejection> {
    poles.sort_by(|left, right| {
        right
            .maximum_radius()
            .total_cmp(&left.maximum_radius())
            .then_with(|| left.first.real.total_cmp(&right.first.real))
            .then_with(|| left.first.imaginary.total_cmp(&right.first.imaginary))
    });
    let mut sections = Vec::with_capacity(poles.len());
    for pole_pair in poles {
        let (index, _) = zeros
            .iter()
            .enumerate()
            .map(|(index, pair)| (index, pair_distance(*pair, pole_pair)))
            .min_by(|left, right| {
                left.1
                    .total_cmp(&right.1)
                    .then_with(|| left.0.cmp(&right.0))
            })
            .ok_or(BoundedResponseCorrectionRejection::NonRealDerivedSection)?;
        let zero_pair = zeros.remove(index);
        let zero_sum = zero_pair.first.add(zero_pair.second);
        let zero_product = zero_pair.first.multiply(zero_pair.second);
        let pole_sum = pole_pair.first.add(pole_pair.second);
        let pole_product = pole_pair.first.multiply(pole_pair.second);
        for value in [zero_sum, zero_product, pole_sum, pole_product] {
            if !approximately_real(value) {
                return Err(BoundedResponseCorrectionRejection::NonRealDerivedSection);
            }
        }
        let section = SecondOrderSectionCoefficients {
            b0: 1.0,
            b1: -zero_sum.real,
            b2: zero_product.real,
            a0: 1.0,
            a1: -pole_sum.real,
            a2: pole_product.real,
        };
        validate_section(section)?;
        sections.push(section);
    }
    Ok(sections)
}

fn pair_distance(left: RootPair, right: RootPair) -> f64 {
    let direct = left.first.subtract(right.first).magnitude()
        + left.second.subtract(right.second).magnitude();
    let crossed = left.first.subtract(right.second).magnitude()
        + left.second.subtract(right.first).magnitude();
    direct.min(crossed)
}

fn approximately_real(value: Complex) -> bool {
    value.imaginary.abs() <= ROOT_PAIR_RELATIVE_TOLERANCE * value.real.abs().max(1.0)
}

fn validate_section(
    section: SecondOrderSectionCoefficients,
) -> Result<(), BoundedResponseCorrectionRejection> {
    if !section.as_sos_row().into_iter().all(f64::is_finite) {
        return Err(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse);
    }
    if section.a0.to_bits() != 1.0_f64.to_bits()
        || section.a2.abs() >= 1.0
        || 1.0 + section.a1 + section.a2 <= 0.0
        || 1.0 - section.a1 + section.a2 <= 0.0
    {
        return Err(BoundedResponseCorrectionRejection::UnstableDerivedSection);
    }
    Ok(())
}

fn analog_response(
    zeros: &[ResponseRoot],
    poles: &[ResponseRoot],
    normalization_factor: f64,
    frequency_hz: f64,
) -> Option<Complex> {
    let s = Complex::new(0.0, std::f64::consts::TAU * frequency_hz);
    let mut response = Complex::new(normalization_factor, 0.0);
    for zero in zeros {
        response = response.multiply(s.subtract(Complex::from(*zero)));
    }
    for pole in poles {
        response = response.divide(s.subtract(Complex::from(*pole)))?;
    }
    response.is_finite().then_some(response)
}

pub(crate) struct InstrumentResponseGridRequest<'a> {
    pub response: &'a AdmittedInstrumentResponse,
    pub shaped_stage_number: u32,
    pub sample_rate_hz: f64,
    pub anchor_frequency_hz: f64,
    pub normalization_factor: f64,
    pub zeros: &'a [ResponseRoot],
    pub poles: &'a [ResponseRoot],
}

pub(crate) fn normalized_instrument_response_grid(
    request: InstrumentResponseGridRequest<'_>,
    frequencies_hz: &[f64],
) -> Result<Vec<(f64, f64)>, BoundedResponseCorrectionRejection> {
    let digital = digital_chain_response_model(
        request.response,
        request.shaped_stage_number,
        request.sample_rate_hz,
    )
    .map_err(|detail| BoundedResponseCorrectionRejection::DigitalChain { detail })?;
    let anchor_analog = analog_response(
        request.zeros,
        request.poles,
        request.normalization_factor,
        request.anchor_frequency_hz,
    )
    .ok_or(BoundedResponseCorrectionRejection::InvalidNormalizationResponse)?;
    let anchor_digital = digital
        .response_at(request.anchor_frequency_hz)
        .map(|value| Complex::new(value.0, value.1))
        .ok_or(BoundedResponseCorrectionRejection::InvalidNormalizationResponse)?;
    let anchor_magnitude = anchor_analog.multiply(anchor_digital).magnitude();
    if !anchor_magnitude.is_finite() || anchor_magnitude <= f64::MIN_POSITIVE {
        return Err(BoundedResponseCorrectionRejection::InvalidNormalizationResponse);
    }
    frequencies_hz
        .iter()
        .copied()
        .map(|frequency_hz| {
            if !frequency_hz.is_finite()
                || frequency_hz < 0.0
                || frequency_hz > request.sample_rate_hz / 2.0
            {
                return Err(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse);
            }
            let analog = analog_response(
                request.zeros,
                request.poles,
                request.normalization_factor,
                frequency_hz,
            )
            .ok_or(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse)?;
            let digital = digital
                .response_at(frequency_hz)
                .map(|value| Complex::new(value.0, value.1))
                .ok_or(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse)?;
            let normalized = analog.multiply(digital).scale(1.0 / anchor_magnitude);
            normalized
                .is_finite()
                .then_some((normalized.real, normalized.imaginary))
                .ok_or(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse)
        })
        .collect()
}

fn cascade_response(
    sections: &[SecondOrderSectionCoefficients],
    frequency_hz: f64,
    sample_rate_hz: f64,
) -> Option<Complex> {
    let omega = std::f64::consts::TAU * frequency_hz / sample_rate_hz;
    let z1 = Complex::new(omega.cos(), -omega.sin());
    let z2 = z1.multiply(z1);
    let mut response = Complex::ONE;
    for section in sections {
        let numerator = Complex::new(section.b0, 0.0)
            .add(z1.scale(section.b1))
            .add(z2.scale(section.b2));
        let denominator = Complex::new(section.a0, 0.0)
            .add(z1.scale(section.a1))
            .add(z2.scale(section.a2));
        response = response.multiply(numerator.divide(denominator)?);
    }
    response.is_finite().then_some(response)
}

fn fir_response(taps: &[f64], frequency_hz: f64, sample_rate_hz: f64) -> Option<Complex> {
    let omega = std::f64::consts::TAU * frequency_hz / sample_rate_hz;
    let mut response = Complex::new(0.0, 0.0);
    for (index, tap) in taps.iter().enumerate() {
        let angle = -omega * bounded_index_as_f64(index);
        let (sine, cosine) = angle.sin_cos();
        response = response.add(Complex::new(*tap * cosine, *tap * sine));
    }
    response.is_finite().then_some(response)
}

fn frequency_at(low: f64, high: f64, point: usize, points: usize) -> f64 {
    if point + 1 == points {
        high
    } else {
        (high - low).mul_add(
            bounded_index_as_f64(point) / bounded_index_as_f64(points - 1),
            low,
        )
    }
}

const GRAM_ZERO_LAG: usize = FULL_RESPONSE_MAX_TAPS - 1;
const GRAM_DIAGONAL_COUNT: usize = 2 * GRAM_ZERO_LAG + 1;

// Each matrix entry depends on row minus column. Accumulate each signed lag
// in the original frequency order, including its own compensation residual.
fn accumulate_gram_diagonals(
    diagonals: &mut [f64; GRAM_DIAGONAL_COUNT],
    errors: &mut [f64; GRAM_DIAGONAL_COUNT],
    omega: f64,
    magnitude_squared: f64,
    compensated: bool,
) {
    for (index, value) in diagonals.iter_mut().enumerate() {
        let lag = bounded_index_as_f64(index) - bounded_index_as_f64(GRAM_ZERO_LAG);
        let term = magnitude_squared * (omega * lag).cos();
        if compensated {
            compensated_add(value, &mut errors[index], term);
        } else {
            *value += term;
        }
    }
}

fn expand_gram_diagonals(diagonals: &[f64; GRAM_DIAGONAL_COUNT]) -> Vec<f64> {
    let mut matrix = Vec::with_capacity(FULL_RESPONSE_MAX_TAPS * FULL_RESPONSE_MAX_TAPS);
    for row in 0..FULL_RESPONSE_MAX_TAPS {
        for column in 0..FULL_RESPONSE_MAX_TAPS {
            matrix.push(diagonals[GRAM_ZERO_LAG + row - column]);
        }
    }
    matrix
}

fn build_normal_system(
    context: &ResponseContext<'_>,
    grid: &SweepGrid,
    compensated: bool,
    target_delay_samples: f64,
) -> Result<(Vec<f64>, Vec<f64>), BoundedResponseCorrectionRejection> {
    debug_assert_eq!(grid.frequencies.len(), FULL_RESPONSE_DESIGN_POINTS);
    let mut diagonals = [0.0_f64; GRAM_DIAGONAL_COUNT];
    let mut vector = vec![0.0_f64; FULL_RESPONSE_MAX_TAPS];
    let mut diagonal_errors = [0.0_f64; GRAM_DIAGONAL_COUNT];
    let mut vector_errors = vec![0.0_f64; vector.len()];
    for point in 0..FULL_RESPONSE_DESIGN_POINTS {
        let frequency_hz = grid.frequencies[point];
        let omega = std::f64::consts::TAU * frequency_hz / context.sample_rate_hz;
        let (q, target) = grid.responses[point]
            .ok_or(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse)?;
        let target = {
            let angle = -omega * target_delay_samples;
            let (sine, cosine) = angle.sin_cos();
            target.multiply(Complex::new(cosine, sine))
        };
        let q_magnitude_squared = q.real.mul_add(q.real, q.imaginary * q.imaginary);
        let q_conjugate_target = q.conjugate().multiply(target);
        for row in 0..FULL_RESPONSE_MAX_TAPS {
            let row_angle = omega * bounded_index_as_f64(row);
            let (row_sine, row_cosine) = row_angle.sin_cos();
            let term = q_conjugate_target
                .multiply(Complex::new(row_cosine, row_sine))
                .real;
            if compensated {
                compensated_add(&mut vector[row], &mut vector_errors[row], term);
            } else {
                vector[row] += term;
            }
        }
        accumulate_gram_diagonals(
            &mut diagonals,
            &mut diagonal_errors,
            omega,
            q_magnitude_squared,
            compensated,
        );
    }
    let divisor = 2.0 * bounded_index_as_f64(FULL_RESPONSE_DESIGN_POINTS);
    for (value, error) in diagonals.iter_mut().zip(diagonal_errors) {
        if compensated {
            *value += error;
        }
        *value /= divisor;
    }
    for (value, error) in vector.iter_mut().zip(vector_errors) {
        if compensated {
            *value += error;
        }
        *value /= divisor;
    }
    if diagonals
        .iter()
        .chain(&vector)
        .any(|value| !value.is_finite())
    {
        return Err(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse);
    }
    Ok((expand_gram_diagonals(&diagonals), vector))
}

/// Neumaier accumulation; retain the rounding residual even when the new term
/// has greater magnitude than the running sum. Used only by equalizer /3.
fn compensated_add(sum: &mut f64, error: &mut f64, term: f64) {
    let next = *sum + term;
    *error += if sum.abs() >= term.abs() {
        (*sum - next) + term
    } else {
        (term - next) + *sum
    };
    *sum = next;
}

fn solve_candidate(
    full_gram: &[f64],
    full_vector: &[f64],
    taps: usize,
    ridge: f64,
) -> Result<Vec<f64>, BoundedResponseCorrectionRejection> {
    let mut matrix = vec![0.0_f64; taps * taps];
    let mut rhs = full_vector[..taps].to_vec();
    let mut maximum_diagonal = 0.0_f64;
    for row in 0..taps {
        for column in 0..taps {
            matrix[row * taps + column] = full_gram[row * FULL_RESPONSE_MAX_TAPS + column];
        }
        maximum_diagonal = maximum_diagonal.max(matrix[row * taps + row]);
    }
    if !maximum_diagonal.is_finite() || maximum_diagonal <= 0.0 {
        return Err(BoundedResponseCorrectionRejection::LinearSystemNotPositiveDefinite);
    }
    for index in 0..taps {
        matrix[index * taps + index] += ridge * maximum_diagonal;
    }
    for row in 0..taps {
        for column in 0..=row {
            let mut value = matrix[row * taps + column];
            for inner in 0..column {
                value -= matrix[row * taps + inner] * matrix[column * taps + inner];
            }
            if row == column {
                if !value.is_finite() || value <= 0.0 {
                    return Err(
                        BoundedResponseCorrectionRejection::LinearSystemNotPositiveDefinite,
                    );
                }
                if value < maximum_diagonal * CHOLESKY_MINIMUM_RELATIVE_PIVOT {
                    return Err(BoundedResponseCorrectionRejection::LinearSystemPivotTooSmall);
                }
                matrix[row * taps + column] = value.sqrt();
            } else {
                let diagonal = matrix[column * taps + column];
                matrix[row * taps + column] = value / diagonal;
            }
        }
    }
    for row in 0..taps {
        let mut value = rhs[row];
        for column in 0..row {
            value -= matrix[row * taps + column] * rhs[column];
        }
        rhs[row] = value / matrix[row * taps + row];
    }
    for row in (0..taps).rev() {
        let mut value = rhs[row];
        for column in (row + 1)..taps {
            value -= matrix[column * taps + row] * rhs[column];
        }
        rhs[row] = value / matrix[row * taps + row];
    }
    if rhs.iter().any(|value| !value.is_finite()) {
        return Err(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse);
    }
    Ok(rhs)
}

/// The parts of a sweep that do not depend on the residual FIR: the grid
/// frequencies, `actual × base` and the target at each one, and each tap's
/// `(sin, cos)` of `-omega * index`, computed exactly as `fir_response` does.
/// Every candidate and delay of one design shares them. A non-finite point is
/// kept as `None` and refused where a sweep or normal system reaches it.
struct SweepGrid {
    frequencies: Vec<f64>,
    responses: Vec<Option<(Complex, Complex)>>,
    tap_phasors: Vec<(f64, f64)>,
}

impl SweepGrid {
    fn new(context: &ResponseContext<'_>, points: usize) -> Self {
        let (low, high) = (context.passband_low_hz, context.passband_high_hz);
        let frequencies = (0..points)
            .map(|point| frequency_at(low, high, point, points))
            .collect::<Vec<_>>();
        let responses = frequencies
            .iter()
            .map(|&frequency_hz| {
                let actual = context
                    .actual_response(frequency_hz)
                    .and_then(|value| Some(value.multiply(context.base_response(frequency_hz)?)))?;
                Some((actual, context.target_response(frequency_hz)?))
            })
            .collect();
        let mut tap_phasors = Vec::with_capacity(points * FULL_RESPONSE_MAX_TAPS);
        for &frequency_hz in &frequencies {
            let omega = std::f64::consts::TAU * frequency_hz / context.sample_rate_hz;
            for index in 0..FULL_RESPONSE_MAX_TAPS {
                let angle = -omega * bounded_index_as_f64(index);
                tap_phasors.push(angle.sin_cos());
            }
        }
        Self {
            frequencies,
            responses,
            tap_phasors,
        }
    }

    /// `fir_response` at one grid point, from the shared phasors.
    fn fir_response(&self, point: usize, taps: &[f64], sample_rate_hz: f64) -> Option<Complex> {
        if taps.len() > FULL_RESPONSE_MAX_TAPS {
            return fir_response(taps, self.frequencies[point], sample_rate_hz);
        }
        let start = point * FULL_RESPONSE_MAX_TAPS;
        let mut response = Complex::new(0.0, 0.0);
        for (tap, &(sine, cosine)) in taps.iter().zip(&self.tap_phasors[start..]) {
            response = response.add(Complex::new(*tap * cosine, *tap * sine));
        }
        response.is_finite().then_some(response)
    }
}

fn evaluate_sweep(
    context: &ResponseContext<'_>,
    taps: &[f64],
    points: usize,
) -> Result<SweepMetrics, BoundedResponseCorrectionRejection> {
    evaluate_sweep_on(context, &SweepGrid::new(context, points), taps)
}

fn evaluate_sweep_on(
    context: &ResponseContext<'_>,
    grid: &SweepGrid,
    taps: &[f64],
) -> Result<SweepMetrics, BoundedResponseCorrectionRejection> {
    let low = context.passband_low_hz;
    let high = context.passband_high_hz;
    let points = grid.frequencies.len();
    let mut phases = Vec::with_capacity(points);
    let mut magnitudes = Vec::with_capacity(points);
    let mut maximum_fir_gain = 0.0_f64;
    for point in 0..points {
        let (actual, target) = grid.responses[point]
            .ok_or(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse)?;
        let fir = grid
            .fir_response(point, taps, context.sample_rate_hz)
            .ok_or(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse)?;
        maximum_fir_gain = maximum_fir_gain.max(fir.magnitude());
        let ratio = actual
            .multiply(fir)
            .divide(target)
            .ok_or(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse)?;
        magnitudes.push(ratio.magnitude());
        phases.push(ratio.phase());
    }
    unwrap_phases(&mut phases);
    let omega_step = std::f64::consts::TAU * (high - low)
        / bounded_index_as_f64(points - 1)
        / context.sample_rate_hz;
    let mut delays = Vec::with_capacity(points);
    for index in 0..points {
        let derivative = if index == 0 {
            (phases[1] - phases[0]) / omega_step
        } else if index + 1 == points {
            (phases[index] - phases[index - 1]) / omega_step
        } else {
            (phases[index + 1] - phases[index - 1]) / (2.0 * omega_step)
        };
        delays.push(-derivative / context.sample_rate_hz);
    }
    let mut maximum_magnitude_error = 0.0_f64;
    let mut weighted_square = 0.0_f64;
    let mut weighted_delay = 0.0_f64;
    let mut delay_low = f64::INFINITY;
    let mut delay_high = f64::NEG_INFINITY;
    for index in 0..points {
        let weight = if index == 0 || index + 1 == points {
            0.5
        } else {
            1.0
        };
        let error = magnitudes[index] - 1.0;
        maximum_magnitude_error = maximum_magnitude_error.max(error.abs());
        weighted_square = error.mul_add(error * weight, weighted_square);
        weighted_delay = delays[index].mul_add(weight, weighted_delay);
        delay_low = delay_low.min(delays[index]);
        delay_high = delay_high.max(delays[index]);
    }
    let divisor = bounded_index_as_f64(points - 1);
    let result = SweepMetrics {
        maximum_magnitude_error,
        rms_magnitude_error: (weighted_square / divisor).sqrt(),
        mean_delay_seconds: weighted_delay / divisor,
        delay_spread_seconds: delay_high - delay_low,
        residual_fir_maximum_gain: maximum_fir_gain,
    };
    if !result.maximum_magnitude_error.is_finite()
        || !result.rms_magnitude_error.is_finite()
        || !result.mean_delay_seconds.is_finite()
        || !result.delay_spread_seconds.is_finite()
        || !result.residual_fir_maximum_gain.is_finite()
    {
        return Err(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse);
    }
    Ok(result)
}

fn unwrap_phases(phases: &mut [f64]) {
    let mut offset = 0.0_f64;
    for index in 1..phases.len() {
        let raw = phases[index];
        let previous = phases[index - 1];
        let delta = raw + offset - previous;
        if delta > std::f64::consts::PI {
            offset -= std::f64::consts::TAU;
        } else if delta < -std::f64::consts::PI {
            offset += std::f64::consts::TAU;
        }
        phases[index] = raw + offset;
    }
}

fn passes_sweep_limits(
    fine: SweepMetrics,
    resolution: BoundedResponseResolutionCheck,
    mean_delay_error_seconds: f64,
    residual_fir_l1_norm: f64,
) -> bool {
    fine.maximum_magnitude_error + resolution.maximum_magnitude_error_delta
        <= FULL_RESPONSE_MAX_MAGNITUDE_ERROR
        && fine.rms_magnitude_error + resolution.rms_magnitude_error_delta
            <= FULL_RESPONSE_RMS_MAGNITUDE_ERROR
        && mean_delay_error_seconds + resolution.mean_delay_seconds_delta
            <= FULL_RESPONSE_MAX_DELAY_ERROR_SECONDS
        && fine.delay_spread_seconds + resolution.delay_spread_seconds_delta
            <= FULL_RESPONSE_MAX_DELAY_SPREAD_SECONDS
        && fine.residual_fir_maximum_gain <= FULL_RESPONSE_MAX_FIR_GAIN
        && residual_fir_l1_norm <= FULL_RESPONSE_MAX_FIR_L1
}

fn resolution_check(
    check: SweepMetrics,
    fine: SweepMetrics,
) -> Result<BoundedResponseResolutionCheck, BoundedResponseCorrectionRejection> {
    let result = BoundedResponseResolutionCheck {
        check_points: FULL_RESPONSE_DESIGN_POINTS,
        fine_points: FULL_RESPONSE_VALIDATION_POINTS,
        maximum_magnitude_error_delta: (fine.maximum_magnitude_error
            - check.maximum_magnitude_error)
            .abs(),
        rms_magnitude_error_delta: (fine.rms_magnitude_error - check.rms_magnitude_error).abs(),
        mean_delay_seconds_delta: (fine.mean_delay_seconds - check.mean_delay_seconds).abs(),
        delay_spread_seconds_delta: (fine.delay_spread_seconds - check.delay_spread_seconds).abs(),
    };
    validate_resolution_delta(
        "maximum_magnitude_error",
        check.maximum_magnitude_error,
        fine.maximum_magnitude_error,
        FULL_RESPONSE_MAX_RESOLUTION_MAGNITUDE_DELTA,
    )?;
    validate_resolution_delta(
        "rms_magnitude_error",
        check.rms_magnitude_error,
        fine.rms_magnitude_error,
        FULL_RESPONSE_MAX_RESOLUTION_MAGNITUDE_DELTA,
    )?;
    validate_resolution_delta(
        "mean_delay_seconds",
        check.mean_delay_seconds,
        fine.mean_delay_seconds,
        FULL_RESPONSE_MAX_RESOLUTION_DELAY_DELTA_SECONDS,
    )?;
    validate_resolution_delta(
        "delay_spread_seconds",
        check.delay_spread_seconds,
        fine.delay_spread_seconds,
        FULL_RESPONSE_MAX_RESOLUTION_DELAY_DELTA_SECONDS,
    )?;
    Ok(result)
}

fn validate_resolution_delta(
    quantity: &'static str,
    check_value: f64,
    fine_value: f64,
    allowed_difference: f64,
) -> Result<(), BoundedResponseCorrectionRejection> {
    let difference = (fine_value - check_value).abs();
    if difference > allowed_difference {
        return Err(
            BoundedResponseCorrectionRejection::ResolutionDidNotConverge {
                quantity,
                check_value,
                fine_value,
                difference,
                allowed_difference,
            },
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default)]
struct SectionState {
    s1: f64,
    s2: f64,
}

impl SectionState {
    fn run(&mut self, section: SecondOrderSectionCoefficients, input: f64) -> f64 {
        let output = self.s1 + section.b0 * input;
        self.s1 = self.s2 + section.b1 * input - section.a1 * output;
        self.s2 = section.b2 * input - section.a2 * output;
        output
    }
}

pub(crate) fn validate_transient(
    sections: &[SecondOrderSectionCoefficients],
    taps: &[f64],
    minimum_startup_samples: usize,
    requested_startup_samples: usize,
) -> Result<(usize, f64, f64), BoundedResponseCorrectionRejection> {
    validate_transient_in_steps(
        sections,
        taps,
        minimum_startup_samples,
        requested_startup_samples,
        requested_startup_samples.saturating_sub(minimum_startup_samples),
    )
}

pub(crate) fn validate_transient_in_steps(
    sections: &[SecondOrderSectionCoefficients],
    taps: &[f64],
    minimum_startup_samples: usize,
    requested_startup_samples: usize,
    step_samples: usize,
) -> Result<(usize, f64, f64), BoundedResponseCorrectionRejection> {
    if minimum_startup_samples >= FULL_RESPONSE_TRANSIENT_SAMPLES
        || FULL_RESPONSE_TRANSIENT_GUARD_SAMPLES >= FULL_RESPONSE_TRANSIENT_SAMPLES
    {
        return Err(
            BoundedResponseCorrectionRejection::TransientHorizonTooShort {
                startup_samples: minimum_startup_samples,
                horizon_samples: FULL_RESPONSE_TRANSIENT_SAMPLES,
            },
        );
    }
    let mut section_states = vec![SectionState::default(); sections.len()];
    let mut history = vec![0.0_f64; taps.len()];
    let mut history_index = 0_usize;
    let mut absolute = Vec::with_capacity(FULL_RESPONSE_TRANSIENT_SAMPLES);
    for index in 0..FULL_RESPONSE_TRANSIENT_SAMPLES {
        let mut value = if index == 0 { 1.0 } else { 0.0 };
        for (section, state) in sections.iter().copied().zip(&mut section_states) {
            value = state.run(section, value);
        }
        history[history_index] = value;
        let mut output = 0.0_f64;
        for (tap_index, tap) in taps.iter().enumerate() {
            let index = (history_index + taps.len() - tap_index) % taps.len();
            output = tap.mul_add(history[index], output);
        }
        history_index = (history_index + 1) % taps.len();
        if !output.is_finite() {
            return Err(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse);
        }
        absolute.push(output.abs());
    }
    let total = absolute.iter().sum::<f64>();
    if !total.is_finite() || total <= f64::MIN_POSITIVE {
        return Err(BoundedResponseCorrectionRejection::NonFiniteDerivedResponse);
    }
    let guard_fraction = absolute
        [FULL_RESPONSE_TRANSIENT_SAMPLES - FULL_RESPONSE_TRANSIENT_GUARD_SAMPLES..]
        .iter()
        .sum::<f64>()
        / total;
    let mut startup_samples = minimum_startup_samples;
    let mut tail_fraction = absolute[startup_samples..].iter().sum::<f64>() / total;
    // Keep the registered minimum and its observed tail for designs that
    // already pass. A caller can declare more history for slow designs only
    // within the same measured horizon and with the same tail bound.
    if tail_fraction > FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION
        && requested_startup_samples > minimum_startup_samples
        && requested_startup_samples < FULL_RESPONSE_TRANSIENT_SAMPLES
    {
        let span = requested_startup_samples - minimum_startup_samples;
        let step = step_samples.max(1);
        let startup_at =
            |index: usize| minimum_startup_samples + span.min(index.saturating_mul(step));
        let mut first = 1;
        let mut last = span.div_ceil(step);
        // The absolute impulse mass beyond an index is non-increasing.
        while first < last {
            let middle = first + (last - first) / 2;
            let tail = absolute[startup_at(middle)..].iter().sum::<f64>() / total;
            if tail <= FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION {
                last = middle;
            } else {
                first = middle + 1;
            }
        }
        startup_samples = startup_at(first);
        tail_fraction = absolute[startup_samples..].iter().sum::<f64>() / total;
    }
    if tail_fraction > FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION
        || guard_fraction > FULL_RESPONSE_MAX_TRANSIENT_GUARD_FRACTION
    {
        return Err(
            BoundedResponseCorrectionRejection::TransientValidationFailed {
                tail_fraction,
                maximum_tail_fraction: FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION,
                guard_fraction,
                maximum_guard_fraction: FULL_RESPONSE_MAX_TRANSIENT_GUARD_FRACTION,
            },
        );
    }
    Ok((startup_samples, tail_fraction, guard_fraction))
}

fn seconds_to_samples(
    seconds: f64,
    sample_rate_hz: f64,
) -> Result<usize, BoundedResponseCorrectionRejection> {
    let samples = seconds * sample_rate_hz;
    if !samples.is_finite() || samples < 0.0 {
        return Err(BoundedResponseCorrectionRejection::ArithmeticOverflow);
    }
    let rounded = samples.ceil();
    format!("{rounded:.0}")
        .parse::<usize>()
        .map_err(|_| BoundedResponseCorrectionRejection::ArithmeticOverflow)
}

fn bounded_index_as_f64(index: usize) -> f64 {
    f64::from(u32::try_from(index).unwrap_or(u32::MAX))
}

pub(crate) fn section_hash(sections: &[SecondOrderSectionCoefficients]) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-bounded-full-response-sos-v1\0");
    hasher.update((sections.len() as u64).to_be_bytes());
    for section in sections {
        for value in section.as_sos_row() {
            hasher.update(value.to_bits().to_be_bytes());
        }
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

fn tap_hash(taps: &[f64]) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-bounded-full-response-fir-v1\0");
    hasher.update((taps.len() as u64).to_be_bytes());
    for tap in taps {
        hasher.update(tap.to_bits().to_be_bytes());
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

fn combined_hash(sos: ContentHash, fir: ContentHash) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-bounded-full-response-coefficients-v1\0");
    hasher.update(sos.as_bytes());
    hasher.update(fir.as_bytes());
    ContentHash::from_bytes(hasher.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compensated_accumulation_retains_small_terms_across_cancellation() {
        for terms in [[1.0e16, 1.0, -1.0e16], [1.0, 1.0e16, -1.0e16]] {
            let mut sum = 0.0;
            let mut error = 0.0;
            for term in terms {
                compensated_add(&mut sum, &mut error, term);
            }
            assert_eq!(sum + error, 1.0);
        }
    }

    #[test]
    fn gram_diagonals_match_direct_cell_accumulation_bit_for_bit() {
        let points = [
            (0.0_f64, 1.0e-12_f64),
            (0.013, 1.0e15),
            (0.27, 3.5),
            (1.85, 1.0e-5),
            (2.7, 2.0e14),
        ];
        for compensated in [false, true] {
            let mut diagonals = [0.0; GRAM_DIAGONAL_COUNT];
            let mut errors = [0.0; GRAM_DIAGONAL_COUNT];
            for (omega, power) in points {
                accumulate_gram_diagonals(&mut diagonals, &mut errors, omega, power, compensated);
            }
            let sums = expand_gram_diagonals(&diagonals);
            let residuals = expand_gram_diagonals(&errors);
            for row in 0..FULL_RESPONSE_MAX_TAPS {
                for column in 0..FULL_RESPONSE_MAX_TAPS {
                    let mut expected = 0.0;
                    let mut residual = 0.0;
                    for (omega, power) in points {
                        let term = power
                            * (omega * (bounded_index_as_f64(row) - bounded_index_as_f64(column)))
                                .cos();
                        if compensated {
                            compensated_add(&mut expected, &mut residual, term);
                        } else {
                            expected += term;
                        }
                    }
                    let index = row * FULL_RESPONSE_MAX_TAPS + column;
                    assert_eq!(sums[index].to_bits(), expected.to_bits());
                    assert_eq!(residuals[index].to_bits(), residual.to_bits());
                }
            }
        }
    }

    #[test]
    fn registered_linear_system_failures_are_typed() {
        let zero_gram = vec![0.0_f64; FULL_RESPONSE_MAX_TAPS * FULL_RESPONSE_MAX_TAPS];
        let vector = vec![1.0_f64; FULL_RESPONSE_MAX_TAPS];
        assert!(matches!(
            solve_candidate(&zero_gram, &vector, 9, 0.0),
            Err(BoundedResponseCorrectionRejection::LinearSystemNotPositiveDefinite)
        ));

        let mut tiny_pivot = vec![0.0_f64; FULL_RESPONSE_MAX_TAPS * FULL_RESPONSE_MAX_TAPS];
        for index in 0..9 {
            tiny_pivot[index * FULL_RESPONSE_MAX_TAPS + index] =
                if index == 0 { 1.0 } else { 1.0e-14 };
        }
        assert!(matches!(
            solve_candidate(&tiny_pivot, &vector, 9, 0.0),
            Err(BoundedResponseCorrectionRejection::LinearSystemPivotTooSmall)
        ));
    }

    #[test]
    fn registered_resolution_delta_refuses_an_unresolved_grid() {
        let check = SweepMetrics {
            maximum_magnitude_error: 0.001,
            rms_magnitude_error: 0.0005,
            mean_delay_seconds: 0.07,
            delay_spread_seconds: 0.0001,
            residual_fir_maximum_gain: 1.0,
        };
        let fine = SweepMetrics {
            maximum_magnitude_error: 0.001_002,
            ..check
        };
        assert!(matches!(
            resolution_check(check, fine),
            Err(
                BoundedResponseCorrectionRejection::ResolutionDidNotConverge {
                    quantity: "maximum_magnitude_error",
                    ..
                }
            )
        ));
    }

    #[test]
    fn registered_transient_horizon_and_tail_fail_closed()
    -> Result<(), BoundedResponseCorrectionRejection> {
        assert!(matches!(
            validate_transient(&[], &[1.0], FULL_RESPONSE_TRANSIENT_SAMPLES, 3_000),
            Err(BoundedResponseCorrectionRejection::TransientHorizonTooShort { .. })
        ));
        let slow_section = SecondOrderSectionCoefficients {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a0: 1.0,
            a1: -1.998,
            a2: 0.998_001,
        };
        assert!(matches!(
            validate_transient(&[slow_section], &[1.0], 3_000, 0),
            Err(BoundedResponseCorrectionRejection::TransientValidationFailed { .. })
        ));
        assert!(matches!(
            validate_transient(
                &[slow_section],
                &[1.0],
                3_000,
                FULL_RESPONSE_TRANSIENT_SAMPLES
            ),
            Err(BoundedResponseCorrectionRejection::TransientValidationFailed { .. })
        ));
        let (startup, tail, guard) = validate_transient(&[slow_section], &[1.0], 3_000, 30_000)?;
        assert_eq!(startup, 30_000);
        assert!(tail <= FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION);
        assert!(guard <= FULL_RESPONSE_MAX_TRANSIENT_GUARD_FRACTION);
        let (legacy_startup, _, _) = validate_transient(&[], &[1.0], 3_000, 30_000)?;
        assert_eq!(legacy_startup, 3_000);
        Ok(())
    }
}
