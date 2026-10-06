//! One complete cache revision per journal entry, including catch-up cuts.

use super::BackendService;
use crate::{
    BackendError,
    lifecycle::{LIFECYCLE_VIEW_SCHEMA, LifecycleViewScope},
};
use eew_protocol::{
    Delta, Lifecycle, Operation, PRODUCT_ENVELOPE_SCHEMA, ProductEnvelope, ProductKind, Revision,
};

const PRODUCT_ID: &str = "lifecycle.owner";
// Bounds the fixed publication-clock fields added by the writer after preflight.
pub(super) const PUBLICATION_RESERVE_BYTES: usize = 4096;
const LIFECYCLE_TRANSPORT_HISTORY_BYTES: usize = 64 * 1024 * 1024;

#[cfg(test)]
mod tests;

impl BackendService {
    /// Drive the retained owner independently of the UI; return a complete view
    /// only after acknowledgement, or when degradation/admission changes.
    pub fn drive_lifecycle(&mut self) -> Result<Option<Delta>, BackendError> {
        // Both owners remain live during paused, absent and partially framed
        // client sessions. Decision storage is independent of event projection.
        let _receipt = self.drive_decisions()?;
        let Some(manager) = self.lifecycle.as_mut() else {
            return Ok(None);
        };
        match manager.poll() {
            Ok(_) => {}
            Err(error) if !manager.faulted() => return Err(error.into()),
            Err(_) => {} // Last acknowledged state remains visible as faulted.
        }
        manager.submit_expiry_if_due()?;
        self.publish_lifecycle_view()
    }

    pub(crate) fn publish_lifecycle_view(&mut self) -> Result<Option<Delta>, BackendError> {
        let Some(manager) = &self.lifecycle else {
            return Ok(None);
        };
        let stamp = (
            manager.head(),
            manager.faulted(),
            manager.lease_clock_faulted(),
            self.mode,
        );
        if self.lifecycle_view_stamp == Some(stamp) {
            return Ok(None);
        }
        self.store
            .limit_retained_journal_bytes(LIFECYCLE_TRANSPORT_HISTORY_BYTES)?;
        let mut view = manager.view(self.mode)?;
        view.recorded_owner()?;
        let timestamp = eew_protocol::ProtocolTimestamp::from_utc(
            self.lifecycle_projection_clock.now()?.utc.utc(),
        );
        let id = crate::identity(PRODUCT_ID)?;
        let prior = self.store.get(&id);
        let revision = prior.map_or(Ok(Revision::FIRST), |old| {
            old.revision
                .next()
                .ok_or(BackendError::StreamEpochExhausted)
        })?;
        let created_utc = prior.map_or(timestamp, |old| old.created_utc);
        let mut envelope = ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: id,
            product_kind: ProductKind::DiagnosticEvent,
            payload_schema_version: LIFECYCLE_VIEW_SCHEMA.to_owned(),
            revision,
            lifecycle: Lifecycle::Active,
            created_utc,
            effective_utc: timestamp,
            expiry_utc: None,
            producer: self.producer.clone(),
            lineage: vec![],
            status_reason: None,
            canonical_content: None,
            payload: serde_json::to_value(&view)
                .map_err(|_| BackendError::LifecyclePublicationBound)?,
        };
        envelope
            .validate()
            .map_err(eew_protocol::StoreError::from)?;
        if !self.lifecycle_projection_fits(&envelope)? {
            if view.scope != LifecycleViewScope::Admitted {
                return Err(BackendError::LifecyclePublicationBound);
            }
            view.scope = LifecycleViewScope::PublicationBound;
            view.data = None;
            view.recorded_owner()?;
            envelope.payload =
                serde_json::to_value(view).map_err(|_| BackendError::LifecyclePublicationBound)?;
            if !self.lifecycle_projection_fits(&envelope)? {
                return Err(BackendError::LifecyclePublicationBound);
            }
        }
        let delta = self.publish(vec![(Operation::Upsert, envelope)])?;
        self.lifecycle_view_stamp = Some(stamp);
        Ok(delta)
    }

    fn lifecycle_projection_fits(
        &mut self,
        envelope: &ProductEnvelope,
    ) -> Result<bool, BackendError> {
        let mut snapshot = self.snapshot();
        snapshot
            .products
            .retain(|product| product.product_id != envelope.product_id);
        snapshot.products.push(envelope.clone());
        if snapshot.products.len() > self.limits.maximum_snapshot_products as usize {
            return Ok(false);
        }
        let bytes =
            serde_json::to_vec(&snapshot).map_err(|_| BackendError::LifecyclePublicationBound)?;
        Ok(bytes
            .len()
            .checked_add(PUBLICATION_RESERVE_BYTES)
            .is_some_and(|size| size as u64 <= self.limits.maximum_message_bytes))
    }
}
