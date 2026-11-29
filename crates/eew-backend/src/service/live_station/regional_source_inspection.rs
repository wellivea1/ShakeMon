use super::{BackendError, BackendService, Change, Delta, Revision, identity, invalid};
use crate::site::policy::source_inspection::{
    BindingKey, Inspection, PRODUCT_ID, Receiver, SCHEMA,
};
use eew_protocol::{
    Lifecycle, PRODUCT_ENVELOPE_SCHEMA, ProductEnvelope, ProductKind, ProtocolTimestamp,
};

impl BackendService {
    /// Attach a private inspection owned by the optional regional source worker.
    ///
    /// # Errors
    /// Refuses a duplicate attachment or missing regional source parents.
    pub fn attach_development_regional_source_inspection(
        &mut self,
        receiver: Receiver,
    ) -> Result<(), BackendError> {
        let station = self.live_station.as_mut().ok_or_else(|| {
            invalid("regional source inspection requires a development station view")
        })?;
        if station.regional_source_inspection.is_some()
            || station.regional_source.is_none()
            || station.regional_prediction.is_none()
            || station.regional_site_arrivals.is_none()
        {
            return Err(invalid(
                "regional source inspection requires its attached parents",
            ));
        }
        station.regional_source_inspection = Some(receiver);
        self.pending_resnapshot = true;
        Ok(())
    }

    pub(in crate::service) fn poll_development_regional_source_inspection(
        &mut self,
    ) -> Result<Option<Delta>, BackendError> {
        let Some(owner) = self
            .live_station
            .as_mut()
            .and_then(|station| station.regional_source_inspection.as_mut())
        else {
            return Ok(None);
        };
        let now = self.publication_clock.now()?;
        let utc = ProtocolTimestamp::from_utc(now.utc.utc());
        let site_matches = !self.sites.recovery_required()
            && self.sites.get(&owner.site.site_id) == Some(&owner.site);
        let mut inspection = Inspection {
            schema_version: SCHEMA.to_owned(),
            site_id: owner.site.site_id.clone(),
            site_revision: owner.site.revision,
            profile_id: owner.profile_id.clone(),
            policy_sha256: owner.policy_sha256,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            readback: None,
        };
        if site_matches && owner.latest.has_changed().is_ok() {
            inspection.readback = owner.latest.borrow().clone();
        }
        let key = inspection.readback.as_ref().and_then(|result| {
            let [a, b, c, d] = result.original.lineage.as_slice() else {
                return None;
            };
            let revision = |pin: &eew_protocol::LineageReference| {
                let product = self.store.get(&pin.id)?;
                product.lifecycle.is_current().then_some(product.revision)
            };
            Some(BindingKey {
                epoch: self.stream_epoch.clone(),
                cut_sha256: result.cut.sha256,
                parents: [revision(a)?, revision(b)?, revision(c)?, revision(d)?],
            })
        });
        match key {
            Some(key) if owner.checked.as_ref().is_none_or(|(held, _)| held != &key) => {
                owner.checked = inspection
                    .bind(&owner.site, |id| self.store.get(id))
                    .map(|bound| (key, bound));
            }
            None => owner.checked = None,
            _ => {}
        }
        let mut current = false;
        if let Some((key, bound)) = &owner.checked {
            let (monotonic_cutoff, utc_cutoff) = bound.display_cutoffs();
            if now.monotonic >= monotonic_cutoff || utc >= utc_cutoff {
                owner.elapsed_cut = Some(key.cut_sha256);
            }
            current =
                owner.elapsed_cut != Some(key.cut_sha256) && bound.current_at(now.monotonic, utc);
        }
        if owner.latest.has_changed().is_err() || !current {
            inspection.readback = None;
        }
        let id = identity(PRODUCT_ID)?;
        let old = self.store.get(&id);
        if old.is_none() && inspection.readback.is_none() {
            return Ok(None);
        }
        let payload =
            serde_json::to_value(inspection).map_err(|error| invalid(&error.to_string()))?;
        if old.is_some_and(|product| product.payload == payload) {
            return Ok(None);
        }
        let mut producer = self.producer.clone();
        producer.component = "eew-backend/regional-source-policy-inspection".to_owned();
        let envelope = ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: id,
            revision: old.map_or(Ok(Revision::FIRST), |product| {
                product
                    .revision
                    .next()
                    .ok_or(BackendError::StreamEpochExhausted)
            })?,
            product_kind: ProductKind::SiteImpact,
            payload_schema_version: SCHEMA.to_owned(),
            lifecycle: Lifecycle::Active,
            created_utc: old.map_or(utc, |product| product.created_utc),
            effective_utc: utc,
            expiry_utc: None,
            lineage: Vec::new(),
            producer,
            status_reason: None,
            canonical_content: None,
            payload,
        };
        let mut next = self.store.fork_committed()?;
        let mut changes: Vec<Change> = Vec::new();
        super::regional_source::apply_product(&mut next, envelope, &mut changes)?;
        self.commit_regional_products(next, changes, now)
    }
}
