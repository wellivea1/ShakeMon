//! Measured passband equivalence for a response's digital filter chain.
//!
//! ADR-0035. A datalogger applies anti-alias filtering before it emits samples,
//! and StationXML records that processing as response stages. This module does
//! not silently remove or ignore those stages. It reconstructs every supported
//! digital stage, evaluates the cumulative response over the detector band,
//! checks each stage's declared delay, and admits the chain only when all frozen
//! tolerances hold.
//!
//! The profile records the dense and independently sampled check grids. The
//! reported extrema are explicitly sampled estimates, with the observed
//! coarse/fine difference added conservatively when a gate is applied. There is
//! no claim that a low-resolution point sweep found an exact continuous-domain
//! extremum.

use std::{collections::BTreeMap, time::Duration};

use eew_domain::ContentHash;
use serde::Serialize;
use sha2::{Digest, Sha256};

use eew_ingest::{
    AdmittedInstrumentResponse, AdmittedResponseStage, AdmittedResponseTransferFunction,
    ResponseCoefficientTransferFunction, ResponseFirSymmetry, ResponsePoleZeroTransferFunction,
    ResponseTransferFunctionKind,
};

/// Identity of the evaluation and admission method retained beside every profile.
pub const DIGITAL_CHAIN_PROFILE_IDENTITY: &str = "eew.digital-chain-passband-equivalence/2";

/// Identity of the numerical sweep, separate from the scientific tolerances.
pub const DIGITAL_CHAIN_EVALUATION_IDENTITY: &str =
    "eew.digital-chain-dense-uniform-trapezoid-with-nested-resolution-check/1";

/// Fine-grid frequencies, endpoints included.
pub const EVALUATION_POINTS: u32 = 16_385;

/// Independent nested check-grid frequencies, endpoints included.
pub const RESOLUTION_CHECK_POINTS: u32 = 4_097;

/// Largest admitted fine/coarse amplitude-metric difference.
pub const MAX_RESOLUTION_MAGNITUDE_DELTA: f64 = 1.0e-6;

/// Largest admitted fine/coarse delay-metric difference, in seconds.
pub const MAX_RESOLUTION_DELAY_DELTA_SECONDS: f64 = 1.0e-6;

/// Resource bounds for response-derived work in the production path.
pub const MAX_DIGITAL_CHAIN_STAGES: usize = 64;
pub const MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE: usize = 4_096;
pub const MAX_DIGITAL_CHAIN_COEFFICIENTS: usize = 16_384;

/// Honest interpretation of the reported extrema.
pub const DIGITAL_CHAIN_EXTREMA_SEMANTICS: &str = "dense_uniform_sampled_estimate_with_nested_grid_delta_added_to_gate_no_exact_continuous_extremum_claim";

/// The tolerances ADR-0035 froze, and where each came from.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DigitalChainTolerances {
    /// Maximum in-band magnitude deviation, as a fraction. MG-4, one tenth.
    pub maximum_magnitude_deviation: f64,
    /// RMS in-band magnitude deviation, as a fraction. Half the maximum.
    pub rms_magnitude_deviation: f64,
    /// Residual constant delay after the declared correction, in nanoseconds.
    pub residual_delay_nanos: i64,
    /// In-band group-delay variation, in nanoseconds. Half the residual.
    pub group_delay_variation_nanos: i64,
}

impl DigitalChainTolerances {
    /// The frozen profile: 2.0% peak, 1.0% RMS, 1.0 ms residual, 0.5 ms spread.
    #[must_use]
    pub const fn frozen() -> Self {
        Self {
            maximum_magnitude_deviation: 0.020,
            rms_magnitude_deviation: 0.010,
            residual_delay_nanos: 1_000_000,
            group_delay_variation_nanos: 500_000,
        }
    }
}

/// The nested-grid values that bound numerical resolution sensitivity.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DigitalChainResolutionCheck {
    pub check_points: u32,
    pub fine_points: u32,
    pub check_frequency_step_hz: f64,
    pub fine_frequency_step_hz: f64,
    pub maximum_magnitude_deviation_check: f64,
    pub maximum_magnitude_deviation_fine: f64,
    pub maximum_magnitude_deviation_delta: f64,
    pub rms_magnitude_deviation_check: f64,
    pub rms_magnitude_deviation_fine: f64,
    pub rms_magnitude_deviation_delta: f64,
    pub intrinsic_delay_check_seconds: f64,
    pub intrinsic_delay_fine_seconds: f64,
    pub intrinsic_delay_delta_seconds: f64,
    pub group_delay_variation_check_seconds: f64,
    pub group_delay_variation_fine_seconds: f64,
    pub group_delay_variation_delta_seconds: f64,
}

/// One digital stage's identity and measured contribution.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DigitalChainStageProfile {
    pub stage_number: u32,
    pub kind: ResponseTransferFunctionKind,
    pub coefficient_transfer_function: Option<ResponseCoefficientTransferFunction>,
    pub fir_symmetry: Option<ResponseFirSymmetry>,
    pub decoded_stage_sha256: ContentHash,
    pub coefficient_sha256: ContentHash,
    pub declared_numerator_coefficient_count: usize,
    pub evaluated_numerator_coefficient_count: usize,
    pub denominator_coefficient_count: usize,
    pub input_sample_rate_hz: f64,
    pub decimation_factor: u32,
    pub stage_gain: f64,
    pub declared_delay_seconds: Option<f64>,
    pub declared_correction_seconds: Option<f64>,
    pub intrinsic_delay_seconds: f64,
    pub intrinsic_delay_resolution_delta_seconds: f64,
    pub group_delay_variation_seconds: f64,
    pub group_delay_variation_resolution_delta_seconds: f64,
    pub declared_delay_residual_seconds: Option<f64>,
}

/// A measured digital chain, retained whole so the verdict can be re-derived.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DigitalChainProfile {
    pub profile_identity: &'static str,
    pub evaluation_identity: &'static str,
    pub extrema_semantics: &'static str,
    pub stages: Vec<DigitalChainStageProfile>,
    pub chain_stage_lineage_sha256: ContentHash,
    pub cumulative_coefficient_sha256: ContentHash,
    pub passband_low_hz: f64,
    pub passband_high_hz: f64,
    pub evaluation_points: u32,
    pub evaluation_frequency_step_hz: f64,
    pub anchor_frequency_hz: f64,
    /// Largest sampled `||H(f)|/|H(anchor)| - 1|` on the fine grid.
    pub maximum_magnitude_deviation: f64,
    /// Trapezoidal RMS estimate of the same quantity on the fine grid.
    pub rms_magnitude_deviation: f64,
    /// Trapezoidal mean coefficient-derived group delay on the fine grid.
    pub intrinsic_delay_seconds: f64,
    /// Largest minus smallest sampled group delay on the fine grid.
    pub group_delay_variation_seconds: f64,
    /// Sum of the stages' declared `Delay`, where any was declared.
    pub declared_delay_seconds: f64,
    /// Sum of the stages' declared `Correction`, where any was declared.
    pub declared_correction_seconds: f64,
    /// `intrinsic_delay_seconds - declared_correction_seconds`.
    pub residual_delay_seconds: f64,
    pub resolution_check: Option<DigitalChainResolutionCheck>,
    pub tolerances: DigitalChainTolerances,
    pub rejections: Vec<DigitalChainRejection>,
    pub verdict: DigitalChainVerdict,
}

