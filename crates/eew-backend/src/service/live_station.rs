use super::{
    Arc, BackendError, BackendMode, BackendService, Change, ClockRunState, CommandType,
    DELTA_SCHEMA, Delta, Limits, MonotonicTimestamp, Operation, PROTOCOL_VERSION, ProducerIdentity,
    ProductStore, ProtocolTimestamp, Revision, RevisionJournal, identity,
};
use crate::{
    live_station::view::{InputMode, View},
    waveform::{
        CHANNEL_LIMIT, LIVE_WAVEFORM_SUPPORT_PRODUCT_ID, LIVE_WAVEFORM_SUPPORT_SCHEMA,
        LiveWaveformSupport, LiveWaveformSupportChannel, valid_live_waveform_channels,
    },
};
use eew_protocol::ProductEnvelope;
use sha2::{Digest, Sha256};

mod monitor;
mod regional_decision;
mod regional_nowcast;
mod regional_prediction;
mod regional_site_arrivals;
mod regional_source;
mod regional_source_inspection;

pub(super) const QUALIFICATION: &str = "EXPERIMENTAL DEVELOPMENT LIVE SHADOW · HOST CLOCK UNQUALIFIED · NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE · DO NOT USE FOR PROTECTIVE ACTION";

pub(super) struct Source {
    receiver: tokio::sync::watch::Receiver<Arc<View>>,
    pub(super) regional_source: Option<crate::source::live::RegionalSourceReceiver>,
    pub(super) regional_nowcast: Option<crate::live_station::nowcast::RegionalNowcastReceiver>,
    pub(super) regional_decision: Option<crate::site::policy::current::RegionalDecisionReceiver>,
    pub(super) regional_prediction: Option<crate::source::prediction::RegionalPredictionReceiver>,
    pub(super) regional_site_arrivals: Option<crate::site::arrival::RegionalSiteArrivalsReceiver>,
    pub(super) regional_source_inspection: Option<crate::site::policy::source_inspection::Receiver>,
    pub(super) latest: Arc<View>,
    pub(super) waveforms: Option<crate::waveform::LiveWaveformHistory>,
    accepted_version: Option<u64>,
    health_revision: Revision,
    last_feed: Option<crate::FeedHealth>,
    monitor: Option<monitor::Source>,
}

pub(super) fn replay_command(kind: CommandType) -> bool {
    matches!(
        kind,
        CommandType::Play
            | CommandType::Pause
            | CommandType::Step
            | CommandType::Seek
            | CommandType::Reset
            | CommandType::SetRate
            | CommandType::LoadBundledScenario
            | CommandType::OpenVerifiedReplay
            | CommandType::RequestWaveformViewport
    )
}

impl BackendService {
    pub(super) fn live_native_rebuild(
        &self,
    ) -> Result<Option<Vec<(Operation, eew_protocol::ProductEnvelope)>>, BackendError> {
        let Some(source) = self.live_station.as_ref() else {
            return Ok(None);
        };
        let observed = self.publication_clock.now()?;
        let feed = feed(
            &source.latest,
            observed.monotonic,
            source.receiver.has_changed().is_err(),
        );
        let mut batch = native_batch(
            &self.producer,
            &source.latest,
            observed,
            Revision::FIRST,
            Revision::FIRST,
            &feed,
            0,
        )?;
        if let Some(monitor) = &source.monitor {
            batch.extend(monitor.rebuild(&self.producer, observed)?);
        } else if let Some(product) = waveform_support_product(
            &self.producer,
            observed,
            Revision::FIRST,
            source.latest.waveform_support.clone(),
        )? {
            batch.push(product);
        }
        Ok(Some(batch))
    }

    pub(super) fn prepare_live_rebuild(
        &self,
    ) -> Result<Option<(ProductEnvelope, crate::FeedHealth)>, BackendError> {
        if self.live_station.is_none() {
            return Ok(None);
        }
        let feed = self
            .store
            .get(&self.feed.product_id)
            .ok_or_else(|| invalid("rebuilt live feed absent"))?
            .clone();
        let state =
            serde_json::from_value(feed.payload.clone()).map_err(|e| invalid(&e.to_string()))?;
        Ok(Some((feed, state)))
    }

    pub(super) fn finish_live_rebuild(
        &mut self,
        prepared: Option<(ProductEnvelope, crate::FeedHealth)>,
    ) {
        if let (Some(source), Some((feed, state))) = (self.live_station.as_mut(), prepared) {
            self.feed_revision = feed.revision;
            self.feed = feed;
            source.accepted_version = Some(source.latest.version);
            source.health_revision = Revision::FIRST;
            source.last_feed = Some(state);
            if let Some(monitor) = &mut source.monitor {
                monitor.rebuild_committed();
            }
        }
    }
    pub(super) fn live_site_reference_available(&self, view: &View) -> bool {
        view.health.transport_link == crate::LinkState::Connected
            && !view.health.finished
            && view.health.failure_category.is_none()
            && view.health.processing.failure.is_none()
            && self
                .live_station
                .as_ref()
                .is_none_or(|s| s.receiver.has_changed().is_ok())
    }
    pub(super) fn unavailable_live_command(&self, kind: CommandType) -> bool {
        replay_command(kind)
            && (kind != CommandType::RequestWaveformViewport
                || self
                    .live_station
                    .as_ref()
                    .is_none_or(|source| source.waveforms.is_none()))
    }

    /// Attach the concrete, bounded station consumer. The application validates
    /// provider execution separately; this method grants no network authority.
    pub fn attach_development_live_station(
        &mut self,
        receiver: tokio::sync::watch::Receiver<Arc<View>>,
    ) -> Result<(), BackendError> {
        self.attach_live_station(receiver, None, None)
    }

