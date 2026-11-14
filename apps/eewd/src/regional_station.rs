//! Recorded regional ingress into separately owned station processors.
//!
//! The initial adapter deliberately keeps one selected delivery per station.
//! Redundant inputs are inspected, never silently added as independent science.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use anyhow::{Result, ensure};
use eew_backend::live_station::DevelopmentStationProcessor;
use eew_core::{Clock, NormalizedWaveformRecord};
use eew_ingest::{AdmittedChannelEpoch, SeedLinkStationKey};
use eew_protocol::{ProducerIdentity, ProductEnvelope};
use serde::Serialize;

pub const MAX_REGIONAL_STATIONS: usize = 64;
const MAX_STATION_CHANNELS: usize = 16;

struct Station {
    connection: String,
    processor: DevelopmentStationProcessor,
    latest: BTreeMap<String, Arc<NormalizedWaveformRecord>>,
    failure: Option<String>,
}

pub struct RegionalStationRuntime {
    stations: BTreeMap<SeedLinkStationKey, Station>,
    last_clock: Option<eew_domain::MonotonicTimestamp>,
    authority_failure: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionalDeliveryDisposition {
    Processed,
    EquivalentRedundant,
    ConflictingRedundant,
    UnprovedRedundant,
    StationFailed,
}

pub struct RegionalStationUpdate {
    pub disposition: RegionalDeliveryDisposition,
    pub products: Vec<ProductEnvelope>,
    pub failure: Option<String>,
}

impl RegionalStationRuntime {
    pub fn new(
        assignments: Vec<(SeedLinkStationKey, String)>,
        producer: ProducerIdentity,
    ) -> Result<Self> {
        ensure!(
            !assignments.is_empty() && assignments.len() <= MAX_REGIONAL_STATIONS,
            "regional ingress requires 1..={MAX_REGIONAL_STATIONS} station assignments"
        );
        let mut stations = BTreeMap::new();
        for (key, connection) in assignments {
            ensure!(!connection.is_empty(), "empty selected connection");
            ensure!(
                !stations.contains_key(&key),
                "duplicate regional station assignment"
            );
            stations.insert(
                key,
                Station {
                    connection,
                    processor: DevelopmentStationProcessor::new(producer.clone())?,
                    latest: BTreeMap::new(),
                    failure: None,
                },
            );
        }
        Ok(Self {
            stations,
            last_clock: None,
            authority_failure: None,
        })
    }

    fn observe_clock(&mut self, clock: &dyn Clock) -> Result<()> {
        if let Some(reason) = &self.authority_failure {
            anyhow::bail!(reason.clone());
        }
        let now = match clock.now() {
            Ok(now) => now.monotonic,
            Err(error) => {
                self.authority_failure = Some(error.to_string());
                return Err(error.into());
            }
        };
        if self.last_clock.is_some_and(|last| now < last) {
            let reason = "regional processing authority clock moved backwards";
            self.authority_failure = Some(reason.to_owned());
            anyhow::bail!(reason);
        }
        self.last_clock = Some(now);
        Ok(())
    }

    fn complete_clock(&mut self, clock: &ProcessingClock<'_>) -> Result<()> {
        let state = match clock.state.lock() {
            Ok(state) => state,
            Err(_) => {
                self.authority_failure =
                    Some("regional processing clock state poisoned".to_owned());
                anyhow::bail!("regional processing clock state poisoned");
            }
        };
        if let Some(reason) = &state.failure {
            self.authority_failure = Some(reason.clone());
            anyhow::bail!(reason.clone());
        }
        self.last_clock = state.last;
        Ok(())
    }

    pub fn ingest(
        &mut self,
        connection: &str,
        record: Arc<NormalizedWaveformRecord>,
        clock: &dyn Clock,
    ) -> Result<RegionalStationUpdate> {
        let clock = ProcessingClock::new(clock, self.last_clock);
        self.observe_clock(&clock)?;
        let source = record.admitted_miniseed().source();
        let key = SeedLinkStationKey::new(source.network(), source.station())?;
        let station = self
            .stations
            .get_mut(&key)
            .ok_or_else(|| anyhow::anyhow!("unassigned regional station"))?;
        let channel = source.source().canonical().to_owned();
        if connection != station.connection {
            let disposition = match station.latest.get(&channel) {
                Some(primary) if same_interval(primary, &record) => {
                    if equivalent(primary, &record) {
                        RegionalDeliveryDisposition::EquivalentRedundant
                    } else {
                        RegionalDeliveryDisposition::ConflictingRedundant
                    }
                }
                _ => RegionalDeliveryDisposition::UnprovedRedundant,
            };
            return Ok(RegionalStationUpdate {
                disposition,
                products: Vec::new(),
                failure: None,
            });
        }
        if !station.latest.contains_key(&channel) && station.latest.len() >= MAX_STATION_CHANNELS {
            station.failure = Some("station channel capacity".to_owned());
        }
        let update = if let Some(reason) = &station.failure {
            station_failure(reason)
        } else {
            match station.processor.ingest(&record, &clock) {
                Ok(products) => {
                    station.latest.insert(channel, record);
                    RegionalStationUpdate {
                        disposition: RegionalDeliveryDisposition::Processed,
                        products,
                        failure: None,
                    }
                }
                Err(error) => {
                    station.failure = Some(error.to_string());
                    station.latest.clear();
                    station_failure(&error.to_string())
                }
            }
        };
        self.complete_clock(&clock)?;
        Ok(update)
    }

    /// A delivery failure invalidates only stations selected from that connection.
    /// This is not automatic failover: an unproved secondary cannot replace it.
    pub fn invalidate_connection(&mut self, connection: &str) -> Result<()> {
        for station in self
            .stations
            .values_mut()
            .filter(|s| s.connection == connection)
        {
            station.processor.invalidate()?;
            station.latest.clear();
            station.failure = None;
        }
        Ok(())
    }

