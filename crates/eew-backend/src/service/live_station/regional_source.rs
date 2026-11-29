use super::{
    BackendError, BackendService, Change, DELTA_SCHEMA, Delta, PROTOCOL_VERSION, ProductEnvelope,
    ProductStore, ProtocolTimestamp, invalid,
};
use crate::source::live::RegionalSourceReceiver;
use eew_core::ClockReading;
use eew_domain::MonotonicTimestamp;
use eew_protocol::store::Applied;

impl BackendService {
    /// Attach the regional journal owner's separate native product relay after the
    /// local station view is attached and before clients negotiate capabilities.
    pub fn attach_development_regional_source(
        &mut self,
        receiver: RegionalSourceReceiver,
    ) -> Result<(), BackendError> {
        let local = self.live_station.as_mut().ok_or_else(|| {
            invalid("regional source requires an attached development station view")
        })?;
        if local.regional_source.is_some() || local.latest.health.source.is_some() {
            return Err(invalid(
                "regional source conflicts with an attached source owner",
            ));
        }
        local.regional_source = Some(receiver);
        self.pending_resnapshot = true;
        Ok(())
    }

    pub(in crate::service) fn regional_retained_products(&self) -> Option<Vec<ProductEnvelope>> {
        let station = self.live_station.as_ref()?;
        if station.regional_source.is_none() && station.regional_nowcast.is_none() {
            return None;
        }
        Some(
            self.store
                .products()
                .into_iter()
                .filter(|p| {
                    station
                        .regional_source
                        .as_ref()
                        .is_some_and(|source| source.owns(p))
                        || station
                            .regional_nowcast
                            .as_ref()
                            .is_some_and(|nowcast| nowcast.owns(p))
                        || station
                            .regional_prediction
                            .as_ref()
                            .is_some_and(|prediction| {
                                prediction.owns(p)
                                    && (!prediction.stopped || !p.lifecycle.is_current())
                            })
                        || station
                            .regional_site_arrivals
                            .as_ref()
                            .is_some_and(|arrivals| arrivals.retains(p, &self.sites))
                })
                .cloned()
                .collect(),
        )
    }

    pub(in crate::service) fn poll_development_regional_source(
        &mut self,
    ) -> Result<Option<Delta>, BackendError> {
        let Some(mut regional) = self
            .live_station
            .as_mut()
            .and_then(|station| station.regional_source.take())
        else {
            return Ok(None);
        };
        let outcome = self.poll_regional_source(&mut regional);
        if let Some(station) = self.live_station.as_mut() {
            station.regional_source = Some(regional);
        }
        outcome
    }

    fn poll_regional_source(
        &mut self,
        source: &mut RegionalSourceReceiver,
    ) -> Result<Option<Delta>, BackendError> {
        if source.withheld {
            return Ok(None);
        }
        let now = self.publication_clock.now()?;
        let stopped = source.closed();
        let mut reason = if source.failed() {
            Some("regional source desktop relay missed an admitted cut")
        } else if stopped {
            Some("regional source owner stopped before a complete desktop terminal cut")
        } else {
            None
        };
        if !source.failed()
            && let Some(products) = source.next()
            && (!stopped || products.iter().all(|p| !p.lifecycle.is_current()))
        {
            match self.adopt_regional_source_cut(source, &products, now, stopped) {
                Ok((delta, next_expiry)) => {
                    if stopped {
                        source.stop();
                    }
                    source.next_expiry = next_expiry;
                    return Ok(delta);
                }
                Err(error) => {
                    tracing::warn!(%error, "refused regional source desktop cut");
                    reason = Some("regional source desktop cut refused");
                }
            }
        }
        if reason.is_none()
            && source
                .next_expiry
                .is_some_and(|expiry| now.monotonic >= expiry)
        {
            reason = Some("regional source desktop lease elapsed before a new owner cut");
        }
        let Some(reason) = reason else {
            return Ok(None);
        };
        let history = self
            .store
            .current_products()
            .into_iter()
            .filter(|p| source.owns(p))
            .cloned()
            .collect::<Vec<_>>();
        let withheld = crate::live_station::motion::withdrawals(&history, now, reason)?;
        let mut next = self.store.fork_committed()?;
        let changes = apply(&mut next, withheld)?;
        let delta = self.commit_regional_products(next, changes, now)?;
        source.stop();
        source.next_expiry = None;
        Ok(delta)
    }

    fn adopt_regional_source_cut(
        &mut self,
        source: &RegionalSourceReceiver,
        batch: &[ProductEnvelope],
        now: ClockReading,
        stopped: bool,
    ) -> Result<(Option<Delta>, Option<MonotonicTimestamp>), BackendError> {
        if batch.len() > self.limits.maximum_delta_changes as usize {
            return Err(invalid("regional source cut exceeds desktop delta count"));
        }
        let mut next = self.store.fork_committed()?;
        let mut changes = Vec::new();
        for product in batch {
            source.validate(product, batch, &next, now)?;
            apply_product(&mut next, product.clone(), &mut changes)?;
        }
        let leases = source.active_leases(&next)?;
        let expiry = leases.iter().min().copied();
        if expiry.is_some_and(|expiry| stopped || now.monotonic >= expiry) {
            return Err(invalid(
                "regional source desktop cut has withheld or elapsed leases",
            ));
        }
        if leases.len() > self.limits.maximum_delta_changes as usize {
            return Err(invalid(
                "regional source cannot withhold all active heads in a desktop delta",
            ));
        }
        let delta = self.commit_regional_products(next, changes, now)?;
        Ok((delta, expiry))
    }

    pub(super) fn commit_regional_products(
        &mut self,
        store: ProductStore,
        changes: Vec<Change>,
        now: ClockReading,
    ) -> Result<Option<Delta>, BackendError> {
        if changes.is_empty() {
            return Ok(None);
        }
        let generated_utc = ProtocolTimestamp::from_utc(now.utc.utc());
        let mut clock = self.clock();
        clock.observed_at_utc = generated_utc;
        let delta = Delta {
            schema_version: DELTA_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: self.next_message_id("delta"),
            generated_utc,
            backend_publication: None,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            previous_sequence: self.store.sequence(),
            sequence: store.sequence(),
            clock,
            coalesced: false,
            coalesced_from_sequence: None,
            changes,
        };
        super::bounds(&store, &[], self.limits)?;
        self.validate_delta_cut(&delta)?;
        self.store = store;
        self.origin = generated_utc;
        Ok(Some(delta))
    }
}

fn apply(
    next: &mut ProductStore,
    products: Vec<ProductEnvelope>,
) -> Result<Vec<Change>, BackendError> {
    let mut changes = Vec::new();
    for p in products {
        apply_product(next, p, &mut changes)?;
    }
    Ok(changes)
}

pub(super) fn apply_product(
    next: &mut ProductStore,
    product: ProductEnvelope,
    changes: &mut Vec<Change>,
) -> Result<(), BackendError> {
    let operation = crate::live_station::native_operation(&product);
    if let Applied::Recorded(_) = next.apply(operation, product.clone())? {
        changes.push(Change { operation, product });
    }
    Ok(())
}
