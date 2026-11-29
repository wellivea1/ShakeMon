//! Exact BA08 admission over an independently journaled regional forecast cut.

use eew_core::ClockReading;
use eew_products::source_prediction::{
    COEFFICIENT_BITS_SHA256, FIELD_SCHEMA, MODEL_ID, SourcePredictionField,
};
use eew_protocol::{
    Lifecycle, LineageKind, OpaqueId, ProductEnvelope, ProductKind, Sha256Hex, store::ProductStore,
};
use sha2::{Digest, Sha256};

use super::{RegionalPrediction, error, regional_expiry};
use crate::BackendError;
use crate::source::live::{
    RegionalSourceReceiver, RegionalSourceSender,
    publication::{AdmittedCuts, admitted_cut_channel},
};

/// Single-producer capability owned by the dispatcher for one prediction request.
pub struct RegionalPredictionSender(RegionalSourceSender);

/// Receives admitted prediction envelopes for one exact source and request.
pub struct RegionalPredictionReceiver {
    pub(crate) cuts: AdmittedCuts,
    pub(crate) stopped: bool,
    source_configuration_sha256: String,
    original_request_sha256: Sha256Hex,
}

impl RegionalPrediction {
    /// Use the sender at the forecast owner's successful journal admission edge.
    #[must_use]
    pub fn regional_publication_channel(
        &self,
    ) -> (RegionalPredictionSender, RegionalPredictionReceiver) {
        let (sender, cuts) = admitted_cut_channel();
        (
            RegionalPredictionSender(sender),
            RegionalPredictionReceiver {
                cuts,
                stopped: false,
                source_configuration_sha256: self.source_configuration_sha256.clone(),
                original_request_sha256: self.original_request_sha256,
            },
        )
    }
}

impl RegionalPredictionSender {
    /// Offer the original complete cut without waiting on the IPC consumer.
    pub fn offer_admitted(&self, products: &[ProductEnvelope]) -> Result<(), BackendError> {
        self.0.offer_admitted(products)
    }
}

impl RegionalPredictionReceiver {
    pub(crate) fn matches_source(&self, source: &RegionalSourceReceiver) -> bool {
        source.matches_source_configuration(&self.source_configuration_sha256)
    }

    pub(crate) fn owns(&self, product: &ProductEnvelope) -> bool {
        product.product_kind == ProductKind::GroundMotionGrid
            && product.payload_schema_version == FIELD_SCHEMA
            && product.producer.component == "eew-backend/source-prediction-reference"
            && has_pin(
                product,
                LineageKind::Configuration,
                "regional-source-prediction-config",
                &self.original_request_sha256.to_hex(),
            )
    }

    pub(crate) fn stop(&mut self) {
        self.cuts.close();
        self.stopped = true;
    }

    /// An intact field for an absent, superseded or expired parent is an
    /// ordinary asynchronous outcome. The desktop leaves that input unpublished.
    pub(crate) fn admit(
        &self,
        product: &ProductEnvelope,
        source: &RegionalSourceReceiver,
        store: &ProductStore,
        now: ClockReading,
    ) -> Result<bool, BackendError> {
        product.validate().map_err(error)?;
        if !self.owns(product) || product.lifecycle == Lifecycle::Final {
            return Err(error("regional desktop prediction authority mismatch"));
        }
        let previous = store.get(&product.product_id);
        if let Some(old) = previous
            && !self.owns(old)
        {
            return Err(error(
                "regional desktop prediction identity collides with another owner",
            ));
        }
        if !product.lifecycle.is_current() {
            let Some(old) = previous else {
                // A native terminal for an undisplayed field has no desktop head.
                return Ok(false);
            };
            if old == product {
                return Ok(false);
            }
            if product.lifecycle == Lifecycle::Expired
                && old.lifecycle == Lifecycle::Active
                && old.revision.next() == Some(product.revision)
                && old.payload == product.payload
                && old.lineage == product.lineage
                && old.producer == product.producer
                && product.created_utc == product.effective_utc
                && product.expiry_utc == Some(product.created_utc)
                && product.created_utc.utc() <= now.utc.utc()
            {
                return Ok(true);
            }
        }

        let field: SourcePredictionField =
            serde_json::from_value(product.payload.clone()).map_err(error)?;
        field.validate().map_err(error)?;
        let parent_id =
            OpaqueId::new("regional_prediction_parent", &field.source.product_id).map_err(error)?;
        let revision = u64::from(field.source.revision);
        let revision_id = format!("{parent_id}:{revision}");
        if field.product_id != product.product_id.as_str()
            || u64::from(field.revision) != product.revision.get()
            || field.configuration_sha256 != product.producer.configuration_sha256.to_hex()
            || !has_pin(
                product,
                LineageKind::Model,
                MODEL_ID,
                COEFFICIENT_BITS_SHA256,
            )
            || !has_pin(
                product,
                LineageKind::Product,
                &revision_id,
                &field.source_payload_sha256,
            )
        {
            return Err(error(
                "regional desktop prediction identity or payload lineage mismatch",
            ));
        }

        let Some(parent) = store.get(&parent_id).filter(|parent| {
            source.owns_source(parent)
                && parent.revision.get() == revision
                && parent.lifecycle == product.lifecycle
        }) else {
            return Ok(false);
        };
        let parent_sha = sha256(parent)?;
        let expiry = product
            .expiry_utc
            .ok_or_else(|| error("regional desktop prediction expiry missing"))?;
        let parent_expiry = parent
            .expiry_utc
            .ok_or_else(|| error("regional desktop source expiry missing"))?;
        let parent_lease = regional_expiry(product)?;
        let timing = field
            .source
            .live_timing
            .as_ref()
            .ok_or_else(|| error("regional desktop prediction original clock missing"))?;
        if product.producer.build != parent.producer.build
            || field.source_payload_sha256 != sha256(&parent.payload)?
            || !has_pin(
                product,
                LineageKind::Product,
                parent_id.as_str(),
                &parent_sha,
            )
            || serde_json::to_value(&field.source).map_err(error)? != parent.payload
            || product.created_utc < parent.created_utc
            || product.created_utc != product.effective_utc
            || product.created_utc.utc() > now.utc.utc()
            || timing.published_monotonic > now.monotonic
        {
            return Err(error(
                "regional desktop prediction original source/clock binding mismatch",
            ));
        }
        if product.lifecycle.is_current() {
            if expiry > parent_expiry {
                return Err(error(
                    "regional desktop prediction lease exceeds original source lease",
                ));
            }
            return Ok(now.monotonic < parent_lease && now.utc.utc() < expiry.utc());
        }
        if expiry != product.created_utc {
            return Err(error(
                "regional desktop prediction terminal cut has a live lease",
            ));
        }
        Ok(true)
    }
}

fn has_pin(product: &ProductEnvelope, kind: LineageKind, id: &str, digest: &str) -> bool {
    product.lineage.iter().any(|pin| {
        pin.kind == kind
            && pin.id.as_str() == id
            && pin
                .sha256
                .as_ref()
                .is_some_and(|hash| hash.to_hex() == digest)
    })
}

fn sha256(value: &impl serde::Serialize) -> Result<String, BackendError> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).map_err(error)?)
    ))
}