    /// Attach a regional station view and its separately bounded raw history.
    pub fn attach_development_live_station_with_waveforms(
        &mut self,
        receiver: tokio::sync::watch::Receiver<Arc<View>>,
        waveforms: crate::waveform::LiveWaveformHistory,
    ) -> Result<(), BackendError> {
        self.attach_live_station(receiver, Some(waveforms), None)
    }

    /// Attach every exact regional assignment and its independently bounded history.
    pub fn attach_development_regional_station_monitor(
        &mut self,
        subscriptions: Vec<crate::live_station::monitor::Subscription>,
    ) -> Result<(), BackendError> {
        let primary = subscriptions
            .first()
            .ok_or_else(|| invalid("empty regional monitor"))?;
        let receiver = primary.receiver.clone();
        let waveforms = primary.waveforms.clone();
        let monitor = monitor::Source::new(subscriptions)?;
        self.attach_live_station(receiver, Some(waveforms), Some(monitor))
    }

    /// Replaces a regional monitor whose run has ended with its rolling
    /// successor at a fresh stream epoch. The finished run's views and their
    /// source, nowcast and decision attachments go with it; connected clients
    /// receive a new snapshot. On refusal the previous attachment stays.
    pub fn replace_development_regional_station_monitor(
        &mut self,
        subscriptions: Vec<crate::live_station::monitor::Subscription>,
    ) -> Result<(), BackendError> {
        if !self.regional_station_monitor_attached() {
            return Err(invalid("no regional monitor to replace"));
        }
        let previous = self.live_station.take();
        let attached = self.attach_development_regional_station_monitor(subscriptions);
        if attached.is_err() {
            self.live_station = previous;
        }
        attached
    }

    pub(super) fn live_waveform_history(
        &self,
        canonical_source: &str,
    ) -> Result<&crate::waveform::LiveWaveformHistory, String> {
        let source = self
            .live_station
            .as_ref()
            .ok_or("no live station is attached")?;
        if let Some(monitor) = &source.monitor {
            return monitor.waveform_history(canonical_source);
        }
        if !source
            .latest
            .health
            .configured_sources
            .iter()
            .any(|id| id == canonical_source)
        {
            return Err("the live attachment does not carry the requested channel".to_owned());
        }
        source
            .waveforms
            .as_ref()
            .ok_or_else(|| "the live attachment has no waveform history".to_owned())
    }

    fn attach_live_station(
        &mut self,
        receiver: tokio::sync::watch::Receiver<Arc<View>>,
        waveforms: Option<crate::waveform::LiveWaveformHistory>,
        mut monitor: Option<monitor::Source>,
    ) -> Result<(), BackendError> {
        if self.live_station.is_some()
            || self.session.is_some()
            || self.lifecycle.is_some()
            || self.decisions.is_some()
            || self.reconstruction_file.is_some()
        {
            return Err(invalid(
                "live station attachment conflicts with an existing authority",
            ));
        }
        let latest = Arc::clone(&receiver.borrow());
        let closed = receiver.has_changed().is_err();
        validate(&latest, 0)?;
        let ntp_snapshot = self.ntp_clock.as_deref().map(eew_core::NtpClock::snapshot);
        let monitor_cut = monitor
            .as_ref()
            .map(|source| source.read((&latest, closed), ntp_snapshot))
            .transpose()?
            .flatten();
        let observed = self.publication_clock.now()?;
        if observed.monotonic < latest.health.observed.monotonic {
            return Err(invalid("live consumer and backend clock epochs disagree"));
        }
        let now = ProtocolTimestamp::from_utc(observed.utc.utc());
        let feed = feed(&latest, observed.monotonic, closed);
        let next_feed = self
            .feed_revision
            .next()
            .ok_or(BackendError::StreamEpochExhausted)?;
        let mut initial = native_batch(
            &self.producer,
            &latest,
            observed,
            Revision::FIRST,
            next_feed,
            &feed,
            0,
        )?;
        if let (Some(monitor), Some(cut)) = (&mut monitor, monitor_cut) {
            initial.extend(monitor.publish(&cut, &self.producer, observed)?);
            monitor.commit(cut);
        } else if let Some(product) = waveform_support_product(
            &self.producer,
            observed,
            Revision::FIRST,
            latest.waveform_support.clone(),
        )? {
            initial.push(product);
        }
        initial.extend(self.site_projection()?);
        let generation = self
            .stream_generation
            .checked_add(1)
            .ok_or(BackendError::StreamEpochExhausted)?;
        let epoch = identity(&format!("{}.{}", self.stream_epoch_prefix, generation))?;
        let mut store = ProductStore::new(RevisionJournal::new(
            self.service_instance_id.clone(),
            epoch.clone(),
            self.limits.journal_capacity as usize,
        )?);
        for (operation, envelope) in &initial {
            store.apply(*operation, envelope.clone())?;
        }
        let site_budget =
            usize::try_from(self.limits.maximum_message_bytes).unwrap_or(usize::MAX) / 4;
        for product in self.nominal_site_arrivals_from(
            &store,
            Some(&latest),
            feed.link_state == crate::LinkState::Connected,
            site_budget,
            (self.limits.maximum_snapshot_products as usize).saturating_sub(store.products().len()),
        )? {
            store.apply(Operation::Upsert, product.clone())?;
            initial.push((Operation::Upsert, product));
        }
        bounds(&store, &initial, self.limits)?;
        let feed_envelope = initial[1].1.clone();
        self.mode = BackendMode::LiveShadow;
        self.archive_baseline.clear();
        self.archive_detections = std::sync::Arc::from(Vec::new());
        self.detection_summary = None;
        self.live_station = Some(Source {
            receiver,
            regional_source: None,
            regional_nowcast: None,
            regional_decision: None,
            regional_prediction: None,
            regional_site_arrivals: None,
            regional_source_inspection: None,
            latest: Arc::clone(&latest),
            waveforms,
            accepted_version: Some(latest.version),
            health_revision: Revision::FIRST,
            last_feed: Some(feed),
            monitor,
        });
        self.origin = now;
        self.store = store;
        self.stream_generation = generation;
        self.site_policy_epoch = epoch.as_str().to_owned();
        self.stream_epoch = epoch;
        self.feed = feed_envelope;
        self.feed_revision = next_feed;
        self.completed.clear();
        self.position_ns = 0;
        self.run_state = ClockRunState::Paused;
        self.pending_resnapshot = true;
        Ok(())
    }