/// What the measurement concluded.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DigitalChainVerdict {
    /// No digital stage shapes the signal and no declaration is inconsistent.
    NoDigitalChain,
    /// Measured, and equivalent to a pass-through in band within tolerance.
    PassbandEquivalent,
    /// Measured successfully, but one or more frozen limits failed.
    Rejected,
}

/// Why a chain could not be measured or admitted.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "rejection", rename_all = "snake_case")]
pub enum DigitalChainRejection {
    InvalidMeasurementInput {
        field: &'static str,
        observed: f64,
    },
    InvalidFloatingTolerance {
        field: &'static str,
        observed: f64,
    },
    InvalidNanosecondTolerance {
        field: &'static str,
        observed: i64,
    },
    PassbandAtOrAboveNyquist {
        passband_high_hz: f64,
        output_sample_rate_hz: f64,
        nyquist_hz: f64,
    },
    AnchorAtOrAboveNyquist {
        anchor_frequency_hz: f64,
        output_sample_rate_hz: f64,
        nyquist_hz: f64,
    },
    MissingShapedStage {
        stage_number: u32,
    },
    InvalidShapedStage {
        stage_number: u32,
        kind: ResponseTransferFunctionKind,
    },
    TooManyStages {
        observed: usize,
        maximum: usize,
    },
    TooManyStageCoefficients {
        stage_number: u32,
        observed: usize,
        maximum: usize,
    },
    TooManyChainCoefficients {
        observed: usize,
        maximum: usize,
    },
    MissingStageGain {
        stage_number: u32,
    },
    InvalidStageGain {
        stage_number: u32,
        value: f64,
        frequency_hz: f64,
    },
    UnsupportedCoefficientTransferFunction {
        stage_number: u32,
        observed: ResponseCoefficientTransferFunction,
    },
    MissingNumeratorCoefficients {
        stage_number: u32,
    },
    UnsupportedStage {
        stage_number: u32,
        kind: ResponseTransferFunctionKind,
    },
    MissingStageRate {
        stage_number: u32,
    },
    StageRateDoesNotCompose {
        stage_number: u32,
        expected_hz: f64,
        declared_hz: f64,
    },
    NonFiniteEvaluation {
        stage_number: u32,
        frequency_hz: f64,
    },
    EvaluationResolutionDidNotConverge {
        stage_number: Option<u32>,
        quantity: &'static str,
        check_value: f64,
        fine_value: f64,
        difference: f64,
        allowed_difference: f64,
    },
    MagnitudeDeviationExceeded {
        maximum: f64,
        rms: f64,
        maximum_allowed: f64,
        rms_allowed: f64,
    },
    MissingDelayDeclaration {
        stage_number: u32,
    },
    DeclaredDelayDisagrees {
        stage_number: u32,
        derived_seconds: f64,
        declared_seconds: f64,
        resolution_delta_seconds: f64,
        allowed_seconds: f64,
    },
    ResidualDelayExceeded {
        residual_seconds: f64,
        resolution_delta_seconds: f64,
        allowed_seconds: f64,
    },
    GroupDelayVariationExceeded {
        variation_seconds: f64,
        resolution_delta_seconds: f64,
        allowed_seconds: f64,
    },
}

/// One digital stage, reduced to what the evaluation needs.
#[derive(Clone)]
struct DigitalStage {
    number: u32,
    kind: ResponseTransferFunctionKind,
    coefficient_transfer_function: Option<ResponseCoefficientTransferFunction>,
    fir_symmetry: Option<ResponseFirSymmetry>,
    decoded_stage_sha256: ContentHash,
    coefficient_sha256: ContentHash,
    declared_numerator_count: usize,
    numerators: Vec<f64>,
    denominators: Vec<f64>,
    rate_hz: f64,
    decimation_factor: u32,
    stage_gain: f64,
    declared_delay_seconds: Option<f64>,
    declared_correction_seconds: Option<f64>,
}

impl DigitalStage {
    /// `H(f)` and coefficient-derived group delay in seconds.
    fn evaluate(&self, frequency_hz: f64) -> Option<(f64, f64)> {
        let omega = std::f64::consts::TAU * frequency_hz / self.rate_hz;
        let (numerator, numerator_delay) = weighted_sums(&self.numerators, omega)?;
        let (denominator, denominator_delay) = if self.denominators.is_empty() {
            ((1.0, 0.0), 0.0)
        } else {
            weighted_sums(&self.denominators, omega)?
        };
        let denominator_magnitude = complex_abs(denominator);
        if denominator_magnitude == 0.0 || !denominator_magnitude.is_finite() {
            return None;
        }
        let magnitude = complex_abs(numerator) / denominator_magnitude;
        let delay_samples = numerator_delay - denominator_delay;
        if !magnitude.is_finite() || !delay_samples.is_finite() {
            return None;
        }
        Some((magnitude, delay_samples / self.rate_hz))
    }

    fn complex_response(&self, frequency_hz: f64) -> Option<(f64, f64)> {
        let omega = std::f64::consts::TAU * frequency_hz / self.rate_hz;
        let (numerator, _) = weighted_sums(&self.numerators, omega)?;
        let denominator = if self.denominators.is_empty() {
            (1.0, 0.0)
        } else {
            weighted_sums(&self.denominators, omega)?.0
        };
        complex_divide(numerator, denominator)
    }
}

/// Prepared, family-checked digital response for full causal correction.
///
/// This deliberately remains crate-private: public callers receive the
/// versioned [`DigitalChainProfile`], while the response corrector reuses the
/// exact coefficient expansion and stage-rate convention from this module.
#[derive(Clone)]
pub(crate) struct DigitalChainResponseModel {
    stages: Vec<DigitalStage>,
}

impl DigitalChainResponseModel {
    pub(crate) fn response_at(&self, frequency_hz: f64) -> Option<(f64, f64)> {
        let mut response = (1.0_f64, 0.0_f64);
        for stage in &self.stages {
            response = complex_multiply(response, stage.complex_response(frequency_hz)?);
        }
        (response.0.is_finite() && response.1.is_finite()).then_some(response)
    }
}

#[derive(Clone, Copy)]
struct StageDelayMetrics {
    mean_seconds: f64,
    variation_seconds: f64,
}

struct SweepMetrics {
    maximum_magnitude_deviation: f64,
    rms_magnitude_deviation: f64,
    intrinsic_delay_seconds: f64,
    group_delay_variation_seconds: f64,
    stage_delays: Vec<StageDelayMetrics>,
}

#[derive(Clone, Copy)]
struct StageDelayAccumulator {
    weighted_sum: f64,
    low: f64,
    high: f64,
}

impl StageDelayAccumulator {
    const fn new() -> Self {
        Self {
            weighted_sum: 0.0,
            low: f64::INFINITY,
            high: f64::NEG_INFINITY,
        }
    }

    fn observe(&mut self, value: f64, weight: f64) {
        self.weighted_sum = value.mul_add(weight, self.weighted_sum);
        self.low = self.low.min(value);
        self.high = self.high.max(value);
    }
}

