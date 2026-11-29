use super::{BackendError, BackendService, Delta, invalid, regional_source::apply_product};
use crate::source::{live::RegionalSourceReceiver, prediction::RegionalPredictionReceiver};

impl BackendService {
    /// Attach the exact independent forecast owner after its parent source relay.
    pub fn attach_development_regional_prediction(
        &mut self,
        receiver: RegionalPredictionReceiver,
    ) -> Result<(), BackendError> {
        let local = self
            .live_station
            .as_mut()
            .ok_or_else(|| invalid("regional prediction requires a development station view"))?;
        if local.regional_prediction.is_some()
            || local
                .regional_source
                .as_ref()
                .is_none_or(|source| !receiver.matches_source(source))
        {
            return Err(invalid(
                "regional prediction requires its original attached source owner",
            ));
        }
        local.regional_prediction = Some(receiver);
        self.pending_resnapshot = true;
        Ok(())
    }

    pub(in crate::service) fn poll_development_regional_prediction(
        &mut self,
    ) -> Result<Option<Delta>, BackendError> {
        let Some(station) = self.live_station.as_mut() else {
            return Ok(None);
        };
        let Some(mut prediction) = station.regional_prediction.take() else {
            return Ok(None);
        };
        let source = station.regional_source.take();
        let outcome = source.as_ref().map_or(Ok(None), |source| {
            self.poll_regional_prediction(&mut prediction, source)
        });
        let unconfirmed_active = prediction.stopped
            && self
                .store
                .current_products()
                .into_iter()
                .any(|p| prediction.owns(p));
        if let Some(station) = self.live_station.as_mut() {
            station.regional_prediction = Some(prediction);
            station.regional_source = source;
        }
        if unconfirmed_active && outcome.is_ok() {
            // An authority gap is the only desktop-local removal here. Ordinary
            // source revisions keep the original forecast head and epoch. The
            // desktop grounds presentation against that head's exact parent.
            self.reset_stream(0)?;
            return Ok(None);
        }
        outcome
    }

    fn poll_regional_prediction(
        &mut self,
        prediction: &mut RegionalPredictionReceiver,
        source: &RegionalSourceReceiver,
    ) -> Result<Option<Delta>, BackendError> {
        if prediction.stopped {
            return Ok(None);
        }
        if prediction.cuts.failed() {
            prediction.stop();
            return Ok(None);
        }
        let closing = prediction.cuts.closed();
        while let Some(batch) = prediction.cuts.next() {
            if closing && batch.iter().any(|p| p.lifecycle.is_current()) {
                // Retained terminal cuts may follow late pending publication.
                // A closed owner cannot establish new live display heads.
                continue;
            }
            let now = self.publication_clock.now()?;
            let mut next = self.store.fork_committed()?;
            let mut changes = Vec::new();
            let staged = (|| {
                if batch.len() > self.limits.maximum_delta_changes as usize {
                    return Err(invalid(
                        "regional prediction cut exceeds desktop delta count",
                    ));
                }
                for product in batch {
                    if prediction.admit(&product, source, &next, now)? {
                        apply_product(&mut next, product, &mut changes)?;
                    }
                }
                if prediction.cuts.failed() {
                    return Err(invalid(
                        "regional prediction desktop relay missed an admitted cut",
                    ));
                }
                self.commit_regional_source_cut(next, changes, now)
            })();
            if let Err(error) = staged {
                tracing::warn!(%error, "refused regional prediction desktop cut");
                prediction.stop();
                return Ok(None);
            }
            return staged;
        }
        if closing {
            prediction.stop();
        }
        Ok(None)
    }
}