    pub(super) fn regional_station_monitor_attached(&self) -> bool {
        self.live_station
            .as_ref()
            .is_some_and(|source| source.monitor.is_some())
    }

    pub fn development_live_station_attached(&self) -> bool {
        self.live_station.is_some()
    }

    pub(super) fn regional_count_windows_configured(&self) -> bool {
        self.live_station
            .as_ref()
            .and_then(|attachment| attachment.monitor.as_ref())
            .is_some_and(monitor::Source::has_count_lanes)
    }

    pub fn poll_development_live_station(&mut self) -> Result<Option<Delta>, BackendError> {
        let Some(source) = self.live_station.as_ref() else {
            return Ok(None);
        };
        let latest = Arc::clone(&source.receiver.borrow());
        let closed = source.receiver.has_changed().is_err();
        validate_progress(&latest, &source.latest)?;
        let ntp_snapshot = self.ntp_clock.as_deref().map(eew_core::NtpClock::snapshot);
        let monitor = source
            .monitor
            .as_ref()
            .map(|source| source.read((&latest, closed), ntp_snapshot))
            .transpose()?
            .flatten();
        let observed = self.publication_clock.now()?;
        if observed.monotonic < latest.health.observed.monotonic {
            return Err(invalid("live consumer and backend clock epochs disagree"));
        }
        let feed = feed(&latest, observed.monotonic, closed);
        if source.accepted_version == Some(latest.version)
            && source.last_feed.as_ref() == Some(&feed)
            && monitor.is_none()
            && !crate::site::arrival::due(&self.store, observed.monotonic)
        {
            return Ok(None);
        }
        let revision = if source.accepted_version.is_none() {
            Revision::FIRST
        } else {
            source
                .health_revision
                .next()
                .ok_or(BackendError::StreamEpochExhausted)?
        };
        let now = ProtocolTimestamp::from_utc(observed.utc.utc());
        let next_feed = self
            .feed_revision
            .next()
            .ok_or(BackendError::StreamEpochExhausted)?;
        let mut batch = native_batch(
            &self.producer,
            &latest,
            observed,
            revision,
            next_feed,
            &feed,
            source.latest.products.len(),
        )?;
        let feed_envelope = batch[1].1.clone();
        if let (Some(source), Some(cut)) = (&source.monitor, &monitor) {
            batch.extend(source.publish(cut, &self.producer, observed)?);
        } else if source.monitor.is_none()
            && let Some(product) = waveform_support_product(
                &self.producer,
                observed,
                revision,
                latest.waveform_support.clone(),
            )?
        {
            batch.push(product);
        }
        // Validate the whole candidate before touching current state.
        let mut candidate = ProductStore::with_initial_products(
            RevisionJournal::new(
                self.service_instance_id.clone(),
                self.stream_epoch.clone(),
                self.limits.journal_capacity as usize,
            )?,
            self.store.products().into_iter().cloned().collect(),
        )?;
        for (operation, product) in &batch {
            candidate.apply(*operation, product.clone())?;
        }
        let used = batch.iter().try_fold(8192_usize, |sum, (_, p)| {
            serde_json::to_vec(p)
                .map(|b| sum.saturating_add(b.len() + 1))
                .map_err(|e| invalid(&e.to_string()))
        })?;
        let budget = usize::try_from(self.limits.maximum_message_bytes)
            .unwrap_or(usize::MAX)
            .saturating_sub(used)
            .min(usize::try_from(self.limits.maximum_message_bytes).unwrap_or(usize::MAX) / 4);
        let capacity = (self.limits.maximum_delta_changes as usize)
            .saturating_sub(batch.len())
            .min(
                (self.limits.maximum_snapshot_products as usize)
                    .saturating_sub(candidate.products().len()),
            );
        for product in self.nominal_site_arrivals_from(
            &candidate,
            Some(&latest),
            feed.link_state == crate::LinkState::Connected,
            budget,
            capacity,
        )? {
            candidate.apply(Operation::Upsert, product.clone())?;
            batch.push((Operation::Upsert, product));
        }
        bounds(&candidate, &batch, self.limits)?;
        let previous_sequence = self.store.sequence();
        let mut changes = Vec::new();
        for (operation, product) in batch {
            if let eew_protocol::store::Applied::Recorded(_) =
                self.store.apply(operation, product.clone())?
            {
                changes.push(Change { operation, product });
            }
        }
        self.origin = now;
        if let Some(source) = self.live_station.as_mut() {
            source.latest = Arc::clone(&latest);
        }
        self.feed = feed_envelope;
        self.feed_revision = next_feed;
        if let Some(source) = self.live_station.as_mut() {
            source.accepted_version = Some(latest.version);
            source.health_revision = revision;
            source.last_feed = Some(feed);
            if let (Some(source), Some(cut)) = (&mut source.monitor, monitor) {
                source.commit(cut);
            }
        }
        Ok(Some(Delta {
            schema_version: DELTA_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: self.next_message_id("delta"),
            generated_utc: now,
            backend_publication: None,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            previous_sequence,
            sequence: self.store.sequence(),
            clock: self.clock(),
            coalesced: false,
            coalesced_from_sequence: None,
            changes,
        }))
    }
}

