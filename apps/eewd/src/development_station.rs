//! Optional finite development station consumer. No source or alert authority.

use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicU64, Ordering},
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
    link: Arc<AtomicU8>,
    observed_loss: u64,
    channels: std::collections::BTreeMap<String, eew_backend::live_station::view::Channel>,
    live: Option<LiveView>,
}

struct LiveView {
    sender: tokio::sync::watch::Sender<Arc<eew_backend::live_station::view::View>>,
    mode: eew_backend::live_station::view::InputMode,
    sources: Vec<String>,
    receipt_stale_after_nanos: u64,
    finished: bool,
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
            link: Arc::new(AtomicU8::new(0)),
            observed_loss: 0,
            channels: std::collections::BTreeMap::new(),
            live: None,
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

    /// Connect this concrete consumer to the existing background service.
    pub fn connect_live_view(
        &mut self,
        mode: eew_backend::live_station::view::InputMode,
        sources: Vec<String>,
        receipt_stale_after_nanos: u64,
    ) -> Result<
        tokio::sync::watch::Receiver<Arc<eew_backend::live_station::view::View>>,
        eew_backend::BackendError,
    > {
        if self.live.is_some() {
            return Err(eew_backend::BackendError::DevelopmentStation {
                reason: "station view already connected".to_owned(),
            });
        }
        let view = self.live_view(
            mode,
            sources.clone(),
            receipt_stale_after_nanos,
            0,
            false,
            Arc::from(self.products.clone()),
        )?;
        view.health.validate()?;
        let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view));
        self.live = Some(LiveView {
            sender,
            mode,
            sources,
            receipt_stale_after_nanos,
            finished: false,
        });
        Ok(receiver)
    }

    fn live_view(
        &self,
        mode: eew_backend::live_station::view::InputMode,
        sources: Vec<String>,
        stale: u64,
        version: u64,
        finished: bool,
        products: Arc<[ProductEnvelope]>,
    ) -> Result<eew_backend::live_station::view::View, eew_backend::BackendError> {
        Ok(eew_backend::live_station::view::View {
            version,
            products,
            health: eew_backend::live_station::view::Health {
                observed: self.clock.now()?,
                schema_version: eew_backend::live_station::view::SCHEMA.to_owned(),
                input_mode: mode,
                processing: self.processor.summary().clone(),
                channels: self.channels.values().cloned().collect(),
                configured_sources: sources,
                receipt_stale_after_nanos: stale,
                transport_link: match self.link.load(Ordering::Acquire) {
                    1 => eew_backend::LinkState::Connected,
                    2 => eew_backend::LinkState::Lost,
                    _ => eew_backend::LinkState::Reconnecting,
                },
                known_loss_events: self.loss.load(Ordering::Acquire),
                retained_products: self.products.len(),
                discarded_batches: self.discarded_batches,
                failure_category: self.failure.map(str::to_owned),
                finished,
                clock_quality: eew_backend::ClockQuality::HostUnqualified,
                data_age_qualified: false,
                warning_capability: false,
            },
        })
    }

    pub(crate) fn publish_live_view(&mut self, finished: bool) {
        let Some(live) = &self.live else {
            return;
        };
        let previous = Arc::clone(&live.sender.borrow());
        if previous.health.failure_category.as_deref() == Some("station_capture_failed") {
            return; // An unknown late worker cannot replace the refused cut.
        }
        let products = if previous.products.len() == self.products.len() {
            Arc::clone(&previous.products)
        } else {
            Arc::from(self.products.clone())
        };
        let Some(version) = previous.version.checked_add(1) else {
            self.failure = Some("station_view_version");
            return;
        };
        let view = self.live_view(
            live.mode,
            live.sources.clone(),
            live.receipt_stale_after_nanos,
            version,
            finished || live.finished,
            products,
        );
        let Ok(mut view) = view else {
            self.failure = Some("station_view_clock");
            return;
        };
        let observed = view.health.observed;
        view.health.observed = previous.health.observed;
        if view.health == previous.health {
            return;
        }
        view.health.observed = observed;
        if let Some(live) = self.live.as_mut() {
            live.finished = view.health.finished;
            live.sender.send_if_modified(|current| {
                if current.health.failure_category.as_deref() == Some("station_capture_failed") {
                    return false;
                }
                *current = Arc::new(view);
                true
            });
        }
    }

    pub(crate) fn output_failed(&mut self) {
        self.failure = Some("station_output_persistence");
    }

    pub(crate) fn loss_signal(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.loss)
    }

    pub(crate) fn link_signal(&self) -> Arc<AtomicU8> {
        Arc::clone(&self.link)
    }

    /// Failure notification does not wait for a possibly stalled scientific worker.
    pub fn capture_failure_notifier(&self) -> impl FnOnce() + Send + 'static {
        let sender = self.live.as_ref().map(|live| live.sender.clone());
        move || {
            if let Some(sender) = sender {
                sender.send_if_modified(|current| {
                    if current.health.failure_category.as_deref() == Some("station_capture_failed")
                    {
                        return false;
                    }
                    let view = Arc::make_mut(current);
                    let Some(version) = view.version.checked_add(1) else {
                        return false;
                    };
                    view.version = version;
                    view.health.failure_category = Some("station_capture_failed".to_owned());
                    view.health.finished = true;
                    true
                });
            }
        }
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
        let channel = eew_backend::live_station::view::Channel::from_record(record);
        if !self.channels.contains_key(&channel.canonical_source)
            && self.channels.len() >= eew_backend::live_station::view::MAX_CHANNELS
        {
            self.failure = Some("station_channel_capacity");
            return Vec::new();
        }
        self.channels
            .insert(channel.canonical_source.clone(), channel);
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

    #[test]
    fn live_failure_publication_does_not_wait_for_worker_or_accept_late_output()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut owner = owner()?;
        let receiver = owner.connect_live_view(
            eew_backend::live_station::view::InputMode::InjectedFixture,
            vec!["FDSN:XF_DIF01_00_H_H_Z".to_owned()],
            5_000_000_000,
        )?;
        owner.publish_live_view(false);
        assert_eq!(receiver.borrow().version, 0, "idle ticks must not churn");
        let failure = owner.capture_failure_notifier();
        let owner = Arc::new(std::sync::Mutex::new(owner));
        let mut held_worker = owner.lock().map_err(|_| "worker lock")?;
        failure(); // Worker lock remains held.
        let refused = Arc::clone(&receiver.borrow());
        assert_eq!(
            refused.health.failure_category.as_deref(),
            Some("station_capture_failed")
        );
        assert!(refused.health.finished);
        held_worker.loss_signal().fetch_add(1, Ordering::Release);
        held_worker.publish_live_view(false);
        assert_eq!(receiver.borrow().version, refused.version);
        assert_eq!(receiver.borrow().health, refused.health);
        Ok(())
    }
}
