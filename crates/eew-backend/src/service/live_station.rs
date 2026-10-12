use super::{
    Arc, BackendError, BackendMode, BackendService, Change, ClockRunState, CommandType,
    DELTA_SCHEMA, Delta, Limits, MonotonicTimestamp, Operation, PROTOCOL_VERSION, ProducerIdentity,
    ProductStore, ProtocolTimestamp, Revision, RevisionJournal, identity,
};
use crate::live_station::view::{Health, InputMode, View};

pub(super) const QUALIFICATION: &str = "EXPERIMENTAL DEVELOPMENT LIVE SHADOW · HOST CLOCK UNQUALIFIED · NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE · DO NOT USE FOR PROTECTIVE ACTION";

pub(super) struct Source {
    receiver: tokio::sync::watch::Receiver<Arc<View>>,
    pub(super) latest: Arc<View>,
    accepted_version: Option<u64>,
    health_revision: Revision,
    last_feed: Option<crate::FeedHealth>,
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
    /// Attach the concrete, bounded station consumer. The application validates
    /// provider execution separately; this method grants no network authority.
    pub fn attach_development_live_station(
        &mut self,
        receiver: tokio::sync::watch::Receiver<Arc<View>>,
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
        validate(&latest)?;
        let observed = self.publication_clock.now()?;
        if observed.monotonic < latest.health.observed.monotonic {
            return Err(invalid("live consumer and backend clock epochs disagree"));
        }
        let now = ProtocolTimestamp::from_utc(observed.utc.utc());
        let feed = feed(
            &latest.health,
            observed.monotonic,
            receiver.has_changed().is_err(),
        );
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
        bounds(&store, &initial, self.limits)?;
        let feed_envelope = initial[1].1.clone();
        self.mode = BackendMode::LiveShadow;
        self.archive_baseline.clear();
        self.archive_detections.clear();
        self.detection_summary = None;
        self.live_station = Some(Source {
            receiver,
            latest: Arc::clone(&latest),
            accepted_version: Some(latest.version),
            health_revision: Revision::FIRST,
            last_feed: Some(feed),
        });
        self.origin = now;
        self.store = store;
        self.stream_generation = generation;
        self.site_policy_epoch = epoch.as_str().to_owned();
        self.stream_epoch = epoch;
        self.feed = feed_envelope;
        self.feed_revision = next_feed;
        self.completed.clear();
        self.completed_order.clear();
        self.position_ns = 0;
        self.run_state = ClockRunState::Paused;
        self.pending_resnapshot = true;
        Ok(())
    }

    pub fn development_live_station_attached(&self) -> bool {
        self.live_station.is_some()
    }

    pub fn poll_development_live_station(&mut self) -> Result<Option<Delta>, BackendError> {
        let Some(source) = self.live_station.as_ref() else {
            return Ok(None);
        };
        let latest = Arc::clone(&source.receiver.borrow());
        if !Arc::ptr_eq(&latest, &source.latest) {
            validate(&latest)?;
            if source
                .accepted_version
                .is_some_and(|old| latest.version < old)
            {
                return Err(invalid("live view version moved backwards"));
            }
            if !latest.products.starts_with(&source.latest.products)
                || (latest.version == source.latest.version
                    && (latest.health != source.latest.health
                        || latest.products != source.latest.products))
            {
                return Err(invalid("live view rewrote retained state"));
            }
            if latest.health.input_mode != source.latest.health.input_mode
                || latest.health.configured_sources != source.latest.health.configured_sources
                || latest.health.receipt_stale_after_nanos
                    != source.latest.health.receipt_stale_after_nanos
                || latest.health.processing.configuration_sha256
                    != source.latest.health.processing.configuration_sha256
                || latest
                    .health
                    .motion
                    .as_ref()
                    .map(|m| &m.configuration_sha256)
                    != source
                        .latest
                        .health
                        .motion
                        .as_ref()
                        .map(|m| &m.configuration_sha256)
                || latest.health.observed.monotonic < source.latest.health.observed.monotonic
            {
                return Err(invalid("live view changed its authority or clock epoch"));
            }
        }
        let observed = self.publication_clock.now()?;
        if observed.monotonic < latest.health.observed.monotonic {
            return Err(invalid("live consumer and backend clock epochs disagree"));
        }
        let feed = feed(
            &latest.health,
            observed.monotonic,
            source.receiver.has_changed().is_err(),
        );
        if source.accepted_version == Some(latest.version)
            && source.last_feed.as_ref() == Some(&feed)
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
        let batch = native_batch(
            &self.producer,
            &latest,
            observed,
            revision,
            next_feed,
            &feed,
            source.latest.products.len(),
        )?;
        let feed_envelope = batch[1].1.clone();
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
        "development.station.health",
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

fn validate(view: &View) -> Result<(), BackendError> {
    view.health.validate()?;
    if view.products.len() != view.health.retained_products {
        return Err(invalid("live native product count mismatch"));
    }
    for product in view.products.iter() {
        product.validate().map_err(|e| invalid(&e.to_string()))?;
        if !matches!(
            product.product_kind,
            eew_protocol::ProductKind::DetectionObservation
                | eew_protocol::ProductKind::PhasePick
                | eew_protocol::ProductKind::StationGroundMotion
        ) || product.payload["warning_capability"] != false
            || product.payload["experimental"] != true
            || product.producer.configuration_sha256.to_hex()
                != if product.product_kind == eew_protocol::ProductKind::StationGroundMotion {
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
            _ => return Err(invalid("unsupported live native product")),
        }
    }
    Ok(())
}

fn feed(health: &Health, now: MonotonicTimestamp, closed: bool) -> crate::FeedHealth {
    let delivering =
        if health.finished || closed || health.transport_link != crate::LinkState::Connected {
            0
        } else {
            u32::try_from(
                health
                    .channels
                    .iter()
                    .filter(|c| {
                        now.nanos()
                            .checked_sub(c.receipt_monotonic.nanos())
                            .is_some_and(|age| age <= health.receipt_stale_after_nanos)
                    })
                    .count(),
            )
            .unwrap_or(u32::MAX)
        };
    let named = u32::try_from(health.configured_sources.len()).unwrap_or(u32::MAX);
    crate::FeedHealth {
        schema_version: crate::FEED_HEALTH_SCHEMA.to_owned(),
        feed_id: "development.station".to_owned(),
        link_state: if health.finished
            || closed
            || health.failure_category.is_some()
            || health.processing.failure.is_some()
        {
            crate::LinkState::Lost
        } else {
            health.transport_link
        },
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

#[cfg(test)]
mod tests;
