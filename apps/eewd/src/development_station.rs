//! Optional finite development station consumer. No source or alert authority.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use eew_backend::live_station::DevelopmentStationProcessor;
use eew_core::{Clock, NormalizedWaveformRecord, SeedLinkCaptureEvent};
use eew_protocol::{
    OpaqueId, ProducerIdentity, ProductEnvelope, RevisionJournal,
    store::{Applied, ProductStore},
};
use serde::Serialize;

pub const MAX_PRODUCTS: usize = 128;
pub const MAX_PRODUCT_BYTES: usize = 1_048_576;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Summary {
    pub processing: eew_backend::live_station::Summary,
    pub retained_products: usize,
    pub retained_bytes: usize,
    pub discarded_batches: u64,
    pub failure_category: Option<&'static str>,
    pub receipt_clock_quality: &'static str,
    pub waveform_data_age_qualified: bool,
    pub warning_capability: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion: Option<eew_backend::live_station::motion::Summary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nowcast: Option<eew_backend::live_station::nowcast::Summary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<eew_backend::source::live::Summary>,
}

pub struct Owner {
    processor: DevelopmentStationProcessor,
    clock: Arc<dyn Clock>,
    products: Vec<ProductEnvelope>,
    bytes: usize,
    discarded_batches: u64,
    failure: Option<&'static str>,
    loss: Arc<AtomicU64>,
    link: tokio::sync::watch::Sender<TransportLink>,
    observed_loss: u64,
    channels: std::collections::BTreeMap<String, eew_backend::live_station::view::Channel>,
    live: Option<LiveView>,
}

