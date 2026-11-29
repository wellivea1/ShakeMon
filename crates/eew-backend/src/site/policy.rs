//! Explicit development policies consuming original nominal-site tracks.
//! The numerical maximum product is deliberately outside this input boundary.
use eew_core::DecisionPolicyClass;
use eew_products::{
    arrival::VelocityModel,
    direct_motion::{DirectMotionNowcast, MotionMeasure},
    geometry::GeoPoint,
    site_motion::{MotionTrack, NominalSiteMotion, PointResult, ReferenceState},
    source_prediction::{Measure, SourcePredictionField},
};
use serde::{Deserialize, Serialize};

pub mod current;
mod host;
pub use host::{HostAssessment, HostObservedPolicy, HostReference};
mod host_source;
pub use host_source::{HOST_SOURCE_ASSESSMENT_SCHEMA, HostSourceAssessment, HostSourcePolicy};
mod preview;
mod recorded;
pub mod source_inspection;
pub(crate) use preview::Runtime;
pub use preview::configuration_hash;
pub(crate) use preview::output as reconstruction_output;
pub use preview::site_identity;
pub use preview::{
    EVALUATIONS_QUALIFICATION, EVALUATIONS_SCHEMA, EvaluationHistory, PolicyEvaluation,
    PolicyPreview, PolicyReconstructionContext, PreviewRow, PreviewScope,
};
pub use recorded::RecordedObservedPolicy;

