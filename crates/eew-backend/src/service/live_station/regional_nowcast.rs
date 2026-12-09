use eew_domain::MonotonicTimestamp;
use eew_protocol::ProductEnvelope;

use super::{BackendError, BackendService, Delta, invalid, regional_source::apply_product};
use crate::{
    live_station::nowcast::{AdmitOutcome, RegionalNowcastReceiver},
    site::policy::current::PARENT_PAIRING_NANOS,
};

impl BackendService {
    /// Attach the independent regional motion journal owner after the station view.
    pub fn attach_development_regional_nowcast(
        &mut self,
        receiver: RegionalNowcastReceiver,
    ) -> Result<(), BackendError> {
        let station = self
            .live_station
            .as_mut()
            .ok_or_else(|| invalid("regional nowcast requires a development station view"))?;
        if station.regional_nowcast.is_some() || station.latest.health.nowcast.is_some() {
            return Err(invalid(
                "regional nowcast conflicts with an attached direct-motion owner",
            ));
        }
        station.regional_nowcast = Some(receiver);
        self.pending_resnapshot = true;
        Ok(())
    }

    pub(in crate::service) fn poll_development_regional_nowcast(
        &mut self,
    ) -> Result<Option<Delta>, BackendError> {
        let Some(mut owner) = self
            .live_station
            .as_mut()
            .and_then(|station| station.regional_nowcast.take())
        else {
            return Ok(None);
        };
        let result = self.poll_regional_nowcast(&mut owner);
        if let Some(station) = self.live_station.as_mut() {
            station.regional_nowcast = Some(owner);
        }
        result
    }

    fn poll_regional_nowcast(
        &mut self,
        owner: &mut RegionalNowcastReceiver,
    ) -> Result<Option<Delta>, BackendError> {
        if owner.stopped {
            return Ok(None);
        }
        let closing = owner.cuts.closed();
        let mut failure = if owner.cuts.failed() {
            Some("regional direct-motion desktop relay missed an admitted cut")
        } else if closing {
            Some("regional direct-motion owner ended before a complete desktop terminal cut")
        } else {
            None
        };
        if !owner.cuts.failed() {
            while let Some((batch, held_since)) = owner
                .held
                .take()
                .map(|(batch, since)| (batch, Some(since)))
                .or_else(|| owner.cuts.next().map(|batch| (batch, None)))
            {
                if closing && batch.iter().any(|p| p.lifecycle.is_current()) {
                    // The owner's exact terminal cut can follow admitted active work.
                    continue;
                }
                let now = self.publication_clock.now()?;
                let since = held_since.unwrap_or(now.monotonic);
                if !closing && self.awaits_site_decision(&batch, since, now.monotonic) {
                    owner.held = Some((batch, since));
                    return Ok(None);
                }
                let mut next_skipped = owner.skipped_head.clone();
                let mut skipped_active = false;
                let result = (|| {
                    let mut next = self.store.fork_committed()?;
                    let mut changes = Vec::new();
                    for product in batch {
                        match owner.admit(&product, &next, now, &mut next_skipped)? {
                            AdmitOutcome::Publish => {
                                apply_product(&mut next, product, &mut changes)?;
                            }
                            AdmitOutcome::ExpiredInTransit => {
                                skipped_active = true;
                            }
                            AdmitOutcome::SkipTerminal => {}
                        }
                    }
                    owner.validate_pair(&next)?;
                    if owner.cuts.failed() {
                        return Err(invalid(
                            "regional nowcast desktop relay missed an admitted cut",
                        ));
                    }
                    if changes.is_empty() {
                        return Ok(None);
                    }
                    self.project_regional_decision(owner, &mut next, &mut changes, now)?;
                    self.commit_regional_products(next, changes, now)
                })();
                match result {
                    Err(error) => {
                        tracing::warn!(%error, "refused regional direct-motion desktop cut");
                        failure = Some("regional direct-motion desktop cut refused");
                        break;
                    }
                    Ok(Some(delta)) => {
                        owner.skipped_head = next_skipped;
                        return Ok(Some(delta));
                    }
                    Ok(None) => {
                        owner.skipped_head = next_skipped;
                        if skipped_active {
                            tracing::debug!(
                                "skipped regional direct-motion cut whose lease elapsed in transit"
                            );
                        }
                        continue;
                    }
                }
            }
        }
        let Some(failure) = failure else {
            // An idle active body remains the original journal revision. The
            // existing reader withholds it at its exact monotonic lease. The
            // regional producer owns the ordinary terminal/successor revisions.
            return Ok(None);
        };
        let history = self
            .store
            .current_products()
            .into_iter()
            .filter(|product| owner.owns(product))
            .cloned()
            .collect::<Vec<_>>();
        let now = self.publication_clock.now()?;
        let terminal = crate::live_station::motion::withdrawals(&history, now, failure)?;
        let mut next = self.store.fork_committed()?;
        let mut changes = Vec::new();
        for product in terminal {
            apply_product(&mut next, product, &mut changes)?;
        }
        self.project_regional_decision(owner, &mut next, &mut changes, now)?;
        let delta = self.commit_regional_products(next, changes, now)?;
        owner.stop();
        Ok(delta)
    }

    /// Whether an admitted cut that advances the site decision's grid waits for
    /// the worker's status evaluated on it, so that both share one delta.
    fn awaits_site_decision(
        &mut self,
        batch: &[ProductEnvelope],
        since: MonotonicTimestamp,
        now: MonotonicTimestamp,
    ) -> bool {
        let Some(decision) = self
            .live_station
            .as_mut()
            .and_then(|station| station.regional_decision.as_mut())
        else {
            return false;
        };
        if now.nanos().saturating_sub(since.nanos()) >= PARENT_PAIRING_NANOS
            || !decision.healthy(now)
        {
            return false;
        }
        let Some(parent) = decision.latest_parent().cloned() else {
            return false;
        };
        let Some(grid) = batch.iter().find(|product| {
            product.product_id == parent.product_id
                && product.lifecycle.is_current()
                && product.revision > parent.revision
        }) else {
            return false;
        };
        // A grid near the end of its own lease is published at once.
        let remaining = grid.payload["live_timing"]["expiry_monotonic"]
            .as_u64()
            .map_or(0, |expiry| expiry.saturating_sub(now.nanos()));
        if remaining < 2 * PARENT_PAIRING_NANOS {
            return false;
        }
        // Wait while no status has arrived, or only one for an earlier grid,
        // which the decision poll applies first.
        decision.peek().is_none_or(|status| {
            status.parent().is_some_and(|status_parent| {
                status_parent.product_id == grid.product_id
                    && status_parent.revision < grid.revision
            })
        })
    }
}
