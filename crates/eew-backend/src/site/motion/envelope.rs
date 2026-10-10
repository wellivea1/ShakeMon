//! Recoverable child of the original nominal-site reference. No new capture,
//! source association, lease renewal or coordinate-bearing payload.
use super::{Input, Parent, error};
use crate::{BackendError, identity};
use eew_products::{
    direct_motion::MotionMeasure,
    motion_envelope::{
        self, CONFLICTS, EnvelopeConfig, EnvelopePair, EnvelopeState, NominalMotionEnvelope,
        SourceUse,
    },
    site_motion::{NominalSiteMotion, PointResult, ReferenceState},
};
use eew_protocol::{
    Lifecycle, LineageKind, ProducerIdentity, ProductEnvelope, ProductStore, ProtocolTimestamp,
    Revision, Sha256Hex,
};
use sha2::{Digest, Sha256};

#[allow(clippy::too_many_arguments)]
pub(super) fn product(
    store: &ProductStore,
    parent: &ProductEnvelope,
    inputs: &[Parent<'_>],
    config: &EnvelopeConfig,
    now: ProtocolTimestamp,
    position: u64,
    budget: usize,
) -> Result<Option<ProductEnvelope>, BackendError> {
    let reference: NominalSiteMotion =
        serde_json::from_value(parent.payload.clone()).map_err(error)?;
    reference.validate().map_err(error)?;
    let id = identity(&format!("site-envelope/{}", reference.site_id))?;
    let previous = store.get(&id);
    let revision = previous.map_or(Ok(Revision::FIRST), |e| {
        e.revision.next().ok_or(BackendError::StreamEpochExhausted)
    })?;
    let current = reference.evaluated_unix_nanos == now.unix_nanos()
        && reference.evaluated_replay_nanos == position
        && reference_matches(&reference, inputs);
    let indices = motion_envelope::pair_indices(&reference);
    let count = indices.len();
    let state = if !current
        || reference.state != ReferenceState::TracksEvaluated
        || count == 0
        || parent
            .expiry_utc
            .is_none_or(|t| t.unix_nanos() <= now.unix_nanos())
    {
        EnvelopeState::ReferenceUnavailable
    } else if count > config.maximum_pairs {
        EnvelopeState::PairCapacityExceeded
    } else {
        EnvelopeState::Evaluated
    };
    let mut payload = NominalMotionEnvelope {
        schema_version: motion_envelope::SCHEMA.to_owned(),
        product_id: id.as_str().to_owned(),
        revision: revision.get(),
        site_id: reference.site_id.clone(),
        site_revision: reference.site_revision,
        reference_product_id: parent.product_id.as_str().to_owned(),
        reference_revision: parent.revision.get(),
        reference_payload_sha256: format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&parent.payload).map_err(error)?)
        ),
        reference_expiry_unix_nanos: parent.expiry_utc.map(|t| t.unix_nanos()),
        evaluated_replay_nanos: reference.evaluated_replay_nanos,
        evaluated_unix_nanos: reference.evaluated_unix_nanos,
        reference_state: reference.state,
        configuration_sha256: configuration_hash(config)?,
        config: config.clone(),
        state,
        candidate_pair_count: count,
        pairs: Vec::new(),
        experimental: true,
        warning_capability: false,
        qualification: motion_envelope::QUALIFICATION.to_owned(),
    };
    if state == EnvelopeState::Evaluated {
        for (measure, source, direct) in indices {
            payload.pairs.push(pair(
                &reference,
                inputs,
                measure,
                source,
                direct,
                config.include_mmi,
            )?);
        }
    }
    let mut output = envelope(&parent.producer, parent, revision, &payload)?;
    if serde_json::to_vec(&output).map_err(error)?.len() > budget {
        payload.state = EnvelopeState::MessageBudgetExceeded;
        payload.pairs.clear();
        output = envelope(&parent.producer, parent, revision, &payload)?;
        if serde_json::to_vec(&output).map_err(error)?.len() > budget {
            return Ok(None);
        }
    }
    if let Some(previous) = previous {
        payload.revision = previous.revision.get();
        if serde_json::to_value(payload).map_err(error)? == previous.payload {
            return Ok(None);
        }
    }
    Ok(Some(output))
}