fn native_batch(
    producer: &ProducerIdentity,
    view: &View,
    observed: eew_core::ClockReading,
    revision: Revision,
    feed_revision: Revision,
    feed: &crate::FeedHealth,
    accepted_native: usize,
) -> Result<Vec<(Operation, eew_protocol::ProductEnvelope)>, BackendError> {
    let now = ProtocolTimestamp::from_utc(observed.utc.utc());
    let mut health = view.health.clone();
    health.observed = observed;
    let envelope = crate::scenario::envelope(
        producer,
        now,
        crate::live_station::view::PRODUCT_ID,
        eew_protocol::ProductKind::StationState,
        &view.health.schema_version,
        revision,
        eew_protocol::Lifecycle::Active,
        Vec::new(),
        serde_json::to_value(health).map_err(|e| invalid(&e.to_string()))?,
    )?;
    let mut batch = vec![
        (Operation::Upsert, envelope),
        (
            Operation::Upsert,
            crate::scenario::feed_envelope(producer, now, feed_revision, feed)?,
        ),
    ];
    batch.extend(
        view.products
            .iter()
            .skip(accepted_native)
            .cloned()
            .map(|p| (crate::live_station::native_operation(&p), p)),
    );
    Ok(batch)
}

fn waveform_support_product(
    producer: &ProducerIdentity,
    observed: eew_core::ClockReading,
    revision: Revision,
    mut channels: Vec<LiveWaveformSupportChannel>,
) -> Result<Option<(Operation, ProductEnvelope)>, BackendError> {
    if channels.is_empty() {
        return Ok(None);
    }
    channels.sort_unstable_by(|a, b| a.canonical_source.cmp(&b.canonical_source));
    let support = LiveWaveformSupport {
        schema_version: LIVE_WAVEFORM_SUPPORT_SCHEMA.to_owned(),
        channels,
    };
    if !support.valid() {
        return Err(invalid("invalid live waveform support"));
    }
    let envelope = crate::scenario::envelope(
        producer,
        ProtocolTimestamp::from_utc(observed.utc.utc()),
        LIVE_WAVEFORM_SUPPORT_PRODUCT_ID,
        eew_protocol::ProductKind::StationState,
        LIVE_WAVEFORM_SUPPORT_SCHEMA,
        revision,
        eew_protocol::Lifecycle::Active,
        Vec::new(),
        serde_json::to_value(support).map_err(|e| invalid(&e.to_string()))?,
    )?;
    Ok(Some((Operation::Upsert, envelope)))
}

fn bounds(
    store: &ProductStore,
    batch: &[(Operation, eew_protocol::ProductEnvelope)],
    limits: Limits,
) -> Result<(), BackendError> {
    let products = store.products();
    let message_limit = usize::try_from(limits.maximum_message_bytes).unwrap_or(usize::MAX);
    if batch.len() > limits.maximum_delta_changes as usize
        || products.len() > limits.maximum_snapshot_products as usize
        || serde_json::to_vec(batch)
            .map_err(|e| invalid(&e.to_string()))?
            .len()
            .saturating_add(8192)
            > message_limit
        || serde_json::to_vec(&products)
            .map_err(|e| invalid(&e.to_string()))?
            .len()
            .saturating_add(8192)
            > message_limit
    {
        return Err(invalid("live native batch exceeds publication limits"));
    }
    Ok(())
}

fn validate_progress(latest: &Arc<View>, previous: &Arc<View>) -> Result<(), BackendError> {
    if !Arc::ptr_eq(latest, previous) {
        if latest.version < previous.version {
            return Err(invalid("live view version moved backwards"));
        }
        if !latest.products.starts_with(&previous.products)
            || (latest.version == previous.version
                && (latest.health != previous.health
                    || latest.products != previous.products
                    || latest.active_transport_session != previous.active_transport_session
                    || latest.count_lane != previous.count_lane
                    || latest.vertical_motion != previous.vertical_motion))
        {
            return Err(invalid("live view rewrote retained state"));
        }
        if latest.health.input_mode != previous.health.input_mode
            || latest
                .count_lane
                .as_ref()
                .map(|lane| &lane.canonical_source)
                != previous
                    .count_lane
                    .as_ref()
                    .map(|lane| &lane.canonical_source)
            || latest
                .vertical_motion
                .as_ref()
                .map(|lane| &lane.canonical_source)
                != previous
                    .vertical_motion
                    .as_ref()
                    .map(|lane| &lane.canonical_source)
            || latest.health.configured_sources != previous.health.configured_sources
            || latest.health.receipt_stale_after_nanos != previous.health.receipt_stale_after_nanos
            || latest.health.processing.configuration_sha256
                != previous.health.processing.configuration_sha256
            || latest
                .health
                .motion
                .as_ref()
                .map(|m| &m.configuration_sha256)
                != previous
                    .health
                    .motion
                    .as_ref()
                    .map(|m| &m.configuration_sha256)
            || latest.health.observed.monotonic < previous.health.observed.monotonic
            || latest.health.nowcast.as_ref().map(|n| {
                (
                    &n.configuration_sha256,
                    &n.original_config_sha256,
                    &n.config,
                )
            }) != previous.health.nowcast.as_ref().map(|n| {
                (
                    &n.configuration_sha256,
                    &n.original_config_sha256,
                    &n.config,
                )
            })
            || latest.health.source.as_ref().map(|s| {
                (
                    &s.configuration_sha256,
                    &s.original_config_sha256,
                    &s.config,
                )
            }) != previous.health.source.as_ref().map(|s| {
                (
                    &s.configuration_sha256,
                    &s.original_config_sha256,
                    &s.config,
                )
            })
        {
            return Err(invalid("live view changed its authority or clock epoch"));
        }
        validate(latest, previous.products.len())?;
    }
    Ok(())
}

