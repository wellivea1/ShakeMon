//! Conditional MMI at a source-prediction median, with separate PGA/PGV bases.
//! Component conversion and GMICE scatter are retained, never promoted to total
//! uncertainty. This is not observed intensity or a calibrated regional model.
use crate::{
    ProductError,
    intensity::{self, MmiEstimate},
    source::MagnitudeEstimate,
    source_prediction::{Measure, PredictionCell, SourcePredictionField, UnavailableReason},
};
use serde::{Deserialize, Serialize};

pub const FIELD_SCHEMA: &str = "eew.product.source-intensity-field/1";
pub const COMPONENT_MODEL_ID: &str = "boore-kishida2017-gmroti50-to-larger-horizontal/1";
pub const USGS_COMMIT: &str = "24eb3ff3274a475f4189160a3eb37b90114770ed";
pub const COMPONENT_COEFFICIENT_BITS_SHA256: &str =
    "aebd950df1a7162d8458f0dee5d150c4ab2a5163ee4d3b6561d3a14fe779f102";
pub const QUALIFICATION: &str = "experimental conditional MMI conversion at the original BA08 median; whole-event GMRotI50 converted to larger horizontal by Boore-Kishida 2017 using an explicit point-hypocentral rupture-distance scenario; California Worden 2012 bilinear relation without magnitude/distance residuals; PGA and PGV bases separate, no fusion; input model, component-conversion and GMICE scatter retained separately, correlation and total uncertainty unknown; unselected regional/site applicability; not observed intensity, damage, warning or protective action";

