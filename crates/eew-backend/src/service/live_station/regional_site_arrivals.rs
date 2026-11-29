use super::{BackendError, BackendService, Delta, invalid, regional_source::apply_product};
use crate::{site::arrival::RegionalSiteArrivalsReceiver, source::live::RegionalSourceReceiver};

impl BackendService {
    /// Attach the journaled references only to their original regional source.
    pub fn attach_development_regional_site_arrivals(
        &mut self,
        receiver: RegionalSiteArrivalsReceiver,
    ) -> Result<(), BackendError> {
        let station = self
            .live_station
            .as_mut()
            .ok_or_else(|| invalid("regional site arrivals require a development station view"))?;
        if station.regional_site_arrivals.is_some()
            || station
                .regional_source
                .as_ref()
                .is_none_or(|source| !receiver.matches_source(source))
        {
            return Err(invalid(
                "regional site arrivals require their original attached source owner",
            ));
        }
        station.regional_site_arrivals = Some(receiver);
        self.pending_resnapshot = true;
        Ok(())
    }

    pub(in crate::service) fn poll_development_regional_site_arrivals(
        &mut self,
    ) -> Result<Option<Delta>, BackendError> {
        let Some(station) = self.live_station.as_mut() else {
            return Ok(None);
        };
        let Some(mut owner) = station.regional_site_arrivals.take() else {
            return Ok(None);
        };
        let source = station.regional_source.take();
        let result = if let Some(source) = &source {
            self.poll_regional_site_arrivals(&mut owner, source)
        } else {
            owner.stop();
            Ok(None)
        };
        let unconfirmed_active = owner.stopped
            && self
                .store
                .current_products()
                .into_iter()
                .any(|product| owner.owns(product));
        if let Some(station) = self.live_station.as_mut() {
            station.regional_site_arrivals = Some(owner);
            station.regional_source = source;
        }
        if unconfirmed_active && result.is_ok() {
            // Only the site owner can author its terminal. A relay gap removes
            // its unconfirmed live heads in a coherent replacement snapshot.
            self.reset_stream(0)?;
            return Ok(None);
        }
        result
    }

    fn poll_regional_site_arrivals(
        &mut self,
        owner: &mut RegionalSiteArrivalsReceiver,
        source: &RegionalSourceReceiver,
    ) -> Result<Option<Delta>, BackendError> {
        if owner.stopped {
            return Ok(None);
        }
        if owner.cuts.failed() {
            owner.stop();
            return Ok(None);
        }
        let closing = owner.cuts.closed();
        while let Some(batch) = owner.cuts.next() {
            if closing && batch.iter().any(|product| product.lifecycle.is_current()) {
                continue;
            }
            let now = self.publication_clock.now()?;
            let result = (|| {
                if batch.len() > self.limits.maximum_delta_changes as usize {
                    return Err(invalid(
                        "regional site arrival cut exceeds desktop delta count",
                    ));
                }
                let mut next = self.store.fork_committed()?;
                let mut changes = Vec::new();
                for product in batch {
                    if owner.admit(&product, source, &self.sites, &next, now)? {
                        apply_product(&mut next, product, &mut changes)?;
                    }
                }
                if owner.cuts.failed() {
                    return Err(invalid(
                        "regional site arrival desktop relay missed an admitted cut",
                    ));
                }
                self.commit_regional_products(next, changes, now)
            })();
            match result {
                Ok(Some(delta)) => return Ok(Some(delta)),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "refused regional site arrival desktop cut");
                    owner.stop();
                    return Ok(None);
                }
            }
        }
        if closing {
            owner.stop();
        }
        Ok(None)
    }
}
