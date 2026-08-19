//! Measured passband equivalence for a response's digital filter chain.
//!
//! ADR-0035. A datalogger applies an anti-alias FIR before it hands over
//! samples, and StationXML records it as stages with coefficients, a decimation
//! carrying the filter's group delay, and the correction the datalogger already
//! applied to the timestamps. Removing that filter properly is deconvolution
//! and belongs to Gate A. What this module does instead is *measure* the chain
//! and admit it only when the measurement shows it is equivalent to a
//! pass-through inside the detector's passband, to within tolerances taken from
//! the project's error budget.
//!
//! The measurement is retained in full, so an admission can be re-derived from
//! what was recorded rather than taken on trust. A chain that cannot be
//! measured, or measures outside tolerance, leaves the channel unavailable with
//! a reason naming the stage and the quantity.

use eew_domain::ContentHash;
use serde::Serialize;
use sha2::{Digest, Sha256};

use eew_ingest::{
    AdmittedInstrumentResponse, AdmittedResponseStage, AdmittedResponseTransferFunction,
    ResponseTransferFunctionKind,
};

/// Identity of the evaluation method, retained beside every measurement.
pub const DIGITAL_CHAIN_PROFILE_IDENTITY: &str = "eew.digital-chain-passband-equivalence/1";

/// Frequencies at which the band is sampled, endpoints included.
///
/// A filter's worst point inside a band is not generally at either edge, so the
/// band is swept rather than spot-checked. Two hundred and fifty-seven points
/// is dense enough that the maximum found is the maximum to well inside the
/// tolerance it is compared against, and cheap enough to run per response.
pub const EVALUATION_POINTS: u32 = 257;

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
    ///
    /// Frozen in ADR-0035 before any target stream was measured, by one stated
    /// allocation rule: a single unmodelled term in the instrument chain may
    /// consume at most one tenth of the tightest published budget it
    /// contributes to. The delay allowance is tightened by a further order of
    /// magnitude from that rule, because one tenth of the pick-error budget is
    /// a whole sample at 100 Hz and a whole sample of unexplained shift should
    /// be modelled rather than allowed.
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

/// One digital stage's identity and measured contribution.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DigitalChainStageProfile {
    pub stage_number: u32,
    pub kind: ResponseTransferFunctionKind,
    pub coefficient_sha256: ContentHash,
    pub input_sample_rate_hz: f64,
    pub decimation_factor: u32,
    pub stage_gain: Option<f64>,
    pub declared_delay_seconds: Option<f64>,
    pub declared_correction_seconds: Option<f64>,
}

/// A measured digital chain, retained whole so the verdict can be re-derived.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DigitalChainProfile {
    pub profile_identity: &'static str,
    pub stages: Vec<DigitalChainStageProfile>,
    pub cumulative_coefficient_sha256: ContentHash,
    pub passband_low_hz: f64,
    pub passband_high_hz: f64,
    pub evaluation_points: u32,
    pub anchor_frequency_hz: f64,
    /// Largest `||H(f)|/|H(anchor)| - 1|` found in the band.
    pub maximum_magnitude_deviation: f64,
    /// Root mean square of the same quantity across the band.
    pub rms_magnitude_deviation: f64,
    /// Mean coefficient-derived group delay across the band.
    pub intrinsic_delay_seconds: f64,
    /// Largest minus smallest coefficient-derived group delay in the band.
    pub group_delay_variation_seconds: f64,
    /// Sum of the stages' declared `Delay`, where any was declared.
    pub declared_delay_seconds: f64,
    /// Sum of the stages' declared `Correction`, where any was declared.
    pub declared_correction_seconds: f64,
    /// `intrinsic_delay_seconds - declared_correction_seconds`, carried onward.
    pub residual_delay_seconds: f64,
    pub tolerances: DigitalChainTolerances,
    pub verdict: DigitalChainVerdict,
}

/// What the measurement concluded.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DigitalChainVerdict {
    /// No digital stage shapes the signal, so there is nothing to bound.
    NoDigitalChain,
    /// Measured, and equivalent to a pass-through in band within tolerance.
    PassbandEquivalent,
}