enum TransportLink {
    Reconnecting,
    Connected(Arc<str>),
    Lost,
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
            link: tokio::sync::watch::channel(TransportLink::Reconnecting).0,
            observed_loss: 0,
            channels: std::collections::BTreeMap::new(),
            live: None,
        })
    }

    pub fn summary(&self) -> Summary {
        let motion = self.motion_summary();
        Summary {
            processing: self.processor.summary().clone(),
            retained_products: self.products.len(),
            retained_bytes: self.bytes,
            discarded_batches: self.discarded_batches,
            failure_category: self.failure,
            receipt_clock_quality: "unqualified_host_utc",
            waveform_data_age_qualified: false,
            warning_capability: false,
            motion,
            nowcast: self.nowcast_summary(),
            source: self.source_summary(),
        }
    }

    fn motion_summary(&self) -> Option<eew_backend::live_station::motion::Summary> {
        let mut summary = self.processor.motion_summary()?.clone();
        summary.expiry_products = u64::try_from(
            self.products
                .iter()
                .filter(|p| {
                    p.product_kind == eew_protocol::ProductKind::StationGroundMotion
                        && p.lifecycle == eew_protocol::Lifecycle::Expired
                })
                .count(),
        )
        .unwrap_or(u64::MAX);
        Some(summary)
    }

    pub fn products(&self) -> &[ProductEnvelope] {
        &self.products
    }

    fn nowcast_summary(&self) -> Option<eew_backend::live_station::nowcast::Summary> {
        let mut summary = self.processor.nowcast_summary()?.clone();
        summary.expiry_products = self
            .products
            .iter()
            .filter(|p| {
                p.product_kind == eew_protocol::ProductKind::GroundMotionGrid
                    && p.payload_schema_version == eew_backend::live_station::nowcast::SCHEMA
                    && p.lifecycle == eew_protocol::Lifecycle::Expired
            })
            .count() as u64;
        Some(summary)
    }

    pub fn enable_direct_nowcast(&mut self, bytes: &[u8]) -> Result<(), eew_backend::BackendError> {
        if self.live.is_some() {
            return Err(eew_backend::BackendError::DevelopmentStation {
                reason: "direct nowcast must be enabled before connecting the view".to_owned(),
            });
        }
        self.processor.enable_direct_nowcast(bytes)
    }

    pub fn nowcast_configuration(&self) -> Option<&[u8]> {
        self.processor.nowcast_configuration()
    }

    pub fn enable_source(
        &mut self,
        bytes: &[u8],
        authority: &str,
    ) -> Result<(), eew_backend::BackendError> {
        if self.live.is_some() {
            return Err(eew_backend::BackendError::DevelopmentStation {
                reason: "source must be enabled before attaching the live view".to_owned(),
            });
        }
        self.processor
            .enable_source(bytes, authority, self.clock.now()?.utc.utc())
    }
    pub fn source_configuration(&self) -> Option<&[u8]> {
        self.processor.source_configuration()
    }
    fn source_summary(&self) -> Option<eew_backend::source::live::Summary> {
        let mut summary = self.processor.source_summary()?.clone();
        summary.withdrawn_products = self
            .products
            .iter()
            .filter(|p| source_kind(p) && !p.lifecycle.is_current())
            .count() as u64;
        Some(summary)
    }

    fn maximum_products(&self) -> usize {
        if self.processor.source_summary().is_some() {
            eew_backend::source::live::MAX_PRODUCTS
        } else if self.processor.nowcast_summary().is_some() {
            eew_backend::live_station::nowcast::MAX_PRODUCTS
        } else if self.processor.motion_summary().is_some() {
            eew_backend::live_station::motion::MAX_PRODUCTS
        } else {
            MAX_PRODUCTS
        }
    }

    pub fn enable_motion(&mut self, authority: &str) -> Result<(), eew_backend::BackendError> {
        if self.live.is_some() {
            return Err(eew_backend::BackendError::DevelopmentStation {
                reason: "motion must be enabled before connecting the view".to_owned(),
            });
        }
        self.processor
            .enable_motion(authority, self.clock.now()?.utc.utc())
    }

    pub fn maximum_product_bytes(&self) -> usize {
        if self.processor.motion_summary().is_some() || self.processor.source_summary().is_some() {
            eew_backend::live_station::motion::MAX_PRODUCT_BYTES
        } else {
            MAX_PRODUCT_BYTES
        }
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
        let (transport_link, active_transport_session) = match &*self.link.borrow() {
            TransportLink::Reconnecting => (eew_backend::LinkState::Reconnecting, None),
            TransportLink::Connected(session) => {
                (eew_backend::LinkState::Connected, Some(Arc::clone(session)))
            }
            TransportLink::Lost => (eew_backend::LinkState::Lost, None),
        };
        Ok(eew_backend::live_station::view::View {
            version,
            products,
            active_transport_session,
            count_lane: None,
            vertical_motion: None,
            display_ratio: None,
            waveform_support: Vec::new(),
            health: eew_backend::live_station::view::Health {
                observed: self.clock.now()?,
                schema_version: if self.processor.source_summary().is_some() {
                    eew_backend::live_station::view::SOURCE_SCHEMA
                } else if self.processor.nowcast_summary().is_some() {
                    eew_backend::live_station::view::NOWCAST_SCHEMA
                } else if self.processor.motion_summary().is_some() {
                    eew_backend::live_station::view::MOTION_SCHEMA
                } else {
                    eew_backend::live_station::view::SCHEMA
                }
                .to_owned(),
                input_mode: mode,
                processing: self.processor.summary().clone(),
                motion: self.motion_summary(),
                nowcast: self.nowcast_summary(),
                source: self.source_summary(),
                channels: self.channels.values().cloned().collect(),
                configured_sources: sources,
                receipt_stale_after_nanos: stale,
                transport_link,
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
        if self.failure.is_some() {
            self.withdraw_motion("live station consumer refused further processing");
        }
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
        if view.health == previous.health
            && view.active_transport_session == previous.active_transport_session
        {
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

    pub(crate) fn link_observer(&self) -> impl Fn(&SeedLinkCaptureEvent) + use<> {
        let link = self.link.clone();
        move |event| {
            let state = match event {
                SeedLinkCaptureEvent::ConnectionAttempted { .. }
                | SeedLinkCaptureEvent::ReconnectScheduled { .. } => TransportLink::Reconnecting,
                SeedLinkCaptureEvent::Connected { session_id, .. } => {
                    TransportLink::Connected(Arc::from(session_id.as_str()))
                }
                SeedLinkCaptureEvent::TransportFailure { .. }
                | SeedLinkCaptureEvent::StorageProbeFailure { .. } => TransportLink::Lost,
                _ => return,
            };
            link.send_replace(state);
        }
    }

    /// Failure notification does not wait for a possibly stalled scientific worker.
    pub fn capture_failure_notifier(&self) -> impl FnOnce() + Send + 'static {
        let sender = self.live.as_ref().map(|live| live.sender.clone());
        let clock = self.clock.clone();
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
                    if (view.health.motion.is_some() || view.health.source.is_some())
                        && let Ok(now) = clock.now()
                        && let Ok(changes) = eew_backend::live_station::motion::withdrawals(
                            &view.products,
                            now,
                            "capture outcome failed or unknown",
                        )
                    {
                        let count = changes
                            .iter()
                            .filter(|p| {
                                p.product_kind == eew_protocol::ProductKind::StationGroundMotion
                            })
                            .count();
                        let source_count = changes.iter().filter(|p| source_kind(p)).count();
                        let direct_count = changes.len() - count - source_count;
                        let mut history = view.products.to_vec();
                        history.extend(changes);
                        view.products = Arc::from(history);
                        view.health.retained_products = view.products.len();
                        if let Some(motion) = view.health.motion.as_mut() {
                            motion.expiry_products = motion
                                .expiry_products
                                .saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
                        }
                        if let Some(nowcast) = view.health.nowcast.as_mut() {
                            nowcast.expiry_products += direct_count as u64;
                        }
                        if let Some(source) = view.health.source.as_mut() {
                            source.withdrawn_products += source_count as u64;
                            source.active_hypotheses = 0;
                        }
                    }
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
            match candidate.apply(
                eew_backend::live_station::native_operation(&product),
                product.clone(),
            ) {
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
        let active_motion: Vec<_> = candidate
            .products()
            .into_iter()
            .filter(|p| {
                (p.product_kind == eew_protocol::ProductKind::StationGroundMotion
                    || source_kind(p)
                    || (p.product_kind == eew_protocol::ProductKind::GroundMotionGrid
                        && p.payload_schema_version == eew_backend::live_station::nowcast::SCHEMA))
                    && p.lifecycle == eew_protocol::Lifecycle::Active
            })
            .collect();
        let withdrawal_bytes = active_motion
            .iter()
            .try_fold(0_usize, |total, p| {
                serde_json::to_vec(p).map(|b| total.saturating_add(b.len() + 1024))
            })
            .unwrap_or(usize::MAX);
        match size {
            Ok(size)
                if size.saturating_add(withdrawal_bytes) <= self.maximum_product_bytes()
                    && self.products.len() + changes.len() + active_motion.len()
                        <= self.maximum_products() =>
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
        self.withdraw_motion("known input loss or continuity invalidation");
        // Output pressure is a run-wide refusal, never cleared by a reset.
        if self.processor.invalidate_after_output_withdrawal().is_err() {
            self.failure = Some("station_reset");
        }
    }

    fn withdraw_motion(&mut self, reason: &str) {
        if self.processor.motion_summary().is_none() && self.processor.source_summary().is_none() {
            return;
        }
        let result = self
            .clock
            .now()
            .map_err(eew_backend::BackendError::from)
            .and_then(|now| {
                eew_backend::live_station::motion::withdrawals(&self.products, now, reason)
            });
        match result {
            Ok(changes) => {
                for change in changes {
                    if let Ok(bytes) = serde_json::to_vec(&change) {
                        self.bytes = self.bytes.saturating_add(bytes.len() + 1);
                    }
                    self.products.push(change);
                }
            }
            Err(_) => self.failure = Some("station_motion_withdrawal"),
        }
    }

    pub(crate) fn discard(&mut self) {
        self.discarded_batches = self.discarded_batches.saturating_add(1);
        self.invalidate();
    }
}

fn source_kind(p: &ProductEnvelope) -> bool {
    matches!(
        p.product_kind,
        eew_protocol::ProductKind::EventHypothesis
            | eew_protocol::ProductKind::SourceRevision
            | eew_protocol::ProductKind::ArrivalField
    )
}

fn staging_store(products: &[ProductEnvelope]) -> Result<ProductStore, eew_backend::BackendError> {
    let journal = RevisionJournal::new(
        OpaqueId::new("service_instance_id", "development.station")?,
        OpaqueId::new("stream_epoch", "development.station.epoch")?,
        MAX_PRODUCTS,
    )?;
    let mut store = ProductStore::new(journal);
    for product in products {
        store.apply(
            eew_backend::live_station::native_operation(product),
            product.clone(),
        )?;
    }
    Ok(store)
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

    #[test]
    fn negotiated_session_survives_coalesced_capture_link_events()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut owner = owner()?;
        let view = owner.connect_live_view(
            eew_backend::live_station::view::InputMode::InjectedFixture,
            vec!["FDSN:XF_DIF01_00_H_H_Z".to_owned()],
            5_000_000_000,
        )?;
        let observe = owner.link_observer();
        let connected = |connection_attempt, session_id: &str| SeedLinkCaptureEvent::Connected {
            connection_attempt,
            session_id: session_id.to_owned(),
            security: eew_ingest::TransportSecurityState::PlaintextUnauthenticated,
            peer_address: None,
            server_software: "authored".to_owned(),
            server_version: "1".to_owned(),
            server_organization: "fixture".to_owned(),
        };
        observe(&connected(1, "authored.1"));
        owner.publish_live_view(false);
        assert_eq!(
            view.borrow().active_transport_session.as_deref(),
            Some("authored.1")
        );

        observe(&SeedLinkCaptureEvent::TransportFailure {
            connection_attempt: 1,
            session_id: Some("authored.1".to_owned()),
            category: "authored_transport_loss",
            message: "authored".to_owned(),
        });
        observe(&SeedLinkCaptureEvent::ConnectionAttempted {
            connection_attempt: 2,
        });
        observe(&connected(2, "authored.2"));
        owner.publish_live_view(false);
        assert_eq!(
            view.borrow().health.transport_link,
            eew_backend::LinkState::Connected
        );
        assert_eq!(
            view.borrow().active_transport_session.as_deref(),
            Some("authored.2")
        );
        Ok(())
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

    fn enable_nowcast(owner: &mut Owner) -> Result<(), Box<dyn std::error::Error>> {
        owner.enable_direct_nowcast(&serde_json::to_vec(&serde_json::json!({
            "grid": {"grid_id":"authored.store", "crs":"EPSG:4326",
                "min_latitude_deg":34.0,"max_latitude_deg":35.0,
                "min_longitude_deg":-119.0,"max_longitude_deg":-118.0,
                "rows":2,"columns":2},
            "radius_km":60.0,"decay_exponent":1.2,"extrapolation_radius_km":5.0,
            "maximum_data_age_nanos":60_000_000_000_i64
        }))?)?;
        Ok(())
    }

    #[test]
    fn live_nowcast_capture_failure_withdraws_both_kinds_without_worker_lock()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut owner = owner()?;
        owner.enable_motion("authored.nowcast.capture-failure")?;
        enable_nowcast(&mut owner)?;
        let mut motion = envelope(&owner)?;
        motion.product_id = OpaqueId::new("product_id", "authored.motion")?;
        motion.product_kind = eew_protocol::ProductKind::StationGroundMotion;
        motion.payload_schema_version = "eew.product.station-observation/2".to_owned();
        motion.payload = serde_json::json!({"opaque_store_fault":1});
        let mut grid = motion.clone();
        grid.product_id = OpaqueId::new("product_id", "authored.grid")?;
        grid.product_kind = eew_protocol::ProductKind::GroundMotionGrid;
        grid.payload_schema_version = eew_backend::live_station::nowcast::SCHEMA.to_owned();
        grid.payload = serde_json::json!({"opaque_store_fault":2});
        owner.admit(vec![motion.clone(), grid.clone()]);
        let view = owner.connect_live_view(
            eew_backend::live_station::view::InputMode::InjectedFixture,
            vec!["FDSN:XF_DIF01_00_H_H_Z".to_owned()],
            5_000_000_000,
        )?;
        let fail = owner.capture_failure_notifier();
        let fail_again = owner.capture_failure_notifier();
        let owner = Arc::new(std::sync::Mutex::new(owner));
        let mut held = owner.lock().map_err(|_| "worker lock")?;
        fail();
        let cut = Arc::clone(&view.borrow());
        assert_eq!(cut.products.len(), 4);
        assert_eq!(
            cut.health.schema_version,
            eew_backend::live_station::view::NOWCAST_SCHEMA
        );
        for original in [motion, grid] {
            let expired = cut
                .products
                .iter()
                .rev()
                .find(|p| p.product_id == original.product_id)
                .ok_or("withdrawal")?;
            assert_eq!(expired.lifecycle, eew_protocol::Lifecycle::Expired);
            assert_eq!(expired.payload, original.payload);
        }
        assert_eq!(
            cut.health.motion.as_ref().ok_or("motion")?.expiry_products,
            1
        );
        assert_eq!(
            cut.health
                .nowcast
                .as_ref()
                .ok_or("nowcast")?
                .expiry_products,
            1
        );
        held.publish_live_view(false);
        assert_eq!(view.borrow().version, cut.version);
        fail_again();
        assert_eq!(view.borrow().products.len(), 4);
        Ok(())
    }

    fn enable_source(owner: &mut Owner) -> Result<(), Box<dyn std::error::Error>> {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "source": {"ground_motion":null,"intensity":null,"fitting":{
                "model":{"model_id":"authored.store","p_velocity_km_s":6.0,"s_velocity_km_s":3.5,"fractional_uncertainty":0.1},
                "grid":{"grid_id":"authored.store","crs":"EPSG:4326","min_latitude_deg":33.5,"max_latitude_deg":34.5,"min_longitude_deg":-118.5,"max_longitude_deg":-117.5,"rows":2,"columns":2},
                "fixed_depth_km":10.0,"residual_tolerance_s":0.3,"minimum_stations":4,
                "maximum_hypotheses":4,"maximum_observations":64,"maximum_distance_km":200.0,
                "refinement_rounds":1,"maximum_evaluations":2_000_000},
                "availability_delay_nanos":0,"observation_window_nanos":30_000_000_000_u64,
                "event_lease_nanos":15_000_000_000_u64,"maximum_updates":64,"maximum_total_evaluations":20_000_000},
            "indeterminate_phase":"exclude"
        }))?;
        owner.enable_source(&bytes, "authored.source.store")?;
        Ok(())
    }

    #[test]
    fn live_source_capture_failure_withdraws_originals_without_worker_lock()
    -> Result<(), Box<dyn std::error::Error>> {
        for mixed in [false, true] {
            let mut owner = owner()?;
            enable_source(&mut owner)?;
            if mixed {
                owner.enable_motion("authored.source.mixed")?;
                enable_nowcast(&mut owner)?;
            }
            let mut originals = Vec::new();
            for (index, kind) in [
                eew_protocol::ProductKind::EventHypothesis,
                eew_protocol::ProductKind::SourceRevision,
                eew_protocol::ProductKind::ArrivalField,
                eew_protocol::ProductKind::StationGroundMotion,
                eew_protocol::ProductKind::GroundMotionGrid,
            ]
            .into_iter()
            .take(if mixed { 5 } else { 3 })
            .enumerate()
            {
                let mut product = envelope(&owner)?;
                product.product_id =
                    OpaqueId::new("product_id", format!("authored.source.{index}"))?;
                product.product_kind = kind;
                product.payload_schema_version = match kind {
                    eew_protocol::ProductKind::StationGroundMotion => {
                        "eew.product.station-observation/2"
                    }
                    eew_protocol::ProductKind::GroundMotionGrid => {
                        eew_backend::live_station::nowcast::SCHEMA
                    }
                    eew_protocol::ProductKind::EventHypothesis => "eew.product.event-hypothesis/1",
                    eew_protocol::ProductKind::SourceRevision => "eew.product.source-revision/3",
                    _ => "eew.product.arrival-field/1",
                }
                .to_owned();
                product.payload = serde_json::json!({"opaque_native_store_fault":index});
                originals.push(product);
            }
            owner.admit(originals.clone());
            let view = owner.connect_live_view(
                eew_backend::live_station::view::InputMode::InjectedFixture,
                vec!["FDSN:XF_DIF01_00_H_H_Z".to_owned()],
                5_000_000_000,
            )?;
            let fail = owner.capture_failure_notifier();
            let fail_again = owner.capture_failure_notifier();
            let owner = Arc::new(std::sync::Mutex::new(owner));
            let mut held = owner.lock().map_err(|_| "worker lock")?;
            fail();
            let cut = Arc::clone(&view.borrow());
            assert_eq!(cut.products.len(), originals.len() * 2);
            assert_eq!(
                cut.health.schema_version,
                eew_backend::live_station::view::SOURCE_SCHEMA
            );
            assert_eq!(
                cut.health
                    .source
                    .as_ref()
                    .ok_or("source")?
                    .withdrawn_products,
                3
            );
            for original in originals {
                let withdrawn = cut
                    .products
                    .iter()
                    .rev()
                    .find(|p| p.product_id == original.product_id)
                    .ok_or("withdrawal")?;
                assert_eq!(withdrawn.lifecycle, eew_protocol::Lifecycle::Expired);
                assert_eq!(withdrawn.payload, original.payload);
                assert_eq!(
                    withdrawn.revision,
                    original.revision.next().ok_or("revision")?
                );
            }
            held.publish_live_view(false);
            fail_again();
            assert_eq!(view.borrow().version, cut.version);
            assert_eq!(view.borrow().products, cut.products);
        }
        Ok(())
    }

    #[test]
    fn live_source_capacity_reserves_original_withdrawal() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut owner = owner()?;
        enable_source(&mut owner)?;
        let mut product = envelope(&owner)?;
        product.product_kind = eew_protocol::ProductKind::SourceRevision;
        product.payload = serde_json::json!({"opaque_native_store_fault":true});
        let count = eew_backend::source::live::MAX_PRODUCTS - 1;
        let mut prefix = Vec::new();
        for _ in 0..count {
            prefix.push(product.clone());
            product.revision = product.revision.next().ok_or("revision")?;
        }
        owner.admit(prefix);
        assert_eq!(owner.products().len(), count);
        owner.admit(vec![product]);
        assert_eq!(owner.products().len(), count);
        assert_eq!(
            owner.summary().failure_category,
            Some("station_output_capacity")
        );
        owner.withdraw_motion("authored source capacity refusal");
        assert_eq!(owner.products().len(), count + 1);
        let last = owner.products().last().ok_or("withdrawal")?;
        assert_eq!(last.lifecycle, eew_protocol::Lifecycle::Expired);
        assert_eq!(last.payload, owner.products()[count - 1].payload);
        assert!(serde_json::to_vec(owner.products())?.len() <= owner.maximum_product_bytes());
        Ok(())
    }

    #[test]
    fn live_nowcast_capacity_reserves_original_grid_withdrawal()
    -> Result<(), Box<dyn std::error::Error>> {
        for byte_pressure in [false, true] {
            let mut owner = owner()?;
            owner.enable_motion("authored.nowcast.capacity")?;
            enable_nowcast(&mut owner)?;
            let mut product = envelope(&owner)?;
            product.product_kind = eew_protocol::ProductKind::GroundMotionGrid;
            product.payload_schema_version = eew_backend::live_station::nowcast::SCHEMA.to_owned();
            product.payload = serde_json::json!({"opaque_store_fault":
                if byte_pressure {"x".repeat(owner.maximum_product_bytes()/4)} else {"count".to_owned()}});
            let count = if byte_pressure {
                2
            } else {
                eew_backend::live_station::nowcast::MAX_PRODUCTS - 1
            };
            let mut prefix = Vec::new();
            for _ in 0..count {
                prefix.push(product.clone());
                product.revision = product.revision.next().ok_or("revision")?;
            }
            owner.admit(prefix);
            assert_eq!(owner.products().len(), count);
            owner.admit(vec![product]);
            assert_eq!(owner.products().len(), count);
            assert_eq!(
                owner.summary().failure_category,
                Some("station_output_capacity")
            );
            owner.withdraw_motion("authored grid capacity refusal");
            assert_eq!(owner.products().len(), count + 1);
            let expired = owner.products().last().ok_or("withdrawal")?;
            assert_eq!(expired.lifecycle, eew_protocol::Lifecycle::Expired);
            assert_eq!(expired.payload, owner.products()[count - 1].payload);
            assert!(serde_json::to_vec(owner.products())?.len() <= owner.maximum_product_bytes());
        }
        Ok(())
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

    #[test]
    fn live_motion_history_survives_revisions_and_loss_withdraws_the_retained_cut()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut owner = owner()?;
        owner.enable_motion("authored.motion.store")?;
        // Opaque authored native-store fault input, never a scientific result.
        let mut product = envelope(&owner)?;
        product.product_kind = eew_protocol::ProductKind::StationGroundMotion;
        product.payload_schema_version = "eew.product.station-observation/2".to_owned();
        product.payload = serde_json::json!({"opaque_fault_input": 1});
        owner.admit(vec![product.clone()]);
        let mut revised = product.clone();
        revised.revision = revised.revision.next().ok_or("revision")?;
        revised.payload = serde_json::json!({"opaque_fault_input": 2});
        owner.admit(vec![revised.clone()]);
        assert_eq!(owner.products().len(), 2);
        owner.loss_signal().fetch_add(1, Ordering::Release);
        owner.admit(vec![revised.clone()]);
        assert_eq!(owner.summary().discarded_batches, 1);
        let withdrawn = owner.products().last().ok_or("withdrawal")?;
        assert_eq!(withdrawn.lifecycle, eew_protocol::Lifecycle::Expired);
        assert_eq!(withdrawn.payload, revised.payload);
        let count = owner.products().len();
        owner.invalidate();
        assert_eq!(owner.products().len(), count, "withdrawal is idempotent");
        Ok(())
    }

    #[test]
    fn live_motion_capture_failure_withdraws_without_taking_worker_lock()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut owner = owner()?;
        owner.enable_motion("authored.motion.capture-failure")?;
        let mut product = envelope(&owner)?;
        product.product_kind = eew_protocol::ProductKind::StationGroundMotion;
        product.payload_schema_version = "eew.product.station-observation/2".to_owned();
        product.payload = serde_json::json!({"opaque_fault_input":true});
        owner.admit(vec![product.clone()]);
        let view = owner.connect_live_view(
            eew_backend::live_station::view::InputMode::InjectedFixture,
            vec!["FDSN:XF_DIF01_00_H_H_Z".to_owned()],
            5_000_000_000,
        )?;
        let fail = owner.capture_failure_notifier();
        let owner = Arc::new(std::sync::Mutex::new(owner));
        let _held_worker = owner.lock().map_err(|_| "worker lock")?;
        fail();
        let cut = view.borrow();
        assert_eq!(cut.products.len(), 2);
        assert_eq!(cut.products[1].lifecycle, eew_protocol::Lifecycle::Expired);
        assert_eq!(cut.products[1].payload, product.payload);
        assert_eq!(
            cut.health
                .motion
                .as_ref()
                .ok_or("motion health")?
                .expiry_products,
            1
        );
        Ok(())
    }

    #[test]
    fn live_motion_capacity_reserves_original_body_withdrawals()
    -> Result<(), Box<dyn std::error::Error>> {
        for byte_pressure in [false, true] {
            let mut owner = owner()?;
            owner.enable_motion("authored.motion.capacity")?;
            // Opaque native-store pressure input, never a scientific result.
            let mut product = envelope(&owner)?;
            product.product_kind = eew_protocol::ProductKind::StationGroundMotion;
            product.payload_schema_version = "eew.product.station-observation/2".to_owned();
            product.payload = serde_json::json!({"opaque_fault_input":
                if byte_pressure { "x".repeat(owner.maximum_product_bytes() / 4) }
                else { "count pressure".to_owned() }
            });
            let count = if byte_pressure {
                2
            } else {
                eew_backend::live_station::motion::MAX_PRODUCTS - 1
            };
            let mut prefix = Vec::new();
            for _ in 0..count {
                prefix.push(product.clone());
                product.revision = product.revision.next().ok_or("revision")?;
            }
            owner.admit(prefix);
            assert_eq!(owner.products().len(), count);
            owner.admit(vec![product]);
            assert_eq!(owner.products().len(), count);
            assert_eq!(
                owner.summary().failure_category,
                Some("station_output_capacity")
            );
            owner.withdraw_motion("authored capacity refusal");
            assert_eq!(owner.products().len(), count + 1);
            let last = owner.products().last().ok_or("withdrawal")?;
            assert_eq!(last.lifecycle, eew_protocol::Lifecycle::Expired);
            assert_eq!(last.payload, owner.products()[count - 1].payload);
            assert!(serde_json::to_vec(owner.products())?.len() <= owner.maximum_product_bytes());
        }
        Ok(())
    }
}
