//! Exact fixed coefficients for the archived PDR development profile.

use std::fmt;

use super::{
    BOUNDED_FULL_RESPONSE_EVALUATION_IDENTITY, BOUNDED_FULL_RESPONSE_EXTREMA_SEMANTICS,
    BoundedResponseCorrectionRejection, BoundedResponseDesignRequest, BoundedResponseValidation,
    Complex, ContentHash, Digest, FULL_RESPONSE_DESIGN_POINTS, FULL_RESPONSE_TARGET_DELAY_SAMPLES,
    FULL_RESPONSE_TARGET_DELAY_SAMPLES_F64, FULL_RESPONSE_TRANSIENT_GUARD_SAMPLES,
    FULL_RESPONSE_TRANSIENT_SAMPLES, FULL_RESPONSE_VALIDATION_POINTS, ResponseContext,
    ResponseRoot, ResponseRootKind, SecondOrderSectionCoefficients, Serialize, Sha256,
    analog_response, canonical_roots, combined_hash, digital_chain_response_model, evaluate_sweep,
    fourth_order_target, passes_sweep_limits, resolution_check, section_hash, tap_hash,
    validate_section, validate_transient,
};

const SOS_COUNT: usize = 4;
const SOS_ROW_WIDTH: usize = 6;
const FIR_COUNT: usize = 65;
const STARTUP_SAMPLES: usize = 3_000;
const RESIDUAL_DELAY_SECONDS: f64 = 0.023_13;
const ORIGINAL_SOS_SHA256: &str =
    "f0915c02aa2c1b63e786b459300056c81a7ca151aa1e096adb764ecdd2fa3a8e";
const ORIGINAL_RESIDUAL_FIR_SHA256: &str =
    "b0811a8554e7f61b6b11e91fa704ad0b13b3a73b44979e96db969e5d9fa496ab";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PdrResponseCoefficientError {
    #[error("PDR {artifact} must contain exactly {expected} bytes, got {observed}")]
    Length {
        artifact: &'static str,
        expected: usize,
        observed: usize,
    },
    #[error("PDR {artifact} does not match the registered original SHA-256")]
    DigestMismatch { artifact: &'static str },
    #[error("PDR {artifact} has invalid filter coefficients")]
    InvalidValues { artifact: &'static str },
}

/// Validated immutable coefficients from the exact retained PDR artifacts.
#[derive(Clone, PartialEq)]
pub struct PdrResponseCoefficients {
    sections: [SecondOrderSectionCoefficients; SOS_COUNT],
    taps: [f64; FIR_COUNT],
    original_sos_sha256: ContentHash,
    original_residual_fir_sha256: ContentHash,
}

impl fmt::Debug for PdrResponseCoefficients {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PdrResponseCoefficients")
            .field("original_sos_sha256", &self.original_sos_sha256)
            .field(
                "original_residual_fir_sha256",
                &self.original_residual_fir_sha256,
            )
            .finish_non_exhaustive()
    }
}

impl PdrResponseCoefficients {
    /// Loads the pinned 4 × 6 SOS rows and 65 FIR taps as little-endian f64 bytes.
    ///
    /// # Errors
    /// Refuses mismatched original bytes and invalid filter values.
    pub fn from_original_bytes(
        sos: &[u8],
        residual: &[u8],
    ) -> Result<Self, PdrResponseCoefficientError> {
        let (rows, original_sos_sha256) =
            decode_pinned::<{ SOS_COUNT * SOS_ROW_WIDTH }>(sos, "SOS", ORIGINAL_SOS_SHA256)?;
        let (taps, original_residual_fir_sha256) =
            decode_pinned::<FIR_COUNT>(residual, "FIR", ORIGINAL_RESIDUAL_FIR_SHA256)?;
        let sections = std::array::from_fn(|index| {
            let offset = index * SOS_ROW_WIDTH;
            SecondOrderSectionCoefficients {
                b0: rows[offset],
                b1: rows[offset + 1],
                b2: rows[offset + 2],
                a0: rows[offset + 3],
                a1: rows[offset + 4],
                a2: rows[offset + 5],
            }
        });
        for section in sections {
            validate_section(section)
                .map_err(|_| PdrResponseCoefficientError::InvalidValues { artifact: "SOS" })?;
        }
        Ok(Self {
            sections,
            taps,
            original_sos_sha256,
            original_residual_fir_sha256,
        })
    }
}

fn decode_pinned<const N: usize>(
    bytes: &[u8],
    artifact: &'static str,
    expected_sha256: &str,
) -> Result<([f64; N], ContentHash), PdrResponseCoefficientError> {
    let expected = N * size_of::<f64>();
    if bytes.len() != expected {
        return Err(PdrResponseCoefficientError::Length {
            artifact,
            expected,
            observed: bytes.len(),
        });
    }
    let digest = ContentHash::from_bytes(Sha256::digest(bytes).into());
    if digest.to_hex() != expected_sha256 {
        return Err(PdrResponseCoefficientError::DigestMismatch { artifact });
    }
    let mut values = [0.0; N];
    for (value, raw) in values.iter_mut().zip(bytes.as_chunks::<8>().0) {
        *value = f64::from_le_bytes(*raw);
        if !value.is_finite() {
            return Err(PdrResponseCoefficientError::InvalidValues { artifact });
        }
    }
    Ok((values, digest))
}

/// Native validation and lineage for the exact archived PDR filter.
///
/// Retains the artifact digests and the decoded coefficient digest in the
/// summary. The private coefficient artifacts are resolved by the archive.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PdrFixedResponseCorrectionDesign {
    pub identity: &'static str,
    pub target_identity: &'static str,
    pub target_delay_samples: usize,
    pub analog_zeros: Vec<ResponseRoot>,
    pub analog_poles: Vec<ResponseRoot>,
    pub original_sos_sha256: ContentHash,
    pub original_residual_fir_sha256: ContentHash,
    pub coefficient_sha256: ContentHash,
    pub declared_correction_seconds: f64,
    pub equalization_delay_seconds: f64,
    pub known_residual_delay_seconds: f64,
    pub minimum_startup_samples: usize,
    pub validation: BoundedResponseValidation,
    #[serde(skip)]
    coefficients: PdrResponseCoefficients,
}

