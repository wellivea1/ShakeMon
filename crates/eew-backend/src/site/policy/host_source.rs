//! Conditional policy at one private site using admitted live parent revisions.
use super::{ConditionUnavailable, PolicyProfile, PolicyRule, PolicyScore, RecordedObservedPolicy};
use crate::BackendError;
use eew_core::{ClockReading, DecisionPolicyClass, DecisionTargetRef};
use eew_domain::{ContentHash, EvidenceClass, MonotonicTimestamp};
use eew_products::{
    arrival::Phase,
    direct_motion::MotionMeasure,
    geometry::GeoPoint,
    site_arrival::{self, NominalSiteArrivals, SiteReferenceClock},
    source::SourceGeometry,
    source_prediction::{self, Measure, SourcePredictionField},
};
use eew_protocol::{
    LineageKind, MonitoredSite, ProductEnvelope, ProductKind, ProtocolTimestamp, Sha256Hex,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(super) const UNITS: &str = "conditional model aleatory probability";

pub struct HostSourcePolicy {
    site: MonitoredSite,
    profile: PolicyProfile,
    policy_sha256: ContentHash,
    target: DecisionTargetRef,
    point: GeoPoint,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostSourceAssessment {
    pub schema_version: String,
    pub evaluated_at: ClockReading,
    pub policy_sha256: ContentHash,
    pub target: DecisionTargetRef,
    pub forecast_envelope_sha256: Sha256Hex,
    pub arrival_envelope_sha256: Sha256Hex,
    pub source_envelope_sha256: Option<Sha256Hex>,
    pub score: PolicyScore,
    pub valid_until_monotonic: Option<MonotonicTimestamp>,
    pub valid_until_utc_nanos: Option<i64>,
    pub warning_capability: bool,
}

pub const HOST_SOURCE_ASSESSMENT_SCHEMA: &str =
    "eew.regional-conditional-source-policy-evaluation/1";

fn error(reason: impl std::fmt::Display) -> BackendError {
    crate::site::SiteRegistryError::Projection {
        reason: reason.to_string(),
    }
    .into()
}

fn digest(value: &impl Serialize) -> Result<ContentHash, BackendError> {
    Ok(ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(value).map_err(error)?).into(),
    ))
}

impl HostSourcePolicy {
    pub fn new(bytes: &[u8], started_at: ClockReading) -> Result<Self, BackendError> {
        if bytes.len() > RecordedObservedPolicy::MAX_CONFIG_BYTES {
            return Err(error("regional source policy configuration byte limit"));
        }
        let super::recorded::Configuration {
            site,
            mut policy,
            evidence_class,
        } = serde_json::from_slice(bytes).map_err(error)?;
        site.validate().map_err(error)?;
        policy.validate().map_err(error)?;
        if evidence_class != EvidenceClass::ComponentOnly
            || !matches!(policy.profiles.as_slice(), [p]
                if p.policy_class == DecisionPolicyClass::Human
                    && matches!(p.rule, PolicyRule::ConditionalSource { .. }))
            || !site.active
            || site.persistence != eew_protocol::SitePersistencePolicy::LocalFile
            || site.updated_utc > ProtocolTimestamp::from_utc(started_at.utc.utc())
        {
            return Err(error(
                "regional source policy requires component evidence and one active local site with one conditional human profile",
            ));
        }
        let profile = policy.profiles.remove(0);
        if site
            .local_decision_profile_id
            .as_ref()
            .is_some_and(|id| id.as_str() != profile.policy_id)
        {
            return Err(error("regional source policy site profile differs"));
        }
        Ok(Self {
            target: DecisionTargetRef {
                identity_sha256: super::site_identity(site.site_id.as_str())?,
                snapshot_sha256: digest(&site)?,
            },
            policy_sha256: digest(&profile)?,
            point: GeoPoint::new(site.latitude_degrees, site.longitude_degrees, 0.0)
                .map_err(error)?,
            site,
            profile,
        })
    }

    pub fn site(&self) -> &MonitoredSite {
        &self.site
    }

    pub fn profile(&self) -> &PolicyProfile {
        &self.profile
    }

    pub const fn policy_sha256(&self) -> ContentHash {
        self.policy_sha256
    }

    pub const fn target(&self) -> DecisionTargetRef {
        self.target
    }

