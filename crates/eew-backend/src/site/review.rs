//! Separate post-session site references; original policy cuts stay unchanged.
use super::{
    motion,
    policy::{EvaluationHistory, PolicyPreview},
};
use crate::{BackendError, scenario::ScheduledProduct};
use eew_products::site_motion::{MotionTrack, PointResult};
use eew_protocol::{
    Lifecycle, MonitoredSite, Operation, ProducerIdentity, ProductEnvelope, ProductKind,
    ProtocolTimestamp, Revision, Sha256Hex,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const SCHEMA: &str = "eew.product.post-event-site-motion/1";
pub const QUALIFICATION: &str = "experimental post-session review at saved nominal surface coordinates; maximum over submitted original native field windows, not broadband measured event impact, finalized DSP, calibrated fusion, JMA or damage; source scenarios and causal direct-motion envelopes remain separate; unknown total uncertainty and missing support remain; original policy cuts unchanged; no warning or protective-action authority";
const MAX_FIELDS: usize = 4096;
const MAX_POINT_EVALUATIONS: usize = 65_536;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalPolicyCut {
    pub preview: PolicyPreview,
    pub original_evaluations: Option<EvaluationHistory>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peak {
    pub input_index: usize,
    pub track: MotionTrack,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackReview {
    pub parent_product_id: String,
    pub parent_schema: String,
    pub submitted_windows: u64,
    pub supported_windows: u64,
    pub peak: Option<Peak>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteReview {
    pub site: MonitoredSite,
    pub tracks: Vec<TrackReview>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewScope {
    Complete,
    InputCapacityExceeded,
    NoNativeFields,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    pub schema_version: String,
    pub product_id: String,
    pub session_id: String,
    pub evidence_class: eew_domain::EvidenceClass,
    pub session_start_unix_nanos: i64,
    pub session_end_exclusive_unix_nanos: i64,
    pub available_at_unix_nanos: i64,
    pub scope: ReviewScope,
    pub native_windows: usize,
    pub native_parent_products: usize,
    pub input_manifest_sha256: String,
    pub sites: Vec<SiteReview>,
    /// Winning original parents are deduplicated across sites and measures.
    pub inputs: Vec<ProductEnvelope>,
    pub original_policy: Option<OriginalPolicyCut>,
    pub experimental: bool,
    pub warning_capability: bool,
    pub protective_action_capability: bool,
    pub qualification: String,
}

fn error(e: impl std::fmt::Display) -> BackendError {
    super::SiteRegistryError::Projection {
        reason: format!("post-session site review: {e}"),
    }
    .into()
}
fn digest<T: Serialize>(value: &T) -> Result<String, BackendError> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).map_err(error)?)
    ))
}
pub(crate) fn native(e: &ProductEnvelope) -> bool {
    matches!(
        e.payload_schema_version.as_str(),
        eew_products::direct_motion::SCHEMA
            | eew_products::source_prediction::FIELD_SCHEMA
            | eew_products::source_intensity::FIELD_SCHEMA
    )
}
pub fn value(track: &MotionTrack) -> Option<f64> {
    match &track.result {
        PointResult::DirectMotion { cell } => cell.value_si,
        PointResult::SourceMotion { cell } => cell.prediction.as_ref().map(|p| p.median_si),
        PointResult::SourceMmi { cell } => cell.estimate.as_ref().map(|m| m.value),
        PointResult::Unavailable { .. } => None,
    }
}

