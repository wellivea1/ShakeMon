//! Optional process-local health views of exact regional station routes.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use eew_backend::{
    ClockQuality, LinkState,
    live_station::{
        Summary,
        monitor::Subscription,
        nowcast::RegionalNowcastReceiver,
        view::{Channel, Health, InputMode, SCHEMA, View},
    },
    source::{live::RegionalSourceReceiver, prediction::RegionalPredictionReceiver},
    waveform::LiveWaveformHistory,
};
use eew_core::{Clock, ClockReading, NormalizedWaveformRecord, SeedLinkCaptureEvent};
use eew_ingest::{SeedLinkProtocol, SeedLinkSessionConfig, SeedLinkStationKey};
use eew_protocol::{ProductEnvelope, ProductKind};
use tokio::sync::{oneshot, watch};

type Receiver = watch::Receiver<Arc<View>>;
pub(super) type SourceReady = oneshot::Sender<Option<RegionalSourceViews>>;
pub(super) type NowcastReady = oneshot::Sender<Option<RegionalNowcastReceiver>>;

pub struct RegionalSourceViews {
    pub(super) source: RegionalSourceReceiver,
    pub(super) prediction: Option<RegionalPredictionReceiver>,
}

impl RegionalSourceViews {
    /// Attach the regional tracks to the already attached station view.
    pub fn attach(
        self,
        service: &mut eew_backend::BackendService,
    ) -> Result<(), eew_backend::BackendError> {
        service.attach_development_regional_source(self.source)?;
        if let Some(prediction) = self.prediction {
            service.attach_development_regional_prediction(prediction)?;
        }
        Ok(())
    }
}

pub struct StationViewRequest {
    scope: Scope,
    source_ready: Option<SourceReady>,
    nowcast_ready: Option<NowcastReady>,
}

enum Scope {
    Fixed {
        station: SeedLinkStationKey,
        ready: Option<oneshot::Sender<Receiver>>,
        waveforms: Option<LiveWaveformHistory>,
    },
    Monitor {
        ready: oneshot::Sender<Vec<Subscription>>,
        subscriptions: Vec<Subscription>,
    },
}

impl StationViewRequest {
    /// Prepare one subscription to the existing regional station owner.
    pub fn new(station: SeedLinkStationKey) -> (Self, oneshot::Receiver<Receiver>) {
        let (ready, receiver) = oneshot::channel();
        (
            Self {
                scope: Scope::Fixed {
                    station,
                    ready: Some(ready),
                    waveforms: None,
                },
                source_ready: None,
                nowcast_ready: None,
            },
            receiver,
        )
    }

    /// Prepare independent subscriptions to every exact descriptor assignment.
    pub fn monitor() -> (Self, oneshot::Receiver<Vec<Subscription>>) {
        let (ready, receiver) = oneshot::channel();
        (
            Self {
                scope: Scope::Monitor {
                    ready,
                    subscriptions: Vec::new(),
                },
                source_ready: None,
                nowcast_ready: None,
            },
            receiver,
        )
    }

    /// Retain the fixed station's admitted original counts for local viewports.
    #[must_use]
    pub fn with_waveforms(mut self, history: LiveWaveformHistory) -> Self {
        if let Scope::Fixed { waveforms, .. } = &mut self.scope {
            *waveforms = Some(history);
        }
        self
    }

    /// Subscribe to the optional regional source owner without changing station scope.
    #[must_use]
    pub fn with_regional_source(
        mut self,
    ) -> (Self, oneshot::Receiver<Option<RegionalSourceViews>>) {
        let (ready, receiver) = oneshot::channel();
        self.source_ready = Some(ready);
        (self, receiver)
    }

    pub(super) fn take_source_ready(&mut self) -> Option<SourceReady> {
        self.source_ready.take()
    }

    /// Subscribe to the optional source-independent regional motion owner.
    #[must_use]
    pub fn with_regional_nowcast(
        mut self,
    ) -> (Self, oneshot::Receiver<Option<RegionalNowcastReceiver>>) {
        let (ready, receiver) = oneshot::channel();
        self.nowcast_ready = Some(ready);
        (self, receiver)
    }

    pub(super) fn take_nowcast_ready(&mut self) -> Option<NowcastReady> {
        self.nowcast_ready.take()
    }

    pub(super) fn fixed(&self) -> Option<&SeedLinkStationKey> {
        match &self.scope {
            Scope::Fixed { station, .. } => Some(station),
            Scope::Monitor { .. } => None,
        }
    }

    pub(super) fn tracks(&self, station: &SeedLinkStationKey) -> bool {
        self.fixed().is_none_or(|fixed| fixed == station)
    }

    pub(super) fn finish(self) -> Result<()> {
        if let Scope::Monitor {
            ready,
            subscriptions,
        } = self.scope
        {
            ready
                .send(subscriptions)
                .map_err(|_| anyhow::anyhow!("regional station monitor receiver is unavailable"))?;
        }
        Ok(())
    }