    pub const fn measure(&self) -> Measure {
        match self.profile.measure {
            MotionMeasure::Pga => Measure::Pga,
            MotionMeasure::Pgv => Measure::Pgv,
        }
    }

    /// Both envelopes must come from the admitted heads of the same regional run.
    pub fn assess(
        &self,
        forecast: &ProductEnvelope,
        arrivals: &ProductEnvelope,
        reading: ClockReading,
    ) -> Result<HostSourceAssessment, BackendError> {
        forecast.validate().map_err(error)?;
        arrivals.validate().map_err(error)?;
        let field: SourcePredictionField =
            serde_json::from_value(forecast.payload.clone()).map_err(error)?;
        field.validate().map_err(error)?;
        let reference: NominalSiteArrivals =
            serde_json::from_value(arrivals.payload.clone()).map_err(error)?;
        reference.validate().map_err(error)?;
        let timing = field
            .source
            .live_timing
            .as_ref()
            .ok_or_else(|| error("original live source clock missing"))?;
        let SiteReferenceClock::Live {
            published_utc,
            published_monotonic,
            expiry_monotonic,
            ..
        } = reference.clock
        else {
            return Err(error(
                "regional source policy requires a live arrival reference",
            ));
        };
        if forecast.product_kind != ProductKind::GroundMotionGrid
            || forecast.payload_schema_version != source_prediction::FIELD_SCHEMA
            || forecast.product_id.as_str() != field.product_id
            || forecast.lifecycle.is_current()
                && forecast.revision.get() != u64::from(field.revision)
            || forecast.producer.configuration_sha256.to_hex() != field.configuration_sha256
            || field.source_payload_sha256
                != digest(&serde_json::to_value(&field.source).map_err(error)?)?.to_hex()
            || field.measure != self.measure()
            || arrivals.product_kind != ProductKind::SiteImpact
            || arrivals.payload_schema_version != site_arrival::SCHEMA
            || arrivals.product_id.as_str() != reference.product_id
            || arrivals.revision.get() != reference.revision
            || arrivals.created_utc.utc() != published_utc
            || reference.site_id != self.site.site_id.as_str()
            || reference.site_revision != self.site.revision.get()
        {
            return Err(error("regional source policy parent identity differs"));
        }
        let original_digest = forecast
            .lineage
            .iter()
            .filter(|item| {
                item.kind == LineageKind::Product && item.id.as_str() == field.source.product_id
            })
            .map(|item| item.sha256)
            .collect::<Vec<_>>();
        let [Some(original_digest)] = original_digest.as_slice() else {
            return Err(error(
                "regional forecast original source envelope identity missing or ambiguous",
            ));
        };
        let digest_hex = original_digest.to_hex();
        let joined = reference.sources.iter().find(|candidate| {
            candidate.source.product_id == field.source.product_id
                && candidate.source.revision == u64::from(field.source.revision)
                && candidate.source.envelope_sha256 == digest_hex
                && candidate.source_expiry_monotonic == Some(timing.expiry_monotonic)
        });
        let now = ProtocolTimestamp::from_utc(reading.utc.utc());
        let cutoff = forecast
            .expiry_utc
            .zip(arrivals.expiry_utc)
            .map(|(f, a)| f.min(a));
        let mono_cutoff = expiry_monotonic.map(|site| site.min(timing.expiry_monotonic));
        let mut assessment = HostSourceAssessment {
            schema_version: HOST_SOURCE_ASSESSMENT_SCHEMA.to_owned(),
            evaluated_at: reading,
            policy_sha256: self.policy_sha256,
            target: self.target,
            forecast_envelope_sha256: Sha256Hex::from_content_hash(digest(forecast)?),
            arrival_envelope_sha256: Sha256Hex::from_content_hash(digest(arrivals)?),
            source_envelope_sha256: joined.map(|_| *original_digest),
            score: PolicyScore::unavailable(ConditionUnavailable::ReferenceUnavailable, UNITS),
            valid_until_monotonic: None,
            valid_until_utc_nanos: None,
            warning_capability: false,
        };
        let Some(joined) = joined else {
            return Ok(assessment);
        };
        let Some(values) = &joined.values else {
            return Ok(assessment);
        };
        let (Some(cutoff), Some(mono_cutoff)) = (cutoff, mono_cutoff) else {
            return Ok(assessment);
        };
        if !forecast.lifecycle.is_current()
            || !arrivals.lifecycle.is_current()
            || !field.source.lifecycle.may_drive_display()
            || now < forecast.created_utc
            || now.utc() < published_utc
            || reading.monotonic < timing.published_monotonic
            || reading.monotonic < published_monotonic
            || now >= cutoff
            || reading.monotonic >= mono_cutoff
        {
            assessment.score.unavailable = Some(ConditionUnavailable::InputLeaseUnavailable);
            return Ok(assessment);
        }
        if serde_json::to_value(EvidenceClass::ComponentOnly)
            .map_err(error)?
            .as_str()
            != Some(field.source.evidence_class.as_str())
        {
            assessment.score.unavailable = Some(ConditionUnavailable::EvidenceClassMismatch);
            return Ok(assessment);
        }
        let PolicyRule::ConditionalSource {
            exceedance_threshold_si,
            minimum_nominal_lead_s,
            velocity_model,
        } = &self.profile.rule
        else {
            return Err(error("regional conditional policy profile differs"));
        };
        let SourceGeometry::PointSource { hypocenter } = &field.source.geometry else {
            return Err(error("regional site arrival values require a point source"));
        };
        let matching_model = values.model_id == velocity_model.model_id
            && values.source_session_start_unix_nanos == timing.session_start_utc.unix_nanos()
            && field.source.model_hashes.iter().any(|(name, hash)| {
                name == "development-consumed-config/1"
                    && hash == &values.source_configuration_sha256
            })
            && [
                (Phase::P, values.p_sensitivity_s),
                (Phase::S, values.s_sensitivity_s),
            ]
            .into_iter()
            .all(|(phase, actual)| {
                velocity_model
                    .point_arrivals_s(
                        phase,
                        field.source.origin_time.nominal_s,
                        hypocenter,
                        &self.point,
                    )
                    .into_iter()
                    .zip(actual)
                    .all(|(expected, actual)| (expected - actual).abs() <= 2e-9)
            });
        if !matching_model {
            assessment.score.unavailable = Some(ConditionUnavailable::IncompatibleTrack);
            return Ok(assessment);
        }
        let elapsed = now
            .unix_nanos()
            .checked_sub(values.source_session_start_unix_nanos)
            .and_then(|nanos| u64::try_from(nanos).ok())
            .ok_or_else(|| error("regional source relative UTC is unsupported"))?;
        let lead =
            values.s_sensitivity_s[1] - std::time::Duration::from_nanos(elapsed).as_secs_f64();
        assessment.score.nominal_s_lead_s = Some(lead);
        let cell = eew_source::ground_motion::predict_point(
            &field.config,
            &field.source,
            &self.point,
            field.measure,
        )
        .map_err(error)?;
        let Some(prediction) = cell.prediction else {
            assessment.score.unavailable = Some(ConditionUnavailable::SourcePredictionUnavailable);
            return Ok(assessment);
        };
        assessment.score.source_model_median_si = Some(prediction.median_si);
        assessment.score.source_model_aleatory_sigma_ln = Some(prediction.model_aleatory_sigma_ln);
        assessment.score.unavailable = Some(ConditionUnavailable::NominalLeadRequirementNotMet);
        let lease = super::preview::floor_nonnegative_nanos(lead - minimum_nominal_lead_s)
            .min(self.profile.maximum_lease_nanos)
            .min(
                u64::try_from(cutoff.unix_nanos().saturating_sub(now.unix_nanos()))
                    .map_err(error)?,
            )
            .min(mono_cutoff.nanos() - reading.monotonic.nanos());
        if lease == 0 {
            return Ok(assessment);
        }
        assessment.score.value = Some(
            eew_source::site_policy::conditional_lognormal_exceedance(
                prediction.median_si,
                prediction.model_aleatory_sigma_ln,
                *exceedance_threshold_si,
            )
            .map_err(error)?,
        );
        assessment.score.unavailable = None;
        assessment.valid_until_monotonic = Some(MonotonicTimestamp::from_nanos(
            reading.monotonic.nanos() + lease,
        ));
        assessment.valid_until_utc_nanos =
            Some(now.unix_nanos() + i64::try_from(lease).map_err(error)?);
        Ok(assessment)
    }
}
