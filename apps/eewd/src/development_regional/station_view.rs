//! Optional process-local health views of exact regional station routes.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use eew_backend::{
    ClockQuality, LinkState,
    live_station::{
        Summary,
        count_window::{ClosedPrefix, CompletedBatch},
        display_ratio::LiveDisplayRatioTracker,
        monitor::Subscription,
        nowcast::RegionalNowcastReceiver,
        vertical_motion,
        view::{Channel, Health, InputMode, RegionalCountLane, SCHEMA, View},
    },
    site::{arrival::RegionalSiteArrivalsReceiver, policy::current::RegionalDecisionReceiver},
    source::{live::RegionalSourceReceiver, prediction::RegionalPredictionReceiver},
    waveform::LiveWaveformHistory,
};
use eew_core::{Clock, ClockReading, NormalizedWaveformRecord, SeedLinkCaptureEvent};
use eew_ingest::{SeedLinkProtocol, SeedLinkSessionConfig, SeedLinkStationKey};
use eew_protocol::{ProductEnvelope, ProductKind};
use tokio::sync::{oneshot, watch};

type Receiver = watch::Receiver<Arc<View>>;
pub(super) const PROCESSING_FAILURE: &str = "regional_station_processing";
pub(super) type SourceReady = oneshot::Sender<Option<RegionalSourceViews>>;
pub(super) type NowcastReady = oneshot::Sender<Option<RegionalNowcastReceiver>>;
pub(super) type DecisionReady = oneshot::Sender<Option<RegionalDecisionReceiver>>;

pub(super) struct DeliveredRecord<'a> {
    pub record: &'a NormalizedWaveformRecord,
    pub closed_prefix: Option<ClosedPrefix>,
    pub generation: Arc<AtomicU64>,
    pub expected_generation: u64,
}

pub struct RegionalSourceViews {
    pub(super) source: RegionalSourceReceiver,
    pub(super) prediction: Option<RegionalPredictionReceiver>,
    pub(super) sites: Option<RegionalSiteArrivalsReceiver>,
    pub(super) conditional_inspection:
        Option<eew_backend::site::policy::source_inspection::Receiver>,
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
        if let Some(sites) = self.sites {
            service.attach_development_regional_site_arrivals(sites)?;
        }
        if let Some(inspection) = self.conditional_inspection {
            service.attach_development_regional_source_inspection(inspection)?;
        }
        Ok(())
    }
}

pub struct StationViewRequest {
    scope: Scope,
    source_ready: Option<SourceReady>,
    nowcast_ready: Option<NowcastReady>,
    decision_ready: Option<DecisionReady>,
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

/// Carried-over display handles from a cleanly finalized predecessor rolling run.
#[derive(Clone)]
pub(super) struct StationDisplayCarryover {
    pub waveforms: LiveWaveformHistory,
    pub display_ratio: LiveDisplayRatioTracker,
    pub session_id: Option<String>,
    pub channels: Vec<Channel>,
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
                decision_ready: None,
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
                decision_ready: None,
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

    #[must_use]
    pub fn with_regional_decision(
        mut self,
    ) -> (Self, oneshot::Receiver<Option<RegionalDecisionReceiver>>) {
        let (ready, receiver) = oneshot::channel();
        self.decision_ready = Some(ready);
        (self, receiver)
    }

