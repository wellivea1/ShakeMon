//! Conditional source-based model products. Released grid/1 stays unchanged.
//! These reference scenarios have explicit unknown total uncertainty and are
//! separate from finite-window station observations and direct nowcasts.
use crate::{
    ProductError,
    geometry::GeoPoint,
    grid::Grid,
    source::{LifecycleState, MagnitudeEstimate, SourceGeometry},
    source_v2::SourceRevisionV2,
};
use serde::{Deserialize, Serialize};
pub const MODEL_ID: &str = "boore-atkinson-2008-original-usgs-reference/1";
pub const USGS_COMMIT: &str = "35e140b8eb665e35d373dbd4a96d2204ce7f2592";
pub const TABLE_BYTES_SHA256: &str =
    "8f59c15e2f83557795d54d009123d3ec887d76371fe95b7f9b6a50d905ac9c10";
pub const COEFFICIENT_BITS_SHA256: &str =
    "76c2c348e2cb422f738e0f3502bf192ccb1a485da91addc726fd27659c70830b";
pub const COMPONENT: &str =
    "GMRotI50 average horizontal; whole-event PGA/PGV or 5%-damped pseudo-spectral acceleration";
/// Exclusive upper limit of the admitted BA08 Joyner–Boore distance domain.
pub const MAX_R_JB_KM: f64 = 200.0;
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
    pub fn index(self) -> Result<usize, ProductError> {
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
            || !(0.0..MAX_R_JB_KM).contains(&self.r_jb_km)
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

pub const FIELD_SCHEMA: &str = "eew.product.source-prediction-field/1";
pub const FIELD_QUALIFICATION: &str = "experimental original BA08 conditional whole-event GMRotI50 reference scenario; point epicenter is explicitly the surface-projection distance of an assumed zero-area rupture, not an inferred finite-fault Rjb; uniform declared Vs30 scenario is not measured site response; model aleatory scatter excludes source, magnitude, geometry, site and applicability uncertainty; total uncertainty unknown; not calibrated selection, observed motion, fusion, warning or protective action";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistanceBasis {
    PointSurfaceProjectionScenario,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceSiteScenario {
    pub vs30_mps: f64,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldConfig<G = Grid> {
    pub model_id: String,
    pub grid: G,
    pub region: Region,
    pub fault_style: FaultStyle,
    pub distance_basis: DistanceBasis,
    pub reference_site: ReferenceSiteScenario,
    pub selected_sa_periods_s: Vec<f64>,
}
/// A source forecast request may omit its grid. Published fields always carry
/// the resolved native grid, including their actual bounds and dimensions.
pub type FieldRequest = FieldConfig<Option<Grid>>;

impl FieldConfig {
    pub fn validate(&self) -> Result<(), ProductError> {
        let g = &self.grid;
        Grid::new(
            &g.grid_id,
            g.min_latitude_deg(),
            g.max_latitude_deg(),
            g.min_longitude_deg(),
            g.max_longitude_deg(),
            g.rows(),
            g.columns(),
        )?;
        for (lat, lon) in [
            (g.min_latitude_deg(), g.min_longitude_deg()),
            (g.max_latitude_deg(), g.max_longitude_deg()),
        ] {
            GeoPoint::new(lat, lon, 0.0)?;
        }
        if g.crs != "EPSG:4326"
            || g.grid_id.is_empty()
            || g.grid_id.len() > 128
            || u64::from(g.rows()) * u64::from(g.columns()) > 256
        {
            return Err(invalid("reference field grid outside declared bounds"));
        }
        self.validate_parameters()
    }
}
impl<G> FieldConfig<G> {
    /// Bind the declared model and site parameters to the actual published grid.
    #[must_use]
    pub fn on_grid(&self, grid: Grid) -> FieldConfig {
        FieldConfig {
            grid,
            model_id: self.model_id.clone(),
            region: self.region,
            fault_style: self.fault_style,
            distance_basis: self.distance_basis,
            reference_site: self.reference_site.clone(),
            selected_sa_periods_s: self.selected_sa_periods_s.clone(),
        }
    }

    pub fn validate_parameters(&self) -> Result<(), ProductError> {
        if self.model_id != MODEL_ID
            || self.region != Region::WesternNorthAmericaActiveShallowCrust
            || !self.reference_site.vs30_mps.is_finite()
            || !(180.0..1300.0).contains(&self.reference_site.vs30_mps)
            || self.reference_site.label.trim().is_empty()
            || self.reference_site.label.len() > 256
            || self.selected_sa_periods_s.len() > 3
        {
            return Err(invalid(
                "reference field configuration outside declared bounds",
            ));
        }
        for (i, &period_s) in self.selected_sa_periods_s.iter().enumerate() {
            Measure::Sa { period_s }.validate()?;
            if self.selected_sa_periods_s[..i].contains(&period_s) {
                return Err(invalid("duplicate spectral period"));
            }
        }
        Ok(())
    }
    #[must_use]
    pub fn measures(&self) -> Vec<Measure> {
        let mut measures = vec![Measure::Pga, Measure::Pgv];
        measures.extend(
            self.selected_sa_periods_s
                .iter()
                .map(|&period_s| Measure::Sa { period_s }),
        );
        measures
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    IncompatibleMagnitude,
    UnsupportedGeometry,
    OutsideDistanceScope,
    SourceWithdrawn,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictionCell {
    pub point_surface_projection_distance_km: Option<f64>,
    pub prediction: Option<Prediction>,
    pub unavailable_reason: Option<UnavailableReason>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcePredictionField {
    pub schema_version: String,
    pub product_id: String,
    pub revision: u32,
    /// Exact original source revision, including native magnitude scale and unknowns.
    pub source: SourceRevisionV2,
    pub source_payload_sha256: String,
    pub configuration_sha256: String,
    pub coefficient_bits_sha256: String,
    pub config: FieldConfig,
    pub measure: Measure,
    pub units: String,
    pub component: String,
    pub cells: Vec<PredictionCell>,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: String,
}
impl SourcePredictionField {
    pub fn validate(&self) -> Result<(), ProductError> {
        self.config.validate()?;
        self.source.validate()?;
        self.measure.validate()?;
        self.config
            .grid
            .require_cell_length(self.cells.len(), "source prediction cells")?;
        let digest = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
        if self.schema_version != FIELD_SCHEMA
            || self.product_id.is_empty()
            || self.product_id.len() > 256
            || self.revision == 0
            || self.revision != self.source.revision
            || !digest(&self.source_payload_sha256)
            || !digest(&self.configuration_sha256)
            || self.coefficient_bits_sha256 != COEFFICIENT_BITS_SHA256
            || !self.config.measures().contains(&self.measure)
            || self.units != self.measure.units_si()
            || self.component != COMPONENT
            || !self.experimental
            || self.warning_capability
            || self.qualification != FIELD_QUALIFICATION
            || self
                .source
                .expiry_time_s
                .is_none_or(|t| t < self.source.generated_time_s)
        {
            return Err(invalid(
                "invalid field identity, source lease or qualification",
            ));
        }
        let points = self.config.grid.cell_centers()?;
        for (cell, point) in self.cells.iter().zip(points) {
            let expected_distance = match &self.source.geometry {
                SourceGeometry::PointSource { hypocenter } => {
                    Some(crate::geometry::great_circle_km(hypocenter, &point))
                }
                _ => None,
            };
            let distance_matches =
                match (cell.point_surface_projection_distance_km, expected_distance) {
                    (None, None) => true,
                    (Some(actual), Some(expected)) => {
                        actual.is_finite() && (actual - expected).abs() <= 2e-9
                    }
                    _ => false,
                };
            if !distance_matches {
                return Err(invalid(
                    "cell distance must match the native point-projection scenario",
                ));
            }
            let scope_input = Input {
                magnitude: self.source.magnitude.clone(),
                r_jb_km: expected_distance.unwrap_or(0.0),
                vs30_mps: self.config.reference_site.vs30_mps,
                fault_style: self.config.fault_style,
                region: self.config.region,
            };
            let expected_reason = if !self.source.lifecycle.may_drive_display() {
                Some(UnavailableReason::SourceWithdrawn)
            } else if expected_distance.is_none() {
                Some(UnavailableReason::UnsupportedGeometry)
            } else if expected_distance.is_some_and(|d| d >= MAX_R_JB_KM) {
                Some(UnavailableReason::OutsideDistanceScope)
            } else if scope_input.validate().is_err() {
                Some(UnavailableReason::IncompatibleMagnitude)
            } else {
                None
            };
            if cell.unavailable_reason != expected_reason {
                return Err(invalid(
                    "cell availability must reflect original source and declared scope",
                ));
            }
            if cell
                .point_surface_projection_distance_km
                .is_some_and(|v| !v.is_finite() || v < 0.0)
            {
                return Err(invalid("invalid distance"));
            }
            match (&cell.prediction, cell.unavailable_reason) {
                (Some(p), None) => {
                    let scale = if self.measure == Measure::Pgv {
                        0.01
                    } else {
                        STANDARD_GRAVITY_MPS2
                    };
                    if (p.ln_median_native.exp() * scale - p.median_si).abs()
                        > 1e-12 * p.median_si.abs().max(1.0)
                        || (p.source_term
                            + p.path_term
                            + p.linear_site_term
                            + p.nonlinear_site_term
                            - p.ln_median_native)
                            .abs()
                            > 1e-12
                    {
                        return Err(invalid("inconsistent native/SI median or model term sum"));
                    }
                    let distance = cell
                        .point_surface_projection_distance_km
                        .ok_or_else(|| invalid("distance unavailable"))?;
                    Input {
                        magnitude: self.source.magnitude.clone(),
                        r_jb_km: distance,
                        vs30_mps: self.config.reference_site.vs30_mps,
                        fault_style: self.config.fault_style,
                        region: self.config.region,
                    }
                    .validate()?;
                    if !matches!(self.source.geometry, SourceGeometry::PointSource { .. })
                        || matches!(
                            self.source.lifecycle,
                            LifecycleState::Cancelled | LifecycleState::Expired
                        )
                        || p.measure != self.measure
                        || p.total_sigma_ln.is_some()
                        || !p.median_si.is_finite()
                        || p.median_si <= 0.0
                        || !p.ln_median_native.is_finite()
                        || [
                            p.within_event_sigma_ln,
                            p.between_event_sigma_ln,
                            p.model_aleatory_sigma_ln,
                            p.reference_rock_pga_g,
                        ]
                        .iter()
                        .any(|x| !x.is_finite() || *x < 0.0)
                        || [
                            p.source_term,
                            p.path_term,
                            p.linear_site_term,
                            p.nonlinear_site_term,
                        ]
                        .iter()
                        .any(|x| !x.is_finite())
                    {
                        return Err(invalid(
                            "invalid conditional prediction or falsely known total uncertainty",
                        ));
                    }
                }
                (None, Some(_)) => {}
                _ => {
                    return Err(invalid(
                        "available value and unavailable reason must be exclusive",
                    ));
                }
            }
        }
        Ok(())
    }
}
fn invalid(reason: &'static str) -> ProductError {
    ProductError::invalid("BA08 reference input/product", reason)
}
