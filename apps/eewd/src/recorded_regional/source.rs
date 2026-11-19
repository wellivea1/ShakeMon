//! The existing bounded source publisher driven by the recorded station timeline.

use std::path::PathBuf;

use anyhow::{Context, Result};
use eew_backend::{BackendError, source::live};
use eew_core::{ClockReading, ComponentInputDisposition, ManualClock, NormalizedWaveformRecord};
use eew_ingest::SeedLinkStationKey;
use eew_protocol::{ProducerIdentity, ProductEnvelope, Sha256Hex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{RecordOutput, RecordedHost, read_track_configuration};
use crate::regional_station::RegionalStationUpdate;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    path: PathBuf,
    sha256: String,
    pub authority: String,
    #[serde(default)]
    pub local_magnitude: bool,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WorkBudget {
    #[default]
    Finite,
    RegionalObservationWindow,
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
    local_magnitude: bool,
}

impl Track {
    pub fn new(
        host: &RecordedHost,
        mut producer: ProducerIdentity,
        bytes: &[u8],
        selection: &Selection,
        reading: ClockReading,
        station_scoped: bool,
        work_budget: WorkBudget,
    ) -> Result<Self> {
        let authority = &selection.authority;
        let mut stations = host.runtime.detector_configurations();
        let regional = work_budget == WorkBudget::RegionalObservationWindow;
        let (source, pins) = if station_scoped {
            let configured = crate::regional_station::station_detector_bindings(stations)?;
            let pins = crate::regional_station::station_detector_pins(&configured);
            let publisher = if selection.local_magnitude {
                live::Publisher::new_regional_station_scoped_with_local_magnitude
            } else if regional {
                live::Publisher::new_regional_station_scoped
            } else {
                live::Publisher::new_recorded_station_scoped
            };
            (
                publisher(&producer, bytes, authority, reading.utc.utc(), configured)?,
                Some(pins),
            )
        } else {
            let (_, hash, _) = stations.next().context("recorded station owner")?;
            producer.configuration_sha256 = Sha256Hex::parse(hash).map_err(anyhow::Error::msg)?;
            let publisher = if regional {
                live::Publisher::new_regional
            } else {
                live::Publisher::new_recorded
            };
            (
                publisher(&producer, bytes, authority, reading.utc.utc())?,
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
        if regional {
            declaration["work_budget"] = json!(work_budget);
        }
        if selection.local_magnitude {
            declaration["local_magnitude"] = json!(true);
        }
        Ok(Self {
            source,
            declaration,
            local_magnitude: selection.local_magnitude,
        })
    }

    pub fn declaration(&self) -> &Value {
        &self.declaration
    }

    pub fn summary(&self) -> &live::Summary {
        &self.source.summary
    }

    pub(super) const fn local_magnitude_enabled(&self) -> bool {
        self.local_magnitude
    }

    pub(super) fn admit_magnitude(
        &mut self,
        station: &SeedLinkStationKey,
        windows: Result<Vec<eew_backend::station_motion::MagnitudeWaveformWindow>, String>,
        reading: ClockReading,
        deliveries: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let windows = match windows {
            Ok(windows) => windows,
            Err(reason) => {
                self.source.retire_regional_magnitude_station(station);
                output.record(&json!({
                    "record_type": "native_magnitude_station_refused",
                    "network": station.network(), "station": station.station(),
                    "after_delivery_count": deliveries,
                    "processing_clock": reading, "reason": reason,
                    "warning_capability": false,
                }))?;
                return Ok(());
            }
        };
        let result = self
            .source
            .admit_regional_magnitude_waveforms(station, windows, reading);
        self.record(
            result.map(|()| Vec::new()),
            reading,
            deliveries,
            None,
            output,
        )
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
        for (retirement, _) in &update.retired_groups {
            self.source.retire_regional_receiver_group(retirement)?;
        }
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
                && let Some(input) = &update.input_observation
                && matches!(
                    input.disposition,
                    ComponentInputDisposition::AcceptedPending
                )
            {
                self.source.register_with_finalized_progress(
                    record,
                    input.prior_finalized_start_utc,
                    &clock,
                )?;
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
        let source_fit_work = self.source.take_fit_work_transition();
        if !products.is_empty() || failure.is_some() || source_fit_work.is_some() {
            let mut row = json!({
                "record_type":"native_source_update", "processing_clock":reading,
                "after_delivery_count":deliveries, "withdrawal_trigger":withdrawal.map(|(reason, _)| reason),
                "source_failure":failure, "products":products, "warning_capability":false,
            });
            if let Some(transition) = source_fit_work {
                row["source_fit_work"] = json!(transition);
            }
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
