//! Named BA08 reference calculation for western North American active crust.
//! Conditional whole-event GMRotI50 medians, not finite-window observations.
//! Original 2008 version: no 2011 adjustment, model promotion or warning policy.
use eew_products::{ProductError, source::MagnitudeEstimate};
use serde::{Deserialize, Serialize};

pub const MODEL_ID: &str = "boore-atkinson-2008-original-usgs-reference/1";
pub const USGS_COMMIT: &str = "35e140b8eb665e35d373dbd4a96d2204ce7f2592";
pub const TABLE_BYTES_SHA256: &str =
    "8f59c15e2f83557795d54d009123d3ec887d76371fe95b7f9b6a50d905ac9c10";
pub const COEFFICIENT_BITS_SHA256: &str =
    "76c2c348e2cb422f738e0f3502bf192ccb1a485da91addc726fd27659c70830b";
pub const COMPONENT: &str =
    "GMRotI50 average horizontal; whole-event PGA/PGV or 5%-damped pseudo-spectral acceleration";
pub const STANDARD_GRAVITY_MPS2: f64 = 9.80665;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FaultStyle {
    Unspecified,
    StrikeSlip,
    Normal,
    Reverse,
}

/// Context must be supplied explicitly. This calculator infers no tectonic region.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Region {
    WesternNorthAmericaActiveShallowCrust,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "measure", rename_all = "snake_case")]
pub enum Measure {
    Pga,
    Pgv,
    /// Exactly a published period; interpolation is not part of this version.
    Sa {
        period_s: f64,
    },
}
impl Measure {
    pub fn validate(self) -> Result<(), ProductError> {
        self.index().map(|_| ())
    }
    fn index(self) -> Result<usize, ProductError> {
        match self {
            Self::Pgv => Ok(0),
            Self::Pga => Ok(1),
            Self::Sa { period_s } => PERIODS
                .iter()
                .position(|p| *p == period_s)
                .map(|i| i + 2)
                .ok_or_else(|| invalid("spectral period is not a published BA08 row")),
        }
    }
    #[must_use]
    pub const fn units_si(self) -> &'static str {
        match self {
            Self::Pgv => "m/s",
            _ => "m/s^2",
        }
    }
}
pub const PERIODS: [f64; 21] = [
    0.01, 0.02, 0.03, 0.05, 0.075, 0.1, 0.15, 0.2, 0.25, 0.3, 0.4, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0,
    4.0, 5.0, 7.5, 10.0,
];