/// Why a chain could not be admitted, naming the stage and the quantity.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "rejection", rename_all = "snake_case")]
pub enum DigitalChainRejection {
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
    MagnitudeDeviationExceeded {
        maximum: f64,
        rms: f64,
        maximum_allowed: f64,
        rms_allowed: f64,
    },
    DeclaredDelayDisagrees {
        derived_seconds: f64,
        declared_seconds: f64,
        allowed_seconds: f64,
    },
    ResidualDelayExceeded {
        residual_seconds: f64,
        allowed_seconds: f64,
    },
    GroupDelayVariationExceeded {
        variation_seconds: f64,
        allowed_seconds: f64,
    },
}

/// One digital stage, reduced to what the evaluation needs.
struct DigitalStage {
    number: u32,
    numerators: Vec<f64>,
    denominators: Vec<f64>,
    rate_hz: f64,
}

impl DigitalStage {
    /// `H(f)` and the numerator/denominator sums the group delay needs.
    ///
    /// For `H(w) = sum_n b_n e^{-jwn}`, the group delay in samples is
    /// `Re{ sum_n n b_n e^{-jwn} / sum_n b_n e^{-jwn} }`, which is the ratio of
    /// the two sums accumulated here. An IIR stage's delay is the numerator's
    /// less the denominator's, so both are evaluated the same way.
    fn evaluate(&self, frequency_hz: f64) -> Option<(f64, f64)> {
        let omega = std::f64::consts::TAU * frequency_hz / self.rate_hz;
        let (numerator, numerator_delay) = weighted_sums(&self.numerators, omega)?;
        let (denominator, denominator_delay) = if self.denominators.is_empty() {
            ((1.0, 0.0), 0.0)
        } else {
            weighted_sums(&self.denominators, omega)?
        };
        let magnitude = complex_abs(numerator) / complex_abs(denominator);
        if !magnitude.is_finite() || complex_abs(denominator) == 0.0 {
            return None;
        }
        let delay_samples = numerator_delay - denominator_delay;
        if !delay_samples.is_finite() {
            return None;
        }
        Some((magnitude, delay_samples / self.rate_hz))
    }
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
    // Re{weighted / sum} = (a*c + b*d) / |sum|^2 for weighted = a+jb, sum = c+jd.
    let delay = weighted.0.mul_add(sum.0, weighted.1 * sum.1) / magnitude_squared;
    Some((sum, delay))
}

fn complex_abs(value: (f64, f64)) -> f64 {
    value.0.hypot(value.1)
}

/// Exact for every coefficient count a response can carry.
fn index_as_f64(index: usize) -> f64 {
    // A stage's coefficient count is bounded by StationXML admission long
    // before it approaches the range where a usize stops converting exactly.
    f64::from(u32::try_from(index).unwrap_or(u32::MAX))
}