impl Review {
    pub fn validate(&self) -> Result<(), BackendError> {
        if self.schema_version != SCHEMA
            || self.product_id.is_empty()
            || self.session_id.is_empty()
            || self.session_start_unix_nanos >= self.session_end_exclusive_unix_nanos
            || self.available_at_unix_nanos < self.session_end_exclusive_unix_nanos
            || self.sites.len() > eew_protocol::MAX_PROTOCOL_MONITORED_SITES as usize
            || self.inputs.len() > MAX_FIELDS
            || self.input_manifest_sha256.len() != 64
            || !self.experimental
            || self.warning_capability
            || self.protective_action_capability
            || self.qualification != QUALIFICATION
        {
            return Err(error("invalid scope, clocks or qualification"));
        }
        Sha256Hex::parse(&self.input_manifest_sha256).map_err(error)?;
        let exceeded = self.native_windows > MAX_FIELDS
            || self.native_windows.saturating_mul(self.sites.len()) > MAX_POINT_EVALUATIONS
            || self.native_parent_products > eew_products::site_motion::MAX_TRACKS;
        if self.sites.is_empty()
            || (self.scope == ReviewScope::Complete && (self.native_windows == 0 || exceeded))
            || (self.scope == ReviewScope::NoNativeFields && self.native_windows != 0)
            || (self.scope == ReviewScope::InputCapacityExceeded && !exceeded)
        {
            return Err(error("scope and complete input bounds disagree"));
        }
        let expected_id = format!(
            "post-event.sites.{}",
            digest(&(
                SCHEMA,
                &self.session_id,
                self.evidence_class,
                self.session_start_unix_nanos,
                self.session_end_exclusive_unix_nanos,
                self.available_at_unix_nanos,
                &self.sites.iter().map(|s| &s.site).collect::<Vec<_>>(),
                &self.input_manifest_sha256,
                &self.original_policy
            ))?
        );
        if self.product_id != expected_id {
            return Err(error("review identity mismatch"));
        }
        if self.scope != ReviewScope::Complete
            && (!self.inputs.is_empty() || self.sites.iter().any(|s| !s.tracks.is_empty()))
        {
            return Err(error("refusal cannot carry a prefix result"));
        }
        if let Some(cut) = &self.original_policy {
            if cut.preview.evidence_class != self.evidence_class {
                return Err(error("original policy evidence class mismatch"));
            }
            if cut.preview.recorded_owner()?.is_none() {
                return Err(error("original policy cut is not evaluated"));
            }
            if cut.preview.evaluated_unix_nanos > self.available_at_unix_nanos
                || i128::from(cut.preview.evaluated_unix_nanos)
                    - i128::from(cut.preview.evaluated_replay_nanos)
                    != i128::from(self.session_start_unix_nanos)
            {
                return Err(error("future original policy cut"));
            }
            if let Some(history) = &cut.original_evaluations {
                history.validate_against(&cut.preview)?;
            }
        }
        let mut sites = BTreeSet::new();
        let mut used = BTreeSet::new();
        for site in &self.sites {
            site.site.validate().map_err(error)?;
            if !sites.insert(&site.site.site_id)
                || site.tracks.len() > eew_products::site_motion::MAX_TRACKS
            {
                return Err(error("site or track capacity"));
            }
            let mut ids = BTreeSet::new();
            if self.scope == ReviewScope::Complete
                && (site.tracks.len() != self.native_parent_products
                    || site
                        .tracks
                        .iter()
                        .try_fold(0_u64, |sum, t| sum.checked_add(t.submitted_windows))
                        != Some(u64::try_from(self.native_windows).map_err(error)?))
            {
                return Err(error("incomplete native window accounting"));
            }
            for track in &site.tracks {
                if !ids.insert(&track.parent_product_id)
                    || track.submitted_windows == 0
                    || track.supported_windows > track.submitted_windows
                    || track.peak.is_none() != (track.supported_windows == 0)
                {
                    return Err(error("track support accounting"));
                }
                if let Some(peak) = &track.peak {
                    let input = self
                        .inputs
                        .get(peak.input_index)
                        .ok_or_else(|| error("missing original peak parent"))?;
                    let expected = motion::original_track(input, &site.site)?;
                    if !site.site.active
                        || !native(input)
                        || input.product_id.as_str() != track.parent_product_id
                        || input.payload_schema_version != track.parent_schema
                        || expected != peak.track
                        || value(&expected).is_none()
                        || input.created_utc.unix_nanos() > self.available_at_unix_nanos
                        || input.created_utc.unix_nanos() < self.session_start_unix_nanos
                    {
                        return Err(error("original peak binding or value mismatch"));
                    }
                    used.insert(peak.input_index);
                }
            }
        }
        if used.len() != self.inputs.len() {
            return Err(error("unreferenced original parents"));
        }
        Ok(())
    }
    pub fn from_envelope(envelope: &ProductEnvelope) -> Result<Self, BackendError> {
        envelope.validate().map_err(error)?;
        let payload: Self = serde_json::from_value(envelope.payload.clone()).map_err(error)?;
        if envelope.product_kind != ProductKind::SiteImpact
            || envelope.payload_schema_version != SCHEMA
            || envelope.product_id.as_str() != payload.product_id
            || envelope.revision != Revision::FIRST
            || envelope.lifecycle != Lifecycle::Final
            || envelope.expiry_utc.is_some()
            || envelope.created_utc != envelope.effective_utc
            || envelope.created_utc.unix_nanos() != payload.available_at_unix_nanos
            || envelope.producer.configuration_sha256.to_hex()
                != digest(&(
                    SCHEMA,
                    &payload.sites.iter().map(|s| &s.site).collect::<Vec<_>>(),
                ))?
        {
            return Err(error("review envelope binding"));
        }
        payload.validate()?;
        Ok(payload)
    }
}

