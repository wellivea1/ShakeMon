//! Desktop relay for the original regional direct-observed projector.

use std::collections::BTreeMap;

use eew_core::ClockReading;
use eew_domain::MonotonicTimestamp;
use eew_products::direct_motion::{DirectMotionNowcast, LIVE_SCHEMA, MotionMeasure, NowcastConfig};
use eew_protocol::{
    Lifecycle, OpaqueId, ProducerIdentity, ProductEnvelope, ProductKind, Revision,
    store::ProductStore,
};

use super::{ComparisonBudget, Publisher, bad};
use crate::{
    BackendError,
    source::live::{
        RegionalSourceSender,
        publication::{AdmittedCuts, admitted_cut_channel},
    },
};

#[derive(Clone)]
struct Owner {
    producer: ProducerIdentity,
    namespace: String,
    config: NowcastConfig,
    start_unix_nanos: i64,
}

impl Owner {
    fn owns(&self, product: &ProductEnvelope) -> bool {
        self.producer == product.producer
            && product.product_kind == ProductKind::GroundMotionGrid
            && product.payload_schema_version == LIVE_SCHEMA
            && product.product_id.as_str().starts_with(&self.namespace)
    }
}

// The active pair is already retained by the projector. Preserve only the
// terminal prefix of its latest return, after native recovery has replaced it.
#[derive(Default)]
pub(super) struct ReturnedCut {
    terminal: Vec<ProductEnvelope>,
    includes_active: bool,
}

/// Capability for the regional nowcast owner after its exact journal admission.
pub struct RegionalNowcastSender {
    owner: Owner,
    sender: RegionalSourceSender,
}

/// Outcome of validating one regional direct-motion cut against authority,
/// revision continuity, and current wall/monotonic leases.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AdmitOutcome {
    /// Apply this cut to the desktop product store.
    Publish,
    /// Validated authentic active cut whose lease elapsed while in transit;
    /// withhold from active publication without tearing down the receiver.
    ExpiredInTransit,
    /// Validated terminal cut for an episode whose opening revision was never
    /// published to the store because it elapsed in transit.
    SkipTerminal,
}

/// Receiver for one explicitly attached regional nowcast projection.
pub struct RegionalNowcastReceiver {
    owner: Owner,
    pub(crate) cuts: AdmittedCuts,
    pub(crate) stopped: bool,
    /// An admitted cut waiting briefly for the site status evaluated on it,
    /// and when it started waiting.
    pub(crate) held: Option<(Vec<ProductEnvelope>, MonotonicTimestamp)>,
    /// Last validated active head per product that was withheld because its
    /// lease elapsed in transit, preserved for exact revision and terminal-body
    /// continuity on subsequent cuts.
    pub(crate) skipped_head: BTreeMap<OpaqueId, ProductEnvelope>,
}

impl Publisher {
    pub(super) fn record_returned_cut(&mut self, products: &[ProductEnvelope]) {
        if matches!(
            self.comparison_budget,
            ComparisonBudget::RegionalProjection(_)
        ) {
            self.returned = ReturnedCut {
                terminal: products
                    .iter()
                    .take_while(|p| !p.lifecycle.is_current())
                    .cloned()
                    .collect(),
                includes_active: products.last().is_some_and(|p| p.lifecycle.is_current()),
            };
        }
    }

    pub fn regional_publication_channel(
        &self,
    ) -> Result<(RegionalNowcastSender, RegionalNowcastReceiver), BackendError> {
        if !matches!(
            self.comparison_budget,
            ComparisonBudget::RegionalProjection(_)
        ) {
            return Err(bad(
                "desktop nowcast requires the regional working publisher",
            ));
        }
        let owner = Owner {
            producer: self.producer.clone(),
            namespace: format!("live-direct-motion.{}.", self.namespace),
            config: self.config.clone(),
            start_unix_nanos: self.start.unix_nanos(),
        };
        let (sender, cuts) = admitted_cut_channel();
        Ok((
            RegionalNowcastSender {
                owner: owner.clone(),
                sender,
            },
            RegionalNowcastReceiver {
                owner,
                cuts,
                stopped: false,
                held: None,
                skipped_head: BTreeMap::new(),
            },
        ))
    }
}

impl RegionalNowcastSender {
    /// Send the exact journal-admitted pair. The publisher's own output binds
    /// every contributing station body/digest and its original receipt lease.
    /// The desktop needs no copies of those other stations' full raw products.
    pub fn offer_admitted(
        &self,
        publisher: &Publisher,
        products: &[ProductEnvelope],
    ) -> Result<(), BackendError> {
        let expected = publisher.returned.terminal.iter().chain(
            publisher
                .active
                .iter()
                .filter(|_| publisher.returned.includes_active)
                .flat_map(|held| &held.products),
        );
        let namespace = format!("live-direct-motion.{}.", publisher.namespace);
        if self.owner.producer != publisher.producer
            || self.owner.namespace != namespace
            || self.owner.start_unix_nanos != publisher.start.unix_nanos()
            || !matches!(
                publisher.comparison_budget,
                ComparisonBudget::RegionalProjection(_)
            )
            || products.len() > 4
            || products.iter().any(|p| !self.owner.owns(p))
            || !products.iter().eq(expected)
        {
            self.sender.refuse();
            return Err(bad(
                "regional desktop nowcast does not match the admitted publisher cut",
            ));
        }
        self.sender.offer_admitted(products)
    }
}

