//! Finite source and arrival revisions from admitted native station picks.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result, ensure};
use eew_backend::{live_station::motion, site::policy::PolicyRule, source::live::Publisher};
use eew_core::{Clock, ClockReading, ComponentGroupRetirement, NormalizedWaveformRecord};
use eew_ingest::SeedLinkStationKey;
use eew_protocol::{OpaqueId, ProducerIdentity, ProductEnvelope, ProductKind};
use serde_json::{Value, json};

use super::{
    AuthorityClock, SourceSelection, conditional_policy, derived, hash, site_arrivals,
    source_prediction,
};
use std::collections::BTreeMap;

const JOURNAL_NAME: &str = "regional-source.journal";
pub(super) const CONFIG_NAME: &str = "regional-source-config.json";

pub(super) fn declaration(selection: &SourceSelection, bytes: &[u8]) -> Value {
    let mut value = derived::declaration(JOURNAL_NAME);
    value["authority"] = json!(selection.authority);
    value["original_config_sha256"] = json!(hash(bytes));
    value["original_config"] = json!(CONFIG_NAME);
    value["input"] = json!(
        "verified selected station epochs and original candidate and pick revisions admitted to the ordered station journal"
    );
    value
}

pub(super) type Dispatch = derived::Dispatch<Work>;
pub(super) struct Run {
    source: derived::Run<Source>,
    sites: Option<site_arrivals::Run>,
    prediction: Option<source_prediction::Run>,
    policy: Option<conditional_policy::Run>,
}

impl Run {
    pub(super) fn dispatch(&self) -> &Dispatch {
        &self.source.dispatch
    }

    pub(super) async fn finish(self) -> Value {
        let mut source = self.source.finish().await;
        let upstream_closed =
            source["journal_terminal_state"] == "closed" && source["failure"].is_null();
        if let Some(sites) = self.sites {
            if !upstream_closed {
                sites
                    .dispatch
                    .status
                    .fail("regional source upstream unconfirmed or failed");
            }
            source["site_references"] = sites.finish().await;
        }
        if let Some(prediction) = self.prediction {
            if !upstream_closed {
                prediction
                    .dispatch
                    .status
                    .fail("regional source upstream unconfirmed or failed");
            }
            source["predictions"] = prediction.finish().await;
        }
        if let Some(policy) = self.policy {
            let parents_closed = [&source["site_references"], &source["predictions"]]
                .into_iter()
                .all(|track| {
                    track["journal_terminal_state"] == "closed" && track["failure"].is_null()
                });
            if !upstream_closed || !parents_closed {
                policy
                    .dispatch
                    .status
                    .fail("regional conditional policy parents unconfirmed or failed");
            }
            source["conditional_policy"] = policy.finish().await;
        }
        source
    }
}

#[derive(Clone)]
pub(super) struct Work {
    record: Option<Arc<NormalizedWaveformRecord>>,
    products: Vec<ProductEnvelope>,
    retirements: Vec<ComponentGroupRetirement>,
    station: SeedLinkStationKey,
    reset: Option<Reset>,
}

#[derive(Clone, Copy)]
pub(super) enum Reset {
    SelectedGenerationChanged,
    StationProcessingFailed,
}

