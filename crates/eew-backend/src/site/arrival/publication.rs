//! Original site-reference admission at the regional journal boundary.

use std::collections::BTreeMap;

use eew_core::ClockReading;
use eew_products::site_arrival::{
    ArrivalReferenceState, NominalSiteArrivals, SCHEMA, SiteReferenceClock,
};
use eew_protocol::{
    Lifecycle, LineageKind, MAX_PROTOCOL_MONITORED_SITES, MonitoredSite, OpaqueId,
    ProducerIdentity, ProductEnvelope, ProductKind, ProductStore, ProtocolTimestamp,
    SitePersistencePolicy,
};

use super::{error, parent};
use crate::{
    BackendError,
    site::{SiteRegistry, site_state_product_id},
    source::live::{
        RegionalSourceReceiver, RegionalSourceSender,
        publication::{AdmittedCuts, admitted_cut_channel},
    },
};

/// Receives the original site-reference journal cuts for a pinned site set.
pub struct RegionalSiteArrivalsReceiver {
    pub(crate) cuts: AdmittedCuts,
    pub(crate) stopped: bool,
    owner: ProducerIdentity,
    source_configuration_sha256: String,
    sites: BTreeMap<OpaqueId, MonitoredSite>,
}

/// Connect the site reference owner after it pins its own source and site snapshot.
pub fn regional_publication_channel(
    owner: &ProducerIdentity,
    source: &crate::source::live::Summary,
    sites: &[MonitoredSite],
) -> Result<(RegionalSourceSender, RegionalSiteArrivalsReceiver), BackendError> {
    if sites.is_empty()
        || sites.len() > usize::try_from(MAX_PROTOCOL_MONITORED_SITES).map_err(error)?
    {
        return Err(error("regional site relay capacity"));
    }
    let mut pinned = BTreeMap::new();
    for site in sites {
        site.validate().map_err(error)?;
        if site.persistence != SitePersistencePolicy::LocalFile
            || pinned.insert(site.site_id.clone(), site.clone()).is_some()
        {
            return Err(error(
                "regional site relay requires exact private site snapshots",
            ));
        }
    }
    let (sender, cuts) = admitted_cut_channel();
    Ok((
        sender,
        RegionalSiteArrivalsReceiver {
            cuts,
            stopped: false,
            owner: owner.clone(),
            source_configuration_sha256: source.configuration_sha256.clone(),
            sites: pinned,
        },
    ))
}

impl RegionalSiteArrivalsReceiver {
    pub(crate) fn matches_source(&self, source: &RegionalSourceReceiver) -> bool {
        source.matches_source_configuration(&self.source_configuration_sha256)
    }

    pub(crate) fn owns(&self, product: &ProductEnvelope) -> bool {
        product.product_kind == ProductKind::SiteImpact
            && product.payload_schema_version == SCHEMA
            && product.producer == self.owner
    }

    pub(crate) fn retains(&self, product: &ProductEnvelope, registry: &SiteRegistry) -> bool {
        self.owns(product)
            && (!self.stopped || !product.lifecycle.is_current())
            && product.payload["site_id"]
                .as_str()
                .and_then(|id| crate::identity(id).ok())
                .and_then(|id| self.sites.get(&id))
                .is_some_and(|site| registry.get(&site.site_id) == Some(site))
    }

    pub(crate) fn stop(&mut self) {
        self.cuts.close();
        self.stopped = true;
    }

