//! The two original envelopes emitted for a regional source event revision.

use anyhow::{Context, Result};
use eew_core::EventLifecycleRef;
use eew_protocol::{LineageKind, LineageReference, ProductEnvelope, Sha256Hex};
use sha2::{Digest, Sha256};

#[cfg(test)]
pub(crate) use eew_backend::source::live::HYPOTHESIS_SCHEMA;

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
    eew_backend::source::live::match_event_revision(source, hypothesis)
        .context("conditional source and typed event revision do not match")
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