pub(super) fn offer(
    dispatch: &Dispatch,
    station: &SeedLinkStationKey,
    record: Option<Arc<NormalizedWaveformRecord>>,
    products: &[ProductEnvelope],
    retirements: &[(ComponentGroupRetirement, usize)],
    reset: Option<Reset>,
) {
    let products = products.iter().filter(|product| {
        matches!(
            product.product_kind,
            ProductKind::DetectionObservation | ProductKind::PhasePick
        )
    });
    if reset.is_some()
        || record.is_some()
        || !retirements.is_empty()
        || products.clone().next().is_some()
    {
        dispatch.offer(Work {
            station: station.clone(),
            record,
            products: products.cloned().collect(),
            retirements: retirements
                .iter()
                .map(|(closed, _)| closed.clone())
                .collect(),
            reset,
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start(
    root: &Path,
    minimum_free_bytes: u64,
    mut producer: ProducerIdentity,
    selection: &SourceSelection,
    bytes: &[u8],
    started: ClockReading,
    bindings: crate::regional_station::DetectorBindings,
    station_scoped: bool,
    clock: Arc<AuthorityClock>,
    sites: Option<site_arrivals::Configuration>,
    prediction: Option<source_prediction::Configuration>,
    policy: Option<conditional_policy::Configuration>,
) -> Result<Run> {
    let mut header = json!({"selection":declaration(selection, bytes)});
    let publisher = if station_scoped {
        header["station_detector_configurations"] =
            json!(crate::regional_station::station_detector_pins(&bindings));
        Publisher::new_regional_station_scoped(
            &producer,
            bytes,
            &selection.authority,
            started.utc.utc(),
            bindings,
        )?
    } else {
        let first = bindings
            .values()
            .next()
            .context("verified source requires a station configuration")?;
        producer.configuration_sha256 = first.configuration_sha256;
        header["station_detector_configuration_sha256"] = json!(producer.configuration_sha256);
        Publisher::new_regional(&producer, bytes, &selection.authority, started.utc.utc())?
    };
    header["configuration_sha256"] = json!(publisher.summary.configuration_sha256);
    let policy = policy
        .map(|config| {
            ensure!(
                matches!(&config.policy.profile().rule, PolicyRule::ConditionalSource { velocity_model, .. }
                    if velocity_model == &publisher.summary.config.source.fitting.model),
                "conditional source policy velocity model differs from the regional source"
            );
            conditional_policy::start(
                root,
                minimum_free_bytes,
                producer.clone(),
                config,
                started,
                clock.clone(),
            )
        })
        .transpose()?;
    let prediction = prediction
        .map(|configuration| {
            source_prediction::start(
                root,
                minimum_free_bytes,
                configuration,
                &publisher.summary,
                started,
                clock.clone(),
                policy.as_ref().map(|(_, parents)| parents.clone()),
            )
        })
        .transpose()?;
    let sites = sites
        .map(|sites| {
            site_arrivals::start(
                root,
                minimum_free_bytes,
                producer,
                sites,
                &publisher.summary,
                started,
                clock.clone(),
                policy.as_ref().map(|(_, parents)| parents.clone()),
            )
        })
        .transpose()?;
    let source = derived::Run::start(
        root,
        minimum_free_bytes,
        Source {
            publisher,
            sites: sites.as_ref().map(|run| run.dispatch.clone()),
            prediction: prediction.as_ref().map(|run| run.dispatch.clone()),
        },
        started,
        clock,
        header,
        None,
    )?;
    Ok(Run {
        source,
        sites,
        prediction,
        policy: policy.map(|(run, _)| run),
    })
}

pub(super) struct Source {
    publisher: Publisher,
    sites: Option<site_arrivals::Dispatch>,
    prediction: Option<source_prediction::Dispatch>,
}

impl derived::Input for Work {
    fn accounted_bytes(&self) -> Result<usize> {
        let record_bytes = self.record.as_ref().map_or(0, |record| {
            // Overestimate the original and physical sample storage at eight
            // bytes per value. The StationXML allocation is independently bounded.
            record
                .admitted_miniseed()
                .raw_record()
                .len()
                .saturating_add(record.original_samples().len().saturating_mul(16))
        });
        Ok(record_bytes
            .saturating_add(derived::product_bytes(&self.products)?)
            .saturating_add(serde_json::to_vec(&self.retirements)?.len()))
    }

    fn withdrawal_trigger(&self) -> Option<(&'static str, &SeedLinkStationKey)> {
        self.reset.map(|reset| {
            let trigger = match reset {
                Reset::SelectedGenerationChanged => "selected_station_generation_changed",
                Reset::StationProcessingFailed => "station_processing_failure",
            };
            (trigger, &self.station)
        })
    }
}

impl derived::Track for Source {
    type Input = Work;
    const NAME: &'static str = "source";
    const UPDATE: &'static str = "native_source_update";
    const JOURNAL_FILE: &'static str = "regional-source.jsonl";

    fn update(&mut self, work: Option<&Work>, clock: &dyn Clock) -> Result<Vec<ProductEnvelope>> {
        let Some(work) = work else {
            return Ok(self.publisher.update(&[], clock)?);
        };
        for retirement in &work.retirements {
            self.publisher.retire_regional_receiver_group(retirement);
        }
        if work.reset.is_some() {
            return Ok(self
                .publisher
                .reset_stations(std::slice::from_ref(&work.station), clock)?);
        }
        if let Some(record) = &work.record {
            ensure!(
                record.capture().is_some(),
                "regional source epoch requires verified raw custody"
            );
            self.publisher.register(record, clock)?;
        }
        Ok(self
            .publisher
            .update_station(&work.station, &work.products, clock)?)
    }

    fn withdraw(
        &mut self,
        confirmed: &[ProductEnvelope],
        reading: ClockReading,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>> {
        if let Some(sites) = self.sites.take() {
            site_arrivals::offer(&sites, &BTreeMap::new());
        }
        if let Some(prediction) = self.prediction.take() {
            source_prediction::upstream_closed(&prediction);
        }
        Ok(motion::withdrawals(confirmed, reading, reason)?)
    }

    fn fit_retry_at(&self) -> Option<eew_domain::MonotonicTimestamp> {
        self.publisher
            .fit_retry()
            .map(|retry| retry.retry_at_monotonic)
    }

    fn take_fit_work_transition(&mut self) -> Option<eew_backend::source::live::FitWorkTransition> {
        self.publisher.take_fit_work_transition()
    }

    fn admitted(&self, heads: &BTreeMap<OpaqueId, ProductEnvelope>) {
        if let Some(sites) = &self.sites {
            site_arrivals::offer(sites, heads);
        }
    }

    fn admitted_batch(&self, products: &[ProductEnvelope]) {
        if let Some(prediction) = &self.prediction {
            source_prediction::offer(prediction, products);
        }
    }

    fn summary(&self) -> Value {
        let mut summary = json!(&self.publisher.summary);
        if let Some(refusals) = self.publisher.availability_refusals() {
            summary["input_availability_refusals"] = json!(refusals);
        }
        summary
    }
}