/// Measures and assesses a response's digital chain without discarding failed metrics.
///
/// Structural, family, rate, resource, or numerical failures return an error.
/// Successfully measured chains return a profile even when scientific limits
/// fail; every failed limit is retained in `profile.rejections`.
///
/// # Errors
///
/// Returns the structured reason the chain could not be measured safely.
pub fn assess_digital_chain(
    response: &AdmittedInstrumentResponse,
    shaped_stage_number: u32,
    output_sample_rate_hz: f64,
    passband_low_hz: f64,
    passband_high_hz: f64,
    anchor_frequency_hz: f64,
    tolerances: DigitalChainTolerances,
) -> Result<DigitalChainProfile, DigitalChainRejection> {
    let (variation_allowed, residual_allowed) = validate_measurement_inputs(
        response,
        shaped_stage_number,
        output_sample_rate_hz,
        passband_low_hz,
        passband_high_hz,
        anchor_frequency_hz,
        tolerances,
    )?;
    let stage_rates = stage_rates(response, shaped_stage_number, output_sample_rate_hz)?;

    let mut evaluated = Vec::new();
    let mut cumulative_coefficients = Sha256::new();
    cumulative_coefficients.update(b"eew-digital-chain-cumulative-coefficients-v2\0");
    let mut chain_stage_lineage = Sha256::new();
    chain_stage_lineage.update(b"eew-digital-chain-stage-lineage-v2\0");
    let mut declared_delay = 0.0_f64;
    let mut declared_correction = 0.0_f64;
    let mut inert_declared_delays = Vec::new();
    let mut total_coefficients = 0_usize;

    for stage in response.stages() {
        validate_stage_gain(stage)?;
        if stage.number() == shaped_stage_number {
            continue;
        }
        chain_stage_lineage.update(stage.number().to_be_bytes());
        chain_stage_lineage.update(stage.decoded_stage_sha256().as_bytes());
        let decimation = stage.decimation();
        if let Some(decimation) = decimation {
            declared_delay += decimation.delay_seconds();
            declared_correction += decimation.correction_seconds();
        }

        let prepared = prepare_transfer_function(stage)?;
        let Some((
            numerators,
            denominators,
            kind,
            coefficient_transfer_function,
            fir_symmetry,
            declared_numerator_count,
        )) = prepared
        else {
            if let Some(decimation) = decimation {
                inert_declared_delays.push((stage.number(), decimation.delay_seconds()));
            }
            continue;
        };

        if evaluated.len() == MAX_DIGITAL_CHAIN_STAGES {
            return Err(DigitalChainRejection::TooManyStages {
                observed: evaluated.len().saturating_add(1),
                maximum: MAX_DIGITAL_CHAIN_STAGES,
            });
        }
        let coefficient_count = numerators.len().checked_add(denominators.len()).ok_or(
            DigitalChainRejection::TooManyStageCoefficients {
                stage_number: stage.number(),
                observed: usize::MAX,
                maximum: MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE,
            },
        )?;
        if coefficient_count > MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE {
            return Err(DigitalChainRejection::TooManyStageCoefficients {
                stage_number: stage.number(),
                observed: coefficient_count,
                maximum: MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE,
            });
        }
        total_coefficients = total_coefficients.checked_add(coefficient_count).ok_or(
            DigitalChainRejection::TooManyChainCoefficients {
                observed: usize::MAX,
                maximum: MAX_DIGITAL_CHAIN_COEFFICIENTS,
            },
        )?;
        if total_coefficients > MAX_DIGITAL_CHAIN_COEFFICIENTS {
            return Err(DigitalChainRejection::TooManyChainCoefficients {
                observed: total_coefficients,
                maximum: MAX_DIGITAL_CHAIN_COEFFICIENTS,
            });
        }

        let rate_hz =
            *stage_rates
                .get(&stage.number())
                .ok_or(DigitalChainRejection::MissingStageRate {
                    stage_number: stage.number(),
                })?;
        let stage_gain = stage
            .stage_gain()
            .ok_or(DigitalChainRejection::MissingStageGain {
                stage_number: stage.number(),
            })?
            .value();
        let coefficient_sha256 = coefficient_hash(
            kind,
            coefficient_transfer_function,
            fir_symmetry,
            &numerators,
            &denominators,
        );
        cumulative_coefficients.update(stage.number().to_be_bytes());
        cumulative_coefficients.update(coefficient_sha256.as_bytes());
        evaluated.push(DigitalStage {
            number: stage.number(),
            kind,
            coefficient_transfer_function,
            fir_symmetry,
            decoded_stage_sha256: stage.decoded_stage_sha256(),
            coefficient_sha256,
            declared_numerator_count,
            numerators,
            denominators,
            rate_hz,
            decimation_factor: decimation.map_or(1, |value| value.factor()),
            stage_gain,
            declared_delay_seconds: decimation.map(|value| value.delay_seconds()),
            declared_correction_seconds: decimation.map(|value| value.correction_seconds()),
        });
    }

    let chain_stage_lineage_sha256 = ContentHash::from_bytes(chain_stage_lineage.finalize().into());
    let cumulative_coefficient_sha256 =
        ContentHash::from_bytes(cumulative_coefficients.finalize().into());
    let evaluation_frequency_step_hz =
        (passband_high_hz - passband_low_hz) / f64::from(EVALUATION_POINTS - 1);

    if evaluated.is_empty() {
        let mut rejections = Vec::new();
        for (stage_number, stage_delay) in inert_declared_delays {
            if stage_delay != 0.0 {
                rejections.push(DigitalChainRejection::DeclaredDelayDisagrees {
                    stage_number,
                    derived_seconds: 0.0,
                    declared_seconds: stage_delay,
                    resolution_delta_seconds: 0.0,
                    allowed_seconds: variation_allowed,
                });
            }
        }
        let residual_delay_seconds = -declared_correction;
        if residual_delay_seconds.abs() > residual_allowed {
            rejections.push(DigitalChainRejection::ResidualDelayExceeded {
                residual_seconds: residual_delay_seconds,
                resolution_delta_seconds: 0.0,
                allowed_seconds: residual_allowed,
            });
        }
        let verdict = if rejections.is_empty() {
            DigitalChainVerdict::NoDigitalChain
        } else {
            DigitalChainVerdict::Rejected
        };
        return Ok(DigitalChainProfile {
            profile_identity: DIGITAL_CHAIN_PROFILE_IDENTITY,
            evaluation_identity: DIGITAL_CHAIN_EVALUATION_IDENTITY,
            extrema_semantics: DIGITAL_CHAIN_EXTREMA_SEMANTICS,
            stages: Vec::new(),
            chain_stage_lineage_sha256,
            cumulative_coefficient_sha256,
            passband_low_hz,
            passband_high_hz,
            evaluation_points: EVALUATION_POINTS,
            evaluation_frequency_step_hz,
            anchor_frequency_hz,
            maximum_magnitude_deviation: 0.0,
            rms_magnitude_deviation: 0.0,
            intrinsic_delay_seconds: 0.0,
            group_delay_variation_seconds: 0.0,
            declared_delay_seconds: declared_delay,
            declared_correction_seconds: declared_correction,
            residual_delay_seconds,
            resolution_check: None,
            tolerances,
            rejections,
            verdict,
        });
    }

    let anchor = cumulative_magnitude(&evaluated, anchor_frequency_hz)?;
    if anchor == 0.0 {
        return Err(DigitalChainRejection::NonFiniteEvaluation {
            stage_number: evaluated[0].number,
            frequency_hz: anchor_frequency_hz,
        });
    }
    let check = evaluate_sweep(
        &evaluated,
        anchor,
        passband_low_hz,
        passband_high_hz,
        RESOLUTION_CHECK_POINTS,
    )?;
    let fine = evaluate_sweep(
        &evaluated,
        anchor,
        passband_low_hz,
        passband_high_hz,
        EVALUATION_POINTS,
    )?;
    validate_resolution(&evaluated, &check, &fine)?;

    let maximum_delta =
        (fine.maximum_magnitude_deviation - check.maximum_magnitude_deviation).abs();
    let rms_delta = (fine.rms_magnitude_deviation - check.rms_magnitude_deviation).abs();
    let intrinsic_delay_delta =
        (fine.intrinsic_delay_seconds - check.intrinsic_delay_seconds).abs();
    let variation_delta =
        (fine.group_delay_variation_seconds - check.group_delay_variation_seconds).abs();
    let resolution_check = DigitalChainResolutionCheck {
        check_points: RESOLUTION_CHECK_POINTS,
        fine_points: EVALUATION_POINTS,
        check_frequency_step_hz: (passband_high_hz - passband_low_hz)
            / f64::from(RESOLUTION_CHECK_POINTS - 1),
        fine_frequency_step_hz: evaluation_frequency_step_hz,
        maximum_magnitude_deviation_check: check.maximum_magnitude_deviation,
        maximum_magnitude_deviation_fine: fine.maximum_magnitude_deviation,
        maximum_magnitude_deviation_delta: maximum_delta,
        rms_magnitude_deviation_check: check.rms_magnitude_deviation,
        rms_magnitude_deviation_fine: fine.rms_magnitude_deviation,
        rms_magnitude_deviation_delta: rms_delta,
        intrinsic_delay_check_seconds: check.intrinsic_delay_seconds,
        intrinsic_delay_fine_seconds: fine.intrinsic_delay_seconds,
        intrinsic_delay_delta_seconds: intrinsic_delay_delta,
        group_delay_variation_check_seconds: check.group_delay_variation_seconds,
        group_delay_variation_fine_seconds: fine.group_delay_variation_seconds,
        group_delay_variation_delta_seconds: variation_delta,
    };

    let mut rejections = Vec::new();
    let conservative_maximum = fine.maximum_magnitude_deviation + maximum_delta;
    let conservative_rms = fine.rms_magnitude_deviation + rms_delta;
    if conservative_maximum > tolerances.maximum_magnitude_deviation
        || conservative_rms > tolerances.rms_magnitude_deviation
    {
        rejections.push(DigitalChainRejection::MagnitudeDeviationExceeded {
            maximum: conservative_maximum,
            rms: conservative_rms,
            maximum_allowed: tolerances.maximum_magnitude_deviation,
            rms_allowed: tolerances.rms_magnitude_deviation,
        });
    }

    let conservative_variation = fine.group_delay_variation_seconds + variation_delta;
    if conservative_variation > variation_allowed {
        rejections.push(DigitalChainRejection::GroupDelayVariationExceeded {
            variation_seconds: fine.group_delay_variation_seconds,
            resolution_delta_seconds: variation_delta,
            allowed_seconds: variation_allowed,
        });
    }

    let mut stages = Vec::with_capacity(evaluated.len());
    for (index, stage) in evaluated.iter().enumerate() {
        let stage_fine = fine.stage_delays[index];
        let stage_check = check.stage_delays[index];
        let stage_mean_delta = (stage_fine.mean_seconds - stage_check.mean_seconds).abs();
        let stage_variation_delta =
            (stage_fine.variation_seconds - stage_check.variation_seconds).abs();
        let declared_delay_residual_seconds = stage
            .declared_delay_seconds
            .map(|declared| stage_fine.mean_seconds - declared);
        match (
            stage.declared_delay_seconds,
            stage.numerators.len(),
            stage.denominators.len(),
        ) {
            (Some(declared), _, _) => {
                if (stage_fine.mean_seconds - declared).abs() + stage_mean_delta > variation_allowed
                {
                    rejections.push(DigitalChainRejection::DeclaredDelayDisagrees {
                        stage_number: stage.number,
                        derived_seconds: stage_fine.mean_seconds,
                        declared_seconds: declared,
                        resolution_delta_seconds: stage_mean_delta,
                        allowed_seconds: variation_allowed,
                    });
                }
            }
            (None, 0 | 1, 0) => {}
            (None, _, _) => {
                rejections.push(DigitalChainRejection::MissingDelayDeclaration {
                    stage_number: stage.number,
                });
            }
        }
        stages.push(DigitalChainStageProfile {
            stage_number: stage.number,
            kind: stage.kind,
            coefficient_transfer_function: stage.coefficient_transfer_function,
            fir_symmetry: stage.fir_symmetry,
            decoded_stage_sha256: stage.decoded_stage_sha256,
            coefficient_sha256: stage.coefficient_sha256,
            declared_numerator_coefficient_count: stage.declared_numerator_count,
            evaluated_numerator_coefficient_count: stage.numerators.len(),
            denominator_coefficient_count: stage.denominators.len(),
            input_sample_rate_hz: stage.rate_hz,
            decimation_factor: stage.decimation_factor,
            stage_gain: stage.stage_gain,
            declared_delay_seconds: stage.declared_delay_seconds,
            declared_correction_seconds: stage.declared_correction_seconds,
            intrinsic_delay_seconds: stage_fine.mean_seconds,
            intrinsic_delay_resolution_delta_seconds: stage_mean_delta,
            group_delay_variation_seconds: stage_fine.variation_seconds,
            group_delay_variation_resolution_delta_seconds: stage_variation_delta,
            declared_delay_residual_seconds,
        });
    }

    let residual_delay_seconds = fine.intrinsic_delay_seconds - declared_correction;
    if residual_delay_seconds.abs() + intrinsic_delay_delta > residual_allowed {
        rejections.push(DigitalChainRejection::ResidualDelayExceeded {
            residual_seconds: residual_delay_seconds,
            resolution_delta_seconds: intrinsic_delay_delta,
            allowed_seconds: residual_allowed,
        });
    }
    let verdict = if rejections.is_empty() {
        DigitalChainVerdict::PassbandEquivalent
    } else {
        DigitalChainVerdict::Rejected
    };
    Ok(DigitalChainProfile {
        profile_identity: DIGITAL_CHAIN_PROFILE_IDENTITY,
        evaluation_identity: DIGITAL_CHAIN_EVALUATION_IDENTITY,
        extrema_semantics: DIGITAL_CHAIN_EXTREMA_SEMANTICS,
        stages,
        chain_stage_lineage_sha256,
        cumulative_coefficient_sha256,
        passband_low_hz,
        passband_high_hz,
        evaluation_points: EVALUATION_POINTS,
        evaluation_frequency_step_hz,
        anchor_frequency_hz,
        maximum_magnitude_deviation: fine.maximum_magnitude_deviation,
        rms_magnitude_deviation: fine.rms_magnitude_deviation,
        intrinsic_delay_seconds: fine.intrinsic_delay_seconds,
        group_delay_variation_seconds: fine.group_delay_variation_seconds,
        declared_delay_seconds: declared_delay,
        declared_correction_seconds: declared_correction,
        residual_delay_seconds,
        resolution_check: Some(resolution_check),
        tolerances,
        rejections,
        verdict,
    })
}