    pub(super) fn take_decision_ready(&mut self) -> Option<DecisionReady> {
        self.decision_ready.take()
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
        carried_display: Option<StationDisplayCarryover>,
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
        let (initial_waveforms, display_ratio, initial_channels, initial_session, initial_support) =
            if let Some(carried) = carried_display {
                let mut channels: Vec<Channel> = carried
                    .channels
                    .into_iter()
                    .filter(|ch| {
                        configured_sources.contains(&ch.canonical_source)
                            && ch.receipt_monotonic <= observed.monotonic
                    })
                    .collect();
                channels.sort_unstable_by(|a, b| a.canonical_source.cmp(&b.canonical_source));
                channels.dedup_by(|a, b| a.canonical_source == b.canonical_source);
                let support = carried.waveforms.support(&configured_sources);
                let session_arc = carried
                    .session_id
                    .filter(|id| !id.is_empty() && id.len() <= 1024)
                    .map(|id| Arc::<str>::from(id.as_str()));
                (
                    Some(carried.waveforms),
                    carried.display_ratio,
                    channels,
                    session_arc,
                    support,
                )
            } else {
                (
                    None,
                    LiveDisplayRatioTracker::new(),
                    Vec::new(),
                    None,
                    Vec::new(),
                )
            };
        let initial_link = if initial_session.is_some() {
            LinkState::Connected
        } else {
            LinkState::Reconnecting
        };
        let initial_ratio = initial_session
            .is_some()
            .then(|| {
                display_ratio
                    .current_at(observed.monotonic)
                    .filter(|ratio| {
                        ratio.updated_monotonic <= observed.monotonic
                            && configured_sources.contains(&ratio.canonical_source)
                    })
            })
            .flatten();
        let health = Health {
            observed,
            schema_version: SCHEMA.to_owned(),
            input_mode: InputMode::DevelopmentProvider,
            processing,
            motion: None,
            nowcast: None,
            source: None,
            channels: initial_channels,
            configured_sources,
            // 15 s covers quiet 6–7 s Steim-2 EarthScope HN packet intervals without
            // blinking stale between normal deliveries, matching TRIPLET_WAIT_NANOS.
            receipt_stale_after_nanos: 15_000_000_000,
            transport_link: initial_link,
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
            active_transport_session: initial_session.clone(),
            count_lane: None,
            vertical_motion: None,
            display_ratio: initial_ratio,
            waveform_support: initial_support,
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
                let waveforms = initial_waveforms.unwrap_or_default();
                let primary = subscriptions.is_empty();
                subscriptions.push(Subscription {
                    station: station.clone(),
                    receiver,
                    waveforms: waveforms.clone(),
                });
                (Some(waveforms), primary)
            }
        };
        let mut transport = Transport::new(routes.0, routes.1);
        if let Some(session_arc) = initial_session
            && let Some(route) = transport.routes.get_mut(routes.0)
        {
            *route = (LinkState::Connected, Some(session_arc));
        }
        Ok(Publisher {
            views: sender,
            transport: Arc::new(Mutex::new(transport)),
            waveforms,
            display_ratio,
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
    display_ratio: LiveDisplayRatioTracker,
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
            !previous.health.finished && Self::revise(previous, observed, change)
        });
    }

    fn revise(
        previous: &mut Arc<View>,
        observed: ClockReading,
        change: impl FnOnce(&mut View) -> bool,
    ) -> bool {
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
    }

    pub(super) fn final_journal_failure(&self, category: &'static str, observed: ClockReading) {
        self.views.send_if_modified(|previous| {
            previous.health.failure_category.is_none()
                && Self::revise(previous, observed, |view| {
                    view.health.failure_category = Some(category.to_owned());
                    view.health.finished = true;
                    view.health.transport_link = LinkState::Lost;
                    view.active_transport_session = None;
                    view.display_ratio = None;
                    true
                })
        });
    }

