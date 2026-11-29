//! Private site references from source heads accepted by the regional journal.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Result, ensure};
use eew_backend::{site::arrival, source::live};
use eew_capture::ImmutableObjectWriter;
use eew_core::{Clock, ClockReading};
use eew_domain::MonotonicTimestamp;
use eew_protocol::{
    MAX_PROTOCOL_MONITORED_SITES, MonitoredSite, OpaqueId, ProducerIdentity, ProductEnvelope,
    ProtocolTimestamp, Sha256Hex, SitePersistencePolicy,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AuthorityClock, conditional_policy, derived, hash};
use crate::recorded_regional::read_track_configuration;

const CONFIG_NAME: &str = "regional-source-sites.json";
const JOURNAL_NAME: &str = "regional-site-arrivals.journal";
const CONFIG_BYTES: usize = 64 * 1024;
const OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    path: PathBuf,
    sha256: String,
}

pub(super) struct Configuration {
    bytes: Vec<u8>,
    sites: Vec<MonitoredSite>,
}

impl Selection {
    pub(super) fn read(&self) -> Result<Configuration> {
        let bytes =
            read_track_configuration(&self.path, &self.sha256, CONFIG_BYTES, "source sites")?;
        let sites: Vec<MonitoredSite> = serde_json::from_slice(&bytes)?;
        ensure!(
            !sites.is_empty() && sites.len() <= usize::try_from(MAX_PROTOCOL_MONITORED_SITES)?,
            "regional source site count"
        );
        let mut ids = BTreeSet::new();
        for site in &sites {
            site.validate()?;
            ensure!(
                site.persistence == SitePersistencePolicy::LocalFile,
                "regional source site snapshots require local-file persistence"
            );
            ensure!(ids.insert(&site.site_id), "duplicate regional source site");
        }
        Ok(Configuration { bytes, sites })
    }
}

impl Configuration {
    pub(super) fn contains(&self, site: &MonitoredSite) -> bool {
        self.sites.contains(site)
    }

    pub(super) fn validate_time(&self, started: ClockReading) -> Result<()> {
        ensure!(
            self.sites
                .iter()
                .all(|site| site.updated_utc <= ProtocolTimestamp::from_utc(started.utc.utc())),
            "regional source site revision is ahead of the run"
        );
        Ok(())
    }
}

pub(super) type Dispatch = derived::Dispatch<Work>;
pub(super) type Run = derived::Run<References>;

#[derive(Clone)]
pub(super) struct Work(Vec<ProductEnvelope>);

impl derived::Input for Work {
    fn accounted_bytes(&self) -> Result<usize> {
        derived::product_bytes(&self.0)
    }
}

