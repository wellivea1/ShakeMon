//! Read-only view of the latest applicable durable conditional source assessment.

use super::{ConditionUnavailable, HostSourceAssessment, site_identity};
use eew_core::{DecisionLifecycleLedgerHead, EventLifecycleRef};
use eew_domain::{ContentHash, MonotonicTimestamp, UtcTimestamp};
use eew_products::{
    site_arrival::{NominalSiteArrivals, SiteReferenceClock},
    source_v2::LiveSourceTiming,
};
use eew_protocol::{
    Lifecycle, LineageKind, MonitoredSite, OpaqueId, ProductEnvelope, ProductKind,
    ProtocolTimestamp, Revision,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A private site diagnostic. It grants no decision or warning authority.
pub const SCHEMA: &str = "eew.product.regional-source-policy-inspection/1";
pub const PRODUCT_ID: &str = "regional.source-policy.inspection";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CutPin {
    pub ordinal: u64,
    pub sha256: ContentHash,
    pub registration_sha256: ContentHash,
    pub acknowledged_head: DecisionLifecycleLedgerHead,
    pub assessment_sha256: ContentHash,
    pub evaluation_sha256: ContentHash,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Readback {
    pub original: ProductEnvelope,
    pub cut: CutPin,
    pub event: EventLifecycleRef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inspection {
    pub schema_version: String,
    pub site_id: OpaqueId,
    pub site_revision: Revision,
    pub profile_id: String,
    pub policy_sha256: ContentHash,
    pub readback: Option<Readback>,
    pub service_instance_id: OpaqueId,
    pub stream_epoch: OpaqueId,
}

#[derive(Clone, Debug)]
pub struct BoundAssessment {
    pub assessment: HostSourceAssessment,
    pub parent_revisions: [Revision; 4],
    pub parent_cutoff_monotonic: MonotonicTimestamp,
    pub parent_cutoff_utc: ProtocolTimestamp,
    pub assessment_cutoff: Option<(MonotonicTimestamp, ProtocolTimestamp)>,
}

impl BoundAssessment {
    /// The display ends at the first parent or assessment deadline on either clock.
    #[must_use]
    pub fn display_cutoffs(&self) -> (MonotonicTimestamp, ProtocolTimestamp) {
        let parents = (self.parent_cutoff_monotonic, self.parent_cutoff_utc);
        self.assessment_cutoff.map_or(parents, |(monotonic, utc)| {
            (parents.0.min(monotonic), parents.1.min(utc))
        })
    }

    #[must_use]
    pub fn current_at(&self, monotonic: MonotonicTimestamp, utc: ProtocolTimestamp) -> bool {
        let (monotonic_cutoff, utc_cutoff) = self.display_cutoffs();
        monotonic >= self.assessment.evaluated_at.monotonic
            && utc.utc() >= self.assessment.evaluated_at.utc.utc()
            && monotonic < monotonic_cutoff
            && utc < utc_cutoff
    }
}

fn digest(value: &impl Serialize) -> Option<ContentHash> {
    Some(ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(value).ok()?).into(),
    ))
}

fn source_cutoff(product: &ProductEnvelope) -> Option<MonotonicTimestamp> {
    let timing: LiveSourceTiming =
        serde_json::from_value(product.payload["live_timing"].clone()).ok()?;
    timing.validate().ok()?;
    Some(timing.expiry_monotonic)
}

/// A retained scoreless result may explain a refusal under current parents.
pub fn scoreless_reason(assessment: &HostSourceAssessment) -> Option<ConditionUnavailable> {
    let score = &assessment.score;
    if score.value.is_some()
        || assessment.valid_until_monotonic.is_some()
        || assessment.valid_until_utc_nanos.is_some()
    {
        return None;
    }
    match score.unavailable? {
        reason @ ConditionUnavailable::SourcePredictionUnavailable => Some(reason),
        reason @ ConditionUnavailable::NominalLeadRequirementNotMet
            if score
                .source_model_median_si
                .is_some_and(|v| v.is_finite() && v > 0.0)
                && score
                    .source_model_aleatory_sigma_ln
                    .is_some_and(|v| v.is_finite() && v > 0.0)
                && score.nominal_s_lead_s.is_some_and(f64::is_finite) =>
        {
            Some(reason)
        }
        _ => None,
    }
}

fn assessment_cutoff(
    original: &ProductEnvelope,
    assessment: &HostSourceAssessment,
) -> Option<Option<(MonotonicTimestamp, ProtocolTimestamp)>> {
    let score = &assessment.score;
    let evaluated = assessment.evaluated_at;
    match (score.value, score.unavailable) {
        (Some(value), None) if (0.0..=1.0).contains(&value) => {
            let monotonic = assessment.valid_until_monotonic?;
            let utc = ProtocolTimestamp::from_utc(
                UtcTimestamp::from_unix_nanos(assessment.valid_until_utc_nanos?).ok()?,
            );
            let duration = monotonic.nanos().checked_sub(evaluated.monotonic.nanos())?;
            let utc_duration = utc
                .unix_nanos()
                .checked_sub(evaluated.utc.utc().unix_nanos())?;
            (duration > 0
                && u64::try_from(utc_duration).ok()? == duration
                && original.lifecycle == Lifecycle::Active
                && original.expiry_utc == Some(utc)
                && score
                    .source_model_median_si
                    .is_some_and(|v| v.is_finite() && v > 0.0)
                && score
                    .source_model_aleatory_sigma_ln
                    .is_some_and(|v| v.is_finite() && v > 0.0)
                && score
                    .nominal_s_lead_s
                    .is_some_and(|v| v.is_finite() && v > 0.0))
            .then_some(Some((monotonic, utc)))
        }
        _ => (original.lifecycle == Lifecycle::Expired
            && original.expiry_utc == Some(ProtocolTimestamp::from_utc(evaluated.utc.utc()))
            && scoreless_reason(assessment).is_some())
        .then_some(None),
    }
}

impl Inspection {
    /// Bind a promoted readback to the supplied coherent product set. The cut
    /// digest is a retained file pin. This view does not re-verify the cut bytes.
    pub fn bind<'a>(
        &self,
        site: &MonitoredSite,
        mut product: impl FnMut(&OpaqueId) -> Option<&'a ProductEnvelope>,
    ) -> Option<BoundAssessment> {
        let readback = self.readback.as_ref()?;
        let original = &readback.original;
        let assessment: HostSourceAssessment =
            serde_json::from_value(original.payload.clone()).ok()?;
        let evaluated_utc = ProtocolTimestamp::from_utc(assessment.evaluated_at.utc.utc());
        if self.schema_version != SCHEMA
            || self.site_id != site.site_id
            || self.site_revision != site.revision
            || !site.active
            || self.profile_id.is_empty()
            || site
                .local_decision_profile_id
                .as_ref()
                .is_some_and(|profile| profile.as_str() != self.profile_id)
            || self.policy_sha256 != assessment.policy_sha256
            || assessment.target.identity_sha256 != site_identity(site.site_id.as_str()).ok()?
            || assessment.target.snapshot_sha256 != digest(site)?
            || original.product_kind != ProductKind::DiagnosticEvent
            || original.producer.component != "eewd/regional-conditional-source-policy"
            || original.payload_schema_version != super::HOST_SOURCE_ASSESSMENT_SCHEMA
            || assessment.schema_version != super::HOST_SOURCE_ASSESSMENT_SCHEMA
            || original.revision != Revision::FIRST
            || original.created_utc != evaluated_utc
            || original.effective_utc != evaluated_utc
            || assessment.warning_capability
            || assessment.score.units != super::host_source::UNITS
            || assessment.score.total_uncertainty_known
            || assessment.score.physically_unwarnable.is_some()
            || readback.cut.ordinal < 2
            || readback.cut.acknowledged_head.sequence == 0
            || digest(original)? != readback.cut.assessment_sha256
            || digest(&original.payload)? != readback.cut.evaluation_sha256
        {
            return None;
        }
        let assessment_cutoff = assessment_cutoff(original, &assessment)?;
        let [forecast_pin, arrival_pin, source_pin, hypothesis_pin] = original.lineage.as_slice()
        else {
            return None;
        };
        if forecast_pin.sha256 != Some(assessment.forecast_envelope_sha256)
            || arrival_pin.sha256 != Some(assessment.arrival_envelope_sha256)
            || source_pin.sha256 != assessment.source_envelope_sha256
        {
            return None;
        }
        let mut parent = |pin: &eew_protocol::LineageReference, kind| {
            let original = product(&pin.id)?;
            (pin.kind == LineageKind::Product
                && original.product_id == pin.id
                && original.product_kind == kind
                && original.lifecycle.is_current()
                && pin.sha256?.content_hash() == digest(original)?)
            .then_some(original)
        };
        let forecast = parent(forecast_pin, ProductKind::GroundMotionGrid)?;
        let arrivals = parent(arrival_pin, ProductKind::SiteImpact)?;
        let source = parent(source_pin, ProductKind::SourceRevision)?;
        let hypothesis = parent(hypothesis_pin, ProductKind::EventHypothesis)?;
        let event = crate::source::live::match_event_revision(source, hypothesis)?;
        let site_reference: NominalSiteArrivals =
            serde_json::from_value(arrivals.payload.clone()).ok()?;
        site_reference.validate().ok()?;
        let source_expiry = source_cutoff(source)?;
        let source_envelope_sha256 = source_pin.sha256?.to_hex();
        let mut forecast_source_refs = forecast
            .lineage
            .iter()
            .filter(|pin| pin.kind == LineageKind::Product && pin.id == source.product_id);
        if event != readback.event
            || forecast.payload_schema_version != eew_products::source_prediction::FIELD_SCHEMA
            || arrivals.payload_schema_version != eew_products::site_arrival::SCHEMA
            || site_reference.product_id != arrivals.product_id.as_str()
            || site_reference.revision != arrivals.revision.get()
            || site_reference.site_id != site.site_id.as_str()
            || site_reference.site_revision != site.revision.get()
            || forecast.payload["source"]["product_id"] != source.product_id.as_str()
            || forecast.payload["source"]["revision"] != source.revision.get()
            || forecast_source_refs.next() != Some(source_pin)
            || forecast_source_refs.next().is_some()
            || !site_reference.sources.iter().any(|entry| {
                entry.source.product_id == source.product_id.as_str()
                    && entry.source.revision == source.revision.get()
                    && entry.source.schema == source.payload_schema_version
                    && entry.source.envelope_sha256 == source_envelope_sha256
                    && entry.source_expiry_monotonic == Some(source_expiry)
                    && entry.values.is_some()
            })
        {
            return None;
        }
        let SiteReferenceClock::Live {
            expiry_monotonic: Some(arrival_cutoff),
            ..
        } = site_reference.clock
        else {
            return None;
        };
        let parent_cutoff_monotonic = arrival_cutoff
            .min(source_expiry)
            .min(source_cutoff(hypothesis)?);
        let parent_cutoff_utc = forecast
            .expiry_utc?
            .min(arrivals.expiry_utc?)
            .min(source.expiry_utc?)
            .min(hypothesis.expiry_utc?);
        let result = BoundAssessment {
            assessment,
            parent_revisions: [
                forecast.revision,
                arrivals.revision,
                source.revision,
                hypothesis.revision,
            ],
            parent_cutoff_monotonic,
            parent_cutoff_utc,
            assessment_cutoff,
        };
        result
            .current_at(result.assessment.evaluated_at.monotonic, evaluated_utc)
            .then_some(result)
    }
}

/// Current parent revisions are immutable within one service epoch.
#[derive(PartialEq, Eq)]
pub(crate) struct BindingKey {
    pub(crate) epoch: OpaqueId,
    pub(crate) cut_sha256: ContentHash,
    pub(crate) parents: [Revision; 4],
}

/// Independent in-process subscription to the last promoted assessment.
pub struct Receiver {
    pub(crate) site: MonitoredSite,
    pub(crate) profile_id: String,
    pub(crate) policy_sha256: ContentHash,
    pub(crate) latest: tokio::sync::watch::Receiver<Option<Readback>>,
    pub(crate) checked: Option<(BindingKey, BoundAssessment)>,
    pub(crate) elapsed_cut: Option<ContentHash>,
}

pub fn channel(
    policy: &super::HostSourcePolicy,
) -> (tokio::sync::watch::Sender<Option<Readback>>, Receiver) {
    let (send, latest) = tokio::sync::watch::channel(None);
    (
        send,
        Receiver {
            site: policy.site().clone(),
            profile_id: policy.profile().policy_id.clone(),
            policy_sha256: policy.policy_sha256(),
            latest,
            checked: None,
            elapsed_cut: None,
        },
    )
}