impl RegionalNowcastReceiver {
    pub(crate) fn owns(&self, product: &ProductEnvelope) -> bool {
        self.owner.owns(product)
    }

    pub(crate) fn stop(&mut self) {
        self.cuts.close();
        self.stopped = true;
    }

    pub(crate) fn admit(
        &self,
        product: &ProductEnvelope,
        store: &ProductStore,
        now: ClockReading,
        skipped_head: &mut BTreeMap<OpaqueId, ProductEnvelope>,
    ) -> Result<AdmitOutcome, BackendError> {
        product.validate().map_err(bad)?;
        if !self.owns(product) || product.created_utc.utc() > now.utc.utc() {
            return Err(bad(
                "regional desktop nowcast authority or receipt clock mismatch",
            ));
        }
        let old_store = store.get(&product.product_id);
        let old_skipped = skipped_head.get(&product.product_id);
        let old = old_skipped.or(old_store);
        if old_skipped.is_none() && old_store == Some(product) {
            return Ok(AdmitOutcome::Publish);
        }
        if let Some(old) = old {
            if !self.owns(old) || old.revision.next() != Some(product.revision) {
                return Err(bad("regional desktop nowcast revision discontinuity"));
            }
        } else if product.revision != Revision::FIRST {
            return Err(bad(
                "regional desktop nowcast requires its original episode start",
            ));
        }
        match product.lifecycle {
            Lifecycle::Active => {
                let field = self.active_field(product)?;
                let timing = field
                    .live_timing
                    .as_ref()
                    .ok_or_else(|| bad("regional desktop nowcast live clocks missing"))?;
                if timing.completed_monotonic > now.monotonic {
                    return Err(bad("regional desktop nowcast publication is in the future"));
                }
                if now.monotonic >= timing.expiry_monotonic
                    || product
                        .expiry_utc
                        .is_none_or(|expiry| now.utc.utc() >= expiry.utc())
                {
                    skipped_head.insert(product.product_id.clone(), product.clone());
                    return Ok(AdmitOutcome::ExpiredInTransit);
                }
                skipped_head.remove(&product.product_id);
                Ok(AdmitOutcome::Publish)
            }
            Lifecycle::Expired
                if old.is_some_and(|old| {
                    old.lifecycle == Lifecycle::Active
                        && old.payload == product.payload
                        && old.lineage == product.lineage
                }) && product.created_utc == product.effective_utc
                    && product.expiry_utc == Some(product.created_utc) =>
            {
                skipped_head.remove(&product.product_id);
                if old_store.is_none() {
                    Ok(AdmitOutcome::SkipTerminal)
                } else {
                    Ok(AdmitOutcome::Publish)
                }
            }
            _ => Err(bad(
                "regional desktop nowcast terminal does not preserve the original body",
            )),
        }
    }

    fn active_field(&self, product: &ProductEnvelope) -> Result<DirectMotionNowcast, BackendError> {
        let field: DirectMotionNowcast =
            serde_json::from_value(product.payload.clone()).map_err(bad)?;
        field.validate().map_err(bad)?;
        if field.schema_version != LIVE_SCHEMA
            || field.config != self.owner.config
            || field.session_start_unix_nanos != self.owner.start_unix_nanos
            || field.include_mmi
            || field.configuration_sha256 != self.owner.producer.configuration_sha256.to_hex()
            || field.product_id != product.product_id.as_str()
            || field.revision != product.revision.get()
            || field.available_at_unix_nanos != product.created_utc.unix_nanos()
            || product.created_utc != product.effective_utc
            || product.expiry_utc.map(|t| t.unix_nanos()) != Some(field.expiry_unix_nanos)
            || field.inputs.len() != product.lineage.len()
            || field
                .inputs
                .iter()
                .zip(&product.lineage)
                .any(|(input, pin)| {
                    pin.kind != eew_protocol::LineageKind::Product
                        || pin.id.as_str()
                            != format!("{}:{}", input.motion.observation_id, input.revision)
                        || pin
                            .sha256
                            .is_none_or(|sha| sha.to_hex() != input.payload_sha256)
                })
        {
            return Err(bad(
                "regional desktop nowcast body, config, or original input pins mismatch",
            ));
        }
        Ok(field)
    }

    /// Each committed cut exposes both measures or neither.
    pub(crate) fn validate_pair(&self, store: &ProductStore) -> Result<(), BackendError> {
        let heads = store.current_products();
        let mut pair = heads.into_iter().filter(|p| self.owns(p));
        let Some(first) = pair.next() else {
            return Ok(());
        };
        let second = pair
            .next()
            .ok_or_else(|| bad("regional desktop nowcast is missing a measure"))?;
        let decoded = |p: &ProductEnvelope| -> Result<DirectMotionNowcast, BackendError> {
            serde_json::from_value(p.payload.clone()).map_err(bad)
        };
        let pga = decoded(first)?;
        let pgv = decoded(second)?;
        let episode = |id: &str| id.rsplit_once('.').map(|(stem, _)| stem.to_owned());
        if pair.next().is_some()
            || pga.measure != MotionMeasure::Pga
            || pgv.measure != MotionMeasure::Pgv
            || episode(&pga.product_id) != episode(&pgv.product_id)
            || pga.revision != pgv.revision
            || pga.inputs != pgv.inputs
            || pga.live_timing != pgv.live_timing
            || first.created_utc != second.created_utc
            || first.expiry_utc != second.expiry_utc
        {
            return Err(bad("regional desktop nowcast has a mismatched PGA/PGV cut"));
        }
        Ok(())
    }
}