    pub fn advance(
        &mut self,
        clock: &dyn Clock,
        finish: bool,
    ) -> Result<Vec<(SeedLinkStationKey, RegionalStationUpdate)>> {
        let clock = ProcessingClock::new(clock, self.last_clock);
        self.observe_clock(&clock)?;
        let updates = self
            .stations
            .iter_mut()
            .map(|(key, station)| {
                if let Some(reason) = &station.failure {
                    return (key.clone(), station_failure(reason));
                }
                let result = if finish {
                    station.processor.finish(&clock)
                } else {
                    station.processor.advance(&clock)
                };
                let update = match result {
                    Ok(products) => RegionalStationUpdate {
                        disposition: RegionalDeliveryDisposition::Processed,
                        products,
                        failure: None,
                    },
                    Err(error) => {
                        station.failure = Some(error.to_string());
                        station.latest.clear();
                        station_failure(&error.to_string())
                    }
                };
                (key.clone(), update)
            })
            .collect();
        self.complete_clock(&clock)?;
        Ok(updates)
    }

    pub fn summaries(&self) -> Vec<RegionalStationSummary> {
        self.stations
            .iter()
            .map(|(key, station)| RegionalStationSummary {
                network: key.network().to_owned(),
                station: key.station().to_owned(),
                selected_connection: station.connection.clone(),
                processing: station.processor.summary().clone(),
                runtime_failure: station.failure.clone(),
            })
            .collect()
    }
}

#[derive(Debug, Serialize)]
pub struct RegionalStationSummary {
    pub network: String,
    pub station: String,
    pub selected_connection: String,
    pub processing: eew_backend::live_station::Summary,
    pub runtime_failure: Option<String>,
}

fn station_failure(reason: &str) -> RegionalStationUpdate {
    RegionalStationUpdate {
        disposition: RegionalDeliveryDisposition::StationFailed,
        products: Vec::new(),
        failure: Some(reason.to_owned()),
    }
}

/// Observes every real kernel clock read, including errors after admission.
/// Results are withheld globally if this authority fails anywhere in the call.
/// It never substitutes authored readings or changes measured processing time.
struct ProcessingClock<'a> {
    inner: &'a dyn Clock,
    state: Mutex<ProcessingClockState>,
}
struct ProcessingClockState {
    last: Option<eew_domain::MonotonicTimestamp>,
    failure: Option<String>,
}
impl<'a> ProcessingClock<'a> {
    fn new(inner: &'a dyn Clock, last: Option<eew_domain::MonotonicTimestamp>) -> Self {
        Self {
            inner,
            state: Mutex::new(ProcessingClockState {
                last,
                failure: None,
            }),
        }
    }
}
impl Clock for ProcessingClock<'_> {
    fn now(&self) -> Result<eew_core::ClockReading, eew_core::ClockError> {
        let result = self.inner.now();
        let mut state = self
            .state
            .lock()
            .map_err(|_| eew_core::ClockError::Poisoned)?;
        match &result {
            Ok(reading) => {
                if state.last.is_some_and(|last| reading.monotonic < last) {
                    state.failure.get_or_insert_with(||"regional processing authority clock moved backwards inside scientific processing".to_owned());
                }
                state.last = Some(reading.monotonic);
            }
            Err(error) => {
                state.failure.get_or_insert_with(|| error.to_string());
            }
        }
        result
    }
}

fn same_interval(a: &NormalizedWaveformRecord, b: &NormalizedWaveformRecord) -> bool {
    let (a, b) = (a.admitted_miniseed(), b.admitted_miniseed());
    a.start_time_utc() == b.start_time_utc()
        && a.expected_next_sample_time_utc() == b.expected_next_sample_time_utc()
        && a.effective_sample_rate_hz() == b.effective_sample_rate_hz()
}

fn equivalent(a: &NormalizedWaveformRecord, b: &NormalizedWaveformRecord) -> bool {
    let (sa, sb) = (a.summary(), b.summary());
    sa.original_sample_type == sb.original_sample_type
        && sa.original_sample_count == sb.original_sample_count
        && sa.original_sample_bits_sha256 == sb.original_sample_bits_sha256
        && sa.timing_quality == sb.timing_quality
        && sa.metadata_admission_conventions == sb.metadata_admission_conventions
        && equivalent_metadata(a.metadata().epoch(), b.metadata().epoch())
}

fn equivalent_metadata(a: &AdmittedChannelEpoch, b: &AdmittedChannelEpoch) -> bool {
    a.source().canonical() == b.source().canonical()
        && a.start_utc() == b.start_utc()
        && a.end_utc() == b.end_utc()
        && a.sample_rate_hz() == b.sample_rate_hz()
        && a.latitude_degrees() == b.latitude_degrees()
        && a.longitude_degrees() == b.longitude_degrees()
        && a.elevation_meters() == b.elevation_meters()
        && a.depth_meters() == b.depth_meters()
        && a.azimuth_degrees() == b.azimuth_degrees()
        && a.dip_degrees() == b.dip_degrees()
        && a.sensitivity_value() == b.sensitivity_value()
        && a.sensitivity_frequency_hz() == b.sensitivity_frequency_hz()
        && a.input_units() == b.input_units()
        && a.output_units() == b.output_units()
        && a.response_stage_count() == b.response_stage_count()
        && a.response_sha256() == b.response_sha256()
        && a.calibration_support() == b.calibration_support()
        && a.sensor_model() == b.sensor_model()
        && a.sensor_serial_number() == b.sensor_serial_number()
        && a.data_logger_model() == b.data_logger_model()
        && a.data_logger_serial_number() == b.data_logger_serial_number()
}