/// Measures a response's digital chain and returns only admitted profiles.
///
/// This is the production admission API. Use [`assess_digital_chain`] for an
/// evidence report that must retain every successfully measured failed limit.
///
/// # Errors
///
/// Returns a structural measurement failure or the first deterministic failed
/// admission limit.
pub fn measure_digital_chain(
    response: &AdmittedInstrumentResponse,
    shaped_stage_number: u32,
    output_sample_rate_hz: f64,
    passband_low_hz: f64,
    passband_high_hz: f64,
    anchor_frequency_hz: f64,
    tolerances: DigitalChainTolerances,
) -> Result<DigitalChainProfile, DigitalChainRejection> {
    let profile = assess_digital_chain(
        response,
        shaped_stage_number,
        output_sample_rate_hz,
        passband_low_hz,
        passband_high_hz,
        anchor_frequency_hz,
        tolerances,
    )?;
    if let Some(rejection) = profile.rejections.first() {
        return Err(rejection.clone());
    }
    Ok(profile)
}

/// Prepare the same bounded digital stage family used by
/// [`assess_digital_chain`] for complex-response evaluation.
///
/// The caller must still retain an assessment profile: this model contains
/// coefficients only for in-process design and intentionally carries no public
/// verdict or provenance surface.
pub(crate) fn digital_chain_response_model(
    response: &AdmittedInstrumentResponse,
    shaped_stage_number: u32,
    output_sample_rate_hz: f64,
) -> Result<DigitalChainResponseModel, DigitalChainRejection> {
    if !output_sample_rate_hz.is_finite() || output_sample_rate_hz <= 0.0 {
        return Err(DigitalChainRejection::InvalidMeasurementInput {
            field: "output_sample_rate_hz",
            observed: output_sample_rate_hz,
        });
    }
    if response.stages().len() > MAX_DIGITAL_CHAIN_STAGES {
        return Err(DigitalChainRejection::TooManyStages {
            observed: response.stages().len(),
            maximum: MAX_DIGITAL_CHAIN_STAGES,
        });
    }
    if !response
        .stages()
        .iter()
        .any(|stage| stage.number() == shaped_stage_number)
    {
        return Err(DigitalChainRejection::MissingShapedStage {
            stage_number: shaped_stage_number,
        });
    }
    let rates = stage_rates(response, shaped_stage_number, output_sample_rate_hz)?;
    let mut stages = Vec::new();
    let mut total_coefficients = 0_usize;
    for stage in response.stages() {
        validate_stage_gain(stage)?;
        if stage.number() == shaped_stage_number {
            continue;
        }
        let Some((
            numerators,
            denominators,
            kind,
            coefficient_transfer_function,
            fir_symmetry,
            declared_numerator_count,
        )) = prepare_transfer_function(stage)?
        else {
            continue;
        };
        if stages.len() == MAX_DIGITAL_CHAIN_STAGES {
            return Err(DigitalChainRejection::TooManyStages {
                observed: stages.len().saturating_add(1),
                maximum: MAX_DIGITAL_CHAIN_STAGES,
            });
        }
        let coefficient_count = numerators.len().checked_add(denominators.len()).ok_or(
            DigitalChainRejection::TooManyStageCoefficients {
                stage_number: stage.number(),
                observed: usize::MAX,
                maximum: MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE,
            },
        )?;
        if coefficient_count > MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE {
            return Err(DigitalChainRejection::TooManyStageCoefficients {
                stage_number: stage.number(),
                observed: coefficient_count,
                maximum: MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE,
            });
        }
        total_coefficients = total_coefficients.checked_add(coefficient_count).ok_or(
            DigitalChainRejection::TooManyChainCoefficients {
                observed: usize::MAX,
                maximum: MAX_DIGITAL_CHAIN_COEFFICIENTS,
            },
        )?;
        if total_coefficients > MAX_DIGITAL_CHAIN_COEFFICIENTS {
            return Err(DigitalChainRejection::TooManyChainCoefficients {
                observed: total_coefficients,
                maximum: MAX_DIGITAL_CHAIN_COEFFICIENTS,
            });
        }
        let rate_hz =
            *rates
                .get(&stage.number())
                .ok_or(DigitalChainRejection::MissingStageRate {
                    stage_number: stage.number(),
                })?;
        let gain = stage
            .stage_gain()
            .ok_or(DigitalChainRejection::MissingStageGain {
                stage_number: stage.number(),
            })?;
        stages.push(DigitalStage {
            number: stage.number(),
            kind,
            coefficient_transfer_function,
            fir_symmetry,
            decoded_stage_sha256: stage.decoded_stage_sha256(),
            coefficient_sha256: coefficient_hash(
                kind,
                coefficient_transfer_function,
                fir_symmetry,
                &numerators,
                &denominators,
            ),
            declared_numerator_count,
            numerators,
            denominators,
            rate_hz,
            decimation_factor: stage.decimation().map_or(1, |value| value.factor()),
            stage_gain: gain.value(),
            declared_delay_seconds: stage.decimation().map(|value| value.delay_seconds()),
            declared_correction_seconds: stage.decimation().map(|value| value.correction_seconds()),
        });
    }
    Ok(DigitalChainResponseModel { stages })
}

