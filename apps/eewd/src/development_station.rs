//! Optional finite development station consumer. No source or alert authority.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use eew_backend::live_station::DevelopmentStationProcessor;
use eew_core::{Clock, NormalizedWaveformRecord};
use eew_protocol::{
    OpaqueId, Operation, ProducerIdentity, ProductEnvelope, RevisionJournal,
    store::{Applied, ProductStore},
};
use serde::Serialize;

pub const MAX_PRODUCTS: usize = 128;
pub const MAX_PRODUCT_BYTES: usize = 1_048_576;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Summary {
    pub processing: eew_backend::live_station::Summary,
    pub retained_products: usize,
    pub retained_bytes: usize,
    pub discarded_batches: u64,
    pub failure_category: Option<&'static str>,
    pub receipt_clock_quality: &'static str,
    pub waveform_data_age_qualified: bool,
    pub warning_capability: bool,
}

pub struct Owner {
    processor: DevelopmentStationProcessor,
    clock: Arc<dyn Clock>,
    products: Vec<ProductEnvelope>,
    bytes: usize,
    discarded_batches: u64,
    failure: Option<&'static str>,
    loss: Arc<AtomicU64>,
    observed_loss: u64,
}

impl Owner {
    pub fn new(
        producer: ProducerIdentity,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, eew_backend::BackendError> {
        Ok(Self {
            processor: DevelopmentStationProcessor::new(producer)?,
            clock,
            products: Vec::new(),
            bytes: 2,
            discarded_batches: 0,
            failure: None,
            loss: Arc::new(AtomicU64::new(0)),
            observed_loss: 0,
        })
    }

    pub fn summary(&self) -> Summary {
        Summary {
            processing: self.processor.summary().clone(),
            retained_products: self.products.len(),
            retained_bytes: self.bytes,
            discarded_batches: self.discarded_batches,
            failure_category: self.failure,
            receipt_clock_quality: "unqualified_host_utc",
            waveform_data_age_qualified: false,
            warning_capability: false,
        }
    }

    pub fn products(&self) -> &[ProductEnvelope] {
        &self.products
    }

    pub(crate) fn output_failed(&mut self) {
        self.failure = Some("station_output_persistence");
    }

    pub(crate) fn loss_signal(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.loss)
    }

    fn notice_loss(&mut self) {
        let observed = self.loss.load(Ordering::Acquire);
        if observed != self.observed_loss {
            self.observed_loss = observed;
            self.invalidate();
        }
    }

    pub(crate) fn ingest(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
    ) -> Vec<ProductEnvelope> {
        self.notice_loss();
        if self.failure.is_some() {
            return Vec::new();
        }
        match self.processor.ingest(record, self.clock.as_ref()) {
            Ok(products) => products,
            Err(_) => {
                self.failure = Some("station_processing");
                Vec::new()
            }
        }
    }

    pub(crate) fn advance(&mut self, finish: bool) -> Vec<ProductEnvelope> {
        self.notice_loss();
        if self.failure.is_some() {
            return Vec::new();
        }
        let result = if finish {
            self.processor.finish(self.clock.as_ref())
        } else {
            self.processor.advance(self.clock.as_ref())
        };
        match result {
            Ok(products) => products,
            Err(_) => {
                self.failure = Some("station_processing");
                Vec::new()
            }
        }
    }

    pub(crate) fn admit(&mut self, products: Vec<ProductEnvelope>) {
        if self.loss.load(Ordering::Acquire) != self.observed_loss {
            self.discarded_batches = self.discarded_batches.saturating_add(1);
            self.notice_loss();
            return;
        }
        if products.is_empty() || self.failure.is_some() {
            return;
        }
        // Stage the existing native store, so exact duplicates are harmless and
        // conflicting revisions or a refused batch cannot alter retained output.
        let Ok(mut candidate) = staging_store(&self.products) else {
            self.failure = Some("station_output_conflict");
            return;
        };
        let mut changes = Vec::new();
        for product in products {
            match candidate.apply(Operation::Upsert, product.clone()) {
                Ok(Applied::Recorded(_)) => changes.push(product),
                Ok(Applied::AlreadyPresent) => {}
                Err(_) => {
                    self.discarded_batches = self.discarded_batches.saturating_add(1);
                    self.failure = Some("station_output_conflict");
                    return;
                }
            }
        }
        let size = changes.iter().try_fold(self.bytes, |total, product| {
            serde_json::to_vec(product).map(|bytes| total.saturating_add(bytes.len() + 1))
        });
        match size {
            Ok(size)
                if size <= MAX_PRODUCT_BYTES
                    && self.products.len() + changes.len() <= MAX_PRODUCTS =>
            {
                if self.loss.load(Ordering::Acquire) != self.observed_loss {
                    self.discarded_batches = self.discarded_batches.saturating_add(1);
                    self.notice_loss();
                    return;
                }
                self.bytes = size;
                self.products.extend(changes);
            }
            _ => {
                self.discarded_batches = self.discarded_batches.saturating_add(1);
                self.failure = Some("station_output_capacity");
            }
        }
    }