pub(super) fn offer(dispatch: &Dispatch, source: &BTreeMap<OpaqueId, ProductEnvelope>) {
    dispatch.offer(Work(
        source
            .values()
            .filter(|product| {
                product.payload_schema_version != eew_backend::source::live::SOURCE_MAGNITUDE_SCHEMA
            })
            .cloned()
            .collect(),
    ));
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start(
    root: &Path,
    minimum_free: u64,
    mut producer: ProducerIdentity,
    configuration: Configuration,
    source: &live::Summary,
    started: ClockReading,
    clock: Arc<AuthorityClock>,
    policy: Option<conditional_policy::Parents>,
    show_on_desktop: bool,
) -> Result<(Run, Option<arrival::RegionalSiteArrivalsReceiver>)> {
    let site_hash = hash(&configuration.bytes);
    let mut original = ImmutableObjectWriter::create(root, CONFIG_NAME)?;
    original.write(&configuration.bytes)?;
    original.promote()?;
    producer.component = "eewd/regional-site-arrivals".to_owned();
    producer.configuration_sha256 = Sha256Hex::parse(&hash(&serde_json::to_vec(&(
        "regional-site-arrivals/1",
        &source.configuration_sha256,
        &site_hash,
    ))?))
    .map_err(anyhow::Error::msg)?;
    let mut selection = derived::declaration(JOURNAL_NAME);
    selection["site_configuration_sha256"] = json!(site_hash);
    selection["site_configuration"] = json!(CONFIG_NAME);
    selection["source_configuration_sha256"] = json!(source.configuration_sha256);
    selection["configuration_sha256"] = json!(producer.configuration_sha256);
    selection["site_count"] = json!(configuration.sites.len());
    selection["maximum_projection_bytes"] = json!(OUTPUT_BYTES);
    let (view, receiver) = if show_on_desktop {
        let (view, receiver) =
            arrival::regional_publication_channel(&producer, source, &configuration.sites)?;
        (Some(view), Some(receiver))
    } else {
        (None, None)
    };
    let engine = References {
        view,
        producer,
        source: source.clone(),
        sites: configuration.sites,
        parents: Vec::new(),
        previous: BTreeMap::new(),
        policy,
    };
    let run = Run::start(
        root,
        derived::journal_storage(minimum_free, None),
        engine,
        started,
        clock,
        json!({"selection": selection}),
        None,
    )?;
    run.dispatch.offer(Work(Vec::new()));
    Ok((run, receiver))
}

pub(super) struct References {
    view: Option<live::RegionalSourceSender>,
    producer: ProducerIdentity,
    source: live::Summary,
    sites: Vec<MonitoredSite>,
    parents: Vec<ProductEnvelope>,
    previous: BTreeMap<OpaqueId, ProductEnvelope>,
    policy: Option<conditional_policy::Parents>,
}

impl References {
    fn publish_to_view(&self, products: &[ProductEnvelope]) {
        if let Some(view) = &self.view
            && let Err(error) = view.offer_admitted(products)
        {
            tracing::warn!(%error, "regional site arrival desktop relay withheld");
        }
    }
}

impl derived::Track for References {
    type Input = Work;
    const NAME: &'static str = "site arrivals";
    const UPDATE: &'static str = "native_site_arrival_update";
    const JOURNAL_FILE: &'static str = "regional-site-arrivals.jsonl";
    const ADMISSION_CLOCK: &'static str = "source_dispatch_clock";

    fn update(&mut self, work: Option<&Work>, clock: &dyn Clock) -> Result<Vec<ProductEnvelope>> {
        if let Some(work) = work {
            self.parents.clone_from(&work.0);
        } else {
            let now = clock.now()?.monotonic;
            if !self.previous.values().any(|parent| {
                parent.payload["clock"]["expiry_monotonic"]
                    .as_u64()
                    .is_some_and(|expiry| now.nanos() >= expiry)
            }) {
                return Ok(Vec::new());
            }
        }
        let changes = arrival::regional_products(
            &self.parents,
            &self.previous,
            &self.sites.iter().collect::<Vec<_>>(),
            &self.producer,
            &self.source,
            clock,
            OUTPUT_BYTES,
        )?;
        for product in &changes {
            self.previous
                .insert(product.product_id.clone(), product.clone());
        }
        Ok(changes)
    }

    fn publication_expiry(
        product: &ProductEnvelope,
        _batch: &[ProductEnvelope],
    ) -> Result<Option<MonotonicTimestamp>> {
        Ok(arrival::regional_expiry(product)?)
    }

    fn withdraw(
        &mut self,
        confirmed: &[ProductEnvelope],
        reading: ClockReading,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>> {
        Ok(arrival::regional_withdrawals(confirmed, reading, reason)?)
    }

    fn summary(&self) -> Value {
        json!({"site_count":self.sites.len(),"configuration_sha256":self.producer.configuration_sha256,
            "source_configuration_sha256":self.source.configuration_sha256,"warning_capability":false})
    }

    fn admitted(&self, heads: &BTreeMap<OpaqueId, ProductEnvelope>) {
        if let Some(policy) = &self.policy {
            policy.arrivals(heads);
        }
    }

    fn admitted_batch(&self, products: &[ProductEnvelope]) {
        self.publish_to_view(products);
    }

    fn terminal_admitted(&self, products: &[ProductEnvelope]) {
        self.publish_to_view(products);
    }

    fn stopped(&self) {
        if let Some(policy) = &self.policy {
            policy.closed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn site_snapshot_refuses_session_only_records_and_duplicate_targets() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("sites.json");
        let stamp = ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(
            1_800_000_000_000_000_000,
        )?);
        let site = json!({
            "schema_version":eew_protocol::MONITORED_SITE_STATE_SCHEMA,
            "site_id":"authored.private","revision":1,"label":"Authored site",
            "latitude_degrees":34.0,"longitude_degrees":-118.0,
            "horizontal_uncertainty_metres":100.0,"location_source":"manual",
            "acquired_utc":stamp,"created_utc":stamp,"updated_utc":stamp,
            "persistence":"local_file","privacy":"private_local_exact","active":true,
        });
        let mut session = site.clone();
        session["persistence"] = json!("session_only");
        for (sites, reason) in [
            (json!([session]), "local-file persistence"),
            (
                json!([site.clone(), site]),
                "duplicate regional source site",
            ),
        ] {
            let bytes = serde_json::to_vec(&sites)?;
            std::fs::write(&path, &bytes)?;
            let selection = Selection {
                path: path.clone(),
                sha256: hash(&bytes),
            };
            let failure = selection
                .read()
                .err()
                .context("invalid snapshot was accepted")?;
            assert!(failure.to_string().contains(reason), "{failure}");
        }
        Ok(())
    }
}