fn validate_measurement_inputs(
    response: &AdmittedInstrumentResponse,
    shaped_stage_number: u32,
    output_sample_rate_hz: f64,
    passband_low_hz: f64,
    passband_high_hz: f64,
    anchor_frequency_hz: f64,
    tolerances: DigitalChainTolerances,
) -> Result<(f64, f64), DigitalChainRejection> {
    for (field, observed) in [
        ("output_sample_rate_hz", output_sample_rate_hz),
        ("passband_low_hz", passband_low_hz),
        ("passband_high_hz", passband_high_hz),
        ("anchor_frequency_hz", anchor_frequency_hz),
    ] {
        if !observed.is_finite() || observed <= 0.0 {
            return Err(DigitalChainRejection::InvalidMeasurementInput { field, observed });
        }
    }
    if passband_low_hz >= passband_high_hz {
        return Err(DigitalChainRejection::InvalidMeasurementInput {
            field: "passband_low_hz_must_be_less_than_passband_high_hz",
            observed: passband_low_hz,
        });
    }
    let nyquist_hz = output_sample_rate_hz / 2.0;
    if passband_high_hz >= nyquist_hz {
        return Err(DigitalChainRejection::PassbandAtOrAboveNyquist {
            passband_high_hz,
            output_sample_rate_hz,
            nyquist_hz,
        });
    }
    if anchor_frequency_hz >= nyquist_hz {
        return Err(DigitalChainRejection::AnchorAtOrAboveNyquist {
            anchor_frequency_hz,
            output_sample_rate_hz,
            nyquist_hz,
        });
    }
    for (field, observed) in [
        (
            "maximum_magnitude_deviation",
            tolerances.maximum_magnitude_deviation,
        ),
        (
            "rms_magnitude_deviation",
            tolerances.rms_magnitude_deviation,
        ),
    ] {
        if !observed.is_finite() || observed < 0.0 {
            return Err(DigitalChainRejection::InvalidFloatingTolerance { field, observed });
        }
    }
    let variation_allowed = tolerance_seconds(
        "group_delay_variation_nanos",
        tolerances.group_delay_variation_nanos,
    )?;
    let residual_allowed =
        tolerance_seconds("residual_delay_nanos", tolerances.residual_delay_nanos)?;
    if response.stages().len() > MAX_DIGITAL_CHAIN_STAGES {
        return Err(DigitalChainRejection::TooManyStages {
            observed: response.stages().len(),
            maximum: MAX_DIGITAL_CHAIN_STAGES,
        });
    }
    let Some(shaped_stage) = response
        .stages()
        .iter()
        .find(|stage| stage.number() == shaped_stage_number)
    else {
        return Err(DigitalChainRejection::MissingShapedStage {
            stage_number: shaped_stage_number,
        });
    };
    let valid_shaped = matches!(
        shaped_stage.transfer_function(),
        AdmittedResponseTransferFunction::PolesZeros {
            transfer_function_type,
            zeros,
            poles,
            ..
        } if *transfer_function_type != ResponsePoleZeroTransferFunction::DigitalZTransform
            && (!zeros.is_empty() || !poles.is_empty())
    );
    if !valid_shaped {
        return Err(DigitalChainRejection::InvalidShapedStage {
            stage_number: shaped_stage_number,
            kind: shaped_stage.transfer_function().kind(),
        });
    }
    Ok((variation_allowed, residual_allowed))
}

