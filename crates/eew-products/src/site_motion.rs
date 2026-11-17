//! Backend-authored conditional nominal-site motion references.
//! Exact coordinates stay in private monitored-site configuration. These
//! references are not qualified site impacts or a fusion/alert policy.
use crate::{
    ProductError,
    direct_motion::NowcastCell,
    source_intensity::IntensityCell,
    source_prediction::{Measure, PredictionCell},
};
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "eew.product.nominal-site-motion/1";
pub const OPERATOR_ID: &str = "original-input-nominal-site-reference/1";
pub const MAX_TRACKS: usize = 64;
pub const QUALIFICATION: &str = "experimental backend conditional motion reference at saved nominal surface coordinate; target coordinate radius, elevation, measured site response, source/model applicability and total uncertainty are not propagated; excluded from qualified site impact and protective decisions; source whole-event scenarios and causal finite-window observed-motion envelopes remain separate; no interpolation, fusion, warning or protective action";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceState {
    TracksEvaluated,
    NoCurrentInputs,
    SiteInactive,
    InputCapacityExceeded,
    InputValidationRefused,
    MessageBudgetExceeded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocationTreatment {
    ConditionalNominalSurfaceOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackUnavailable {
    ParentNotCurrent,
    ParentLeaseUnavailable,
    ParentExpired,
    ParentNotYetAvailable,
    CalculationRefused,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PointResult {
    SourceMotion { cell: PredictionCell },
    SourceMmi { cell: IntensityCell },
    DirectMotion { cell: NowcastCell },
    Unavailable { reason: TrackUnavailable },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MotionTrack {
    pub parent_product_id: String,
    pub parent_revision: u64,
    pub parent_payload_sha256: String,
    pub parent_schema: String,
    pub parent_expiry_unix_nanos: Option<i64>,
    pub measure: Measure,
    pub units: String,
    pub basis: String,
    pub parent_configuration_sha256: String,
    pub result: PointResult,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NominalSiteMotion {
    pub schema_version: String,
    pub product_id: String,
    pub revision: u64,
    pub site_id: String,
    pub site_revision: u64,
    pub horizontal_coordinate_uncertainty_metres: f64,
    pub location_treatment: LocationTreatment,
    pub evaluated_replay_nanos: u64,
    pub evaluated_unix_nanos: i64,
    pub state: ReferenceState,
    pub parent_count: usize,
    pub tracks: Vec<MotionTrack>,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: String,
}
impl NominalSiteMotion {
    pub fn validate(&self) -> Result<(), ProductError> {
        let identifier = |s: &str| !s.is_empty() && s.len() <= 256;
        if self.schema_version != SCHEMA
            || !identifier(&self.product_id)
            || !identifier(&self.site_id)
            || self.revision == 0
            || self.site_revision == 0
            || !self.horizontal_coordinate_uncertainty_metres.is_finite()
            || !(0.0..=1_000_000.0).contains(&self.horizontal_coordinate_uncertainty_metres)
            || self.tracks.len() > MAX_TRACKS
            || !self.experimental
            || self.warning_capability
            || self.qualification != QUALIFICATION
        {
            return Err(invalid("identity, target or qualification"));
        }
        if self.state == ReferenceState::TracksEvaluated {
            if self.tracks.is_empty() || self.parent_count != self.tracks.len() {
                return Err(invalid("complete track set"));
            }
        } else if !self.tracks.is_empty() {
            return Err(invalid("unavailable state must not carry tracks"));
        }
        if (self.state == ReferenceState::NoCurrentInputs && self.parent_count != 0)
            || (self.state == ReferenceState::InputCapacityExceeded
                && self.parent_count <= MAX_TRACKS)
            || (self.state == ReferenceState::InputValidationRefused
                && !(1..=MAX_TRACKS).contains(&self.parent_count))
        {
            return Err(invalid("refusal state and original parent count"));
        }
        let mut ids = std::collections::BTreeSet::new();
        for track in &self.tracks {
            track.measure.validate()?;
            if !identifier(&track.parent_product_id)
                || track.parent_revision == 0
                || !ids.insert(&track.parent_product_id)
                || !digest(&track.parent_payload_sha256)
                || !digest(&track.parent_configuration_sha256)
                || track.basis.is_empty()
                || track.basis.len() > 1024
            {
                return Err(invalid("original parent identity or basis"));
            }
            let motion_schema = track.parent_schema == crate::source_prediction::FIELD_SCHEMA;
            let mmi_schema = track.parent_schema == crate::source_intensity::FIELD_SCHEMA;
            let direct_schema = matches!(
                track.parent_schema.as_str(),
                crate::direct_motion::SCHEMA | crate::direct_motion::LIVE_SCHEMA
            );
            if !(motion_schema || mmi_schema || direct_schema)
                || track.units
                    != if mmi_schema {
                        "MMI"
                    } else {
                        track.measure.units_si()
                    }
            {
                return Err(invalid("parent schema or units"));
            }
            if !matches!(track.result, PointResult::Unavailable { .. })
                && track
                    .parent_expiry_unix_nanos
                    .is_none_or(|t| t <= self.evaluated_unix_nanos)
            {
                return Err(invalid("computed track requires original current lease"));
            }
            match &track.result {
                PointResult::SourceMotion { cell } if motion_schema => {
                    if cell.prediction.is_some() == cell.unavailable_reason.is_some() {
                        return Err(invalid("source availability"));
                    }
                    if let Some(p) = &cell.prediction {
                        let scale = if p.measure == Measure::Pgv {
                            0.01
                        } else {
                            crate::source_prediction::STANDARD_GRAVITY_MPS2
                        };
                        if p.measure != track.measure
                            || !p.median_si.is_finite()
                            || p.median_si <= 0.0
                            || p.total_sigma_ln.is_some()
                            || !p.ln_median_native.is_finite()
                            || (p.ln_median_native.exp() * scale - p.median_si).abs()
                                > 1e-12 * p.median_si.max(1.0)
                            || [
                                p.within_event_sigma_ln,
                                p.between_event_sigma_ln,
                                p.model_aleatory_sigma_ln,
                                p.reference_rock_pga_g,
                            ]
                            .iter()
                            .any(|v| !v.is_finite() || *v < 0.0)
                            || [
                                p.source_term,
                                p.path_term,
                                p.linear_site_term,
                                p.nonlinear_site_term,
                            ]
                            .iter()
                            .any(|v| !v.is_finite())
                            || cell
                                .point_surface_projection_distance_km
                                .is_none_or(|v| !v.is_finite() || !(0.0..200.0).contains(&v))
                        {
                            return Err(invalid("conditional source prediction"));
                        }
                    }
                }
                PointResult::SourceMmi { cell } if mmi_schema => {
                    if cell.estimate.is_some() == cell.unavailable_reason.is_some()
                        || cell.total_sigma_mmi.is_some()
                        || cell.estimate.is_some() != cell.component_conversion.is_some()
                    {
                        return Err(invalid("MMI availability/uncertainty"));
                    }
                    if let Some(e) = &cell.estimate {
                        validate_mmi(e, track.measure)?;
                    }
                    if let Some(c) = &cell.component_conversion
                        && ([
                            c.ln_larger_over_gmroti50,
                            c.larger_horizontal_amplitude_si,
                            c.conversion_sigma_ln,
                            c.reference_distance_km,
                        ]
                        .iter()
                        .any(|v| !v.is_finite())
                            || c.larger_horizontal_amplitude_si <= 0.0
                            || c.conversion_sigma_ln <= 0.0
                            || !(0.01..=400.0).contains(&c.reference_distance_km))
                    {
                        return Err(invalid("component conversion"));
                    }
                }
                PointResult::DirectMotion { cell } if direct_schema => {
                    if !matches!(track.measure, Measure::Pga | Measure::Pgv)
                        || cell.total_sigma_ln.is_some()
                        || cell.mmi_total_sigma.is_some()
                        || cell.value_si.is_some_and(|v| !v.is_finite() || v < 0.0)
                        || cell.oldest_data_age_nanos.is_some_and(|v| v < 0)
                        || cell
                            .nearest_eligible_input_km
                            .is_some_and(|v| !v.is_finite() || v < 0.0)
                        || cell.value_si.is_some()
                            != (!cell.contributing_inputs.is_empty()
                                && cell.winning_input.is_some())
                        || cell.contributing_inputs.len() > crate::direct_motion::MAX_INPUTS
                        || cell
                            .contributing_inputs
                            .iter()
                            .any(|i| *i >= crate::direct_motion::MAX_INPUTS)
                        || cell.contributing_inputs.windows(2).any(|w| w[0] >= w[1])
                        || cell
                            .winning_input
                            .is_some_and(|i| !cell.contributing_inputs.contains(&i))
                        || (cell.value_si.is_some()
                            && (cell.oldest_data_age_nanos.is_none()
                                || cell.nearest_eligible_input_km.is_none()
                                || cell.clipped == Some(true)))
                        || (cell.value_si.is_none()
                            && (cell.winning_input.is_some()
                                || !cell.contributing_inputs.is_empty()
                                || cell.oldest_data_age_nanos.is_some()
                                || cell.mmi.is_some()))
                        || (cell.mmi.is_some() && cell.value_si.is_none_or(|v| v <= 0.0))
                    {
                        return Err(invalid("direct point envelope"));
                    }
                    if let Some(e) = &cell.mmi {
                        validate_mmi(e, track.measure)?;
                    }
                }
                PointResult::Unavailable { .. } => {}
                _ => return Err(invalid("track result must match original parent kind")),
            }
        }
        Ok(())
    }
}
fn validate_mmi(e: &crate::intensity::MmiEstimate, measure: Measure) -> Result<(), ProductError> {
    let (basis, sigma, model) = match measure {
        Measure::Pga => (
            crate::intensity::MmiBasis::Pga,
            0.66,
            "worden2012_california_pga_to_mmi",
        ),
        Measure::Pgv => (
            crate::intensity::MmiBasis::Pgv,
            0.63,
            "worden2012_california_pgv_to_mmi",
        ),
        _ => return Err(invalid("MMI requires PGA or PGV")),
    };
    if !e.value.is_finite()
        || !(1.0..=10.0).contains(&e.value)
        || e.basis != basis
        || e.sigma != sigma
        || e.conversion_model != model
    {
        return Err(invalid("MMI estimate basis/scatter"));
    }
    Ok(())
}
fn digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn invalid(reason: &str) -> ProductError {
    ProductError::invalid("nominal site motion", reason)
}