    pub(super) fn attach(
        &mut self,
        station: &SeedLinkStationKey,
        session: &SeedLinkSessionConfig,
        routes: (&str, Option<&str>),
        processing: Summary,
        observed: ClockReading,
    ) -> Result<Publisher> {
        let subscription = session
            .subscriptions()
            .iter()
            .find(|subscription| subscription.key() == station)
            .context("station view requires the selected connection's subscription")?;
        let mut configured_sources = Vec::new();
        for selector in subscription.selectors() {
            let (code, _) = selector
                .split_once('.')
                .context("exact waveform selector")?;
            let stream = match session.protocol() {
                SeedLinkProtocol::V4 => code.to_owned(),
                SeedLinkProtocol::V3 => {
                    let [a, b, c, d, e] = code.as_bytes() else {
                        anyhow::bail!("invalid exact SeedLink 3 waveform selector");
                    };
                    format!(
                        "{}{}_{}_{}_{}",
                        char::from(*a),
                        char::from(*b),
                        char::from(*c),
                        char::from(*d),
                        char::from(*e)
                    )
                }
            };
            configured_sources.push(format!("FDSN:{}_{stream}", super::wire_station(station)));
        }
        configured_sources.sort_unstable();
        configured_sources.dedup();
        let health = Health {
            observed,
            schema_version: SCHEMA.to_owned(),
            input_mode: InputMode::DevelopmentProvider,
            processing,
            motion: None,
            nowcast: None,
            source: None,
            channels: Vec::new(),
            configured_sources,
            receipt_stale_after_nanos: 5_000_000_000,
            transport_link: LinkState::Reconnecting,
            known_loss_events: 0,
            retained_products: 0,
            discarded_batches: 0,
            failure_category: None,
            finished: false,
            clock_quality: ClockQuality::HostUnqualified,
            data_age_qualified: false,
            warning_capability: false,
        };
        health.validate()?;
        let (sender, receiver) = watch::channel(Arc::new(View {
            version: 0,
            health,
            products: Arc::from([]),
            active_transport_session: None,
        }));
        let (waveforms, retain_products) = match &mut self.scope {
            Scope::Fixed {
                ready, waveforms, ..
            } => {
                ready
                    .take()
                    .context("fixed station view subscribed twice")?
                    .send(receiver)
                    .map_err(|_| {
                        anyhow::anyhow!("regional station view receiver is unavailable")
                    })?;
                (waveforms.take(), true)
            }
            Scope::Monitor { subscriptions, .. } => {
                let waveforms = LiveWaveformHistory::default();
                let primary = subscriptions.is_empty();
                subscriptions.push(Subscription {
                    station: station.clone(),
                    receiver,
                    waveforms: waveforms.clone(),
                });
                (Some(waveforms), primary)
            }
        };
        Ok(Publisher {
            views: sender,
            transport: Arc::new(Mutex::new(Transport::new(routes.0, routes.1))),
            waveforms,
            retain_products,
            remaining_products: crate::development_station::MAX_PRODUCTS,
            remaining_product_bytes: crate::development_station::MAX_PRODUCT_BYTES - 2,
        })
    }
}

#[derive(Clone)]
pub(super) struct Publisher {
    views: watch::Sender<Arc<View>>,
    transport: Arc<Mutex<Transport>>,
    waveforms: Option<LiveWaveformHistory>,
    // Only the station worker adds observations. Transport observers update link and loss.
    retain_products: bool,
    remaining_products: usize,
    remaining_product_bytes: usize,
}

struct Transport {
    selected: String,
    routes: BTreeMap<String, (LinkState, Option<Arc<str>>)>,
}

impl Transport {
    fn new(selected: &str, alternate: Option<&str>) -> Self {
        Self {
            selected: selected.to_owned(),
            routes: std::iter::once(selected)
                .chain(alternate)
                .map(|connection| (connection.to_owned(), (LinkState::Reconnecting, None)))
                .collect(),
        }
    }
}

impl Publisher {
    fn update(&self, observed: ClockReading, change: impl FnOnce(&mut View) -> bool) {
        self.views.send_if_modified(|previous| {
            if previous.health.finished {
                return false;
            }
            let Some(version) = previous.version.checked_add(1) else {
                return false;
            };
            let view = Arc::make_mut(previous);
            if !change(view) {
                return false;
            }
            view.version = version;
            if observed.monotonic >= view.health.observed.monotonic {
                view.health.observed = observed;
            }
            true
        });
    }

    pub(super) fn transport(
        &self,
        connection: &str,
        event: &SeedLinkCaptureEvent,
        clock: &dyn Clock,
    ) {
        let next = match event {
            SeedLinkCaptureEvent::ConnectionAttempted { .. }
            | SeedLinkCaptureEvent::ReconnectScheduled { .. } => {
                (LinkState::Reconnecting, None, false)
            }
            SeedLinkCaptureEvent::Connected { session_id, .. } => (
                LinkState::Connected,
                Some(Arc::from(session_id.as_str())),
                false,
            ),
            SeedLinkCaptureEvent::TransportFailure { .. }
            | SeedLinkCaptureEvent::StorageProbeFailure { .. } => (LinkState::Lost, None, true),
            SeedLinkCaptureEvent::ExposureExcluded { .. } => {
                if let Ok(observed) = clock.now() {
                    self.withheld(connection, observed);
                }
                return;
            }
            _ => return,
        };
        if let Ok(observed) = clock.now() {
            self.transport_state(connection, next, observed);
        }
    }

