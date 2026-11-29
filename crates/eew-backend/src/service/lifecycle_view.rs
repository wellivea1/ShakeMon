//! Complete acknowledged owner checkpoints, combined in one tick delta.

use super::BackendService;
use crate::{
    BackendError,
    decision::{DECISION_VIEW_SCHEMA, DecisionView, DecisionViewScope},
    lifecycle::{LIFECYCLE_VIEW_SCHEMA, LifecycleView, LifecycleViewScope},
};
use eew_protocol::{
    Delta, Lifecycle, Operation, PRODUCT_ENVELOPE_SCHEMA, ProductEnvelope, ProductKind, Revision,
};

pub(super) const PUBLICATION_RESERVE_BYTES: usize = 4096;
const LIFECYCLE_TRANSPORT_HISTORY_BYTES: usize = 64 * 1024 * 1024;

#[cfg(test)]
mod decision_tests;
#[cfg(test)]
mod tests;

enum OwnerView {
    Event(LifecycleView),
    Decision(DecisionView),
}
impl OwnerView {
    fn identity(&self) -> (&'static str, &'static str) {
        match self {
            Self::Event(_) => ("lifecycle.owner", LIFECYCLE_VIEW_SCHEMA),
            Self::Decision(_) => ("decision.owner", DECISION_VIEW_SCHEMA),
        }
    }
    fn payload(&self) -> Result<serde_json::Value, BackendError> {
        match self {
            Self::Event(view) => serde_json::to_value(view),
            Self::Decision(view) => serde_json::to_value(view),
        }
        .map_err(|_| BackendError::LifecyclePublicationBound)
    }
    fn validate(&self) -> Result<(), BackendError> {
        match self {
            Self::Event(view) => {
                view.recorded_owner()?;
            }
            Self::Decision(view) => {
                view.recorded_owner()?;
            }
        }
        Ok(())
    }
    fn bound(&mut self) -> Result<bool, BackendError> {
        match self {
            Self::Event(view) if view.scope == LifecycleViewScope::Admitted => {
                view.scope = LifecycleViewScope::PublicationBound;
                view.data = None;
            }
            Self::Decision(view) if view.scope == DecisionViewScope::Admitted => {
                view.scope = DecisionViewScope::PublicationBound;
                view.data = None;
            }
            _ => return Ok(false),
        }
        self.validate()?;
        Ok(true)
    }
}
struct Projection {
    view: OwnerView,
    envelope: ProductEnvelope,
}

impl BackendService {
    /// Poll both independent owners. A storage fault publishes the last
    /// acknowledged checkpoint with degradation; rejected commands remain errors.
    pub fn drive_lifecycle(&mut self) -> Result<Option<Delta>, BackendError> {
        if self.development_live_station_attached() {
            if let Some(regional_nowcast) = self.poll_development_regional_nowcast()? {
                return Ok(Some(regional_nowcast));
            }
            if let Some(regional_decision) = self.poll_development_regional_decision()? {
                return Ok(Some(regional_decision));
            }
            if let Some(regional) = self.poll_development_regional_source()? {
                return Ok(Some(regional));
            }
            let epoch = self.stream_epoch.clone();
            if let Some(regional_prediction) = self.poll_development_regional_prediction()? {
                return Ok(Some(regional_prediction));
            }
            if self.stream_epoch != epoch {
                return Ok(None);
            }
            if let Some(regional_sites) = self.poll_development_regional_site_arrivals()? {
                return Ok(Some(regional_sites));
            }
            if self.stream_epoch != epoch {
                return Ok(None);
            }
            if let Some(inspection) = self.poll_development_regional_source_inspection()? {
                return Ok(Some(inspection));
            }
            return self.poll_development_live_station();
        }
        if let Some(manager) = self.decisions.as_mut() {
            match manager.poll() {
                Ok(_) => {}
                Err(error) if !manager.faulted() => return Err(error.into()),
                Err(_) => {}
            }
            manager.submit_expiry_if_due()?;
        }
        if let Some(manager) = self.lifecycle.as_mut() {
            match manager.poll() {
                Ok(_) => {}
                Err(error) if !manager.faulted() => return Err(error.into()),
                Err(_) => {}
            }
            manager.submit_expiry_if_due()?;
        }
        self.publish_lifecycle_view()
    }