impl PdrFixedResponseCorrectionDesign {
    pub(crate) fn sections(&self) -> &[SecondOrderSectionCoefficients] {
        &self.coefficients.sections
    }

    pub(crate) fn residual_fir_taps(&self) -> &[f64] {
        &self.coefficients.taps
    }
}

pub(crate) fn validate_pdr_fixed_response(
    request: BoundedResponseDesignRequest<'_>,
    coefficients: &PdrResponseCoefficients,
) -> Result<PdrFixedResponseCorrectionDesign, BoundedResponseCorrectionRejection> {
    let analog_zeros = canonical_roots(request.zeros, ResponseRootKind::Zero)?;
    let analog_poles = canonical_roots(request.poles, ResponseRootKind::Pole)?;
    let target_sections = fourth_order_target(request.config, request.sample_rate_hz)?;
    let digital = digital_chain_response_model(
        request.response,
        request.shaped_stage_number,
        request.sample_rate_hz,
    )
    .map_err(|detail| BoundedResponseCorrectionRejection::DigitalChain { detail })?;
    let anchor_frequency = request.sensitivity_frequency_hz;
    let analog = analog_response(
        &analog_zeros,
        &analog_poles,
        request.normalization_factor,
        anchor_frequency,
    )
    .ok_or(BoundedResponseCorrectionRejection::InvalidNormalizationResponse)?;
    let (real, imaginary) = digital
        .response_at(anchor_frequency)
        .ok_or(BoundedResponseCorrectionRejection::InvalidNormalizationResponse)?;
    let anchor_magnitude = analog.multiply(Complex::new(real, imaginary)).magnitude();
    if !anchor_magnitude.is_finite() || anchor_magnitude <= f64::MIN_POSITIVE {
        return Err(BoundedResponseCorrectionRejection::InvalidNormalizationResponse);
    }

    let context = ResponseContext {
        sample_rate_hz: request.sample_rate_hz,
        passband_low_hz: request.config.high_pass_hz(),
        passband_high_hz: request.config.low_pass_hz(),
        anchor_magnitude,
        normalization_factor: request.normalization_factor,
        zeros: &analog_zeros,
        poles: &analog_poles,
        digital,
        base_sections: &coefficients.sections,
        target_sections: &target_sections,
    };
    let taps = &coefficients.taps;
    let coarse = evaluate_sweep(&context, taps, FULL_RESPONSE_DESIGN_POINTS)?;
    let fine = evaluate_sweep(&context, taps, FULL_RESPONSE_VALIDATION_POINTS)?;
    let resolution = resolution_check(coarse, fine)?;
    let equalization_delay_seconds =
        FULL_RESPONSE_TARGET_DELAY_SAMPLES_F64 / request.sample_rate_hz;
    let known_residual_delay_seconds =
        equalization_delay_seconds - request.declared_correction_seconds;
    let mean_delay_error_seconds = (fine.mean_delay_seconds - equalization_delay_seconds).abs();
    let residual_fir_l1_norm = taps.iter().map(|value| value.abs()).sum::<f64>();
    if !passes_sweep_limits(
        fine,
        resolution,
        mean_delay_error_seconds,
        residual_fir_l1_norm,
    ) || !known_residual_delay_seconds.is_finite()
        || (known_residual_delay_seconds - RESIDUAL_DELAY_SECONDS).abs() >= 1e-15
    {
        return Err(BoundedResponseCorrectionRejection::FixedPdrBoundsExceeded);
    }
    let (startup, tail, guard) = validate_transient(
        &coefficients.sections,
        taps,
        STARTUP_SAMPLES,
        STARTUP_SAMPLES,
    )?;
    Ok(PdrFixedResponseCorrectionDesign {
        identity: "eew-core/pdr-fixed-original-coefficients/1",
        target_identity: "digital-butterworth-highpass4+lowpass4/1",
        target_delay_samples: FULL_RESPONSE_TARGET_DELAY_SAMPLES,
        analog_zeros,
        analog_poles,
        original_sos_sha256: coefficients.original_sos_sha256,
        original_residual_fir_sha256: coefficients.original_residual_fir_sha256,
        coefficient_sha256: combined_hash(section_hash(&coefficients.sections), tap_hash(taps)),
        declared_correction_seconds: request.declared_correction_seconds,
        equalization_delay_seconds,
        known_residual_delay_seconds,
        minimum_startup_samples: startup,
        validation: BoundedResponseValidation {
            evaluation_identity: BOUNDED_FULL_RESPONSE_EVALUATION_IDENTITY,
            extrema_semantics: BOUNDED_FULL_RESPONSE_EXTREMA_SEMANTICS,
            design_points: FULL_RESPONSE_DESIGN_POINTS,
            validation_points: FULL_RESPONSE_VALIDATION_POINTS,
            maximum_magnitude_error: fine.maximum_magnitude_error,
            rms_magnitude_error: fine.rms_magnitude_error,
            mean_delay_seconds: fine.mean_delay_seconds,
            target_delay_seconds: equalization_delay_seconds,
            mean_delay_error_seconds,
            delay_spread_seconds: fine.delay_spread_seconds,
            residual_fir_maximum_gain: fine.residual_fir_maximum_gain,
            residual_fir_l1_norm,
            resolution,
            transient_horizon_samples: FULL_RESPONSE_TRANSIENT_SAMPLES,
            transient_startup_samples: startup,
            transient_tail_mass_fraction: tail,
            transient_guard_samples: FULL_RESPONSE_TRANSIENT_GUARD_SAMPLES,
            transient_guard_mass_fraction: guard,
        },
        coefficients: coefficients.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdr_coefficient_loader_refuses_unregistered_artifacts() {
        let sos = [0; SOS_COUNT * SOS_ROW_WIDTH * 8];
        let taps = [0; FIR_COUNT * 8];
        assert!(matches!(
            PdrResponseCoefficients::from_original_bytes(&sos[..191], &taps),
            Err(PdrResponseCoefficientError::Length {
                artifact: "SOS",
                ..
            })
        ));
        assert!(matches!(
            PdrResponseCoefficients::from_original_bytes(&sos, &taps),
            Err(PdrResponseCoefficientError::DigestMismatch { artifact: "SOS" })
        ));
        assert!(matches!(
            decode_pinned::<FIR_COUNT>(&taps[..519], "FIR", ORIGINAL_RESIDUAL_FIR_SHA256),
            Err(PdrResponseCoefficientError::Length {
                artifact: "FIR",
                ..
            })
        ));
        assert!(matches!(
            decode_pinned::<FIR_COUNT>(&taps, "FIR", ORIGINAL_RESIDUAL_FIR_SHA256),
            Err(PdrResponseCoefficientError::DigestMismatch { artifact: "FIR" })
        ));
    }
}