/// Evaluate complete retained native windows, independent of client tick cadence.
#[allow(clippy::too_many_arguments)]
pub(crate) fn product(
    session_id: &str,
    evidence_class: eew_domain::EvidenceClass,
    start: i64,
    end: i64,
    scheduled: &[ScheduledProduct],
    sites: &[&MonitoredSite],
    original_policy: Option<OriginalPolicyCut>,
    producer: &ProducerIdentity,
    now: ProtocolTimestamp,
    budget: usize,
) -> Result<Option<ProductEnvelope>, BackendError> {
    if sites.is_empty() {
        return Ok(None);
    }
    let fields: Vec<_> = scheduled
        .iter()
        .filter(|s| {
            s.operation == Operation::Upsert
                && s.envelope.lifecycle.is_current()
                && native(&s.envelope)
        })
        .collect();
    let available = fields
        .iter()
        .map(|s| s.envelope.created_utc.unix_nanos())
        .max()
        .unwrap_or(end)
        .max(end)
        .max(
            original_policy
                .as_ref()
                .map_or(end, |cut| cut.preview.evaluated_unix_nanos),
        );
    if now.unix_nanos() < available {
        return Ok(None);
    }
    let mut manifest = Sha256::new();
    for s in &fields {
        let bytes = serde_json::to_vec(&s.envelope).map_err(error)?;
        manifest.update(u64::try_from(bytes.len()).map_err(error)?.to_le_bytes());
        manifest.update(bytes);
    }
    let scope = if fields.is_empty() {
        ReviewScope::NoNativeFields
    } else if fields.len() > MAX_FIELDS
        || fields.len().saturating_mul(sites.len()) > MAX_POINT_EVALUATIONS
        || fields
            .iter()
            .map(|s| &s.envelope.product_id)
            .collect::<BTreeSet<_>>()
            .len()
            > eew_products::site_motion::MAX_TRACKS
    {
        ReviewScope::InputCapacityExceeded
    } else {
        ReviewScope::Complete
    };
    let mut review = Review {
        schema_version: SCHEMA.to_owned(),
        product_id: String::new(),
        session_id: session_id.to_owned(),
        evidence_class,
        session_start_unix_nanos: start,
        session_end_exclusive_unix_nanos: end,
        available_at_unix_nanos: available,
        scope,
        native_windows: fields.len(),
        native_parent_products: fields
            .iter()
            .map(|s| &s.envelope.product_id)
            .collect::<BTreeSet<_>>()
            .len(),
        input_manifest_sha256: format!("{:x}", manifest.finalize()),
        sites: Vec::new(),
        inputs: Vec::new(),
        original_policy,
        experimental: true,
        warning_capability: false,
        protective_action_capability: false,
        qualification: QUALIFICATION.to_owned(),
    };
    let mut selected = BTreeMap::new();
    let mut selected_bytes = 0_usize;
    for site in sites {
        let mut tracks: BTreeMap<String, (TrackReview, Option<usize>)> = BTreeMap::new();
        if scope == ReviewScope::Complete {
            for (index, s) in fields.iter().enumerate() {
                let id = s.envelope.product_id.as_str();
                let held = tracks.entry(id.to_owned()).or_insert_with(|| {
                    (
                        TrackReview {
                            parent_product_id: id.to_owned(),
                            parent_schema: s.envelope.payload_schema_version.clone(),
                            submitted_windows: 0,
                            supported_windows: 0,
                            peak: None,
                        },
                        None,
                    )
                });
                held.0.submitted_windows += 1;
                if site.active {
                    let point = motion::original_track(&s.envelope, site)?;
                    if let Some(number) = value(&point) {
                        held.0.supported_windows += 1;
                        if held
                            .0
                            .peak
                            .as_ref()
                            .and_then(|p| value(&p.track))
                            .is_none_or(|old| number > old)
                        {
                            held.0.peak = Some(Peak {
                                input_index: 0,
                                track: point,
                            });
                            held.1 = Some(index);
                        }
                    }
                }
            }
        }
        let mut outcomes = Vec::new();
        for (_, (mut track, index)) in tracks {
            if let Some(index) = index {
                if !selected.contains_key(&index) {
                    selected_bytes = selected_bytes.saturating_add(
                        serde_json::to_vec(&fields[index].envelope)
                            .map_err(error)?
                            .len(),
                    );
                    if selected_bytes > budget {
                        return Ok(None);
                    }
                }
                let next = review.inputs.len();
                let original = *selected.entry(index).or_insert_with(|| {
                    review.inputs.push(fields[index].envelope.clone());
                    next
                });
                track
                    .peak
                    .as_mut()
                    .ok_or_else(|| error("peak missing"))?
                    .input_index = original;
            }
            outcomes.push(track);
        }
        review.sites.push(SiteReview {
            site: (*site).clone(),
            tracks: outcomes,
        });
    }
    review.product_id = format!(
        "post-event.sites.{}",
        digest(&(
            SCHEMA,
            session_id,
            evidence_class,
            start,
            end,
            available,
            &review.sites.iter().map(|s| &s.site).collect::<Vec<_>>(),
            &review.input_manifest_sha256,
            &review.original_policy
        ))?
    );
    review.validate()?;
    let mut producer = producer.clone();
    producer.component = "eew-backend/post-event-sites".to_owned();
    producer.configuration_sha256 = Sha256Hex::parse(&digest(&(
        SCHEMA,
        &review.sites.iter().map(|s| &s.site).collect::<Vec<_>>(),
    ))?)
    .map_err(error)?;
    let at = ProtocolTimestamp::from_utc(
        eew_domain::UtcTimestamp::from_unix_nanos(available).map_err(error)?,
    );
    let envelope = crate::scenario::envelope(
        &producer,
        at,
        &review.product_id,
        ProductKind::SiteImpact,
        SCHEMA,
        Revision::FIRST,
        Lifecycle::Final,
        Vec::new(),
        serde_json::to_value(&review).map_err(error)?,
    )?;
    Ok((serde_json::to_vec(&envelope).map_err(error)?.len() <= budget).then_some(envelope))
}
