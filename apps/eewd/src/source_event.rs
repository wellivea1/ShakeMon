//! The two original envelopes emitted for a regional source event revision.

use anyhow::{Context, Result, ensure};
use eew_core::{EVENT_LIFECYCLE_RECORD_SCHEMA, EventLifecycleRecord, EventLifecycleRef};
use eew_products::source_v2::{LiveSourceTiming, SourceRevisionV2};
use eew_protocol::{
    Lifecycle, LineageKind, LineageReference, ProductEnvelope, ProductKind, Sha256Hex,
};
use sha2::{Digest, Sha256};

pub(crate) const HYPOTHESIS_SCHEMA: &str = "eew.product.event-hypothesis/1";

#[derive(Clone)]
pub(crate) struct Emission {
    pub(crate) identity: EventLifecycleRef,
    pub(crate) source: ProductEnvelope,
    pub(crate) hypothesis: ProductEnvelope,
}

pub fn match_revision(
    source: &ProductEnvelope,
    hypothesis: &ProductEnvelope,
) -> Result<EventLifecycleRef> {
    source.validate()?;
    hypothesis.validate()?;
    let body: SourceRevisionV2 = serde_json::from_value(source.payload.clone())?;
    body.validate()?;
    let timing = body
        .live_timing
        .as_ref()
        .context("source event lacks live timing")?;
    let hypothesis_timing: LiveSourceTiming =
        serde_json::from_value(hypothesis.payload["live_timing"].clone())?;
    let original: EventLifecycleRecord =
        serde_json::from_value(hypothesis.payload["event_lifecycle"].clone())?;
    let identity = original.identity;
    let stem = format!(
        "event.{}.{}",
        identity.event_id.authority_sha256.to_hex(),
        identity.event_id.sequence
    );
    ensure!(
        source.product_kind == ProductKind::SourceRevision
            && source.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA
            && hypothesis.product_kind == ProductKind::EventHypothesis
            && hypothesis.payload_schema_version == HYPOTHESIS_SCHEMA
            && source.lifecycle == Lifecycle::Active
            && hypothesis.lifecycle == source.lifecycle
            && source.product_id.as_str() == format!("{stem}.source")
            && source.product_id.as_str() == body.product_id
            && hypothesis.product_id.as_str() == format!("{stem}.hypothesis")
            && hypothesis.payload["hypothesis_id"] == stem
            && hypothesis.payload["schema_version"] == HYPOTHESIS_SCHEMA
            && hypothesis.payload["revisions"] == serde_json::json!([body.revision])
            && hypothesis.payload["assigned_pick_ids"] == source.payload["input_observation_ids"]
            && hypothesis.payload["lifecycle"] == source.payload["lifecycle"]
            && hypothesis.payload["experimental"] == true
            && hypothesis.payload["warning_capability"] == false
            && hypothesis.revision == source.revision
            && source.revision.get() == u64::from(body.revision)
            && identity.revision == source.revision.get()
            && identity.event_id.sequence > 0
            && !original.state.is_terminal()
            && original.schema_version == EVENT_LIFECYCLE_RECORD_SCHEMA
            && original.supersedes_revision == body.supersedes_revision.map(u64::from)
            && !original.evidence_refs.is_empty()
            && original
                .evidence_refs
                .windows(2)
                .all(|refs| refs[0] < refs[1])
            && serde_json::to_value(original.evidence_class)? == source.payload["evidence_class"]
            && source.producer == hypothesis.producer
            && source.lineage == hypothesis.lineage
            && source.created_utc == hypothesis.created_utc
            && source.effective_utc == hypothesis.effective_utc
            && source.expiry_utc == hypothesis.expiry_utc
            && *timing == hypothesis_timing
            && original.generated_at_monotonic <= timing.published_monotonic
            && timing.expiry_monotonic <= original.expires_at_monotonic,
        "conditional source and typed event revision do not match"
    );
    Ok(identity)
}

pub fn envelope_pin(product: &ProductEnvelope) -> Result<LineageReference> {
    Ok(LineageReference {
        kind: LineageKind::Product,
        id: product.product_id.clone(),
        sha256: Some(Sha256Hex::from_content_hash(
            eew_domain::ContentHash::from_bytes(
                Sha256::digest(serde_json::to_vec(product)?).into(),
            ),
        )),
    })
}