fn validate_stage_gain(stage: &AdmittedResponseStage) -> Result<(), DigitalChainRejection> {
    let Some(gain) = stage.stage_gain() else {
        return Err(DigitalChainRejection::MissingStageGain {
            stage_number: stage.number(),
        });
    };
    if !gain.value().is_finite()
        || gain.value() <= 0.0
        || !gain.frequency_hz().is_finite()
        || gain.frequency_hz() < 0.0
    {
        return Err(DigitalChainRejection::InvalidStageGain {
            stage_number: stage.number(),
            value: gain.value(),
            frequency_hz: gain.frequency_hz(),
        });
    }
    Ok(())
}

type PreparedTransferFunction = (
    Vec<f64>,
    Vec<f64>,
    ResponseTransferFunctionKind,
    Option<ResponseCoefficientTransferFunction>,
    Option<ResponseFirSymmetry>,
    usize,
);

fn prepare_transfer_function(
    stage: &AdmittedResponseStage,
) -> Result<Option<PreparedTransferFunction>, DigitalChainRejection> {
    match stage.transfer_function() {
        AdmittedResponseTransferFunction::GainOnly => Ok(None),
        AdmittedResponseTransferFunction::PolesZeros { zeros, poles, .. }
            if zeros.is_empty() && poles.is_empty() =>
        {
            Ok(None)
        }
        AdmittedResponseTransferFunction::Coefficients {
            numerators,
            denominators,
            ..
        } if numerators.is_empty() && denominators.is_empty() => Ok(None),
        AdmittedResponseTransferFunction::Coefficients {
            transfer_function_type,
            numerators,
            denominators,
        } => {
            if *transfer_function_type != ResponseCoefficientTransferFunction::Digital {
                return Err(
                    DigitalChainRejection::UnsupportedCoefficientTransferFunction {
                        stage_number: stage.number(),
                        observed: *transfer_function_type,
                    },
                );
            }
            if numerators.is_empty() {
                return Err(DigitalChainRejection::MissingNumeratorCoefficients {
                    stage_number: stage.number(),
                });
            }
            Ok(Some((
                numerators.clone(),
                denominators.clone(),
                ResponseTransferFunctionKind::Coefficients,
                Some(*transfer_function_type),
                None,
                numerators.len(),
            )))
        }
        AdmittedResponseTransferFunction::Fir {
            symmetry,
            numerator_coefficients,
        } => {
            if numerator_coefficients.is_empty() {
                return Err(DigitalChainRejection::MissingNumeratorCoefficients {
                    stage_number: stage.number(),
                });
            }
            let expanded = expand_fir(stage.number(), *symmetry, numerator_coefficients)?;
            Ok(Some((
                expanded,
                Vec::new(),
                ResponseTransferFunctionKind::Fir,
                None,
                Some(*symmetry),
                numerator_coefficients.len(),
            )))
        }
        transfer => Err(DigitalChainRejection::UnsupportedStage {
            stage_number: stage.number(),
            kind: transfer.kind(),
        }),
    }
}

fn expand_fir(
    stage_number: u32,
    symmetry: ResponseFirSymmetry,
    coefficients: &[f64],
) -> Result<Vec<f64>, DigitalChainRejection> {
    let expanded_length = match symmetry {
        ResponseFirSymmetry::None => Some(coefficients.len()),
        ResponseFirSymmetry::Even => coefficients.len().checked_mul(2),
        ResponseFirSymmetry::Odd => coefficients
            .len()
            .checked_mul(2)
            .and_then(|value| value.checked_sub(1)),
    }
    .ok_or(DigitalChainRejection::TooManyStageCoefficients {
        stage_number,
        observed: usize::MAX,
        maximum: MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE,
    })?;
    if expanded_length > MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE {
        return Err(DigitalChainRejection::TooManyStageCoefficients {
            stage_number,
            observed: expanded_length,
            maximum: MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE,
        });
    }
    let mut expanded = Vec::with_capacity(expanded_length);
    expanded.extend_from_slice(coefficients);
    match symmetry {
        ResponseFirSymmetry::None => {}
        ResponseFirSymmetry::Even => expanded.extend(coefficients.iter().rev().copied()),
        ResponseFirSymmetry::Odd => {
            expanded.extend(coefficients[..coefficients.len() - 1].iter().rev().copied());
        }
    }
    Ok(expanded)
}

/// Resolve stage rates backwards from the actual output rate.
///
/// A coefficient stage without decimation inherits the downstream rate. This
/// avoids evaluating it at the final output rate when a later stage decimates.
fn stage_rates(
    response: &AdmittedInstrumentResponse,
    shaped_stage_number: u32,
    output_sample_rate_hz: f64,
) -> Result<BTreeMap<u32, f64>, DigitalChainRejection> {
    let mut downstream_rate_hz = output_sample_rate_hz;
    let mut rates = BTreeMap::new();
    for stage in response.stages().iter().rev() {
        if stage.number() == shaped_stage_number {
            continue;
        }
        let stage_rate_hz = if let Some(decimation) = stage.decimation() {
            let declared_input_hz = decimation.input_sample_rate_hz();
            let factor = decimation.factor();
            if !declared_input_hz.is_finite() || declared_input_hz <= 0.0 || factor == 0 {
                return Err(DigitalChainRejection::MissingStageRate {
                    stage_number: stage.number(),
                });
            }
            let declared_output_hz = declared_input_hz / f64::from(factor);
            if !rates_match(declared_output_hz, downstream_rate_hz) {
                return Err(DigitalChainRejection::StageRateDoesNotCompose {
                    stage_number: stage.number(),
                    expected_hz: downstream_rate_hz,
                    declared_hz: declared_output_hz,
                });
            }
            downstream_rate_hz = declared_input_hz;
            declared_input_hz
        } else {
            downstream_rate_hz
        };
        rates.insert(stage.number(), stage_rate_hz);
    }
    Ok(rates)
}

fn rates_match(left: f64, right: f64) -> bool {
    let scale = left.abs().max(right.abs());
    scale.is_finite() && scale > 0.0 && (left - right).abs() <= scale * 1.0e-9
}

