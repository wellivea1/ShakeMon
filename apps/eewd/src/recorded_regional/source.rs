//! The existing bounded source publisher driven by the recorded station timeline.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result};
use eew_backend::{BackendError, source::live};
use eew_core::{ClockReading, ComponentInputDisposition, ManualClock, NormalizedWaveformRecord};
use eew_ingest::SeedLinkStationKey;
use eew_protocol::{ProducerIdentity, ProductEnvelope, Sha256Hex};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{RecordOutput, RecordedHost, read_track_configuration};
use crate::regional_station::RegionalStationUpdate;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    path: PathBuf,
    sha256: String,
    pub authority: String,
}

impl Selection {
    pub fn read(&self) -> Result<Vec<u8>> {
        read_track_configuration(
            &self.path,
            &self.sha256,
            live::MAX_CONFIG_BYTES,
            "native source",
        )
    }
}

pub(super) struct Track {
    source: live::Publisher,
    declaration: Value,
}

impl Track {
    pub fn new(
        host: &RecordedHost,
        mut producer: ProducerIdentity,
        bytes: &[u8],
        authority: &str,
        reading: ClockReading,
        station_scoped: bool,
    ) -> Result<Self> {
        let mut stations = host.runtime.detector_configurations();
        let (source, pins) = if station_scoped {
            let configured = stations
                .map(|(station, hash, response_profile)| {
                    Ok((
                        station.clone(),
                        live::StationDetectorConfiguration {
                            configuration_sha256: Sha256Hex::parse(hash)
                                .map_err(anyhow::Error::msg)?,
                            response_profile,
                        },
                    ))
                })
                .collect::<Result<BTreeMap<_, _>>>()?;
            let pins = configured
                .iter()
                .map(|(station, configuration)| {
                    json!({
                        "network":station.network(), "station":station.station(),
                        "configuration_sha256":configuration.configuration_sha256,
                        "response_profile":configuration.response_profile,
                    })
                })
                .collect::<Vec<_>>();
            (
                live::Publisher::new_recorded_station_scoped(
                    &producer,
                    bytes,
                    authority,
                    reading.utc.utc(),
                    configured,
                )?,
                Some(pins),
            )
        } else {
            let (_, hash, _) = stations.next().context("recorded station owner")?;
            producer.configuration_sha256 = Sha256Hex::parse(hash).map_err(anyhow::Error::msg)?;
            (
                live::Publisher::new_recorded(&producer, bytes, authority, reading.utc.utc())?,
                None,
            )
        };
        let mut declaration = json!({
            "authority":authority,
            "original_config_sha256":source.summary.original_config_sha256,
            "configuration_sha256":source.summary.configuration_sha256,
        });
        if let Some(pins) = pins {
            declaration["station_detector_configurations"] = json!(pins);
        }
        Ok(Self {
            source,
            declaration,
        })
    }

    pub fn declaration(&self) -> &Value {
        &self.declaration
    }

    pub fn summary(&self) -> &live::Summary {
        &self.source.summary
    }

    pub fn observe(
        &mut self,
        station: &SeedLinkStationKey,
        record: Option<&NormalizedWaveformRecord>,
        update: &RegionalStationUpdate,
        reading: ClockReading,
        deliveries: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        if update.failure.is_some() {
            return self.withdraw_stations(
                std::slice::from_ref(station),
                reading,
                deliveries,
                "station_processing_failure",
                output,
            );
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
            self.source
                .update_station(station, &update.products, &clock)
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
        self.record(result, reading, deliveries, Some((reason, &[])), output)
    }

    pub fn withdraw_stations(
        &mut self,
        stations: &[SeedLinkStationKey],
        reading: ClockReading,
        deliveries: u64,
        reason: &str,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let clock = ManualClock::new(reading.utc, reading.monotonic);
        let result = self.source.reset_stations(stations, &clock);
        self.record(
            result,
            reading,
            deliveries,
            Some((reason, stations)),
            output,
        )
    }

    fn record(
        &mut self,
        result: Result<Vec<ProductEnvelope>, BackendError>,
        reading: ClockReading,
        deliveries: u64,
        withdrawal: Option<(&str, &[SeedLinkStationKey])>,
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
            let mut row = json!({
                "record_type":"native_source_update", "processing_clock":reading,
                "after_delivery_count":deliveries, "withdrawal_trigger":withdrawal.map(|(reason, _)| reason),
                "source_failure":failure, "products":products, "warning_capability":false,
            });
            if let Some((_, stations)) = withdrawal
                && !stations.is_empty()
            {
                row["withdrawal_stations"] = json!(
                    stations
                        .iter()
                        .map(|station| json!({
                            "network":station.network(), "station":station.station(),
                        }))
                        .collect::<Vec<_>>()
                );
            }
            output.record(&row)?;
        }
        Ok(())
    }
}
