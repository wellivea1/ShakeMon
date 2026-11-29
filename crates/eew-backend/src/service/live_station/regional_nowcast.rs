use super::{BackendError, BackendService, Delta, invalid, regional_source::apply_product};
use crate::live_station::nowcast::RegionalNowcastReceiver;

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
            while let Some(batch) = owner.cuts.next() {
                if closing && batch.iter().any(|p| p.lifecycle.is_current()) {
                    // The owner's exact terminal cut can follow admitted active work.
                    continue;
                }
                let now = self.publication_clock.now()?;
                let result = (|| {
                    let mut next = self.store.fork_committed()?;
                    let mut changes = Vec::new();
                    for product in batch {
                        owner.admit(&product, &next, now)?;
                        apply_product(&mut next, product, &mut changes)?;
                    }
                    owner.validate_pair(&next)?;
                    if owner.cuts.failed() {
                        return Err(invalid(
                            "regional nowcast desktop relay missed an admitted cut",
                        ));
                    }
                    self.project_regional_decision(owner, &mut next, &mut changes, now)?;
                    self.commit_regional_products(next, changes, now)
                })();
                if let Err(error) = result {
                    tracing::warn!(%error, "refused regional direct-motion desktop cut");
                    failure = Some("regional direct-motion desktop cut refused");
                    break;
                }
                return result;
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
}