fn reference_matches(reference: &NominalSiteMotion, inputs: &[Parent<'_>]) -> bool {
    reference.parent_count == inputs.len()
        && (reference.state != ReferenceState::TracksEvaluated
            || inputs.iter().all(|p| p.input.is_some())
                && reference.tracks.iter().all(|t| {
                    inputs.iter().any(|p| {
                        p.envelope.product_id.as_str() == t.parent_product_id
                            && p.envelope.revision.get() == t.parent_revision
                            && p.hash == t.parent_payload_sha256
                            && p.envelope.payload_schema_version == t.parent_schema
                    })
                }))
}

fn pair(
    reference: &NominalSiteMotion,
    parents: &[Parent<'_>],
    measure: MotionMeasure,
    source: Option<usize>,
    direct: Option<usize>,
    include_mmi: bool,
) -> Result<EnvelopePair, BackendError> {
    let (conversion, source_use) = match source {
        None => (None, SourceUse::NotSubmitted),
        Some(index) => {
            let track = &reference.tracks[index];
            if let PointResult::SourceMotion { cell } = &track.result {
                let parent = parents
                    .iter()
                    .find(|p| p.envelope.product_id.as_str() == track.parent_product_id)
                    .ok_or_else(|| error("source context missing"))?;
                let Some(Input::Source(field)) = &parent.input else {
                    return Err(error("validated source context required"));
                };
                match eew_source::motion_envelope::source_larger_horizontal(
                    track.measure,
                    &field.source,
                    cell,
                ) {
                    Ok(Some(c)) => (Some(c), SourceUse::Converted),
                    Ok(None) => (None, SourceUse::InputUnavailable),
                    Err(_) => (None, SourceUse::ConversionRefused),
                }
            } else {
                (None, SourceUse::InputUnavailable)
            }
        }
    };
    let direct_value = direct.and_then(|index| match &reference.tracks[index].result {
        PointResult::DirectMotion { cell } => cell.value_si,
        _ => None,
    });
    let result = eew_source::motion_envelope::maximum(
        measure,
        conversion
            .as_ref()
            .map(|c| c.larger_horizontal_amplitude_si),
        direct_value,
        include_mmi,
    )
    .map_err(error)?;
    let pair = EnvelopePair {
        measure,
        source_track_index: source,
        direct_track_index: direct,
        source_component_conversion: conversion,
        source_use,
        direct_value_si: direct_value,
        conflicts: if source.is_some() && direct.is_some() {
            CONFLICTS.to_vec()
        } else {
            Vec::new()
        },
        result,
    };
    pair.validate(include_mmi).map_err(error)?;
    Ok(pair)
}
pub(super) fn configuration_hash(config: &EnvelopeConfig) -> Result<String, BackendError> {
    let mut hash = Sha256::new();
    hash.update(b"eew-nominal-motion-envelope-config/1\0");
    hash.update(eew_products::source_intensity::COMPONENT_COEFFICIENT_BITS_SHA256.as_bytes());
    if config.include_mmi {
        hash.update(eew_products::intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256.as_bytes());
    }
    hash.update(serde_json::to_vec(config).map_err(error)?);
    Ok(format!("{:x}", hash.finalize()))
}
fn envelope(
    producer: &ProducerIdentity,
    parent: &ProductEnvelope,
    revision: Revision,
    payload: &NominalMotionEnvelope,
) -> Result<ProductEnvelope, BackendError> {
    payload.validate().map_err(error)?;
    let mut producer = producer.clone();
    producer.component = "eew-backend/submitted-motion-envelope".to_owned();
    producer.configuration_sha256 =
        Sha256Hex::parse(&payload.configuration_sha256).map_err(error)?;
    let mut lineage = crate::scenario::lineage(LineageKind::Product, parent.product_id.as_str())?;
    lineage.sha256 = Some(Sha256Hex::parse(&payload.reference_payload_sha256).map_err(error)?);
    let mut output = crate::scenario::envelope(
        &producer,
        parent.effective_utc,
        &payload.product_id,
        eew_protocol::ProductKind::SiteImpact,
        motion_envelope::SCHEMA,
        revision,
        Lifecycle::Active,
        vec![lineage],
        serde_json::to_value(payload).map_err(error)?,
    )?;
    output.expiry_utc = parent.expiry_utc;
    output.validate().map_err(error)?;
    Ok(output)
}