    fn transport_state(
        &self,
        connection: &str,
        (link, session, loss): (LinkState, Option<Arc<str>>, bool),
        observed: ClockReading,
    ) {
        let Ok(mut transport) = self.transport.lock() else {
            return;
        };
        if let Some(route) = transport.routes.get_mut(connection) {
            *route = (link, session.clone());
            if transport.selected == connection {
                self.update(observed, |view| {
                    view.health.known_loss_events = view
                        .health
                        .known_loss_events
                        .saturating_add(u64::from(loss));
                    view.health.transport_link = link;
                    view.active_transport_session = session;
                    true
                });
            }
        }
    }

    pub(super) fn select(&self, connection: &str, observed: ClockReading) {
        let Ok(mut transport) = self.transport.lock() else {
            return;
        };
        if let Some((link, session)) = transport.routes.get(connection).cloned() {
            transport.selected = connection.to_owned();
            self.update(observed, |view| {
                view.health.transport_link = link;
                view.active_transport_session = session;
                true
            });
        }
    }

    pub(super) fn withheld(&self, connection: &str, observed: ClockReading) {
        if let Ok(transport) = self.transport.lock()
            && transport.selected == connection
        {
            self.update(observed, |view| {
                view.health.known_loss_events = view.health.known_loss_events.saturating_add(1);
                view.health.discarded_batches = view.health.discarded_batches.saturating_add(1);
                true
            });
        }
    }

    fn retain_observations(
        &mut self,
        products: &[ProductEnvelope],
    ) -> Option<Vec<ProductEnvelope>> {
        let observations = products
            .iter()
            .filter(|product| {
                matches!(
                    product.product_kind,
                    ProductKind::DetectionObservation | ProductKind::PhasePick
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        if observations.is_empty() {
            return Some(observations);
        }
        let bytes = super::derived::product_bytes(&observations)
            .ok()
            .map(|size| size.saturating_add(observations.len()));
        if let Some(bytes) = bytes.filter(|size| {
            observations.len() <= self.remaining_products && *size <= self.remaining_product_bytes
        }) {
            self.remaining_products -= observations.len();
            self.remaining_product_bytes -= bytes;
            Some(observations)
        } else {
            // Preserve a complete prefix of admitted station products. A later
            // pick can cite a candidate from the batch the view could not keep.
            self.remaining_products = 0;
            None
        }
    }

    pub(super) fn station(
        &mut self,
        record: Option<&NormalizedWaveformRecord>,
        products: &[ProductEnvelope],
        processing: Option<&Summary>,
        failure: bool,
        finished: bool,
        observed: ClockReading,
    ) {
        let witness = record.and_then(|record| {
            let channel = Channel::from_record(record);
            self.views
                .borrow()
                .health
                .configured_sources
                .contains(&channel.canonical_source)
                .then_some((record, channel))
        });
        if let (Some((record, _)), Some(history)) = (&witness, &self.waveforms)
            && let Err(reason) = history.retain(record)
        {
            tracing::debug!(%reason, "regional station waveform retention refused");
        }
        let retained = if self.retain_products {
            self.retain_observations(products)
        } else {
            Some(Vec::new())
        };
        self.update(observed, |view| {
            let category = if finished && !failure {
                view.health.failure_category.clone()
            } else {
                failure.then(|| "regional_station_processing".to_owned())
            };
            let mut changed = finished || view.health.failure_category != category;
            view.health.failure_category = category;
            if let Some(processing) = processing
                && view.health.processing != *processing
            {
                view.health.processing = processing.clone();
                changed = true;
            }
            match retained {
                Some(observations) if !observations.is_empty() => {
                    let mut products = view.products.to_vec();
                    products.extend(observations);
                    view.health.retained_products = products.len();
                    view.products = products.into();
                    changed = true;
                }
                None => {
                    view.health.discarded_batches = view.health.discarded_batches.saturating_add(1);
                    changed = true;
                }
                Some(_) => {}
            }
            if let Some((_, channel)) = witness {
                let channels = &mut view.health.channels;
                match channels
                    .binary_search_by(|old| old.canonical_source.cmp(&channel.canonical_source))
                {
                    Ok(index) => channels[index] = channel,
                    Err(index) => channels.insert(index, channel),
                }
                changed = true;
            }
            if finished {
                view.health.finished = true;
                view.health.transport_link = LinkState::Lost;
                view.active_transport_session = None;
            }
            changed
        });
    }

    pub(super) fn disconnected(&self, connection: &str, observed: ClockReading) {
        self.transport_state(connection, (LinkState::Lost, None, false), observed);
    }
}