fn coefficient_hash(
    kind: ResponseTransferFunctionKind,
    coefficient_transfer_function: Option<ResponseCoefficientTransferFunction>,
    fir_symmetry: Option<ResponseFirSymmetry>,
    numerators: &[f64],
    denominators: &[f64],
) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-digital-stage-evaluated-coefficients-v2\0");
    match kind {
        ResponseTransferFunctionKind::Coefficients => hasher.update(b"coefficients\0"),
        ResponseTransferFunctionKind::Fir => hasher.update(b"fir\0"),
        ResponseTransferFunctionKind::GainOnly => hasher.update(b"gain-only\0"),
        ResponseTransferFunctionKind::PolesZeros => hasher.update(b"poles-zeros\0"),
    }
    match coefficient_transfer_function {
        Some(ResponseCoefficientTransferFunction::Digital) => hasher.update(b"digital\0"),
        Some(ResponseCoefficientTransferFunction::AnalogHertz) => {
            hasher.update(b"analog-hertz\0");
        }
        Some(ResponseCoefficientTransferFunction::AnalogRadiansPerSecond) => {
            hasher.update(b"analog-radians-per-second\0");
        }
        None => hasher.update(b"no-coefficient-family\0"),
    }
    match fir_symmetry {
        Some(ResponseFirSymmetry::None) => hasher.update(b"fir-none\0"),
        Some(ResponseFirSymmetry::Even) => hasher.update(b"fir-even-expanded\0"),
        Some(ResponseFirSymmetry::Odd) => hasher.update(b"fir-odd-expanded\0"),
        None => hasher.update(b"no-fir-symmetry\0"),
    }
    hasher.update(
        u64::try_from(numerators.len())
            .unwrap_or(u64::MAX)
            .to_be_bytes(),
    );
    for coefficient in numerators {
        hasher.update(coefficient.to_bits().to_be_bytes());
    }
    hasher.update(
        u64::try_from(denominators.len())
            .unwrap_or(u64::MAX)
            .to_be_bytes(),
    );
    for coefficient in denominators {
        hasher.update(coefficient.to_bits().to_be_bytes());
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

fn evaluate_sweep(
    stages: &[DigitalStage],
    anchor: f64,
    passband_low_hz: f64,
    passband_high_hz: f64,
    points: u32,
) -> Result<SweepMetrics, DigitalChainRejection> {
    let intervals = points - 1;
    let mut maximum = 0.0_f64;
    let mut weighted_square_sum = 0.0_f64;
    let mut weighted_delay_sum = 0.0_f64;
    let mut delay_low = f64::INFINITY;
    let mut delay_high = f64::NEG_INFINITY;
    let mut stage_accumulators = vec![StageDelayAccumulator::new(); stages.len()];
    for point in 0..points {
        let fraction = f64::from(point) / f64::from(intervals);
        let frequency_hz = if point == intervals {
            passband_high_hz
        } else {
            (passband_high_hz - passband_low_hz).mul_add(fraction, passband_low_hz)
        };
        let weight = if point == 0 || point == intervals {
            0.5
        } else {
            1.0
        };
        let mut magnitude = 1.0_f64;
        let mut delay = 0.0_f64;
        for (index, stage) in stages.iter().enumerate() {
            let Some((stage_magnitude, stage_delay)) = stage.evaluate(frequency_hz) else {
                return Err(DigitalChainRejection::NonFiniteEvaluation {
                    stage_number: stage.number,
                    frequency_hz,
                });
            };
            magnitude *= stage_magnitude;
            delay += stage_delay;
            stage_accumulators[index].observe(stage_delay, weight);
        }
        let deviation = (magnitude / anchor - 1.0).abs();
        if !deviation.is_finite() || !delay.is_finite() {
            return Err(DigitalChainRejection::NonFiniteEvaluation {
                stage_number: stages[0].number,
                frequency_hz,
            });
        }
        maximum = maximum.max(deviation);
        weighted_square_sum = deviation.mul_add(deviation * weight, weighted_square_sum);
        weighted_delay_sum = delay.mul_add(weight, weighted_delay_sum);
        delay_low = delay_low.min(delay);
        delay_high = delay_high.max(delay);
    }
    let divisor = f64::from(intervals);
    let rms = (weighted_square_sum / divisor).sqrt();
    let intrinsic_delay_seconds = weighted_delay_sum / divisor;
    let group_delay_variation_seconds = delay_high - delay_low;
    let stage_delays = stage_accumulators
        .into_iter()
        .map(|accumulator| StageDelayMetrics {
            mean_seconds: accumulator.weighted_sum / divisor,
            variation_seconds: accumulator.high - accumulator.low,
        })
        .collect();
    if !rms.is_finite()
        || !intrinsic_delay_seconds.is_finite()
        || !group_delay_variation_seconds.is_finite()
    {
        return Err(DigitalChainRejection::NonFiniteEvaluation {
            stage_number: stages[0].number,
            frequency_hz: passband_low_hz,
        });
    }
    Ok(SweepMetrics {
        maximum_magnitude_deviation: maximum,
        rms_magnitude_deviation: rms,
        intrinsic_delay_seconds,
        group_delay_variation_seconds,
        stage_delays,
    })
}

fn validate_resolution(
    stages: &[DigitalStage],
    check: &SweepMetrics,
    fine: &SweepMetrics,
) -> Result<(), DigitalChainRejection> {
    resolution_difference(
        None,
        "maximum_magnitude_deviation",
        check.maximum_magnitude_deviation,
        fine.maximum_magnitude_deviation,
        MAX_RESOLUTION_MAGNITUDE_DELTA,
    )?;
    resolution_difference(
        None,
        "rms_magnitude_deviation",
        check.rms_magnitude_deviation,
        fine.rms_magnitude_deviation,
        MAX_RESOLUTION_MAGNITUDE_DELTA,
    )?;
    resolution_difference(
        None,
        "intrinsic_delay_seconds",
        check.intrinsic_delay_seconds,
        fine.intrinsic_delay_seconds,
        MAX_RESOLUTION_DELAY_DELTA_SECONDS,
    )?;
    resolution_difference(
        None,
        "group_delay_variation_seconds",
        check.group_delay_variation_seconds,
        fine.group_delay_variation_seconds,
        MAX_RESOLUTION_DELAY_DELTA_SECONDS,
    )?;
    for (index, stage) in stages.iter().enumerate() {
        resolution_difference(
            Some(stage.number),
            "stage_intrinsic_delay_seconds",
            check.stage_delays[index].mean_seconds,
            fine.stage_delays[index].mean_seconds,
            MAX_RESOLUTION_DELAY_DELTA_SECONDS,
        )?;
        resolution_difference(
            Some(stage.number),
            "stage_group_delay_variation_seconds",
            check.stage_delays[index].variation_seconds,
            fine.stage_delays[index].variation_seconds,
            MAX_RESOLUTION_DELAY_DELTA_SECONDS,
        )?;
    }
    Ok(())
}

fn resolution_difference(
    stage_number: Option<u32>,
    quantity: &'static str,
    check_value: f64,
    fine_value: f64,
    allowed_difference: f64,
) -> Result<(), DigitalChainRejection> {
    let difference = (fine_value - check_value).abs();
    if difference > allowed_difference {
        return Err(DigitalChainRejection::EvaluationResolutionDidNotConverge {
            stage_number,
            quantity,
            check_value,
            fine_value,
            difference,
            allowed_difference,
        });
    }
    Ok(())
}

fn cumulative_magnitude(
    stages: &[DigitalStage],
    frequency_hz: f64,
) -> Result<f64, DigitalChainRejection> {
    let mut magnitude = 1.0_f64;
    for stage in stages {
        let Some((stage_magnitude, _)) = stage.evaluate(frequency_hz) else {
            return Err(DigitalChainRejection::NonFiniteEvaluation {
                stage_number: stage.number,
                frequency_hz,
            });
        };
        magnitude *= stage_magnitude;
    }
    if !magnitude.is_finite() {
        return Err(DigitalChainRejection::NonFiniteEvaluation {
            stage_number: stages[0].number,
            frequency_hz,
        });
    }
    Ok(magnitude)
}

/// `(sum b_n e^{-jwn}, Re{sum n b_n e^{-jwn} / sum b_n e^{-jwn}})`.
fn weighted_sums(coefficients: &[f64], omega: f64) -> Option<((f64, f64), f64)> {
    let mut sum = (0.0_f64, 0.0_f64);
    let mut weighted = (0.0_f64, 0.0_f64);
    for (index, coefficient) in coefficients.iter().enumerate() {
        let angle = -omega * index_as_f64(index);
        let (sin, cos) = angle.sin_cos();
        sum.0 += coefficient * cos;
        sum.1 += coefficient * sin;
        weighted.0 += coefficient * index_as_f64(index) * cos;
        weighted.1 += coefficient * index_as_f64(index) * sin;
    }
    if !sum.0.is_finite() || !sum.1.is_finite() {
        return None;
    }
    let magnitude_squared = sum.0.mul_add(sum.0, sum.1 * sum.1);
    if magnitude_squared == 0.0 || !magnitude_squared.is_finite() {
        return None;
    }
    let delay = weighted.0.mul_add(sum.0, weighted.1 * sum.1) / magnitude_squared;
    Some((sum, delay))
}

fn complex_abs(value: (f64, f64)) -> f64 {
    value.0.hypot(value.1)
}

fn complex_multiply(left: (f64, f64), right: (f64, f64)) -> (f64, f64) {
    (
        left.0.mul_add(right.0, -(left.1 * right.1)),
        left.0.mul_add(right.1, left.1 * right.0),
    )
}

fn complex_divide(numerator: (f64, f64), denominator: (f64, f64)) -> Option<(f64, f64)> {
    let norm = denominator
        .0
        .mul_add(denominator.0, denominator.1 * denominator.1);
    if !norm.is_finite() || norm == 0.0 {
        return None;
    }
    let value = (
        numerator
            .0
            .mul_add(denominator.0, numerator.1 * denominator.1)
            / norm,
        numerator
            .1
            .mul_add(denominator.0, -(numerator.0 * denominator.1))
            / norm,
    );
    (value.0.is_finite() && value.1.is_finite()).then_some(value)
}

/// Exact for every coefficient count this module admits.
fn index_as_f64(index: usize) -> f64 {
    f64::from(u32::try_from(index).unwrap_or(u32::MAX))
}

fn tolerance_seconds(field: &'static str, nanos: i64) -> Result<f64, DigitalChainRejection> {
    let value =
        u64::try_from(nanos).map_err(|_| DigitalChainRejection::InvalidNanosecondTolerance {
            field,
            observed: nanos,
        })?;
    Ok(Duration::from_nanos(value).as_secs_f64())
}

#[cfg(test)]
mod tests {
    use eew_ingest::ResponseFirSymmetry;

    use super::{
        DigitalChainRejection, DigitalStage, EVALUATION_POINTS,
        MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE, RESOLUTION_CHECK_POINTS, expand_fir,
        tolerance_seconds,
    };

    fn close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{actual:.12} against {expected:.12}"
        );
    }

    fn stage(numerators: Vec<f64>, denominators: Vec<f64>) -> DigitalStage {
        DigitalStage {
            number: 1,
            kind: eew_ingest::ResponseTransferFunctionKind::Coefficients,
            coefficient_transfer_function: None,
            fir_symmetry: None,
            decoded_stage_sha256: eew_domain::ContentHash::from_bytes([1_u8; 32]),
            coefficient_sha256: eew_domain::ContentHash::from_bytes([0_u8; 32]),
            declared_numerator_count: numerators.len(),
            numerators,
            denominators,
            rate_hz: 100.0,
            decimation_factor: 1,
            stage_gain: 1.0,
            declared_delay_seconds: None,
            declared_correction_seconds: None,
        }
    }

    #[test]
    fn a_single_unity_tap_is_transparent() {
        let stage = stage(vec![1.0], Vec::new());
        for frequency in [0.5_f64, 5.0, 20.0, 49.0] {
            let (magnitude, delay) = stage.evaluate(frequency).expect("finite");
            close(magnitude, 1.0, 1.0e-15);
            close(delay, 0.0, 1.0e-15);
        }
    }

    #[test]
    fn a_symmetric_filter_has_the_linear_phase_group_delay() {
        for taps in [vec![0.2, 0.6, 0.2], vec![0.1, 0.2, 0.4, 0.2, 0.1]] {
            let expected_samples = f64::from(u32::try_from(taps.len() - 1).expect("small")) / 2.0;
            let stage = stage(taps, Vec::new());
            for frequency in [0.5_f64, 5.0, 12.5, 20.0] {
                let (_, delay) = stage.evaluate(frequency).expect("finite");
                close(delay * 100.0, expected_samples, 1.0e-12);
            }
        }
    }

    #[test]
    fn an_asymmetric_filter_matches_its_closed_form_group_delay() {
        let a = 0.5_f64;
        let stage = stage(vec![1.0, a], Vec::new());
        for frequency in [0.5_f64, 5.0, 12.5, 20.0, 33.0] {
            let omega = std::f64::consts::TAU * frequency / 100.0;
            let expected =
                a.mul_add(a, a * omega.cos()) / (2.0 * a).mul_add(omega.cos(), a.mul_add(a, 1.0));
            let (magnitude, delay) = stage.evaluate(frequency).expect("finite");
            close(delay * 100.0, expected, 1.0e-12);
            let expected_magnitude = (2.0 * a).mul_add(omega.cos(), a.mul_add(a, 1.0)).sqrt();
            close(magnitude, expected_magnitude, 1.0e-12);
        }
    }

    #[test]
    fn a_denominator_contributes_the_opposite_delay() {
        let numerator = stage(vec![1.0, 0.5], Vec::new());
        let denominator = stage(vec![1.0], vec![1.0, 0.5]);
        for frequency in [0.5_f64, 5.0, 20.0] {
            let (_, forward) = numerator.evaluate(frequency).expect("finite");
            let (_, reverse) = denominator.evaluate(frequency).expect("finite");
            close(reverse, -forward, 1.0e-12);
        }
    }

    #[test]
    fn stationxml_fir_symmetry_is_expanded_before_evaluation() {
        assert_eq!(
            expand_fir(1, ResponseFirSymmetry::Odd, &[0.1, 0.4, 0.5]).expect("bounded"),
            [0.1, 0.4, 0.5, 0.4, 0.1]
        );
        assert_eq!(
            expand_fir(1, ResponseFirSymmetry::Even, &[0.1, 0.4, 0.5]).expect("bounded"),
            [0.1, 0.4, 0.5, 0.5, 0.4, 0.1]
        );
        let overbound_half = vec![0.0; MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE / 2 + 1];
        assert!(matches!(
            expand_fir(7, ResponseFirSymmetry::Even, &overbound_half),
            Err(DigitalChainRejection::TooManyStageCoefficients {
                stage_number: 7,
                ..
            })
        ));
    }

    #[test]
    fn the_fine_and_check_grids_are_nested_and_include_both_edges() {
        assert_eq!((EVALUATION_POINTS - 1) % (RESOLUTION_CHECK_POINTS - 1), 0);
    }

    #[test]
    fn nanosecond_tolerance_conversion_does_not_saturate_at_i32_max() {
        let converted = tolerance_seconds("test", i64::MAX).expect("non-negative");
        assert!(converted > 9_000_000_000.0);
        assert!(tolerance_seconds("test", -1).is_err());
    }
}