    pub(crate) fn invalidate(&mut self) {
        // Output pressure is a run-wide refusal, never cleared by a reset.
        if self.processor.invalidate().is_err() {
            self.failure = Some("station_reset");
        }
    }

    pub(crate) fn discard(&mut self) {
        self.discarded_batches = self.discarded_batches.saturating_add(1);
        self.invalidate();
    }
}

fn staging_store(products: &[ProductEnvelope]) -> Result<ProductStore, eew_backend::BackendError> {
    let journal = RevisionJournal::new(
        OpaqueId::new("service_instance_id", "development.station")?,
        OpaqueId::new("stream_epoch", "development.station.epoch")?,
        MAX_PRODUCTS,
    )?;
    Ok(ProductStore::with_initial_products(
        journal,
        products.to_vec(),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_protocol::{BuildIdentity, ProtocolTimestamp, Revision, Sha256Hex};

    fn owner() -> Result<Owner, Box<dyn std::error::Error>> {
        Ok(Owner::new(
            producer()?,
            Arc::new(eew_core::ManualClock::new(
                eew_domain::ServerReceiptTimestamp::new(
                    ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?.utc(),
                ),
                eew_domain::MonotonicTimestamp::from_nanos(0),
            )),
        )?)
    }

    fn producer() -> Result<ProducerIdentity, Box<dyn std::error::Error>> {
        Ok(ProducerIdentity {
            component: "eewd".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build_id", "build.test")?,
                commit_sha: "0".repeat(40),
                version: "0.1.0".to_owned(),
                target: "test".to_owned(),
                dirty: true,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
        })
    }

    fn envelope(_owner: &Owner) -> Result<ProductEnvelope, Box<dyn std::error::Error>> {
        // Authored opaque native-store fault input; no scientific result.
        Ok(eew_backend::scenario::feed_envelope(
            &producer()?,
            ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
            Revision::FIRST,
            &eew_backend::FeedHealth::bundled(),
        )?)
    }

    #[test]
    fn native_output_is_idempotent_and_conflict_refusal_preserves_originals()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut owner = owner()?;
        let product = envelope(&owner)?;
        owner.admit(vec![product.clone()]);
        owner.admit(vec![product.clone()]);
        assert_eq!(owner.products(), std::slice::from_ref(&product));
        let mut conflict = product.clone();
        conflict.payload = serde_json::json!({"changed":true});
        owner.admit(vec![conflict]);
        assert_eq!(owner.products(), &[product]);
        assert_eq!(
            owner.summary().failure_category,
            Some("station_output_conflict")
        );
        owner.invalidate();
        assert!(owner.advance(false).is_empty());
        assert_eq!(
            owner.summary().failure_category,
            Some("station_output_conflict")
        );
        Ok(())
    }

    #[test]
    fn native_output_count_and_byte_pressure_refuse_whole_batches()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut owner = owner()?;
        let product = envelope(&owner)?;
        owner.admit(vec![product.clone()]);
        let mut overflow = product.clone();
        overflow.product_id = OpaqueId::new("product_id", "overflow.bytes")?;
        overflow.payload = serde_json::json!({"padding":"x".repeat(MAX_PRODUCT_BYTES)});
        owner.admit(vec![overflow]);
        assert_eq!(owner.products(), std::slice::from_ref(&product));
        assert_eq!(
            owner.summary().failure_category,
            Some("station_output_capacity")
        );
        let mut count_owner = self::owner()?;
        let mut products = Vec::new();
        for index in 0..=MAX_PRODUCTS {
            let mut product = product.clone();
            product.product_id = OpaqueId::new("product_id", format!("output.{index}"))?;
            products.push(product);
        }
        count_owner.admit(products);
        assert!(count_owner.products().is_empty());
        assert_eq!(
            count_owner.summary().failure_category,
            Some("station_output_capacity")
        );
        Ok(())
    }

    #[test]
    fn signaled_loss_discards_inflight_batch_and_resets_without_erasing_originals()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut owner = owner()?;
        let product = envelope(&owner)?;
        owner.admit(vec![product.clone()]);
        owner.loss_signal().fetch_add(1, Ordering::Release);
        owner.admit(vec![product.clone()]);
        assert_eq!(owner.products(), &[product]);
        assert_eq!(owner.summary().discarded_batches, 1);
        assert_eq!(owner.summary().processing.continuity_resets, 1);
        assert_eq!(owner.summary().failure_category, None);
        Ok(())
    }
}