fn validate(view: &View, accepted: usize) -> Result<(), BackendError> {
    view.health.validate()?;
    if view.waveform_support.len() > CHANNEL_LIMIT
        || !valid_live_waveform_channels(&view.waveform_support)
        || view.waveform_support.iter().any(|channel| {
            !view
                .health
                .configured_sources
                .contains(&channel.canonical_source)
        })
    {
        return Err(invalid(
            "live waveform support differs from its attachment scope",
        ));
    }
    if (view.health.transport_link == crate::LinkState::Connected)
        != view.active_transport_session.is_some()
        || view
            .active_transport_session
            .as_ref()
            .is_some_and(|session| session.is_empty() || session.len() > 1024)
    {
        return Err(invalid("invalid active live transport session"));
    }
    if view.count_lane.as_ref().is_some_and(|lane| {
        !crate::live_station::vertical_counts::is_registered_source(&lane.canonical_source)
            || !view
                .health
                .configured_sources
                .contains(&lane.canonical_source)
            || lane
                .last_completed
                .as_ref()
                .is_some_and(|window| !window.valid())
    }) {
        return Err(invalid("invalid live count-detector lane"));
    }
    if view.vertical_motion.as_ref().is_some_and(|lane| {
        !lane.valid()
            || !view
                .health
                .configured_sources
                .contains(&lane.canonical_source)
    }) {
        return Err(invalid("invalid live vertical-only motion lane"));
    }
    if view.products.len() != view.health.retained_products {
        return Err(invalid("live native product count mismatch"));
    }
    let originals: std::collections::BTreeMap<_, _> = view
        .products
        .iter()
        .filter(|p| {
            p.product_kind == eew_protocol::ProductKind::StationGroundMotion
                && p.lifecycle == eew_protocol::Lifecycle::Active
        })
        .map(|p| ((p.product_id.as_str(), p.revision.get()), p))
        .collect();
    for product in view.products.iter().skip(accepted) {
        product.validate().map_err(|e| invalid(&e.to_string()))?;
        if !matches!(
            product.product_kind,
            eew_protocol::ProductKind::DetectionObservation
                | eew_protocol::ProductKind::PhasePick
                | eew_protocol::ProductKind::StationGroundMotion
                | eew_protocol::ProductKind::GroundMotionGrid
                | eew_protocol::ProductKind::EventHypothesis
                | eew_protocol::ProductKind::SourceRevision
                | eew_protocol::ProductKind::ArrivalField
        ) || (product.product_kind != eew_protocol::ProductKind::SourceRevision
            && (product.payload["warning_capability"] != false
                || product.payload["experimental"] != true))
            || product.producer.configuration_sha256.to_hex()
                != if matches!(
                    product.product_kind,
                    eew_protocol::ProductKind::EventHypothesis
                        | eew_protocol::ProductKind::SourceRevision
                        | eew_protocol::ProductKind::ArrivalField
                ) {
                    view.health
                        .source
                        .as_ref()
                        .ok_or_else(|| invalid("source product without enabled consumer"))?
                        .configuration_sha256
                        .clone()
                } else if product.product_kind == eew_protocol::ProductKind::GroundMotionGrid {
                    view.health
                        .nowcast
                        .as_ref()
                        .ok_or_else(|| invalid("direct grid without enabled consumer"))?
                        .configuration_sha256
                        .clone()
                } else if product.product_kind == eew_protocol::ProductKind::StationGroundMotion {
                    view.health
                        .motion
                        .as_ref()
                        .ok_or_else(|| invalid("motion product without enabled consumer"))?
                        .configuration_sha256
                        .clone()
                } else {
                    view.health.processing.configuration_sha256.clone()
                }
        {
            return Err(invalid("live native product authority mismatch"));
        }
        match product.product_kind {
            eew_protocol::ProductKind::EventHypothesis
            | eew_protocol::ProductKind::SourceRevision
            | eew_protocol::ProductKind::ArrivalField => {
                validate_source(product, view)?;
            }
            eew_protocol::ProductKind::DetectionObservation => {
                let candidate: eew_products::detection::DetectionCandidate =
                    serde_json::from_value(product.payload.clone())
                        .map_err(|e| invalid(&e.to_string()))?;
                candidate.validate().map_err(|e| invalid(&e.to_string()))?;
                if candidate.schema_version != eew_products::detection::DETECTION_CANDIDATE_SCHEMA
                    || product.payload_schema_version != candidate.schema_version
                    || eew_station::envelope::candidate_product_id(&candidate)
                        != product.product_id.as_str()
                    || candidate.detector.threshold_basis
                        != Some(eew_products::detection::ThresholdBasis::Unselected)
                {
                    return Err(invalid("live candidate identity or threshold mismatch"));
                }
            }
            eew_protocol::ProductKind::PhasePick => {
                let pick: eew_products::phase_pick::PhasePick =
                    serde_json::from_value(product.payload.clone())
                        .map_err(|e| invalid(&e.to_string()))?;
                pick.validate().map_err(|e| invalid(&e.to_string()))?;
                if pick.schema_version != eew_products::phase_pick::PHASE_PICK_SCHEMA
                    || product.payload_schema_version != pick.schema_version
                    || eew_station::envelope::pick_product_id(&pick) != product.product_id.as_str()
                    || pick.picker.threshold_basis
                        != Some(eew_products::detection::ThresholdBasis::Unselected)
                {
                    return Err(invalid("live pick identity or threshold mismatch"));
                }
            }
            eew_protocol::ProductKind::StationGroundMotion => {
                let motion: eew_products::ground_motion_v2::StationMotionObservation =
                    serde_json::from_value(product.payload.clone())
                        .map_err(|e| invalid(&e.to_string()))?;
                motion.validate().map_err(|e| invalid(&e.to_string()))?;
                if product.payload_schema_version
                    != eew_products::ground_motion_v2::STATION_MOTION_SCHEMA
                    || motion.observation_id != product.product_id.as_str()
                    || motion.pipeline_configuration_sha256
                        != view.health.processing.configuration_sha256
                {
                    return Err(invalid("live motion identity or pipeline mismatch"));
                }
            }
            eew_protocol::ProductKind::GroundMotionGrid => {
                let frame: eew_products::direct_motion::DirectMotionNowcast =
                    serde_json::from_value(product.payload.clone())
                        .map_err(|e| invalid(&e.to_string()))?;
                frame.validate().map_err(|e| invalid(&e.to_string()))?;
                let config = view
                    .health
                    .nowcast
                    .as_ref()
                    .ok_or_else(|| invalid("missing direct config"))?;
                let timing = frame
                    .live_timing
                    .as_ref()
                    .ok_or_else(|| invalid("missing direct live clocks"))?;
                let revision = if product.lifecycle == eew_protocol::Lifecycle::Expired {
                    frame.revision.checked_add(1)
                } else {
                    Some(frame.revision)
                };
                if product.payload_schema_version != eew_products::direct_motion::LIVE_SCHEMA
                    || frame.schema_version != product.payload_schema_version
                    || frame.product_id != product.product_id.as_str()
                    || revision != Some(product.revision.get())
                    || frame.config != config.config
                    || frame.configuration_sha256 != config.configuration_sha256
                    || timing.completed_monotonic > view.health.observed.monotonic
                    || (product.lifecycle == eew_protocol::Lifecycle::Active
                        && (frame.available_at_unix_nanos != product.created_utc.unix_nanos()
                            || Some(frame.expiry_unix_nanos)
                                != product.expiry_utc.map(|t| t.unix_nanos())))
                {
                    return Err(invalid("direct grid identity, config or clock mismatch"));
                }
                for input in &frame.inputs {
                    let original = originals
                        .get(&(input.motion.observation_id.as_str(), input.revision))
                        .ok_or_else(|| invalid("original direct input missing"))?;
                    let motion: eew_products::ground_motion_v2::StationMotionObservation =
                        serde_json::from_value(original.payload.clone())
                            .map_err(|e| invalid(&e.to_string()))?;
                    let completed: eew_core::ClockReading = serde_json::from_value(
                        original.payload["motion_processing_completed"].clone(),
                    )
                    .map_err(|e| invalid(&e.to_string()))?;
                    let input_deadline = completed
                        .monotonic
                        .nanos()
                        .checked_add(30_000_000_000)
                        .ok_or_else(|| invalid("input deadline overflow"))?;
                    if motion != input.motion
                        || input.payload_sha256
                            != format!(
                                "{:x}",
                                Sha256::digest(
                                    serde_json::to_vec(&original.payload)
                                        .map_err(|e| invalid(&e.to_string()))?
                                )
                            )
                        || Some(input.expiry_unix_nanos)
                            != original.expiry_utc.map(|t| t.unix_nanos())
                        || completed.monotonic > timing.evaluation_monotonic
                        || timing.expiry_monotonic.nanos() > input_deadline
                    {
                        return Err(invalid("direct input original body or lease mismatch"));
                    }
                }
            }
            _ => return Err(invalid("unsupported live native product")),
        }
    }
    Ok(())
}