    pub(crate) fn admit(
        &self,
        product: &ProductEnvelope,
        source: &RegionalSourceReceiver,
        registry: &SiteRegistry,
        store: &ProductStore,
        now: ClockReading,
    ) -> Result<bool, BackendError> {
        product.validate().map_err(error)?;
        if !self.owns(product)
            || !matches!(product.lifecycle, Lifecycle::Active | Lifecycle::Expired)
        {
            return Err(error("regional site arrival authority mismatch"));
        }
        let reference: NominalSiteArrivals =
            serde_json::from_value(product.payload.clone()).map_err(error)?;
        reference.validate().map_err(error)?;
        let site_id = crate::identity(&reference.site_id)?;
        let pinned = self
            .sites
            .get(&site_id)
            .ok_or_else(|| error("regional site arrival target was not pinned"))?;
        let site_revision = format!(
            "{}:{}",
            site_state_product_id(&site_id)?,
            pinned.revision.get()
        );
        let SiteReferenceClock::Live {
            published_utc,
            published_monotonic,
            expiry_monotonic,
            ..
        } = reference.clock
        else {
            return Err(error(
                "regional site arrival requires the original live clock",
            ));
        };
        if reference.product_id != format!("site-arrivals/{site_id}")
            || reference.product_id != product.product_id.as_str()
            || reference.revision != product.revision.get()
            || reference.site_revision != pinned.revision.get()
            || reference.horizontal_coordinate_uncertainty_metres
                != pinned.horizontal_uncertainty_metres
            || !product.lineage.iter().any(|pin| {
                pin.kind == LineageKind::Configuration
                    && pin.id.as_str() == site_revision
                    && pin.sha256.is_none()
            })
            || product.created_utc != ProtocolTimestamp::from_utc(published_utc)
            || product.created_utc != product.effective_utc
            || published_monotonic > now.monotonic
        {
            return Err(error(
                "regional site arrival identity or clock binding mismatch",
            ));
        }
        if registry.get(&site_id) != Some(pinned) {
            return Ok(false);
        }
        let previous = store.get(&product.product_id);
        if previous.is_some_and(|old| !self.owns(old)) {
            return Err(error(
                "regional site arrival identity collides with another owner",
            ));
        }
        if product.lifecycle == Lifecycle::Expired {
            if reference.state != ArrivalReferenceState::NoCurrentSources
                || expiry_monotonic.is_some()
                || product.expiry_utc != Some(product.created_utc)
            {
                return Err(error(
                    "regional site arrival terminal carries an active reference",
                ));
            }
            return Ok(previous.is_some());
        }
        let utc_lease = product
            .expiry_utc
            .map(|expiry| {
                expiry
                    .unix_nanos()
                    .checked_sub(product.created_utc.unix_nanos())
                    .and_then(|duration| u64::try_from(duration).ok())
                    .ok_or_else(|| error("regional site arrival UTC lease"))
            })
            .transpose()?;
        let monotonic_lease =
            expiry_monotonic.map(|expiry| expiry.nanos() - published_monotonic.nanos());
        if utc_lease != monotonic_lease
            || (!reference.sources.is_empty() && expiry_monotonic.is_none())
        {
            return Err(error("regional site arrival leases disagree"));
        }
        if expiry_monotonic.is_some_and(|expiry| now.monotonic >= expiry) {
            return Ok(false);
        }
        for reference in &reference.sources {
            let expected = std::iter::once((&reference.source, ProductKind::SourceRevision)).chain(
                reference
                    .original_arrivals
                    .iter()
                    .flatten()
                    .map(|arrival| (arrival, ProductKind::ArrivalField)),
            );
            if reference.values.as_ref().is_some_and(|values| {
                values.source_configuration_sha256 != self.source_configuration_sha256
            }) {
                return Err(error("regional site arrival source configuration mismatch"));
            }
            for (original, kind) in expected {
                let parent_id = crate::identity(&original.product_id)?;
                let Some(product_parent) = store.get(&parent_id).filter(|parent| {
                    parent.lifecycle.is_current() && parent.revision.get() == original.revision
                }) else {
                    return Ok(false);
                };
                let digest =
                    eew_protocol::Sha256Hex::parse(&original.envelope_sha256).map_err(error)?;
                if product_parent.product_kind != kind
                    || !source.owns(product_parent)
                    || parent(product_parent)? != *original
                    || !product.lineage.iter().any(|pin| {
                        pin.kind == LineageKind::Product
                            && pin.id == parent_id
                            && pin.sha256 == Some(digest)
                    })
                    || expiry_monotonic
                        .zip(original.expiry_monotonic)
                        .is_some_and(|(site, parent)| site > parent)
                {
                    return Err(error("regional site arrival original parent mismatch"));
                }
                if original
                    .expiry_monotonic
                    .is_none_or(|expiry| now.monotonic >= expiry)
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
