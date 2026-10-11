//! Numerical inputs for explicitly conditional development policy previews.
//! Neither model aleatory probability nor nominal arrival is total uncertainty,
//! calibrated warning confidence or physically achievable warning time.
use eew_products::{
    ProductError,
    arrival::{Phase, VelocityModel},
    geometry::GeoPoint,
    source::SourceGeometry,
    source_v2::SourceRevisionV2,
};

/// Tail probability conditional on the submitted lognormal model parameters.
/// Callers must retain the original model/basis and omitted uncertainty terms.
pub fn conditional_lognormal_exceedance(
    median_si: f64,
    model_aleatory_sigma_ln: f64,
    threshold_si: f64,
) -> Result<f64, ProductError> {
    if [median_si, model_aleatory_sigma_ln, threshold_si]
        .iter()
        .any(|v| !v.is_finite() || *v <= 0.0)
    {
        return Err(invalid(
            "positive finite median, model sigma and threshold required",
        ));
    }
    // Subtract logs instead of dividing amplitudes; finite inputs may span a
    // ratio larger than binary64. erfc retains small positive tail probabilities.
    let z = (threshold_si.ln() - median_si.ln()) / model_aleatory_sigma_ln;
    Ok(0.5 * libm::erfc(z / std::f64::consts::SQRT_2))
}

/// Conditional point-source nominal S arrival relative to a replay instant.
/// Negative/zero lead is retained; it does not prove physical unwarnability.
pub fn nominal_s_lead(
    source: &SourceRevisionV2,
    model: &VelocityModel,
    target: &GeoPoint,
    replay_time_s: f64,
) -> Result<f64, ProductError> {
    source.validate()?;
    VelocityModel::new(
        &model.model_id,
        model.velocity(Phase::P),
        model.velocity(Phase::S),
        model.fractional_uncertainty(),
    )?;
    if !replay_time_s.is_finite() || !source.lifecycle.may_drive_display() {
        return Err(invalid("current source and finite replay time required"));
    }
    let SourceGeometry::PointSource { hypocenter } = &source.geometry else {
        return Err(invalid("declared point-source arrival scenario required"));
    };
    let lead = source.origin_time.nominal_s + model.travel_time_s(Phase::S, hypocenter, target)
        - replay_time_s;
    if !lead.is_finite() {
        return Err(invalid("finite nominal lead required"));
    }
    Ok(lead)
}

fn invalid(requirement: &str) -> ProductError {
    ProductError::Invalid {
        field: "development site policy input".to_owned(),
        requirement: requirement.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_tail_matches_independent_python_erfc_reference_and_preserves_tiny_tails() {
        // Python 3 math.erfc(z/sqrt(2))/2, evaluated independently at standard
        // normal z. Median=1, sigma=1, threshold=exp(z).
        for (z, expected) in [
            (-8.0_f64, 0.9999999999999993),
            (-2.0, 0.9772498680518208),
            (-1.0, 0.8413447460685429),
            (0.0, 0.5),
            (1.0, 0.15865525393145707),
            (2.0, 0.02275013194817922),
            (8.0, 6.220960574271819e-16),
            (12.0, 1.776482112077702e-33),
        ] {
            let actual = conditional_lognormal_exceedance(1.0, 1.0, z.exp()).unwrap();
            assert!((actual - expected).abs() <= 3e-14 * expected.max(1e-300));
        }
        assert_eq!(
            conditional_lognormal_exceedance(1e-300, 1.0, 1e300).unwrap(),
            0.0
        );
        assert_eq!(
            conditional_lognormal_exceedance(1e300, 1.0, 1e-300).unwrap(),
            1.0
        );
        for value in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(conditional_lognormal_exceedance(value, 0.5, 1.0).is_err());
            assert!(conditional_lognormal_exceedance(1.0, value, 1.0).is_err());
            assert!(conditional_lognormal_exceedance(1.0, 0.5, value).is_err());
        }
    }
}