/// Measures a response's digital chain against the frozen tolerances.
///
/// `shaped_stage_number` is the analogue stage the correction removes; it is
/// excluded, because a stage that is modelled is not a stage that needs
/// bounding. Every remaining stage that shapes the signal is measured.
///
/// # Errors
///
/// Returns the structured reason the chain could not be admitted.
pub fn measure_digital_chain(
    response: &AdmittedInstrumentResponse,
    shaped_stage_number: u32,
    output_sample_rate_hz: f64,
    passband_low_hz: f64,
    passband_high_hz: f64,
    anchor_frequency_hz: f64,
    tolerances: DigitalChainTolerances,
) -> Result<DigitalChainProfile, DigitalChainRejection> {
    let mut stages = Vec::new();
    let mut evaluated = Vec::new();
    let mut cumulative = Sha256::new();
    cumulative.update(DIGITAL_CHAIN_PROFILE_IDENTITY.as_bytes());
    let mut declared_delay = 0.0_f64;
    let mut declared_correction = 0.0_f64;

    for stage in response.stages() {
        if stage.number() == shaped_stage_number {
            continue;
        }
        let (numerators, denominators, kind) = match stage.transfer_function() {
            AdmittedResponseTransferFunction::GainOnly => (Vec::new(), Vec::new(), None),
            AdmittedResponseTransferFunction::PolesZeros { zeros, poles, .. }
                if zeros.is_empty() && poles.is_empty() =>
            {
                (Vec::new(), Vec::new(), None)
            }
            AdmittedResponseTransferFunction::Coefficients {
                numerators,
                denominators,
                ..
            } if numerators.is_empty() && denominators.is_empty() => (Vec::new(), Vec::new(), None),
            AdmittedResponseTransferFunction::Coefficients {
                numerators,
                denominators,
                ..
            } => (
                numerators.clone(),
                denominators.clone(),
                Some(ResponseTransferFunctionKind::Coefficients),
            ),
            AdmittedResponseTransferFunction::Fir {
                numerator_coefficients,
                ..
            } => (
                numerator_coefficients.clone(),
                Vec::new(),
                Some(ResponseTransferFunctionKind::Fir),
            ),
            // A second poles-and-zeros stage is analogue shaping the correction
            // does not model, and bounding it would be claiming otherwise.
            transfer => {
                return Err(DigitalChainRejection::UnsupportedStage {
                    stage_number: stage.number(),
                    kind: transfer.kind(),
                });
            }
        };

        let decimation = stage.decimation();
        if let Some(decimation) = decimation {
            declared_delay += decimation.delay_seconds();
            declared_correction += decimation.correction_seconds();
        }

        let Some(kind) = kind else {
            // Inert: it contributes no shape and no delay, so it is recorded as
            // part of the chain's identity and nothing else.
            cumulative.update(stage.decoded_stage_sha256().as_bytes());
            continue;
        };

        let rate_hz = stage_rate(stage, output_sample_rate_hz)?;
        cumulative.update(stage.decoded_stage_sha256().as_bytes());
        stages.push(DigitalChainStageProfile {
            stage_number: stage.number(),
            kind,
            coefficient_sha256: stage.decoded_stage_sha256(),
            input_sample_rate_hz: rate_hz,
            decimation_factor: decimation.map_or(1, |value| value.factor()),
            stage_gain: stage.stage_gain().map(|gain| gain.value()),
            declared_delay_seconds: decimation.map(|value| value.delay_seconds()),
            declared_correction_seconds: decimation.map(|value| value.correction_seconds()),
        });
        evaluated.push(DigitalStage {
            number: stage.number(),
            numerators,
            denominators,
            rate_hz,
        });
    }

    let cumulative_coefficient_sha256 = ContentHash::from_bytes(cumulative.finalize().into());

    // The declared rates have to compose: each decimating stage's output rate
    // is the next one's input rate, and the last must be the rate the record
    // actually carries. A chain that does not compose is a chain whose stages
    // do not describe one signal path (ADR-0035 decision 2).
    let mut expected: Option<f64> = None;
    for stage in response.stages() {
        if stage.number() == shaped_stage_number {
            continue;
        }
        let Some(decimation) = stage.decimation() else {
            continue;
        };
        let declared = decimation.input_sample_rate_hz();
        if let Some(expected) = expected
            && (declared - expected).abs() > expected * 1e-9
        {
            return Err(DigitalChainRejection::StageRateDoesNotCompose {
                stage_number: stage.number(),
                expected_hz: expected,
                declared_hz: declared,
            });
        }
        let factor = f64::from(decimation.factor());
        if factor <= 0.0 {
            return Err(DigitalChainRejection::MissingStageRate {
                stage_number: stage.number(),
            });
        }
        expected = Some(declared / factor);
    }
    if let Some(expected) = expected
        && (expected - output_sample_rate_hz).abs() > output_sample_rate_hz * 1e-9
    {
        return Err(DigitalChainRejection::StageRateDoesNotCompose {
            stage_number: response
                .stages()
                .last()
                .map_or(0, AdmittedResponseStage::number),
            expected_hz: output_sample_rate_hz,
            declared_hz: expected,
        });
    }

    if evaluated.is_empty() {
        // Nothing shapes the signal, so nothing can be delaying it either. A
        // chain that declares a delay with no coefficients behind it is
        // metadata we cannot check and must not wave through.
        if declared_delay != 0.0 {
            return Err(DigitalChainRejection::DeclaredDelayDisagrees {
                derived_seconds: 0.0,
                declared_seconds: declared_delay,
                allowed_seconds: seconds(tolerances.group_delay_variation_nanos),
            });
        }
        return Ok(DigitalChainProfile {
            profile_identity: DIGITAL_CHAIN_PROFILE_IDENTITY,
            stages,
            cumulative_coefficient_sha256,
            passband_low_hz,
            passband_high_hz,
            evaluation_points: EVALUATION_POINTS,
            anchor_frequency_hz,
            maximum_magnitude_deviation: 0.0,
            rms_magnitude_deviation: 0.0,
            intrinsic_delay_seconds: 0.0,
            group_delay_variation_seconds: 0.0,
            declared_delay_seconds: declared_delay,
            declared_correction_seconds: declared_correction,
            residual_delay_seconds: 0.0,
            tolerances,
            verdict: DigitalChainVerdict::NoDigitalChain,
        });
    }

    // The anchor is the frequency the sensitivity was declared at, so the
    // deviation measured is deviation *relative to the point the correction's
    // own scale factor was taken from* (ADR-0035 decision 3).
    let anchor = cumulative_magnitude(&evaluated, anchor_frequency_hz)?;
    if anchor == 0.0 {
        return Err(DigitalChainRejection::NonFiniteEvaluation {
            stage_number: evaluated[0].number,
            frequency_hz: anchor_frequency_hz,
        });
    }

    let mut maximum = 0.0_f64;
    let mut square_sum = 0.0_f64;
    let mut delay_sum = 0.0_f64;
    let mut delay_low = f64::INFINITY;
    let mut delay_high = f64::NEG_INFINITY;
    let points = EVALUATION_POINTS;
    for point in 0..points {
        let fraction = f64::from(point) / f64::from(points - 1);
        let frequency_hz = passband_high_hz.mul_add(fraction, passband_low_hz * (1.0 - fraction));
        let mut magnitude = 1.0_f64;
        let mut delay = 0.0_f64;
        for stage in &evaluated {
            let Some((stage_magnitude, stage_delay)) = stage.evaluate(frequency_hz) else {
                return Err(DigitalChainRejection::NonFiniteEvaluation {
                    stage_number: stage.number,
                    frequency_hz,
                });
            };
            magnitude *= stage_magnitude;
            delay += stage_delay;
        }
        let deviation = (magnitude / anchor - 1.0).abs();
        if !deviation.is_finite() || !delay.is_finite() {
            return Err(DigitalChainRejection::NonFiniteEvaluation {
                stage_number: evaluated[0].number,
                frequency_hz,
            });
        }
        maximum = maximum.max(deviation);
        square_sum = deviation.mul_add(deviation, square_sum);
        delay_sum += delay;
        delay_low = delay_low.min(delay);
        delay_high = delay_high.max(delay);
    }
    let rms = (square_sum / f64::from(points)).sqrt();
    let intrinsic_delay_seconds = delay_sum / f64::from(points);
    let group_delay_variation_seconds = delay_high - delay_low;
    let residual_delay_seconds = intrinsic_delay_seconds - declared_correction;

    if maximum > tolerances.maximum_magnitude_deviation || rms > tolerances.rms_magnitude_deviation
    {
        return Err(DigitalChainRejection::MagnitudeDeviationExceeded {
            maximum,
            rms,
            maximum_allowed: tolerances.maximum_magnitude_deviation,
            rms_allowed: tolerances.rms_magnitude_deviation,
        });
    }

    let variation_allowed = seconds(tolerances.group_delay_variation_nanos);
    if group_delay_variation_seconds > variation_allowed {
        return Err(DigitalChainRejection::GroupDelayVariationExceeded {
            variation_seconds: group_delay_variation_seconds,
            allowed_seconds: variation_allowed,
        });
    }

    // A chain whose coefficients disagree with its own declared delay is not a
    // chain we understand well enough to admit (ADR-0035 decision 8). The
    // comparison is skipped only when nothing was declared to compare against.
    if declared_delay != 0.0 && (intrinsic_delay_seconds - declared_delay).abs() > variation_allowed
    {
        return Err(DigitalChainRejection::DeclaredDelayDisagrees {
            derived_seconds: intrinsic_delay_seconds,
            declared_seconds: declared_delay,
            allowed_seconds: variation_allowed,
        });
    }

    let residual_allowed = seconds(tolerances.residual_delay_nanos);
    if residual_delay_seconds.abs() > residual_allowed {
        return Err(DigitalChainRejection::ResidualDelayExceeded {
            residual_seconds: residual_delay_seconds,
            allowed_seconds: residual_allowed,
        });
    }

    Ok(DigitalChainProfile {
        profile_identity: DIGITAL_CHAIN_PROFILE_IDENTITY,
        stages,
        cumulative_coefficient_sha256,
        passband_low_hz,
        passband_high_hz,
        evaluation_points: points,
        anchor_frequency_hz,
        maximum_magnitude_deviation: maximum,
        rms_magnitude_deviation: rms,
        intrinsic_delay_seconds,
        group_delay_variation_seconds,
        declared_delay_seconds: declared_delay,
        declared_correction_seconds: declared_correction,
        residual_delay_seconds,
        tolerances,
        verdict: DigitalChainVerdict::PassbandEquivalent,
    })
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

/// The rate a stage's coefficients are defined at.
///
/// StationXML declares it on the stage's own decimation. A stage without one
/// runs at the rate the record carries, which is the only rate the chain can be
/// anchored to from outside.
fn stage_rate(
    stage: &AdmittedResponseStage,
    output_sample_rate_hz: f64,
) -> Result<f64, DigitalChainRejection> {
    let Some(decimation) = stage.decimation() else {
        return Ok(output_sample_rate_hz);
    };
    let rate = decimation.input_sample_rate_hz();
    if !rate.is_finite() || rate <= 0.0 {
        return Err(DigitalChainRejection::MissingStageRate {
            stage_number: stage.number(),
        });
    }
    Ok(rate)
}

/// A nanosecond tolerance as seconds.
///
/// The frozen tolerances are small integers. A tolerance beyond `i32` is one
/// no measurement can exceed, so saturating there loosens nothing.
fn seconds(nanos: i64) -> f64 {
    f64::from(i32::try_from(nanos).unwrap_or(i32::MAX)) / 1e9
}

#[cfg(test)]
mod tests {
    use super::{DigitalStage, EVALUATION_POINTS};

    fn close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{actual:.12} against {expected:.12}"
        );
    }

    fn stage(numerators: Vec<f64>, denominators: Vec<f64>) -> DigitalStage {
        DigitalStage {
            number: 1,
            numerators,
            denominators,
            rate_hz: 100.0,
        }
    }

    /// A pass-through has no magnitude and no delay, at any frequency.
    #[test]
    fn a_single_unity_tap_is_transparent() {
        let stage = stage(vec![1.0], Vec::new());
        for frequency in [0.5_f64, 5.0, 20.0, 49.0] {
            let (magnitude, delay) = stage.evaluate(frequency).expect("finite");
            close(magnitude, 1.0, 1.0e-15);
            close(delay, 0.0, 1.0e-15);
        }
    }

    /// A symmetric filter has constant group delay of `(taps - 1) / 2` samples.
    ///
    /// The linear-phase property, which is the closed form the measurement has
    /// to reproduce before any number it reports about a real instrument means
    /// anything.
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

    /// A two-tap filter matches its closed-form group delay away from linearity.
    ///
    /// For `H(w) = 1 + a e^{-jw}` the group delay in samples is
    /// `(a^2 + a cos w) / (1 + 2a cos w + a^2)`, which is frequency dependent.
    /// A symmetric filter alone would not catch a formula that only works for
    /// linear phase.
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
            // And the magnitude, from the same closed form.
            let expected_magnitude = (2.0 * a).mul_add(omega.cos(), a.mul_add(a, 1.0)).sqrt();
            close(magnitude, expected_magnitude, 1.0e-12);
        }
    }

    /// The denominator subtracts, so an all-pole stage delays the other way.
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

    /// The sweep includes both endpoints, so an edge extremum is not missed.
    #[test]
    fn the_sweep_reaches_both_band_edges() {
        let low = 0.5_f64;
        let high = 20.0_f64;
        let first = f64::from(0_u32) / f64::from(EVALUATION_POINTS - 1);
        let last = f64::from(EVALUATION_POINTS - 1) / f64::from(EVALUATION_POINTS - 1);
        close(high.mul_add(first, low * (1.0 - first)), low, 1.0e-15);
        close(high.mul_add(last, low * (1.0 - last)), high, 1.0e-15);
    }
}
