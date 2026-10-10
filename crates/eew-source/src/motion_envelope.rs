//! Explicit submitted-amplitude maximum. This operator neither estimates a
//! posterior nor resolves temporal/band/site/covariance conflicts.
use eew_products::{
    ProductError,
    direct_motion::MotionMeasure,
    intensity,
    motion_envelope::{Dominance, MaximumResult},
    source::{MagnitudeEstimate, SourceGeometry},
    source_intensity::{ComponentConversion, convert_component},
    source_prediction::{Measure, PredictionCell},
    source_v2::SourceRevisionV2,
};

pub fn maximum(
    measure: MotionMeasure,
    source: Option<f64>,
    direct: Option<f64>,
    include_mmi: bool,
) -> Result<MaximumResult, ProductError> {
    if source.is_some_and(|v| !v.is_finite() || v <= 0.0)
        || direct.is_some_and(|v| !v.is_finite() || v < 0.0)
    {
        return Err(invalid(
            "positive finite source and nonnegative finite direct amplitudes required",
        ));
    }
    let (value_si, dominance) = match (source, direct) {
        (None, None) => (None, Dominance::Neither),
        (Some(s), None) => (Some(s), Dominance::SourceOnly),
        (None, Some(d)) => (Some(d), Dominance::DirectOnly),
        (Some(s), Some(d)) => (
            Some(s.max(d)),
            if s > d {
                Dominance::Source
            } else if d > s {
                Dominance::Direct
            } else {
                Dominance::Equal
            },
        ),
    };
    let ln_direct_over_source = source
        .zip(direct)
        .filter(|(s, d)| *s > 0.0 && *d > 0.0)
        .map(|(s, d)| d.ln() - s.ln());
    let mmi = value_si
        .filter(|v| *v > 0.0 && include_mmi)
        .map(|v| match measure {
            MotionMeasure::Pga => intensity::mmi_from_pga(v * 100.0),
            MotionMeasure::Pgv => intensity::mmi_from_pgv(v * 100.0),
        })
        .transpose()?;
    Ok(MaximumResult {
        value_si,
        dominance,
        ln_direct_over_source,
        total_sigma_ln: None,
        mmi,
        total_sigma_mmi: None,
    })
}

pub fn source_larger_horizontal(
    measure: Measure,
    source: &SourceRevisionV2,
    cell: &PredictionCell,
) -> Result<Option<ComponentConversion>, ProductError> {
    source.validate()?;
    measure.validate()?;
    let Some(prediction) = &cell.prediction else {
        return Ok(None);
    };
    if !matches!(measure, Measure::Pga | Measure::Pgv)
        || prediction.measure != measure
        || cell.unavailable_reason.is_some()
        || !source.lifecycle.may_drive_display()
    {
        return Err(invalid("current PGA/PGV source point required"));
    }
    let mw = match &source.magnitude {
        MagnitudeEstimate::Calibrated { value, scale, .. }
        | MagnitudeEstimate::ProvisionalUncalibrated { value, scale, .. }
            if scale == "Mw" && (5.0..=8.0).contains(value) =>
        {
            *value
        }
        _ => return Err(invalid("compatible full BA08 Mw required")),
    };
    let SourceGeometry::PointSource { hypocenter } = &source.geometry else {
        return Err(invalid("point rupture scenario required"));
    };
    let rjb = cell
        .point_surface_projection_distance_km
        .filter(|v| v.is_finite() && (0.0..200.0).contains(v))
        .ok_or_else(|| invalid("point surface distance required"))?;
    convert_component(
        measure,
        prediction.median_si,
        mw,
        rjb.hypot(hypocenter.depth_km()),
    )
    .map(Some)
}
fn invalid(s: &str) -> ProductError {
    ProductError::Invalid {
        field: "submitted motion envelope".to_owned(),
        requirement: s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submitted_maximum_matches_independent_frozen_python_numbers() {
        let reference: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/submitted-motion-maximum-reference.json"
        ))
        .unwrap();
        for c in reference["cases"].as_array().unwrap() {
            let measure = if c["measure"] == "pga" {
                MotionMeasure::Pga
            } else {
                MotionMeasure::Pgv
            };
            let result =
                maximum(measure, c["source"].as_f64(), c["direct"].as_f64(), true).unwrap();
            assert_eq!(result.value_si, c["value"].as_f64());
            for (a, b) in [
                (result.ln_direct_over_source, c["ln_ratio"].as_f64()),
                (result.mmi.map(|v| v.value), c["mmi"].as_f64()),
            ] {
                assert_eq!(a.is_some(), b.is_some());
                if let Some((a, b)) = a.zip(b) {
                    assert!((a - b).abs() < 2e-14);
                }
            }
        }
    }
    #[test]
    fn named_maximum_preserves_both_single_missing_zero_equal_and_ordered_cases() {
        for (source, direct, value, dominance) in [
            (None, None, None, Dominance::Neither),
            (Some(2.0), None, Some(2.0), Dominance::SourceOnly),
            (None, Some(0.0), Some(0.0), Dominance::DirectOnly),
            (Some(2.0), Some(1.0), Some(2.0), Dominance::Source),
            (Some(1.0), Some(2.0), Some(2.0), Dominance::Direct),
            (Some(2.0), Some(2.0), Some(2.0), Dominance::Equal),
        ] {
            let result = maximum(MotionMeasure::Pga, source, direct, true).unwrap();
            assert_eq!(result.value_si, value);
            assert_eq!(result.dominance, dominance);
            assert!(result.total_sigma_ln.is_none() && result.total_sigma_mmi.is_none());
            assert_eq!(result.mmi.is_some(), value.is_some_and(|v| v > 0.0));
        }
        let result = maximum(MotionMeasure::Pgv, Some(1e-300), Some(1e300), false).unwrap();
        assert!(result.ln_direct_over_source.unwrap().is_finite());
        for (s, d) in [
            (Some(0.0), None),
            (Some(-1.0), None),
            (Some(f64::NAN), None),
            (None, Some(-1.0)),
            (None, Some(f64::INFINITY)),
        ] {
            assert!(maximum(MotionMeasure::Pga, s, d, false).is_err());
        }
    }
}