fn feed(view: &View, now: MonotonicTimestamp, closed: bool) -> crate::FeedHealth {
    let health = &view.health;
    let link_state = if health.finished
        || closed
        || health.failure_category.is_some()
        || health.processing.failure.is_some()
    {
        crate::LinkState::Lost
    } else {
        health.transport_link
    };
    let delivering = if link_state == crate::LinkState::Connected {
        u32::try_from(
            health
                .channels
                .iter()
                .filter(|c| {
                    view.active_transport_session.as_deref() == Some(c.transport_session.as_str())
                        && now
                            .nanos()
                            .checked_sub(c.receipt_monotonic.nanos())
                            .is_some_and(|age| age <= health.receipt_stale_after_nanos)
                })
                .count(),
        )
        .unwrap_or(u32::MAX)
    } else {
        0
    };
    let named = u32::try_from(health.configured_sources.len()).unwrap_or(u32::MAX);
    crate::FeedHealth {
        schema_version: crate::FEED_HEALTH_SCHEMA.to_owned(),
        feed_id: "development.station".to_owned(),
        link_state,
        source_kind: match health.input_mode {
            InputMode::DevelopmentProvider => crate::SourceKind::LiveStream,
            InputMode::InjectedFixture => crate::SourceKind::BundledFixture,
        },
        newest_data_utc: health
            .channels
            .iter()
            .map(|c| c.sample_end_utc)
            .max()
            .and_then(|t| ProtocolTimestamp::from_utc(t).render().ok()),
        newest_product_utc: None,
        clock_quality: crate::ClockQuality::HostUnqualified,
        latency_basis: crate::LatencyBasis::Unavailable,
        latency: crate::LatencyDecomposition::default(),
        stations: crate::StationCensus {
            named,
            delivering,
            degraded: delivering,
            silent: named.saturating_sub(delivering),
        },
        warning_capability: false,
    }
}