    /// Captures the station's display handles and active channel witnesses for
    /// seamless handover to the next contiguous rolling run.
    pub(super) fn carryover_display(&self) -> Option<StationDisplayCarryover> {
        let waveforms = self.waveforms.clone()?;
        let current = self.views.borrow();
        let session_id = current
            .active_transport_session
            .as_deref()
            .map(str::to_owned);
        let channels = if let Some(active) = session_id.as_deref() {
            current
                .health
                .channels
                .iter()
                .filter(|ch| ch.transport_session == active)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        Some(StationDisplayCarryover {
            waveforms,
            display_ratio: self.display_ratio.clone(),
            session_id,
            channels,
        })
    }

    /// Explicitly marks this view finished (used when a deferred handover is
    /// aborted by shutdown or failure).
    pub(super) fn mark_finished(
        &self,
        failure_category: Option<&'static str>,
        observed: ClockReading,
    ) {
        self.update(observed, |view| {
            if let Some(category) = failure_category {
                view.health.failure_category = Some(category.to_owned());
            }
            Self::discard_count_window(view);
            view.display_ratio = None;
            view.health.finished = true;
            view.health.transport_link = LinkState::Lost;
            view.active_transport_session = None;
            true
        });
    }

    pub(super) fn enable_count_lane(&self, source: &str, observed: ClockReading) {
        self.update(observed, |view| {
            view.count_lane = Some(RegionalCountLane {
                canonical_source: source.to_owned(),
                last_completed: None,
                latest_closed_prefix: None,
            });
            true
        });
    }

    /// Declares the station's vertical-only lane with its initial snapshot,
    /// so its source never appears mid-session.
    pub(super) fn enable_vertical_motion(&self, lane: vertical_motion::Lane) {
        let observed = self.views.borrow().health.observed;
        self.update(observed, |view| {
            view.vertical_motion = Some(lane);
            true
        });
    }

    /// Replaces the lane snapshot after its windows were journaled.
    pub(super) fn vertical_motion(&self, lane: vertical_motion::Lane) {
        let observed = self.views.borrow().health.observed;
        self.update(observed, |view| {
            if view.vertical_motion.as_ref() == Some(&lane)
                || view
                    .vertical_motion
                    .as_ref()
                    .is_some_and(|current| current.canonical_source != lane.canonical_source)
            {
                return false;
            }
            view.vertical_motion = Some(lane);
            true
        });
    }

    pub(super) fn clear_count_window(&self) {
        let observed = self.views.borrow().health.observed;
        self.update(observed, Self::discard_count_window);
    }

    fn discard_count_window(view: &mut View) -> bool {
        view.count_lane.as_mut().is_some_and(|lane| {
            let completed = lane.last_completed.take().is_some();
            let intake = lane.latest_closed_prefix.take().is_some();
            completed || intake
        })
    }

    pub(super) fn count_window(
        &self,
        window: CompletedBatch,
        generation: &AtomicU64,
        expected_generation: u64,
    ) {
        let observed = self.views.borrow().health.observed;
        self.update(observed, |view| {
            if generation.load(Ordering::Acquire) != expected_generation
                || view.active_transport_session.as_deref()
                    != Some(window.latest.observation.transport_session.as_str())
            {
                return false;
            }
            let Some(lane) = &mut view.count_lane else {
                return false;
            };
            lane.last_completed = Some(window);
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
                    if loss {
                        Self::discard_count_window(view);
                        view.display_ratio = None;
                        self.display_ratio.clear();
                    } else if view.active_transport_session != session {
                        Self::discard_count_window(view);
                        if session.is_some() {
                            if view.display_ratio.is_none() {
                                view.display_ratio = self
                                    .display_ratio
                                    .current_at(observed.monotonic)
                                    .filter(|ratio| {
                                        ratio.updated_monotonic <= observed.monotonic
                                            && view
                                                .health
                                                .configured_sources
                                                .contains(&ratio.canonical_source)
                                    });
                            }
                        } else {
                            view.display_ratio = None;
                        }
                    }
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
                Self::discard_count_window(view);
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
                Self::discard_count_window(view);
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
        delivered: Option<DeliveredRecord<'_>>,
        products: &[ProductEnvelope],
        processing: Option<&Summary>,
        failure_category: Option<&'static str>,
        finished: bool,
        observed: ClockReading,
    ) {
        let witness = delivered.and_then(|input| {
            let channel = Channel::from_record(input.record);
            self.views
                .borrow()
                .health
                .configured_sources
                .contains(&channel.canonical_source)
                .then_some((input, channel))
        });
        let support =
            witness
                .as_ref()
                .zip(self.waveforms.as_ref())
                .and_then(|((input, _), history)| {
                    history.retain(input.record).unwrap_or_else(|reason| {
                        tracing::debug!(%reason, "regional station waveform retention refused");
                        None
                    })
                });
        let display_ratio = witness
            .as_ref()
            .and_then(|(input, _)| self.display_ratio.observe(input.record));
        let retained = if self.retain_products {
            self.retain_observations(products)
        } else {
            Some(Vec::new())
        };
        self.update(observed, |view| {
            let category = if finished && failure_category.is_none() {
                view.health.failure_category.clone()
            } else {
                failure_category.map(str::to_owned)
            };
            let mut changed = finished || view.health.failure_category != category;
            view.health.failure_category = category;
            if let Some(support) = support {
                let channels = &mut view.waveform_support;
                match channels
                    .binary_search_by(|old| old.canonical_source.cmp(&support.canonical_source))
                {
                    Ok(index) => channels[index] = support,
                    Err(index) => channels.insert(index, support),
                }
                changed = true;
            }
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
            if let Some((input, channel)) = witness {
                if let Some(lane) = &mut view.count_lane
                    && lane.canonical_source == channel.canonical_source
                {
                    if lane
                        .last_completed
                        .as_ref()
                        .is_some_and(|batch| !batch.latest.observation.matches_channel(&channel))
                    {
                        lane.last_completed = None;
                    }
                    lane.latest_closed_prefix = input.closed_prefix.filter(|prefix| {
                        input.generation.load(Ordering::Acquire) == input.expected_generation
                            && view.health.transport_link == LinkState::Connected
                            && view.active_transport_session.as_deref()
                                == Some(prefix.transport_session.as_str())
                            && prefix.matches_channel(&channel)
                    });
                }
                let channels = &mut view.health.channels;
                match channels
                    .binary_search_by(|old| old.canonical_source.cmp(&channel.canonical_source))
                {
                    Ok(index) => channels[index] = channel,
                    Err(index) => channels.insert(index, channel),
                }
                changed = true;
            }
            if let Some(ratio) = display_ratio {
                view.display_ratio = Some(ratio);
                changed = true;
            }
            if finished
                || view.health.failure_category.is_some()
                || view.health.processing.failure.is_some()
            {
                changed |= Self::discard_count_window(view);
                if view.display_ratio.take().is_some() {
                    changed = true;
                }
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

#[cfg(test)]
mod tests {
    use super::{LinkState, StationViewRequest, Summary};
    use eew_core::{Clock, SystemClock};
    use eew_ingest::{
        FrameLimits, SeedLinkEndpoint, SeedLinkProtocol, SeedLinkSessionConfig, SeedLinkStationKey,
        SeedLinkStationSubscription, SeedLinkTransportSecurity,
    };
    use std::{sync::Arc, time::Duration};

    #[test]
    fn standby_receipt_scope_changes_only_with_selected_route() -> anyhow::Result<()> {
        let key = SeedLinkStationKey::new("XF", "REG01")?;
        let session = SeedLinkSessionConfig::new(
            SeedLinkEndpoint::new(
                "127.0.0.1".to_owned(),
                18000,
                SeedLinkTransportSecurity::Plaintext,
            )?,
            SeedLinkProtocol::V4,
            vec![SeedLinkStationSubscription::new(
                key.clone(),
                vec!["00_H_H_Z.3D".to_owned()],
            )?],
            Some("authored-station-monitor/1".to_owned()),
            Duration::from_secs(1),
            Duration::from_secs(1),
            FrameLimits::default(),
        )?;
        let processing = Summary {
            configuration_sha256: "0".repeat(64),
            records_consumed: 0,
            frames_consumed: 0,
            frames_available: 0,
            candidates: 0,
            picks: 0,
            continuity_resets: 0,
            failure: None,
            warning_capability: false,
        };
        let observed = SystemClock::new().now()?;
        let (mut request, mut ready) = StationViewRequest::monitor();
        let publisher = request.attach(
            &key,
            &session,
            ("primary", Some("standby")),
            processing,
            observed,
            None,
        )?;
        request.finish()?;
        let subscriptions = ready.try_recv()?;
        let [subscription] = subscriptions.as_slice() else {
            anyhow::bail!("expected one exact station")
        };
        let receiver = &subscription.receiver;
        let connect = |connection: &str, session| {
            publisher.transport_state(
                connection,
                (LinkState::Connected, Some(Arc::from(session)), false),
                observed,
            );
        };
        let lose = |connection: &str| {
            publisher.transport_state(connection, (LinkState::Lost, None, true), observed);
        };
        connect("primary", "primary.session");
        let original = Arc::clone(&receiver.borrow());
        assert_eq!(
            original.active_transport_session.as_deref(),
            Some("primary.session")
        );
        connect("standby", "standby.session");
        assert_eq!(receiver.borrow().version, original.version);

        lose("primary");
        assert_eq!(receiver.borrow().health.transport_link, LinkState::Lost);
        assert_eq!(receiver.borrow().health.known_loss_events, 1);
        assert!(receiver.borrow().active_transport_session.is_none());
        publisher.select("standby", observed);
        let replacement = Arc::clone(&receiver.borrow());
        assert_eq!(replacement.health.transport_link, LinkState::Connected);
        assert_eq!(
            replacement.active_transport_session.as_deref(),
            Some("standby.session")
        );
        assert_eq!(replacement.health.known_loss_events, 1);
        assert!(replacement.health.channels.is_empty());

        connect("primary", "primary.successor");
        lose("primary");
        assert_eq!(receiver.borrow().version, replacement.version);
        lose("standby");
        assert_eq!(receiver.borrow().health.known_loss_events, 2);
        assert!(receiver.borrow().active_transport_session.is_none());
        Ok(())
    }
}
