//! Recorded regional policy over the original independent motion grids.

use crate::{BackendError, identity, site::motion};
use eew_core::{ClockReading, DecisionPolicyClass};
use eew_domain::{ContentHash, EvidenceClass};
use eew_products::direct_motion;
use eew_protocol::{
    MonitoredSite, Operation, ProducerIdentity, ProductEnvelope, ProductStore, ProtocolTimestamp,
    RevisionJournal,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{PolicyConfig, PolicyRule, Runtime};

const PUBLICATION_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Configuration {
    pub(super) site: MonitoredSite,
    pub(super) policy: PolicyConfig,
    pub(super) evidence_class: EvidenceClass,
}

pub(super) fn observed_only(config: &PolicyConfig) -> bool {
    matches!(config.profiles.as_slice(), [profile]
        if profile.rule == PolicyRule::ObservedFiniteWindow
            && profile.policy_class == DecisionPolicyClass::Human)
}

pub struct RecordedObservedPolicy {
    runtime: Runtime,
    producer: ProducerIdentity,
    site: MonitoredSite,
    origin: ClockReading,
    last_original_receipt: Option<ClockReading>,
    heads: Vec<ProductEnvelope>,
}

impl RecordedObservedPolicy {
    pub const MAX_CONFIG_BYTES: usize = 65_536;

    pub fn new(
        producer: ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        origin: ClockReading,
    ) -> Result<Self, BackendError> {
        Self::from_configuration(producer, bytes, authority, origin, None)
    }

    /// Construct an archival policy for a single stopped run's verified clock
    /// pairs. The caller verifies the stopped result and the supplied receipts.
    pub fn new_with_original_receipts(
        producer: ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        origin: ClockReading,
        run_result_sha256: ContentHash,
    ) -> Result<Self, BackendError> {
        Self::from_configuration(producer, bytes, authority, origin, Some(run_result_sha256))
    }

    fn from_configuration(
        producer: ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        origin: ClockReading,
        run_result_sha256: Option<ContentHash>,
    ) -> Result<Self, BackendError> {
        if bytes.len() > Self::MAX_CONFIG_BYTES || authority.is_empty() || authority.len() > 256 {
            return Err(error(
                "recorded observed policy configuration or authority capacity",
            ));
        }
        let Configuration {
            site,
            policy,
            evidence_class,
        } = serde_json::from_slice(bytes).map_err(error)?;
        site.validate().map_err(error)?;
        policy.validate().map_err(error)?;
        if !matches!(
            evidence_class,
            EvidenceClass::ComponentOnly | EvidenceClass::SyntheticFaultInjection
        ) || !observed_only(&policy)
            || !site.active
            || site.updated_utc > ProtocolTimestamp::from_utc(origin.utc.utc())
            || site
                .local_decision_profile_id
                .as_ref()
                .is_some_and(|id| id.as_str() != policy.profiles[0].policy_id)
        {
            return Err(error(
                "recorded policy requires component or authored evidence, one active target and one observed human profile at the series origin",
            ));
        }
        let original = format!("{:x}", Sha256::digest(bytes));
        let epoch_input = match run_result_sha256 {
            Some(result) => serde_json::to_vec(&(
                "recorded-policy-original-receipts/1",
                authority,
                original,
                origin,
                result,
            )),
            None => serde_json::to_vec(&(authority, original, origin)),
        }
        .map_err(error)?;
        let epoch = format!("{:x}", Sha256::digest(epoch_input));
        Ok(Self {
            runtime: Runtime::new_with_clock_basis(
                policy,
                &epoch,
                evidence_class,
                run_result_sha256.is_some(),
            )?,
            producer,
            site,
            origin,
            last_original_receipt: run_result_sha256.map(|_| origin),
            heads: Vec::new(),
        })
    }

    /// Check whether an active decision needs servicing at this cut. Original
    /// receipts use both the committed UTC cap and the monotonic lease.
    pub fn expiry_due(&self, reading: ClockReading) -> bool {
        self.runtime.expiry_due(reading)
    }

    /// Inputs are the current confirmed grid heads from the regional projection.
    /// An empty cut closes episodes while retaining their original history.
    pub fn update(
        &mut self,
        parents: impl IntoIterator<Item = ProductEnvelope>,
        reading: ClockReading,
    ) -> Result<Vec<ProductEnvelope>, BackendError> {
        let now = ProtocolTimestamp::from_utc(reading.utc.utc());
        let position = reading.monotonic.nanos();
        if let Some(last) = self.last_original_receipt {
            if reading.utc < last.utc || reading.monotonic < last.monotonic {
                return Err(error("recorded policy original receipt clock regressed"));
            }
        } else {
            let utc_delta = now
                .unix_nanos()
                .checked_sub(self.origin.utc.utc().unix_nanos());
            let mono_delta = position.checked_sub(self.origin.monotonic.nanos());
            if utc_delta.and_then(|delta| u64::try_from(delta).ok()) != mono_delta
                || mono_delta.is_none()
            {
                return Err(error(
                    "recorded policy requires a consistent authored UTC and monotonic clock",
                ));
            }
        }

        let mut current = Vec::with_capacity(5);
        for parent in parents {
            if current.len() == 2
                || parent.payload_schema_version != direct_motion::LIVE_SCHEMA
                || !parent.lifecycle.is_current()
            {
                return Err(error(
                    "recorded policy requires up to two current original direct grids",
                ));
            }
            current.push(parent);
        }
        current.extend(self.heads.iter().cloned());
        let journal = RevisionJournal::new(
            identity("recorded-regional-policy")?,
            identity("recorded-regional-policy")?,
            3,
        )?;
        let mut store = ProductStore::with_initial_products(journal, current)?;
        let reference = motion::recorded_direct_product(
            &store,
            &self.site,
            &self.producer,
            now,
            position,
            PUBLICATION_BYTES,
        )?;
        if let Some(product) = &reference {
            store.apply(Operation::Upsert, product.clone())?;
        }
        let decisions = self.runtime.products(
            &store,
            &[&self.site],
            &self.producer,
            now,
            position,
            (PUBLICATION_BYTES, 2),
        )?;
        if decisions.len() != 2 && (!decisions.is_empty() || reference.is_some()) {
            return Err(error(
                "bounded recorded policy and evaluation custody were not both admitted",
            ));
        }
        let products = reference.into_iter().chain(decisions).collect::<Vec<_>>();
        for product in &products {
            if let Some(head) = self
                .heads
                .iter_mut()
                .find(|head| head.product_id == product.product_id)
            {
                *head = product.clone();
            } else {
                self.heads.push(product.clone());
            }
        }
        if let Some(last) = &mut self.last_original_receipt {
            *last = reading;
        }
        Ok(products)
    }
}

fn error(value: impl std::fmt::Display) -> BackendError {
    crate::site::SiteRegistryError::Projection {
        reason: value.to_string(),
    }
    .into()
}