fn invalid(reason: &str) -> BackendError {
    BackendError::DevelopmentStation {
        reason: reason.to_owned(),
    }
}

fn validate_source(
    product: &eew_protocol::ProductEnvelope,
    view: &View,
) -> Result<(), BackendError> {
    use eew_products::source_v2::{LiveSourceTiming, SourceRevisionV2};
    use eew_protocol::{Lifecycle, ProductKind};
    let config = &view
        .health
        .source
        .as_ref()
        .ok_or_else(|| invalid("missing source configuration"))?
        .config
        .source;
    if product.producer.component != "eew-backend/live-system-source" {
        return Err(invalid("live source producer mismatch"));
    }
    let timing: LiveSourceTiming = serde_json::from_value(product.payload["live_timing"].clone())
        .map_err(|_| invalid("source clocks missing"))?;
    timing
        .validate()
        .map_err(|_| invalid("invalid source clock boundary"))?;
    if timing.published_monotonic > view.health.observed.monotonic {
        return Err(invalid("source publication is in the future"));
    }
    let retained_body = product.lifecycle == Lifecycle::Expired
        && view.products.iter().any(|old| {
            old.product_id == product.product_id
                && old.lifecycle == Lifecycle::Active
                && old.revision.next() == Some(product.revision)
                && old.payload == product.payload
        });
    if !retained_body {
        let remaining =
            i64::try_from(timing.expiry_monotonic.nanos() - timing.published_monotonic.nanos())
                .map_err(|_| invalid("source lease overflow"))?;
        if product.created_utc.utc() != timing.published_utc
            || product.expiry_utc.map(|t| t.unix_nanos())
                != timing.published_utc.unix_nanos().checked_add(remaining)
        {
            return Err(invalid("source original publication/expiry mismatch"));
        }
    }
    match product.product_kind {
        ProductKind::EventHypothesis => {
            if product.payload_schema_version != "eew.product.event-hypothesis/1"
                || product.payload["probability"] != serde_json::Value::Null
            {
                return Err(invalid("source hypothesis schema or probability mismatch"));
            }
            let hypothesis: eew_products::source::EventHypothesis =
                serde_json::from_value(product.payload.clone())
                    .map_err(|_| invalid("source hypothesis body invalid"))?;
            if format!("{}.hypothesis", hypothesis.hypothesis_id) != product.product_id.as_str()
                || product.payload["observation_basis"] != "unselected_system_phase_pick"
            {
                return Err(invalid("source hypothesis identity/basis mismatch"));
            }
            let inputs = product.payload["input_provenance"]
                .as_array()
                .ok_or_else(|| invalid("source original inputs absent"))?;
            let mut assigned = Vec::new();
            let mut stations = std::collections::BTreeSet::new();
            for input in inputs {
                let pick_id = input["pick_product_id"]
                    .as_str()
                    .ok_or_else(|| invalid("source pick identity missing"))?;
                let candidate_id = input["candidate_product_id"]
                    .as_str()
                    .ok_or_else(|| invalid("source candidate identity missing"))?;
                let pick = view
                    .products
                    .iter()
                    .find(|p| {
                        p.product_id.as_str() == pick_id && p.product_kind == ProductKind::PhasePick
                    })
                    .ok_or_else(|| invalid("source original native pick absent"))?;
                let candidate = view
                    .products
                    .iter()
                    .find(|p| {
                        p.product_id.as_str() == candidate_id
                            && p.product_kind == ProductKind::DetectionObservation
                    })
                    .ok_or_else(|| invalid("source original native candidate absent"))?;
                let hash = |p: &eew_protocol::ProductEnvelope| -> Result<String, BackendError> {
                    use sha2::{Digest, Sha256};
                    Ok(format!(
                        "{:x}",
                        Sha256::digest(
                            serde_json::to_vec(p)
                                .map_err(|_| invalid("native input hash encoding"))?
                        )
                    ))
                };
                let native_pick: eew_products::phase_pick::PhasePick =
                    serde_json::from_value(pick.payload.clone())
                        .map_err(|_| invalid("native pick body"))?;
                let native_candidate: eew_products::detection::DetectionCandidate =
                    serde_json::from_value(candidate.payload.clone())
                        .map_err(|_| invalid("native candidate body"))?;
                if input["original_pick"] != pick.payload {
                    return Err(invalid("source original pick payload mismatch"));
                }
                if input["original_candidate"] != candidate.payload {
                    return Err(invalid("source original candidate payload mismatch"));
                }
                if input["pick_product_sha256"] != hash(pick)? {
                    return Err(invalid("source original pick envelope hash mismatch"));
                }
                if input["candidate_product_sha256"] != hash(candidate)? {
                    return Err(invalid("source original candidate envelope hash mismatch"));
                }
                if native_pick.candidate_id != native_candidate.candidate_id {
                    return Err(invalid("source pick/candidate association mismatch"));
                }
                let available = native_pick
                    .timing
                    .as_ref()
                    .ok_or_else(|| invalid("source original pick availability absent"))?
                    .station_processing
                    .adapter_compute
                    .completed_at;
                if available > timing.fitting_started_monotonic {
                    return Err(invalid("source pick available after fitting start"));
                }
                let assumed = input["phase_assumed"]
                    .as_bool()
                    .ok_or_else(|| invalid("source phase assumption absent"))?;
                let family = native_pick.family;
                let policy = view
                    .health
                    .source
                    .as_ref()
                    .ok_or_else(|| invalid("source configuration"))?
                    .config
                    .indeterminate_phase;
                let expected = match family {
                    eew_products::phase_pick::PhaseFamily::P if !assumed => {
                        eew_products::arrival::Phase::P
                    }
                    eew_products::phase_pick::PhaseFamily::S if !assumed => {
                        eew_products::arrival::Phase::S
                    }
                    eew_products::phase_pick::PhaseFamily::Indeterminate
                        if assumed
                            && policy == crate::source::IndeterminatePhasePolicy::AssumeP =>
                    {
                        eew_products::arrival::Phase::P
                    }
                    _ => return Err(invalid("source phase reassessment or hidden assumption")),
                };
                if input["phase_used"]
                    != serde_json::to_value(expected).map_err(|_| invalid("phase encoding"))?
                    || input["original_phase_assessment"]
                        != serde_json::to_value(family).map_err(|_| invalid("phase encoding"))?
                {
                    return Err(invalid("source original phase basis mismatch"));
                }
                assigned.push(native_pick.pick_id);
                stations.insert((
                    native_candidate.stream.network,
                    native_candidate.stream.station,
                ));
            }
            if assigned != hypothesis.assigned_pick_ids
                || stations.len() < config.fitting.minimum_stations
                || product.payload["distinct_stations"].as_u64() != Some(stations.len() as u64)
            {
                return Err(invalid("source original distinct-station support mismatch"));
            }
        }
        ProductKind::SourceRevision => {
            let source: SourceRevisionV2 = serde_json::from_value(product.payload.clone())
                .map_err(|_| invalid("live source body invalid"))?;
            source
                .validate()
                .map_err(|_| invalid("live source clock/body invalid"))?;
            if product.payload_schema_version != SourceRevisionV2::LIVE_SCHEMA
                || source.schema_version != product.payload_schema_version
                || source.product_id != product.product_id.as_str()
                || u64::from(source.revision) + u64::from(retained_body) != product.revision.get()
                || source.horizontal_uncertainty_km.is_some()
                || source.depth_uncertainty_km.is_some()
                || source.origin_time.earliest_s.is_some()
                || source.origin_time.latest_s.is_some()
                || source.magnitude != eew_products::source::MagnitudeEstimate::Unavailable
            {
                return Err(invalid("live source identity or invented qualification"));
            }
            let hypothesis_id = source
                .product_id
                .strip_suffix(".source")
                .ok_or_else(|| invalid("source identity"))?
                .to_owned()
                + ".hypothesis";
            let hypothesis = view
                .products
                .iter()
                .find(|p| {
                    p.product_id.as_str() == hypothesis_id
                        && p.revision.get() == u64::from(source.revision)
                })
                .ok_or_else(|| invalid("source original hypothesis missing"))?;
            if hypothesis.payload["assigned_pick_ids"]
                != serde_json::to_value(&source.input_observation_ids)
                    .map_err(|_| invalid("source input encoding"))?
            {
                return Err(invalid("source assigned input mismatch"));
            }
        }
        ProductKind::ArrivalField => {
            let field: eew_products::arrival::ArrivalField =
                serde_json::from_value(product.payload.clone())
                    .map_err(|_| invalid("arrival body invalid"))?;
            field
                .validate()
                .map_err(|_| invalid("arrival values invalid"))?;
            if product.payload_schema_version != "eew.product.arrival-field/1"
                || field.product_id != product.product_id.as_str()
            {
                return Err(invalid("arrival identity/schema mismatch"));
            }
            let (id, revision) = field
                .source_revision_id
                .rsplit_once(':')
                .ok_or_else(|| invalid("arrival parent identity"))?;
            let revision: u64 = revision
                .parse()
                .map_err(|_| invalid("arrival parent revision"))?;
            let original = view
                .products
                .iter()
                .find(|p| {
                    p.product_id.as_str() == id
                        && p.revision.get() == revision
                        && p.lifecycle == Lifecycle::Active
                })
                .ok_or_else(|| invalid("arrival original source absent"))?;
            let source: SourceRevisionV2 = serde_json::from_value(original.payload.clone())
                .map_err(|_| invalid("arrival source body"))?;
            let point = source
                .geometry
                .hypocenter()
                .ok_or_else(|| invalid("arrival tentative source"))?;
            let expected = eew_products::arrival::point_source_arrival_field(
                eew_products::arrival::ArrivalFieldRequest {
                    product_id: field.product_id.clone(),
                    source_revision_id: field.source_revision_id.clone(),
                    phase: field.phase,
                    origin_time_s: source.origin_time.nominal_s,
                    model: &config.fitting.model,
                    grid: &config.fitting.grid,
                    evidence_class: source.evidence_class.clone(),
                },
                point,
            )
            .map_err(|_| invalid("arrival reference computation refused"))?;
            if field != expected
                || (product.lifecycle.is_current()
                    && timing.expiry_monotonic
                        > source
                            .live_timing
                            .as_ref()
                            .ok_or_else(|| invalid("arrival parent clocks"))?
                            .expiry_monotonic)
            {
                return Err(invalid("arrival original model, values or lease mismatch"));
            }
        }
        _ => return Err(invalid("unexpected source product")),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