/// Inputs are conditional model parameters. A numeric Vs30 alone establishes no
/// measured site characterization; the consuming product must name its basis.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub magnitude: MagnitudeEstimate,
    /// Closest horizontal distance to surface projection of the rupture, km.
    /// Epicentral/hypocentral distance must never silently stand in for this.
    pub r_jb_km: f64,
    pub vs30_mps: f64,
    pub fault_style: FaultStyle,
    pub region: Region,
}
impl Input {
    pub fn validate(&self) -> Result<(), ProductError> {
        self.magnitude.validate()?;
        let magnitude = match &self.magnitude {
            MagnitudeEstimate::Calibrated { value, scale, .. }
            | MagnitudeEstimate::ProvisionalUncalibrated { value, scale, .. }
                if scale == "Mw" =>
            {
                *value
            }
            _ => {
                return Err(invalid(
                    "requires a full explicitly Mw estimate; ML, Mlr, lower bounds and unknown scales are unavailable",
                ));
            }
        };
        if self.region != Region::WesternNorthAmericaActiveShallowCrust
            || !(5.0..=8.0).contains(&magnitude)
            || !self.r_jb_km.is_finite()
            || !(0.0..200.0).contains(&self.r_jb_km)
            || !self.vs30_mps.is_finite()
            || !(180.0..1300.0).contains(&self.vs30_mps)
        {
            return Err(invalid(
                "requires declared WNA active shallow crust, Mw 5-8, 0<=Rjb<200 km and 180<=Vs30<1300 m/s",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prediction {
    pub measure: Measure,
    pub median_si: f64,
    /// ln(g) for acceleration; ln(cm/s) for velocity. Median is exp of this mean.
    pub ln_median_native: f64,
    /// Published rounded table values, conditional on the nominal model inputs.
    pub within_event_sigma_ln: f64,
    pub between_event_sigma_ln: f64,
    pub model_aleatory_sigma_ln: f64,
    /// Source, magnitude, geometry, site and applicability uncertainty are not
    /// calibrated here. The model's aleatory scatter is not total uncertainty.
    pub total_sigma_ln: Option<f64>,
    pub reference_rock_pga_g: f64,
    pub source_term: f64,
    pub path_term: f64,
    pub linear_site_term: f64,
    pub nonlinear_site_term: f64,
}

pub fn predict(input: &Input, measure: Measure) -> Result<Prediction, ProductError> {
    input.validate()?;
    let index = measure.index()?;
    let magnitude = input
        .magnitude
        .value()
        .ok_or_else(|| invalid("magnitude unavailable"))?;
    let c = &COEFFICIENTS[index];
    let pga = &COEFFICIENTS[1];
    let reference_rock_pga_g = (source_term(pga, magnitude, input.fault_style)
        + path_term(pga, magnitude, input.r_jb_km))
    .exp();
    let source_term = source_term(c, magnitude, input.fault_style);
    let path_term = path_term(c, magnitude, input.r_jb_km);
    let (linear_site_term, nonlinear_site_term) =
        site_terms(c, reference_rock_pga_g, input.vs30_mps);
    let ln_median_native = source_term + path_term + linear_site_term + nonlinear_site_term;
    let scale = if measure == Measure::Pgv {
        0.01
    } else {
        STANDARD_GRAVITY_MPS2
    };
    let median_si = ln_median_native.exp() * scale;
    if !median_si.is_finite() || median_si <= 0.0 {
        return Err(invalid("nonfinite or nonpositive median"));
    }
    let unspecified = input.fault_style == FaultStyle::Unspecified;
    Ok(Prediction {
        measure,
        median_si,
        ln_median_native,
        within_event_sigma_ln: c[15],
        between_event_sigma_ln: c[if unspecified { 16 } else { 18 }],
        model_aleatory_sigma_ln: c[if unspecified { 17 } else { 19 }],
        total_sigma_ln: None,
        reference_rock_pga_g,
        source_term,
        path_term,
        linear_site_term,
        nonlinear_site_term,
    })
}
fn source_term(c: &[f64; 20], mw: f64, style: FaultStyle) -> f64 {
    let intercept = c[match style {
        FaultStyle::Unspecified => 6,
        FaultStyle::StrikeSlip => 7,
        FaultStyle::Normal => 8,
        FaultStyle::Reverse => 9,
    }];
    let delta = mw - c[14];
    intercept
        + if mw <= c[14] {
            c[10] * delta + c[11] * delta * delta
        } else {
            c[12] * delta
        }
}
fn path_term(c: &[f64; 20], mw: f64, r_jb: f64) -> f64 {
    let r = (r_jb * r_jb + c[13] * c[13]).sqrt();
    (c[3] + c[4] * (mw - 4.5)) * r.ln() + c[5] * (r - 1.0)
}
fn site_terms(c: &[f64; 20], reference_pga_g: f64, vs30: f64) -> (f64, f64) {
    let linear = c[0] * (vs30 / 760.0).ln();
    let nonlinear_slope = if vs30 >= 760.0 {
        0.0
    } else if vs30 > 300.0 {
        c[2] * (vs30 / 760.0).ln() / (300.0_f64 / 760.0).ln()
    } else if vs30 > 180.0 {
        (c[1] - c[2]) * (vs30 / 300.0).ln() / (180.0_f64 / 300.0).ln() + c[2]
    } else {
        c[1]
    };
    let nonlinear = if reference_pga_g <= 0.03 {
        nonlinear_slope * (0.06_f64 / 0.1).ln()
    } else if reference_pga_g <= 0.09 {
        let dx = (0.09_f64 / 0.03).ln();
        let dy = nonlinear_slope * (0.09_f64 / 0.06).ln();
        let quadratic = (3.0 * dy - nonlinear_slope * dx) / (dx * dx);
        let cubic = -(2.0 * dy - nonlinear_slope * dx) / (dx * dx * dx);
        let p = (reference_pga_g / 0.03).ln();
        nonlinear_slope * (0.06_f64 / 0.1).ln() + quadratic * p * p + cubic * p * p * p
    } else {
        nonlinear_slope * (reference_pga_g / 0.1).ln()
    };
    (linear, nonlinear)
}
fn invalid(reason: &'static str) -> ProductError {
    ProductError::Invalid {
        field: "BA08 reference input".to_owned(),
        requirement: reason.to_owned(),
    }
}

// USGS public-domain BA08.csv, pinned above. PGV, PGA, then PERIODS order.
// b_lin,b1,b2,c1,c2,c3,e1..e7,h,mh,s,t_u,s_tu,t_m,s_tm.
#[expect(
    clippy::approx_constant,
    reason = "published empirical coefficient values are not approximations to mathematical constants"
)]
const COEFFICIENTS: [[f64; 20]; 23] = [
    [
        -0.6, -0.5, -0.06, -0.8737, 0.1006, -0.00334, 5.0012, 5.0473, 4.6319, 5.0821, 0.18322,
        -0.12736, 0.0, 2.54, 8.5, 0.5, 0.286, 0.576, 0.256, 0.56,
    ],
    [
        -0.36, -0.64, -0.14, -0.6605, 0.1197, -0.01151, -0.53804, -0.5035, -0.75472, -0.5097,
        0.28805, -0.10164, 0.0, 1.35, 6.75, 0.502, 0.265, 0.566, 0.26, 0.564,
    ],
    [
        -0.36, -0.64, -0.14, -0.6622, 0.12, -0.01151, -0.52883, -0.49429, -0.74551, -0.49966,
        0.28897, -0.10019, 0.0, 1.35, 6.75, 0.502, 0.267, 0.569, 0.262, 0.566,
    ],
    [
        -0.34, -0.63, -0.12, -0.666, 0.1228, -0.01151, -0.52192, -0.48508, -0.73906, -0.48895,
        0.25144, -0.11006, 0.0, 1.35, 6.75, 0.502, 0.267, 0.569, 0.262, 0.566,
    ],
    [
        -0.33, -0.62, -0.11, -0.6901, 0.1283, -0.01151, -0.45285, -0.41831, -0.66722, -0.42229,
        0.17976, -0.12858, 0.0, 1.35, 6.75, 0.507, 0.276, 0.578, 0.274, 0.576,
    ],
    [
        -0.29, -0.64, -0.11, -0.717, 0.1317, -0.01151, -0.28476, -0.25022, -0.48462, -0.26092,
        0.06369, -0.15752, 0.0, 1.35, 6.75, 0.516, 0.286, 0.589, 0.286, 0.589,
    ],
    [
        -0.23, -0.64, -0.11, -0.7205, 0.1237, -0.01151, 0.00767, 0.04912, -0.20578, 0.02706,
        0.0117, -0.17051, 0.0, 1.55, 6.75, 0.513, 0.322, 0.606, 0.32, 0.606,
    ],
    [
        -0.25, -0.6, -0.13, -0.7081, 0.1117, -0.01151, 0.20109, 0.23102, 0.03058, 0.22193, 0.04697,
        -0.15948, 0.0, 1.68, 6.75, 0.52, 0.313, 0.608, 0.318, 0.608,
    ],
    [
        -0.28, -0.53, -0.18, -0.6961, 0.09884, -0.01113, 0.46128, 0.48661, 0.30185, 0.49328,
        0.1799, -0.14539, 0.0, 1.86, 6.75, 0.518, 0.288, 0.592, 0.29, 0.594,
    ],
    [
        -0.31, -0.52, -0.19, -0.583, 0.04273, -0.00952, 0.5718, 0.59253, 0.4086, 0.61472, 0.52729,
        -0.12964, 0.00102, 1.98, 6.75, 0.523, 0.283, 0.596, 0.288, 0.596,
    ],
    [
        -0.39, -0.52, -0.16, -0.5726, 0.02977, -0.00837, 0.51884, 0.53496, 0.3388, 0.57747, 0.6088,
        -0.13843, 0.08607, 2.07, 6.75, 0.527, 0.267, 0.592, 0.267, 0.592,
    ],
    [
        -0.44, -0.52, -0.14, -0.5543, 0.01955, -0.0075, 0.43825, 0.44516, 0.25356, 0.5199, 0.64472,
        -0.15694, 0.10601, 2.14, 6.75, 0.546, 0.272, 0.608, 0.269, 0.608,
    ],
    [
        -0.5, -0.51, -0.1, -0.6443, 0.04394, -0.00626, 0.3922, 0.40602, 0.21398, 0.4608, 0.7861,
        -0.07843, 0.02262, 2.24, 6.75, 0.541, 0.267, 0.603, 0.267, 0.603,
    ],
    [
        -0.6, -0.5, -0.06, -0.6914, 0.0608, -0.0054, 0.18957, 0.19878, 0.00967, 0.26337, 0.76837,
        -0.09054, 0.0, 2.32, 6.75, 0.555, 0.265, 0.615, 0.265, 0.615,
    ],
    [
        -0.69, -0.47, 0.0, -0.7408, 0.07518, -0.00409, -0.21338, -0.19496, -0.49176, -0.10813,
        0.75179, -0.14053, 0.10302, 2.46, 6.75, 0.571, 0.311, 0.649, 0.299, 0.645,
    ],
    [
        -0.7, -0.44, 0.0, -0.8183, 0.1027, -0.00334, -0.46896, -0.43443, -0.78465, -0.3933, 0.6788,
        -0.18257, 0.05393, 2.54, 6.75, 0.573, 0.318, 0.654, 0.302, 0.647,
    ],
    [
        -0.72, -0.4, 0.0, -0.8303, 0.09793, -0.00255, -0.86271, -0.79593, -1.209, -0.88085,
        0.70689, -0.2595, 0.19082, 2.66, 6.75, 0.566, 0.382, 0.684, 0.373, 0.679,
    ],
    [
        -0.73, -0.38, 0.0, -0.8285, 0.09432, -0.00217, -1.2265, -1.1551, -1.577, -1.2767, 0.77989,
        -0.29657, 0.29888, 2.73, 6.75, 0.58, 0.398, 0.702, 0.389, 0.7,
    ],
    [
        -0.74, -0.34, 0.0, -0.7844, 0.07282, -0.00191, -1.8298, -1.7469, -2.2258, -1.9181, 0.77966,
        -0.45384, 0.67466, 2.83, 6.75, 0.566, 0.41, 0.7, 0.401, 0.695,
    ],
    [
        -0.75, -0.31, 0.0, -0.6854, 0.03758, -0.00191, -2.2466, -2.1591, -2.5823, -2.3817, 1.2496,
        -0.35874, 0.79508, 2.89, 6.75, 0.583, 0.394, 0.702, 0.385, 0.698,
    ],
    [
        -0.75, -0.291, 0.0, -0.5096, -0.02391, -0.00191, -1.2841, -1.2127, -1.509, -1.4109,
        0.14271, -0.39006, 0.0, 2.93, 8.5, 0.601, 0.414, 0.73, 0.437, 0.744,
    ],
    [
        -0.692, -0.247, 0.0, -0.3724, -0.06568, -0.00191, -1.4314, -1.3163, -1.8102, -1.5922,
        0.52407, -0.37578, 0.0, 3.0, 8.5, 0.626, 0.465, 0.781, 0.477, 0.787,
    ],
    [
        -0.65, -0.215, 0.0, -0.09824, -0.138, -0.00191, -2.1545, -2.1614, -2.5332, -2.1463,
        0.40387, -0.48492, 0.0, 3.04, 8.5, 0.645, 0.355, 0.735, 0.477, 0.801,
    ],
];

#[cfg(test)]
mod tests {
    use super::{
        COEFFICIENTS, FaultStyle, Input, Measure, PERIODS, Region, STANDARD_GRAVITY_MPS2, predict,
        site_terms,
    };
    use eew_products::source::MagnitudeEstimate;
    fn input() -> Input {
        Input {
            magnitude: MagnitudeEstimate::ProvisionalUncalibrated {
                value: 6.0,
                scale: "Mw".to_owned(),
                uncertainty: None,
            },
            r_jb_km: 20.0,
            vs30_mps: 760.0,
            fault_style: FaultStyle::Unspecified,
            region: Region::WesternNorthAmericaActiveShallowCrust,
        }
    }
    #[test]
    fn published_usgs_regression_vectors_match_native_units_and_conditional_scatter()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/ba08-usgs-reference.json"))?;
        let vectors = fixture["vectors"].as_array().ok_or("vectors")?;
        assert_eq!(vectors.len(), 440);
        for row in vectors {
            let input: Input = serde_json::from_value(row["input"].clone())?;
            let measure: Measure = serde_json::from_value(row["measure"].clone())?;
            let prediction = predict(&input, measure)?;
            let expected = row["median_native"].as_f64().ok_or("median")?;
            assert!(
                (prediction.ln_median_native.exp() - expected).abs() <= 5.1e-11,
                "{}",
                row["original_case_id"]
            );
            assert!(
                (prediction.model_aleatory_sigma_ln - row["sigma_ln"].as_f64().ok_or("sigma")?)
                    .abs()
                    < 1e-12
            );
            assert_eq!(prediction.total_sigma_ln, None);
            assert!((prediction.median_si - expected * STANDARD_GRAVITY_MPS2).abs() < 5.1e-10);
        }
        Ok(())
    }
    #[test]
    fn all_measures_match_independent_python_across_magnitude_and_site_branches()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/ba08-python-reference.json"))?;
        let vectors = fixture["vectors"].as_array().ok_or("vectors")?;
        assert_eq!(vectors.len(), 161);
        for row in vectors {
            let input: Input = serde_json::from_value(row["input"].clone())?;
            let measure: Measure = serde_json::from_value(row["measure"].clone())?;
            let actual = serde_json::to_value(predict(&input, measure)?)?;
            let expected = row["expected"].as_object().ok_or("expected")?;
            for (key, value) in expected {
                if value.is_null() {
                    assert!(actual[key].is_null());
                } else {
                    let value = value.as_f64().ok_or("numeric reference")?;
                    let computed = actual[key].as_f64().ok_or("computed value")?;
                    assert!(
                        (computed - value).abs() <= 2e-13 * value.abs().max(1.0),
                        "{measure:?} {input:?}: {key}: {computed} != {value}"
                    );
                }
            }
        }
        Ok(())
    }
    #[test]
    fn native_ml_mlr_bounds_unknown_region_units_and_unsupported_periods_are_refused() {
        for scale in [
            "ML_hutton_boore1987_development",
            "ML",
            "Mlr",
            "Ms",
            "unknown",
            "mw",
            "",
        ] {
            let mut i = input();
            i.magnitude = MagnitudeEstimate::ProvisionalUncalibrated {
                value: 6.0,
                scale: scale.to_owned(),
                uncertainty: None,
            };
            assert!(predict(&i, Measure::Pga).is_err(), "{scale}");
        }
        for magnitude in [
            MagnitudeEstimate::Unavailable,
            MagnitudeEstimate::LowerBound {
                value: 6.0,
                scale: "Mw".to_owned(),
                uncertainty: None,
            },
        ] {
            let mut i = input();
            i.magnitude = magnitude;
            assert!(predict(&i, Measure::Pga).is_err());
        }
        for mw in [4.999, 8.001, f64::NAN, f64::INFINITY] {
            let mut i = input();
            i.magnitude = MagnitudeEstimate::ProvisionalUncalibrated {
                value: mw,
                scale: "Mw".to_owned(),
                uncertainty: None,
            };
            assert!(i.validate().is_err());
        }
        for r in [-1.0, 200.0, f64::NAN, f64::INFINITY] {
            let mut i = input();
            i.r_jb_km = r;
            assert!(i.validate().is_err());
        }
        for v in [179.99, 1300.0, f64::NAN, f64::INFINITY] {
            let mut i = input();
            i.vs30_mps = v;
            assert!(i.validate().is_err());
        }
        let mut i = input();
        i.region = Region::Other;
        assert!(i.validate().is_err());
        for p in [0.0, 0.04, 0.201, 10.001, f64::NAN] {
            assert!(predict(&input(), Measure::Sa { period_s: p }).is_err());
        }
    }
    #[test]
    fn every_published_period_and_velocity_has_explicit_si_units_and_aleatory_components()
    -> Result<(), Box<dyn std::error::Error>> {
        let i = input();
        let pga = predict(&i, Measure::Pga)?;
        let pgv = predict(&i, Measure::Pgv)?;
        assert_eq!(Measure::Pga.units_si(), "m/s^2");
        assert_eq!(Measure::Pgv.units_si(), "m/s");
        assert_eq!(pga.within_event_sigma_ln, 0.502);
        assert_eq!(pga.between_event_sigma_ln, 0.265);
        assert_eq!(pga.model_aleatory_sigma_ln, 0.566);
        assert_eq!(pgv.within_event_sigma_ln, 0.5);
        assert_eq!(pgv.between_event_sigma_ln, 0.286);
        assert_eq!(pgv.model_aleatory_sigma_ln, 0.576);
        assert!((pgv.median_si - pgv.ln_median_native.exp() * 0.01).abs() < 1e-15);
        for p in PERIODS {
            let result = predict(&i, Measure::Sa { period_s: p })?;
            assert!(result.median_si > 0.0);
            assert_eq!(result.total_sigma_ln, None);
        }
        let mut known_style = i;
        known_style.fault_style = FaultStyle::StrikeSlip;
        let known = predict(&known_style, Measure::Pga)?;
        assert_eq!(known.between_event_sigma_ln, 0.26);
        assert_eq!(known.model_aleatory_sigma_ln, 0.564);
        Ok(())
    }
    #[test]
    fn nonlinear_site_branches_are_continuous_and_reference_rock_is_not_defaulted() {
        for c in &COEFFICIENTS {
            for velocity in [180.0, 300.0, 760.0] {
                let left = site_terms(c, 0.05, velocity - 1e-7);
                let right = site_terms(c, 0.05, velocity + 1e-7);
                assert!((left.0 + left.1 - right.0 - right.1).abs() < 1e-8);
            }
            for acceleration in [0.03, 0.09] {
                let left = site_terms(c, acceleration - 1e-10, 250.0);
                let right = site_terms(c, acceleration + 1e-10, 250.0);
                assert!((left.0 + left.1 - right.0 - right.1).abs() < 1e-8);
            }
            assert_eq!(site_terms(c, 0.02, 760.0), (0.0, 0.0));
            assert_eq!(site_terms(c, 0.2, 760.0), (0.0, 0.0));
        }
    }
}
