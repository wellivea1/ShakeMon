//! Named development maximum of submitted amplitudes, never a posterior or
//! a bound on physical shaking. Source and direct input meanings remain visible.
use crate::{
    ProductError,
    direct_motion::MotionMeasure,
    intensity::MmiEstimate,
    site_motion::ReferenceState,
    source_intensity::{ComponentConversion, FieldConfig},
};
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "eew.product.nominal-motion-envelope/1";
pub const POLICY_ID: &str = "larger-horizontal-heterogeneous-submitted-maximum/1";
pub const MAX_PAIRS: usize = 128;
pub const QUALIFICATION: &str = "experimental named maximum of submitted nominal-surface amplitudes; original whole-event conditional source GMRotI50 median converted to larger horizontal and independent causal finite-window 0.5-20 Hz local observed-motion envelope retain different band/window/statistical/site meanings; numerical separation is not a residual, statistical disagreement or calibrated posterior; maximum does not bound actual shaking; total uncertainty, covariance, regional/site applicability and location terms unknown; PGA/PGV separate; excluded from qualified impact, warnings and protective decisions";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvelopeConfig {
    pub policy_id: String,
    pub conversion: FieldConfig,
    pub include_mmi: bool,
    pub maximum_pairs: usize,
}
impl EnvelopeConfig {
    pub fn validate(&self) -> Result<(), ProductError> {
        self.conversion.validate()?;
        if self.policy_id != POLICY_ID || !(1..=MAX_PAIRS).contains(&self.maximum_pairs) {
            return Err(invalid("named policy or pair bound"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvelopeState {
    Evaluated,
    ReferenceUnavailable,
    PairCapacityExceeded,
    MessageBudgetExceeded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dominance {
    Neither,
    SourceOnly,
    DirectOnly,
    Source,
    Direct,
    Equal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceUse {
    NotSubmitted,
    InputUnavailable,
    Converted,
    ConversionRefused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BasisConflict {
    WholeEventVersusFiniteWindow,
    BandTransferUnknown,
    ReferenceSiteVersusObservedSpatialEnvelope,
    TotalUncertaintyAndCovarianceUnknown,
}
pub const CONFLICTS: [BasisConflict; 4] = [
    BasisConflict::WholeEventVersusFiniteWindow,
    BasisConflict::BandTransferUnknown,
    BasisConflict::ReferenceSiteVersusObservedSpatialEnvelope,
    BasisConflict::TotalUncertaintyAndCovarianceUnknown,
];

/// Deterministic pairing of all source/direct producers, without choosing a
/// first hypothesis or combining PGA with PGV. At most 64 input tracks.
pub fn pair_indices(
    reference: &crate::site_motion::NominalSiteMotion,
) -> Vec<(MotionMeasure, Option<usize>, Option<usize>)> {
    let mut result = Vec::new();
    for (measure, native) in [
        (MotionMeasure::Pga, crate::source_prediction::Measure::Pga),
        (MotionMeasure::Pgv, crate::source_prediction::Measure::Pgv),
    ] {
        let sources: Vec<_> = reference
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.parent_schema == crate::source_prediction::FIELD_SCHEMA && t.measure == native
            })
            .map(|(i, _)| i)
            .collect();
        let directs: Vec<_> = reference
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.parent_schema == crate::direct_motion::SCHEMA && t.measure == native)
            .map(|(i, _)| i)
            .collect();
        if sources.is_empty() {
            result.extend(directs.iter().map(|d| (measure, None, Some(*d))));
        } else if directs.is_empty() {
            result.extend(sources.iter().map(|s| (measure, Some(*s), None)));
        } else {
            for s in &sources {
                for d in &directs {
                    result.push((measure, Some(*s), Some(*d)));
                }
            }
        }
    }
    result
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaximumResult {
    pub value_si: Option<f64>,
    pub dominance: Dominance,
    /// Descriptive log amplitude separation only; absent at zero/missing input.
    pub ln_direct_over_source: Option<f64>,
    pub total_sigma_ln: Option<f64>,
    pub mmi: Option<MmiEstimate>,
    pub total_sigma_mmi: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvelopePair {
    pub measure: MotionMeasure,
    /// Exact indices into the original nominal-site reference's track array.
    pub source_track_index: Option<usize>,
    pub direct_track_index: Option<usize>,
    pub source_component_conversion: Option<ComponentConversion>,
    pub source_use: SourceUse,
    pub direct_value_si: Option<f64>,
    pub conflicts: Vec<BasisConflict>,
    pub result: MaximumResult,
}
impl EnvelopePair {
    pub fn source_value_si(&self) -> Option<f64> {
        self.source_component_conversion
            .as_ref()
            .map(|v| v.larger_horizontal_amplitude_si)
    }
    pub fn validate(&self, include_mmi: bool) -> Result<(), ProductError> {
        let source = self.source_value_si();
        let direct = self.direct_value_si;
        if self.source_track_index.is_none() && self.direct_track_index.is_none()
            || self
                .source_track_index
                .is_some_and(|i| i >= crate::site_motion::MAX_TRACKS)
            || self
                .direct_track_index
                .is_some_and(|i| i >= crate::site_motion::MAX_TRACKS)
            || self.source_track_index.is_none() && source.is_some()
            || (self.source_use == SourceUse::NotSubmitted) != self.source_track_index.is_none()
            || (self.source_use == SourceUse::Converted) != source.is_some()
            || self.direct_track_index.is_none() && direct.is_some()
            || source.is_some_and(|v| !v.is_finite() || v <= 0.0)
            || direct.is_some_and(|v| !v.is_finite() || v < 0.0)
            || self.result.total_sigma_ln.is_some()
            || self.result.total_sigma_mmi.is_some()
        {
            return Err(invalid(
                "input identity, amplitude or unknown total uncertainty",
            ));
        }
        if let Some(c) = &self.source_component_conversion {
            let index = if self.measure == MotionMeasure::Pga {
                0
            } else {
                1
            };
            if !c.ln_larger_over_gmroti50.is_finite()
                || !c.reference_distance_km.is_finite()
                || !(0.01..=400.0).contains(&c.reference_distance_km)
                || c.conversion_sigma_ln
                    != crate::source_intensity::COMPONENT_COEFFICIENTS[index][0]
            {
                return Err(invalid("original component conversion"));
            }
        }
        let expected = match (source, direct) {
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
        let separation = source
            .zip(direct)
            .filter(|(s, d)| *s > 0.0 && *d > 0.0)
            .map(|(s, d)| d.ln() - s.ln());
        let expected_conflicts =
            if self.source_track_index.is_some() && self.direct_track_index.is_some() {
                CONFLICTS.to_vec()
            } else {
                Vec::new()
            };
        if self.result.value_si != expected.0
            || self.result.dominance != expected.1
            || !same(self.result.ln_direct_over_source, separation)
            || self.conflicts != expected_conflicts
        {
            return Err(invalid("maximum, separation or declared basis conflicts"));
        }
        let expected_mmi = expected
            .0
            .filter(|v| *v > 0.0 && include_mmi)
            .map(|v| match self.measure {
                MotionMeasure::Pga => crate::intensity::mmi_from_pga(v * 100.0),
                MotionMeasure::Pgv => crate::intensity::mmi_from_pgv(v * 100.0),
            })
            .transpose()?;
        if self.result.mmi != expected_mmi {
            return Err(invalid("separate relation-only MMI"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NominalMotionEnvelope {
    pub schema_version: String,
    pub product_id: String,
    pub revision: u64,
    pub site_id: String,
    pub site_revision: u64,
    pub reference_product_id: String,
    pub reference_revision: u64,
    pub reference_payload_sha256: String,
    pub reference_expiry_unix_nanos: Option<i64>,
    pub evaluated_replay_nanos: u64,
    pub evaluated_unix_nanos: i64,
    pub reference_state: ReferenceState,
    pub configuration_sha256: String,
    pub config: EnvelopeConfig,
    pub state: EnvelopeState,
    pub candidate_pair_count: usize,
    pub pairs: Vec<EnvelopePair>,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: String,
}
impl NominalMotionEnvelope {
    pub fn validate(&self) -> Result<(), ProductError> {
        self.config.validate()?;
        if self.schema_version != SCHEMA
            || self.product_id.is_empty()
            || self.product_id.len() > 256
            || self.site_id.is_empty()
            || self.site_id.len() > 256
            || self.reference_product_id.is_empty()
            || self.reference_product_id.len() > 256
            || self.revision == 0
            || self.site_revision == 0
            || self.reference_revision == 0
            || !digest(&self.reference_payload_sha256)
            || !digest(&self.configuration_sha256)
            || self.pairs.len() > self.config.maximum_pairs
            || !self.experimental
            || self.warning_capability
            || self.qualification != QUALIFICATION
        {
            return Err(invalid("identity, configuration or qualification"));
        }
        if self.state == EnvelopeState::Evaluated {
            if self.reference_state != ReferenceState::TracksEvaluated
                || self.pairs.is_empty()
                || self.pairs.len() != self.candidate_pair_count
                || self
                    .reference_expiry_unix_nanos
                    .is_none_or(|t| t <= self.evaluated_unix_nanos)
            {
                return Err(invalid("current evaluated pair set"));
            }
        } else if !self.pairs.is_empty() {
            return Err(invalid("refusal cannot carry values"));
        }
        if self.state == EnvelopeState::PairCapacityExceeded
            && self.candidate_pair_count <= self.config.maximum_pairs
        {
            return Err(invalid("pair capacity state"));
        }
        let mut identities = std::collections::BTreeSet::new();
        for p in &self.pairs {
            p.validate(self.config.include_mmi)?;
            if !identities.insert((
                p.measure.label(),
                p.source_track_index,
                p.direct_track_index,
            )) {
                return Err(invalid("duplicate pair"));
            }
        }
        Ok(())
    }
}
fn same(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.is_finite() && (a - b).abs() <= 1e-12 * b.abs().max(1.0),
        _ => false,
    }
}
fn digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn invalid(s: &str) -> ProductError {
    ProductError::invalid("nominal motion envelope", s)
}