    pub(crate) fn publish_lifecycle_view(&mut self) -> Result<Option<Delta>, BackendError> {
        let event_stamp = self.lifecycle.as_ref().map(|manager| {
            (
                manager.head(),
                manager.faulted(),
                manager.lease_clock_faulted(),
                self.mode,
            )
        });
        let decision_stamp = self.decisions.as_ref().map(|manager| {
            (
                manager.head(),
                manager.faulted(),
                manager.lease_clock_faulted(),
                self.mode,
            )
        });
        let context = (
            self.store.sequence(),
            self.limits.maximum_message_bytes,
            self.limits.maximum_snapshot_products,
            self.limits.maximum_delta_changes,
        );
        let retry_bound = self.owner_view_context != Some(context)
            || event_stamp != self.lifecycle_view_stamp
            || decision_stamp != self.decision_view_stamp;
        let mut views = Vec::with_capacity(2);
        if event_stamp.is_some()
            && (event_stamp != self.lifecycle_view_stamp
                || (retry_bound && self.owner_view_bound("lifecycle.owner")?))
        {
            views.push(OwnerView::Event(
                self.lifecycle
                    .as_ref()
                    .ok_or(BackendError::LifecyclePublicationBound)?
                    .view(self.mode)?,
            ));
        }
        if decision_stamp.is_some()
            && (decision_stamp != self.decision_view_stamp
                || (retry_bound && self.owner_view_bound("decision.owner")?))
        {
            views.push(OwnerView::Decision(
                self.decisions
                    .as_ref()
                    .ok_or(BackendError::LifecyclePublicationBound)?
                    .view(self.mode)?,
            ));
        }
        if views.is_empty() {
            return Ok(None);
        }
        self.store
            .limit_retained_journal_bytes(LIFECYCLE_TRANSPORT_HISTORY_BYTES)?;
        let timestamp = eew_protocol::ProtocolTimestamp::from_utc(
            self.lifecycle_projection_clock.now()?.utc.utc(),
        );
        let mut projections = Vec::with_capacity(views.len());
        for view in views {
            view.validate()?;
            let (name, schema) = view.identity();
            let id = crate::identity(name)?;
            let prior = self.store.get(&id);
            if prior.is_some_and(|prior| {
                prior.product_kind != ProductKind::DiagnosticEvent
                    || prior.payload_schema_version != schema
                    || prior.lifecycle != Lifecycle::Active
            }) {
                return Err(BackendError::LifecyclePublicationBound);
            }
            let revision = prior.map_or(Ok(Revision::FIRST), |prior| {
                prior
                    .revision
                    .next()
                    .ok_or(BackendError::StreamEpochExhausted)
            })?;
            let envelope = ProductEnvelope {
                schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
                product_id: id,
                product_kind: ProductKind::DiagnosticEvent,
                payload_schema_version: schema.to_owned(),
                revision,
                lifecycle: Lifecycle::Active,
                created_utc: prior.map_or(timestamp, |prior| prior.created_utc),
                effective_utc: timestamp,
                expiry_utc: None,
                producer: self.producer.clone(),
                lineage: vec![],
                status_reason: None,
                canonical_content: None,
                payload: view.payload()?,
            };
            envelope
                .validate()
                .map_err(eew_protocol::StoreError::from)?;
            projections.push(Projection { view, envelope });
        }
        // Drop only complete checkpoint data, largest first, keeping each head
        // and explicit publication-bound state. Never send a partial record set.
        while !self.owner_projections_fit(&projections)? {
            let largest = projections
                .iter()
                .enumerate()
                .filter_map(|(index, projection)| {
                    let admitted = match &projection.view {
                        OwnerView::Event(view) => view.scope == LifecycleViewScope::Admitted,
                        OwnerView::Decision(view) => view.scope == DecisionViewScope::Admitted,
                    };
                    admitted.then_some((index, projection.envelope.payload.to_string().len()))
                })
                .max_by_key(|(_, size)| *size)
                .map(|(index, _)| index);
            let Some(index) = largest else {
                return Err(BackendError::LifecyclePublicationBound);
            };
            if !projections[index].view.bound()? {
                return Err(BackendError::LifecyclePublicationBound);
            }
            projections[index].envelope.payload = projections[index].view.payload()?;
        }
        // A capacity retry that remains unavailable has identical data. It
        // must not create periodic diagnostic revisions or transport entries.
        projections.retain(|projection| {
            self.store
                .get(&projection.envelope.product_id)
                .is_none_or(|prior| prior.payload != projection.envelope.payload)
        });
        if projections.len() > self.limits.maximum_delta_changes as usize {
            return Err(BackendError::LifecyclePublicationBound);
        }
        // All owned envelopes, revisions, resource limits and sequence space are
        // checked before the first apply. The two owned IDs cannot collide.
        let mut sequence = self.store.sequence();
        for _ in &projections {
            sequence = sequence.next().ok_or(BackendError::StreamEpochExhausted)?;
        }
        let batch = projections
            .into_iter()
            .map(|projection| (Operation::Upsert, projection.envelope))
            .collect();
        let delta = self.publish(batch)?;
        self.lifecycle_view_stamp = event_stamp;
        self.decision_view_stamp = decision_stamp;
        self.owner_view_context = Some((self.store.sequence(), context.1, context.2, context.3));
        Ok(delta)
    }

    fn owner_view_bound(&self, id: &str) -> Result<bool, BackendError> {
        Ok(self
            .store
            .get(&crate::identity(id)?)
            .is_some_and(|product| product.payload["scope"] == "publication_bound"))
    }

    fn owner_projections_fit(&mut self, projections: &[Projection]) -> Result<bool, BackendError> {
        let mut snapshot = self.snapshot();
        for projection in projections {
            snapshot
                .products
                .retain(|product| product.product_id != projection.envelope.product_id);
            snapshot.products.push(projection.envelope.clone());
        }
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
