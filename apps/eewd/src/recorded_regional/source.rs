//! The existing bounded source publisher driven by the recorded station timeline.

use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use eew_backend::{BackendError, source::live};
use eew_core::{ClockReading, ComponentInputDisposition, ManualClock, NormalizedWaveformRecord};
use eew_protocol::{ProducerIdentity, ProductEnvelope, Sha256Hex};
use serde::Deserialize;
use serde_json::json;

use super::{RecordOutput, RecordedHost, hash, read_bounded};
use crate::regional_station::RegionalStationUpdate;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    path: PathBuf,
    sha256: String,
    pub authority: String,
}

impl Selection {
    pub fn read(&self) -> Result<Vec<u8>> {
        ensure!(
            self.path.is_absolute(),
            "recorded native source configuration path must be absolute"
        );
        Sha256Hex::parse(&self.sha256).map_err(anyhow::Error::msg)?;
        let bytes = read_bounded(&self.path, live::MAX_CONFIG_BYTES)?;
        ensure!(
            hash(&bytes) == self.sha256,
            "recorded native source configuration SHA-256 differs"
        );
        Ok(bytes)
    }
}

pub(super) struct Track {
    source: live::Publisher,
    pub authority: String,
}

impl Track {
    pub fn new(
        host: &RecordedHost,
        mut producer: ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        reading: ClockReading,
    ) -> Result<Self> {
        let station = host
            .runtime
            .summaries()
            .into_iter()
            .next()
            .context("recorded station owner")?;
        producer.configuration_sha256 = Sha256Hex::parse(&station.processing.configuration_sha256)
            .map_err(anyhow::Error::msg)?;
        let source = live::Publisher::new(&producer, bytes, authority, reading.utc.utc())?;
        Ok(Self {
            source,
            authority: authority.to_owned(),
        })
    }

    pub fn summary(&self) -> &live::Summary {
        &self.source.summary
    }

    pub fn observe(
        &mut self,
        record: Option<&NormalizedWaveformRecord>,
        update: &RegionalStationUpdate,
        reading: ClockReading,
        deliveries: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        if update.failure.is_some() {
            return self.withdraw(reading, deliveries, "station_processing_failure", output);
        }
        let clock = ManualClock::new(reading.utc, reading.monotonic);
        let result = (|| {
            if let Some(record) = record
                && update.input_observation.as_ref().is_some_and(|item| {
                    matches!(item.disposition, ComponentInputDisposition::AcceptedPending)
                })
            {
                self.source.register(record, &clock)?;
            }
            self.source.update(&update.products, &clock)
        })();
        self.record(result, reading, deliveries, None, output)
    }

    pub fn withdraw(
        &mut self,
        reading: ClockReading,
        deliveries: u64,
        reason: &str,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        self.source.invalidate();
        let clock = ManualClock::new(reading.utc, reading.monotonic);
        let result = self.source.update(&[], &clock);
        self.record(result, reading, deliveries, Some(reason), output)
    }

    fn record(
        &mut self,
        result: Result<Vec<ProductEnvelope>, BackendError>,
        reading: ClockReading,
        deliveries: u64,
        reason: Option<&str>,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let (products, failure) = match result {
            Ok(products) => (products, None),
            Err(BackendError::DevelopmentSourceCapacity { reason }) => (
                self.source.disable_after_capacity(&reason, reading)?,
                Some(reason),
            ),
            Err(error) => return Err(error.into()),
        };
        if !products.is_empty() || failure.is_some() {
            output.record(&json!({
                "record_type":"native_source_update", "processing_clock":reading,
                "after_delivery_count":deliveries, "withdrawal_trigger":reason,
                "source_failure":failure, "products":products, "warning_capability":false,
            }))?;
        }
        Ok(())
    }
}