/// Published Larger/GM50 rows, PGA then PGV: sigma, c0, r1, m1, m2.
pub const COMPONENT_COEFFICIENTS: [[f64; 5]; 2] = [
    [
        0.101199308326899,
        0.115947896009042,
        -0.0124559728277706,
        -0.00503384934694965,
        -0.00268300899259115,
    ],
    [
        0.112105923493823,
        0.137480668977252,
        -0.0153151923505167,
        0.00273368041271849,
        -0.000916611151481212,
    ],
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Region {
    California,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistanceBasis {
    PointHypocentralRuptureScenario,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldConfig {
    pub component_model_id: String,
    pub gmice_model_id: String,
    pub region: Region,
    pub distance_basis: DistanceBasis,
}
impl FieldConfig {
    pub fn validate(&self) -> Result<(), ProductError> {
        if self.component_model_id != COMPONENT_MODEL_ID
            || self.gmice_model_id != intensity::WORDEN_BILINEAR_ID
        {
            return Err(invalid("unsupported component conversion or GMICE"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentConversion {
    pub ln_larger_over_gmroti50: f64,
    pub larger_horizontal_amplitude_si: f64,
    pub conversion_sigma_ln: f64,
    /// Matches the primary implementation's 0.01 km floor. No upper or Mw clamp.
    pub reference_distance_km: f64,
    pub distance_floor_applied: bool,
}

/// Narrow direct conversion. Out-of-scope inputs are refused rather than clipped.
pub fn convert_component(
    measure: Measure,
    amplitude_si: f64,
    mw: f64,
    rrup_km: f64,
) -> Result<ComponentConversion, ProductError> {
    let coefficients = match measure {
        Measure::Pga => COMPONENT_COEFFICIENTS[0],
        Measure::Pgv => COMPONENT_COEFFICIENTS[1],
        Measure::Sa { .. } => return Err(invalid("MMI requires PGA or PGV")),
    };
    if !amplitude_si.is_finite()
        || amplitude_si <= 0.0
        || !(2.0..=9.0).contains(&mw)
        || !rrup_km.is_finite()
        || !(0.0..=400.0).contains(&rrup_km)
    {
        return Err(invalid(
            "component conversion requires positive finite amplitude, Mw 2-9 and Rrup 0-400 km",
        ));
    }
    let [sigma, c0, r1, m1, m2] = coefficients;
    let distance = rrup_km.max(0.01);
    let dm = mw - 5.5;
    let ln_ratio = c0 + r1 * (distance / 50.0).ln() + m1 * dm + m2 * dm * dm;
    let amplitude = amplitude_si * ln_ratio.exp();
    if !amplitude.is_finite() || amplitude <= 0.0 {
        return Err(invalid("converted amplitude overflow or underflow"));
    }
    Ok(ComponentConversion {
        ln_larger_over_gmroti50: ln_ratio,
        larger_horizontal_amplitude_si: amplitude,
        conversion_sigma_ln: sigma,
        reference_distance_km: distance,
        distance_floor_applied: rrup_km < 0.01,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IntensityUnavailable {
    InputPrediction { reason: UnavailableReason },
    ComponentDistanceOutsideScope,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntensityCell {
    pub point_hypocentral_rupture_distance_km: Option<f64>,
    pub component_conversion: Option<ComponentConversion>,
    pub estimate: Option<MmiEstimate>,
    pub unavailable_reason: Option<IntensityUnavailable>,
    pub total_sigma_mmi: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceIntensityField {
    pub schema_version: String,
    pub product_id: String,
    pub revision: u32,
    /// Original complete prediction child, including native source and scenario.
    pub input_prediction: SourcePredictionField,
    pub input_prediction_payload_sha256: String,
    pub configuration_sha256: String,
    pub config: FieldConfig,
    pub component_coefficient_bits_sha256: String,
    pub gmice_coefficient_bits_sha256: String,
    pub cells: Vec<IntensityCell>,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: String,
}
impl SourceIntensityField {
    pub fn from_prediction(
        input_prediction: SourcePredictionField,
        input_prediction_payload_sha256: String,
        configuration_sha256: String,
        config: FieldConfig,
    ) -> Result<Self, ProductError> {
        input_prediction.validate()?;
        config.validate()?;
        if !matches!(input_prediction.measure, Measure::Pga | Measure::Pgv) {
            return Err(invalid("MMI requires a PGA or PGV prediction child"));
        }
        let cells = input_prediction
            .cells
            .iter()
            .map(|cell| convert_cell(&input_prediction, cell))
            .collect::<Result<_, _>>()?;
        let field = Self {
            schema_version: FIELD_SCHEMA.to_owned(),
            product_id: format!("{}.mmi", input_prediction.product_id),
            revision: input_prediction.revision,
            input_prediction,
            input_prediction_payload_sha256,
            configuration_sha256,
            config,
            component_coefficient_bits_sha256: COMPONENT_COEFFICIENT_BITS_SHA256.to_owned(),
            gmice_coefficient_bits_sha256: intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256
                .to_owned(),
            cells,
            experimental: true,
            warning_capability: false,
            qualification: QUALIFICATION.to_owned(),
        };
        field.validate()?;
        Ok(field)
    }
    pub fn validate(&self) -> Result<(), ProductError> {
        let parent = &self.input_prediction;
        parent.validate()?;
        self.config.validate()?;
        let digest = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
        if self.schema_version != FIELD_SCHEMA
            || self.product_id != format!("{}.mmi", parent.product_id)
            || self.revision != parent.revision
            || self.product_id.len() > 256
            || !matches!(parent.measure, Measure::Pga | Measure::Pgv)
            || !digest(&self.input_prediction_payload_sha256)
            || !digest(&self.configuration_sha256)
            || self.component_coefficient_bits_sha256 != COMPONENT_COEFFICIENT_BITS_SHA256
            || self.gmice_coefficient_bits_sha256
                != intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256
            || !self.experimental
            || self.warning_capability
            || self.qualification != QUALIFICATION
        {
            return Err(invalid(
                "invalid intensity identity, basis or qualification",
            ));
        }
        parent
            .config
            .grid
            .require_cell_length(self.cells.len(), "source intensity cells")?;
        for (cell, input) in self.cells.iter().zip(&parent.cells) {
            let expected = convert_cell(parent, input)?;
            if !matches_conversion(cell, &expected) {
                return Err(invalid(
                    "intensity must match its original prediction and preserve unknown total uncertainty",
                ));
            }
        }
        Ok(())
    }
}

fn convert_cell(
    parent: &SourcePredictionField,
    input: &PredictionCell,
) -> Result<IntensityCell, ProductError> {
    convert_point_cell(&parent.source, parent.measure, input)
}

/// Component-aware conversion of an actual point prediction, with the same
/// source, rupture-distance convention and explicit unknown uncertainty.
pub fn convert_point_cell(
    source: &crate::source_v2::SourceRevisionV2,
    measure: Measure,
    input: &PredictionCell,
) -> Result<IntensityCell, ProductError> {
    source.validate()?;
    if !matches!(measure, Measure::Pga | Measure::Pgv) {
        return Err(invalid("MMI requires PGA or PGV"));
    }
    if input.prediction.is_some() == input.unavailable_reason.is_some()
        || input
            .point_surface_projection_distance_km
            .is_some_and(|d| !d.is_finite() || d < 0.0)
        || input
            .prediction
            .as_ref()
            .is_some_and(|p| p.measure != measure || !p.median_si.is_finite() || p.median_si <= 0.0)
    {
        return Err(invalid(
            "point prediction availability, measure or amplitude",
        ));
    }
    let rrup = source
        .geometry
        .hypocenter()
        .zip(input.point_surface_projection_distance_km)
        .map(|(point, distance)| distance.hypot(point.depth_km()));
    let mut cell = IntensityCell {
        point_hypocentral_rupture_distance_km: rrup,
        component_conversion: None,
        estimate: None,
        unavailable_reason: input
            .unavailable_reason
            .map(|reason| IntensityUnavailable::InputPrediction { reason }),
        total_sigma_mmi: None,
    };
    if let Some(prediction) = &input.prediction {
        let distance = rrup.ok_or_else(|| invalid("prediction has no point rupture distance"))?;
        if distance > 400.0 {
            cell.unavailable_reason = Some(IntensityUnavailable::ComponentDistanceOutsideScope);
            return Ok(cell);
        }
        let magnitude = match &source.magnitude {
            MagnitudeEstimate::Calibrated { value, scale, .. }
            | MagnitudeEstimate::ProvisionalUncalibrated { value, scale, .. }
                if scale == "Mw" =>
            {
                *value
            }
            _ => return Err(invalid("prediction has no compatible full Mw")),
        };
        if !(5.0..=8.0).contains(&magnitude) || !source.lifecycle.may_drive_display() {
            return Err(invalid(
                "point prediction is outside the current BA08 source scope",
            ));
        }
        let conversion = convert_component(measure, prediction.median_si, magnitude, distance)?;
        let amplitude = conversion.larger_horizontal_amplitude_si * 100.0;
        cell.estimate = Some(match measure {
            Measure::Pga => intensity::mmi_from_pga(amplitude)?,
            Measure::Pgv => intensity::mmi_from_pgv(amplitude)?,
            Measure::Sa { .. } => return Err(invalid("MMI requires PGA or PGV")),
        });
        cell.component_conversion = Some(conversion);
    }
    Ok(cell)
}

fn close(a: f64, b: f64) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 2e-12 * b.abs().max(1.0)
}
fn optional_close(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => close(a, b),
        (None, None) => true,
        _ => false,
    }
}
/// Compares a published value with the reference conversion, allowing for
/// floating-point rounding across math libraries.
#[must_use]
pub fn matches_conversion(a: &IntensityCell, b: &IntensityCell) -> bool {
    optional_close(
        a.point_hypocentral_rupture_distance_km,
        b.point_hypocentral_rupture_distance_km,
    ) && a.unavailable_reason == b.unavailable_reason
        && a.total_sigma_mmi.is_none()
        && b.total_sigma_mmi.is_none()
        && match (&a.component_conversion, &b.component_conversion) {
            (Some(a), Some(b)) => {
                close(a.ln_larger_over_gmroti50, b.ln_larger_over_gmroti50)
                    && close(
                        a.larger_horizontal_amplitude_si,
                        b.larger_horizontal_amplitude_si,
                    )
                    && close(a.conversion_sigma_ln, b.conversion_sigma_ln)
                    && close(a.reference_distance_km, b.reference_distance_km)
                    && a.distance_floor_applied == b.distance_floor_applied
            }
            (None, None) => true,
            _ => false,
        }
        && match (&a.estimate, &b.estimate) {
            (Some(a), Some(b)) => {
                close(a.value, b.value)
                    && close(a.sigma, b.sigma)
                    && a.basis == b.basis
                    && a.conversion_model == b.conversion_model
                    && a.clipped == b.clipped
            }
            (None, None) => true,
            _ => false,
        }
}
fn invalid(requirement: &str) -> ProductError {
    ProductError::invalid("source intensity", requirement)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_component_oracle_and_independent_conversion_vectors()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/source-intensity-reference.json"
        ))?;
        let primary = fixture["primary_vectors"]
            .as_array()
            .ok_or("primary vectors")?;
        assert_eq!(primary.len(), 12);
        let independent = fixture["independent_vectors"]
            .as_array()
            .ok_or("independent vectors")?;
        assert_eq!(independent.len(), 180);
        for row in primary.iter().chain(independent) {
            let measure = if row["measure"] == "pga" {
                Measure::Pga
            } else {
                Measure::Pgv
            };
            let number = |key: &str| row[key].as_f64().ok_or("numeric input");
            let result = convert_component(
                measure,
                number("amplitude_si")?,
                number("mw")?,
                number("rrup_km")?,
            )?;
            if let Some(expected) = row["expected_ln_amplitude"].as_f64() {
                assert!((result.larger_horizontal_amplitude_si.ln() - expected).abs() <= 5.1e-9);
            } else {
                let expected = &row["expected"];
                let actual = serde_json::to_value(&result)?;
                for key in [
                    "ln_larger_over_gmroti50",
                    "larger_horizontal_amplitude_si",
                    "conversion_sigma_ln",
                    "reference_distance_km",
                ] {
                    assert!(
                        close(
                            actual[key].as_f64().ok_or("actual")?,
                            expected[key].as_f64().ok_or("expected")?
                        ),
                        "{key}: {row}"
                    );
                }
                assert_eq!(
                    actual["distance_floor_applied"],
                    expected["distance_floor_applied"]
                );
                let estimate = match measure {
                    Measure::Pga => {
                        intensity::mmi_from_pga(result.larger_horizontal_amplitude_si * 100.0)?
                    }
                    _ => intensity::mmi_from_pgv(result.larger_horizontal_amplitude_si * 100.0)?,
                };
                let expected: MmiEstimate = serde_json::from_value(expected["estimate"].clone())?;
                assert!(close(estimate.value, expected.value));
                assert_eq!(estimate.sigma, expected.sigma);
                assert_eq!(estimate.basis, expected.basis);
                assert_eq!(estimate.clipped, expected.clipped);
            }
        }
        Ok(())
    }

    #[test]
    fn conversion_refuses_invalid_inputs_and_spectral_intensity() {
        for (a, m, d) in [
            (0.0, 6.0, 10.0),
            (-1.0, 6.0, 10.0),
            (f64::NAN, 6.0, 10.0),
            (1.0, f64::NAN, 10.0),
            (1.0, 1.9, 10.0),
            (1.0, 9.1, 10.0),
            (1.0, 6.0, -1.0),
            (1.0, 6.0, 400.1),
            (1.0, 6.0, f64::INFINITY),
        ] {
            assert!(convert_component(Measure::Pga, a, m, d).is_err());
        }
        assert!(convert_component(Measure::Sa { period_s: 1.0 }, 1.0, 6.0, 10.0).is_err());
    }
}
