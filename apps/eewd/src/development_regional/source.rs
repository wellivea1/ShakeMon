//! Finite source and arrival revisions from admitted native station picks.

use std::{path::Path, sync::Arc};

use anyhow::{Result, ensure};
use eew_backend::{live_station::motion, source::live::Publisher};
use eew_core::{Clock, ClockReading, ComponentGroupRetirement, NormalizedWaveformRecord};
use eew_ingest::SeedLinkStationKey;
use eew_protocol::{ProducerIdentity, ProductEnvelope, ProductKind, Sha256Hex};
use serde_json::{Value, json};

use super::{AuthorityClock, SourceSelection, derived, hash};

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
pub(super) type Run = derived::Run<Source>;

#[derive(Clone)]
pub(super) struct Work {
    record: Option<Arc<NormalizedWaveformRecord>>,
    products: Vec<ProductEnvelope>,
    retirements: Vec<ComponentGroupRetirement>,
    reset: Option<(Reset, SeedLinkStationKey)>,
}

#[derive(Clone, Copy)]
pub(super) enum Reset {
    SelectedGenerationChanged,
    StationProcessingFailed,
}

pub(super) fn offer(
    dispatch: &Dispatch,
    record: Option<Arc<NormalizedWaveformRecord>>,
    products: &[ProductEnvelope],
    retirements: &[(ComponentGroupRetirement, usize)],
    reset: Option<(Reset, SeedLinkStationKey)>,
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
    detector_config: &str,
    clock: Arc<AuthorityClock>,
) -> Result<Run> {
    producer.configuration_sha256 =
        Sha256Hex::parse(detector_config).map_err(anyhow::Error::msg)?;
    let publisher =
        Publisher::new_regional(&producer, bytes, &selection.authority, started.utc.utc())?;
    let header = json!({
        "selection":declaration(selection, bytes),
        "configuration_sha256":publisher.summary.configuration_sha256,
        "station_detector_configuration_sha256":detector_config,
    });
    Run::start(
        root,
        minimum_free_bytes,
        Source(publisher),
        started,
        clock,
        header,
    )
}

pub(super) struct Source(Publisher);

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
        self.reset.as_ref().map(|(reset, station)| {
            let trigger = match reset {
                Reset::SelectedGenerationChanged => "selected_station_generation_changed",
                Reset::StationProcessingFailed => "station_processing_failure",
            };
            (trigger, station)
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
            return Ok(self.0.update(&[], clock)?);
        };
        for retirement in &work.retirements {
            self.0.retire_regional_receiver_group(retirement);
        }
        if let Some((_, station)) = &work.reset {
            return Ok(self
                .0
                .reset_stations(std::slice::from_ref(station), clock)?);
        }
        if let Some(record) = &work.record {
            ensure!(
                record.capture().is_some(),
                "regional source epoch requires verified raw custody"
            );
            self.0.register(record, clock)?;
        }
        Ok(self.0.update(&work.products, clock)?)
    }

    fn withdraw(
        &mut self,
        confirmed: &[ProductEnvelope],
        reading: ClockReading,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>> {
        Ok(motion::withdrawals(confirmed, reading, reason)?)
    }

    fn summary(&self) -> Value {
        json!(&self.0.summary)
    }
}