pub const PREVIEW_SCHEMA: &str = "eew.product.site-policy-preview/1";
pub const QUALIFICATION: &str = "experimental historical site-policy preview; observed finite-window thresholds and conditional source-model aleatory probabilities retain separate bases; source lead uses a policy-declared constant-velocity nominal S-arrival scenario; model probabilities exclude source, site, regional, coordinate and total uncertainty; nominal lead is not a calibrated warning-time distribution or physical opportunity; human/fixed-asset/protective classes are descriptive; volatile replay decision records, no immutable delivery ledger or notifications; warning and protective-action capability disabled";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PolicyRule {
    ObservedFiniteWindow,
    ConditionalSource {
        exceedance_threshold_si: f64,
        minimum_nominal_lead_s: f64,
        velocity_model: VelocityModel,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyLevel {
    pub ordinal: u16,
    pub issue_score: f64,
    pub retain_score: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyProfile {
    pub policy_id: String,
    pub policy_class: DecisionPolicyClass,
    pub measure: MotionMeasure,
    pub rule: PolicyRule,
    pub levels: Vec<PolicyLevel>,
    /// Bounds the preview episode; the original scientific lease also applies.
    pub maximum_lease_nanos: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfig {
    pub profiles: Vec<PolicyProfile>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionUnavailable {
    ReferenceUnavailable,
    InputLeaseUnavailable,
    IncompatibleTrack,
    SourcePredictionUnavailable,
    DirectSupportUnavailable,
    DirectDataStale,
    CalculationRefused,
    NominalLeadRequirementNotMet,
    EvidenceClassMismatch,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyScore {
    pub value: Option<f64>,
    pub units: String,
    pub source_model_median_si: Option<f64>,
    pub source_model_aleatory_sigma_ln: Option<f64>,
    pub nominal_s_lead_s: Option<f64>,
    pub total_uncertainty_known: bool,
    pub physically_unwarnable: Option<bool>,
    pub unavailable: Option<ConditionUnavailable>,
}
impl PolicyScore {
    fn unavailable(reason: ConditionUnavailable, units: &str) -> Self {
        Self {
            value: None,
            units: units.to_owned(),
            source_model_median_si: None,
            source_model_aleatory_sigma_ln: None,
            nominal_s_lead_s: None,
            total_uncertainty_known: false,
            physically_unwarnable: None,
            unavailable: Some(reason),
        }
    }
}

/// Original typed producer contexts, validated once by the consuming driver.
pub struct EvaluationContext<'a> {
    pub source: Option<&'a SourcePredictionField>,
    pub direct: Option<&'a DirectMotionNowcast>,
    pub target: &'a GeoPoint,
    pub now_unix_nanos: i64,
    pub replay_time_s: f64,
    pub evidence_class: eew_domain::EvidenceClass,
}

pub fn evaluate_track(
    profile: &PolicyProfile,
    reference: &NominalSiteMotion,
    track: &MotionTrack,
    context: &EvaluationContext<'_>,
) -> PolicyScore {
    let units = match profile.rule {
        PolicyRule::ObservedFiniteWindow => profile.measure.units(),
        PolicyRule::ConditionalSource { .. } => "conditional model aleatory probability",
    };
    let unavailable = |reason| PolicyScore::unavailable(reason, units);
    if reference.state != ReferenceState::TracksEvaluated
        || reference.evaluated_unix_nanos > context.now_unix_nanos
    {
        return unavailable(ConditionUnavailable::ReferenceUnavailable);
    }
    if track
        .parent_expiry_unix_nanos
        .is_none_or(|t| t <= context.now_unix_nanos)
    {
        return unavailable(ConditionUnavailable::InputLeaseUnavailable);
    }
    let measure = match profile.measure {
        MotionMeasure::Pga => Measure::Pga,
        MotionMeasure::Pgv => Measure::Pgv,
    };
    if track.measure != measure {
        return unavailable(ConditionUnavailable::IncompatibleTrack);
    }
    match (&profile.rule, &track.result) {
        (PolicyRule::ObservedFiniteWindow, PointResult::DirectMotion { cell }) => observed_score(
            profile,
            track,
            cell,
            context.direct,
            reference.evaluated_unix_nanos,
            context.now_unix_nanos,
            context.evidence_class,
        ),
        (
            PolicyRule::ConditionalSource {
                exceedance_threshold_si,
                minimum_nominal_lead_s,
                velocity_model,
            },
            PointResult::SourceMotion { cell },
        ) => {
            let Some(field) = context.source.filter(|f| {
                f.product_id == track.parent_product_id
                    && u64::from(f.revision) == track.parent_revision
                    && f.measure == measure
            }) else {
                return unavailable(ConditionUnavailable::IncompatibleTrack);
            };
            if serde_json::from_value::<eew_domain::EvidenceClass>(serde_json::Value::String(
                field.source.evidence_class.clone(),
            ))
            .ok()
                != Some(context.evidence_class)
            {
                return unavailable(ConditionUnavailable::EvidenceClassMismatch);
            }
            let Some(prediction) = &cell.prediction else {
                return unavailable(ConditionUnavailable::SourcePredictionUnavailable);
            };
            if prediction.measure != measure || cell.unavailable_reason.is_some() {
                return unavailable(ConditionUnavailable::SourcePredictionUnavailable);
            }
            let Ok(lead) = eew_source::site_policy::nominal_s_lead(
                &field.source,
                velocity_model,
                context.target,
                context.replay_time_s,
            ) else {
                return unavailable(ConditionUnavailable::CalculationRefused);
            };
            let mut score = unavailable(ConditionUnavailable::NominalLeadRequirementNotMet);
            score.source_model_median_si = Some(prediction.median_si);
            score.source_model_aleatory_sigma_ln = Some(prediction.model_aleatory_sigma_ln);
            score.nominal_s_lead_s = Some(lead);
            if lead < *minimum_nominal_lead_s {
                return score;
            }
            match eew_source::site_policy::conditional_lognormal_exceedance(
                prediction.median_si,
                prediction.model_aleatory_sigma_ln,
                *exceedance_threshold_si,
            ) {
                Ok(value) => {
                    score.value = Some(value);
                    score.unavailable = None;
                }
                Err(_) => {
                    score.unavailable = Some(ConditionUnavailable::CalculationRefused);
                }
            }
            score
        }
        _ => unavailable(ConditionUnavailable::IncompatibleTrack),
    }
}
fn observed_score(
    profile: &PolicyProfile,
    track: &MotionTrack,
    cell: &eew_products::direct_motion::NowcastCell,
    direct: Option<&DirectMotionNowcast>,
    reference_utc: i64,
    now_unix_nanos: i64,
    class: eew_domain::EvidenceClass,
) -> PolicyScore {
    let units = profile.measure.units();
    let unavailable = |reason| PolicyScore::unavailable(reason, units);
    let Some(frame) = direct.filter(|f| {
        f.product_id == track.parent_product_id
            && f.revision == track.parent_revision
            && f.measure == profile.measure
    }) else {
        return unavailable(ConditionUnavailable::IncompatibleTrack);
    };
    if frame.inputs.iter().any(|i| {
        serde_json::from_value::<eew_domain::EvidenceClass>(serde_json::Value::String(
            i.motion.evidence_class.clone(),
        ))
        .ok()
            != Some(class)
    }) {
        return unavailable(ConditionUnavailable::EvidenceClassMismatch);
    }
    let age = now_unix_nanos
        .checked_sub(reference_utc)
        .filter(|e| *e >= 0)
        .zip(cell.oldest_data_age_nanos)
        .and_then(|(e, a)| a.checked_add(e));
    if cell.value_si.is_some() && age.is_none_or(|a| a >= frame.config.maximum_data_age_nanos) {
        return unavailable(ConditionUnavailable::DirectDataStale);
    }
    let Some(value) = cell.value_si else {
        return unavailable(ConditionUnavailable::DirectSupportUnavailable);
    };
    let mut score = unavailable(ConditionUnavailable::DirectSupportUnavailable);
    score.value = Some(value);
    score.unavailable = None;
    score
}

impl PolicyConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.profiles.is_empty() || self.profiles.len() > 16 {
            return Err("site policy requires 1..16 explicit profiles".to_owned());
        }
        let mut identities = std::collections::BTreeSet::new();
        for profile in &self.profiles {
            profile.validate()?;
            if !identities.insert(&profile.policy_id) {
                return Err("duplicate site policy identity".to_owned());
            }
        }
        Ok(())
    }
}
impl PolicyProfile {
    pub fn validate(&self) -> Result<(), String> {
        if self.policy_id.is_empty()
            || self.policy_id.len() > 96
            || self.levels.is_empty()
            || self.levels.len() > 16
            || !(1..=60_000_000_000).contains(&self.maximum_lease_nanos)
        {
            return Err("unsupported policy identity, levels or lease".to_owned());
        }
        let probability = matches!(self.rule, PolicyRule::ConditionalSource { .. });
        if let PolicyRule::ConditionalSource {
            exceedance_threshold_si,
            minimum_nominal_lead_s,
            velocity_model,
        } = &self.rule
        {
            if !exceedance_threshold_si.is_finite()
                || *exceedance_threshold_si <= 0.0
                || !minimum_nominal_lead_s.is_finite()
                || !(0.0..=3600.0).contains(minimum_nominal_lead_s)
                || velocity_model.model_id.is_empty()
                || velocity_model.model_id.len() > 128
            {
                return Err("unsupported conditional source policy scenario".to_owned());
            }
            VelocityModel::new(
                &velocity_model.model_id,
                velocity_model.velocity(eew_products::arrival::Phase::P),
                velocity_model.velocity(eew_products::arrival::Phase::S),
                velocity_model.fractional_uncertainty(),
            )
            .map_err(|e| e.to_string())?;
        }
        let mut previous = None;
        for level in &self.levels {
            if level.ordinal == 0
                || !level.issue_score.is_finite()
                || level.issue_score <= 0.0
                || !level.retain_score.is_finite()
                || level.retain_score < 0.0
                || level.retain_score > level.issue_score
                || probability && level.issue_score > 1.0
                || previous.is_some_and(|(ordinal, score)| {
                    level.ordinal <= ordinal || level.issue_score <= score
                })
            {
                return Err(
                    "policy levels require increasing ordinal/issue scores and explicit hysteresis"
                        .to_owned(),
                );
            }
            previous = Some((level.ordinal, level.issue_score));
        }
        Ok(())
    }

    /// Selects an ordinal with explicit hysteresis; missing input cancels.
    /// Previous level belongs to this exact policy profile/version.
    pub fn level_for(&self, score: Option<f64>, previous: Option<u16>) -> Option<u16> {
        let score = score.filter(|v| v.is_finite() && *v >= 0.0)?;
        let issue = self.levels.iter().rev().find(|l| score >= l.issue_score);
        if let Some(retained) = previous.and_then(|p| self.levels.iter().find(|l| l.ordinal == p))
            && score >= retained.retain_score
            && issue.is_none_or(|l| l.ordinal < retained.ordinal)
        {
            return Some(retained.ordinal);
        }
        issue.map(|l| l.ordinal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_levels_escalate_retain_downgrade_cancel_and_preserve_classes() {
        for policy_class in [
            DecisionPolicyClass::Human,
            DecisionPolicyClass::FixedAsset,
            DecisionPolicyClass::ProtectiveAction,
        ] {
            let profile = PolicyProfile {
                policy_id: "authored observed preview".to_owned(),
                policy_class,
                measure: MotionMeasure::Pga,
                rule: PolicyRule::ObservedFiniteWindow,
                levels: vec![
                    PolicyLevel {
                        ordinal: 1,
                        issue_score: 1.0,
                        retain_score: 0.8,
                    },
                    PolicyLevel {
                        ordinal: 2,
                        issue_score: 2.0,
                        retain_score: 1.5,
                    },
                ],
                maximum_lease_nanos: 10_000_000_000,
            };
            profile.validate().unwrap();
            for (score, previous, expected) in [
                (Some(0.0), None, None),
                (Some(1.0), None, Some(1)),
                (Some(2.0), Some(1), Some(2)),
                (Some(1.6), Some(2), Some(2)),
                (Some(1.2), Some(2), Some(1)),
                (Some(0.9), Some(1), Some(1)),
                (Some(0.7), Some(1), None),
                (None, Some(2), None),
            ] {
                assert_eq!(profile.level_for(score, previous), expected);
            }
            let mut invalid = profile;
            invalid.levels[0].retain_score = 2.0;
            assert!(invalid.validate().is_err());
        }
    }
}
