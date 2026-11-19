//! Recorded-only count diagnostics, isolated from native picks and source association.
use super::{RecordOutput, Topology};
use anyhow::{Context, Result};
use eew_backend::live_station::vertical_counts::{CountAssembly, SOURCES, Station, Update};
use eew_core::{ClockReading, ManualClock, NormalizedWaveformRecord};
use eew_ingest::SeedLinkStationKey;
use eew_protocol::ProducerIdentity;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Selection {
    Enabled(bool),
    Configured(CountAssembly),
}

impl Default for Selection {
    fn default() -> Self {
        Self::Enabled(false)
    }
}

impl Selection {
    pub fn resolve(&self) -> Result<Option<&Self>> {
        match self {
            Self::Enabled(false) => Ok(None),
            Self::Enabled(true) => Ok(Some(self)),
            Self::Configured(config) => {
                eew_core::ComponentAssemblyConfig::default()
                    .with_reorder_window_nanos(config.maximum_wait_nanos)?;
                Ok(Some(self))
            }
        }
    }
}

struct Lane {
    source: &'static str,
    owner: Station,
    connection: String,
    failure: Option<String>,
    frames: u64,
    valid: u64,
    candidates: u64,
    resets: u64,
}

impl Lane {
    fn write(
        &mut self,
        result: Result<Update, eew_backend::BackendError>,
        reading: ClockReading,
        after: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let update = match result {
            Ok(update) => update,
            Err(error) => {
                self.failure = Some(error.to_string());
                output.record(&json!({"record_type":"qualified_vertical_count_refused","canonical_source":self.source,"selected_connection":self.connection,
                    "after_delivery_count":after,"processing_clock":reading,"reason":self.failure,"warning_capability":false}))?;
                return Ok(());
            }
        };
        if update.observation.is_some() || update.withheld_before.is_some() {
            output.record(&json!({"record_type":"qualified_vertical_count_input","canonical_source":self.source,"selected_connection":self.connection,
                "after_delivery_count":after,"processing_clock":reading,"observation":update.observation,"replacement_withhold_before_utc":update.withheld_before}))?;
        }
        for frame in update.frames {
            self.frames += 1;
            self.valid += frame.valid_samples_offered;
            self.candidates += u64::try_from(frame.candidates.len())?;
            let mut row = json!({"record_type":"qualified_vertical_count_frame","canonical_source":self.source,"selected_connection":self.connection,
                "after_delivery_count":after,"processing_clock":reading,"input":frame.input,"valid_samples_offered":frame.valid_samples_offered,"detector_observations":frame.diagnostics,
                "detector_resets":frame.detector_resets,"candidate_products":frame.candidates,"warning_capability":false});
            if let Some(release) = frame.window_release {
                row["window_release"] = serde_json::to_value(release)?;
            }
            output.record(&row)?;
        }
        Ok(())
    }

    fn reset(
        &mut self,
        replacement: Option<&str>,
        reason: &str,
        reading: ClockReading,
        after: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let prior = self.connection.clone();
        if let Some(new) = replacement {
            self.connection = new.to_owned();
        }
        let discarded = match self.owner.reset(replacement.is_some()) {
            Ok(discarded) => {
                self.failure = None;
                Some(discarded)
            }
            Err(error) => {
                self.failure = Some(error.to_string());
                None
            }
        };
        self.resets += 1;
        output.record(&json!({"record_type":"qualified_vertical_count_reset","canonical_source":self.source,"previous_connection":prior,"selected_connection":self.connection,
            "after_delivery_count":after,"processing_clock":reading,"reason":reason,"discarded_pending_records":discarded,"replacement_withhold_before_utc":self.owner.replacement_floor(),"failure":self.failure}))
    }
}

pub(super) struct Track {
    lanes: BTreeMap<SeedLinkStationKey, Lane>,
    assembly: Option<CountAssembly>,
}

impl Track {
    pub fn new(
        topology: &Topology,
        producer: &ProducerIdentity,
        selection: &Selection,
    ) -> Result<Self> {
        let assembly = match selection {
            Selection::Enabled(_) => None,
            Selection::Configured(config) => Some(*config),
        };
        let mut lanes = BTreeMap::new();
        for source in SOURCES {
            let (network, station) = source
                .strip_prefix("FDSN:")
                .and_then(|s| s.split_once('_'))
                .and_then(|(net, s)| s.split_once('_').map(|(sta, _)| (net, sta)))
                .context("registered count stream identity")?;
            let key = SeedLinkStationKey::new(network, station)?;
            if let Some(connection) = topology.assignments.get(&key) {
                lanes.insert(
                    key,
                    Lane {
                        source,
                        owner: match assembly {
                            Some(config) => {
                                Station::with_assembly(source, producer.clone(), config)?
                            }
                            None => Station::new(source, producer.clone())?,
                        },
                        connection: connection.clone(),
                        failure: None,
                        frames: 0,
                        valid: 0,
                        candidates: 0,
                        resets: 0,
                    },
                );
            }
        }
        Ok(Self { lanes, assembly })
    }
    pub fn declaration(&self) -> Value {
        let mut declaration = json!({"registered_vertical_sources":SOURCES,"eligible_assignments": self.lanes.values().map(|s|json!({"canonical_source":s.source,"configuration_sha256":s.owner.configuration_sha256()})).collect::<Vec<_>>(),
            "value_domain":"digital_counts","threshold_basis":"unselected","warning_capability":false});
        if let Some(config) = self.assembly {
            declaration["assembly"] = json!(config);
        }
        declaration
    }
    pub fn summary(&self) -> Value {
        json!({"declaration":self.declaration(),"streams":self.lanes.values().map(|s|json!({"canonical_source":s.source,"selected_connection":s.connection,"frames":s.frames,
            "valid_samples_offered":s.valid,"candidates":s.candidates,"resets":s.resets,"failure":s.failure})).collect::<Vec<_>>()})
    }
    pub fn ingest(
        &mut self,
        key: &SeedLinkStationKey,
        connection: &str,
        record: &Arc<NormalizedWaveformRecord>,
        reading: ClockReading,
        after: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let Some(lane) = self.lanes.get_mut(key) else {
            return Ok(());
        };
        anyhow::ensure!(
            lane.connection == connection,
            "count selection differs from approved station route"
        );
        if lane.failure.is_none() {
            let result = lane
                .owner
                .ingest(record, &ManualClock::new(reading.utc, reading.monotonic));
            lane.write(result, reading, after, output)?;
        }
        Ok(())
    }
    pub fn advance(
        &mut self,
        reading: ClockReading,
        after: u64,
        finish: bool,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let clock = ManualClock::new(reading.utc, reading.monotonic);
        for lane in self
            .lanes
            .values_mut()
            .filter(|lane| lane.failure.is_none())
        {
            let result = lane.owner.advance(&clock, finish);
            lane.write(result, reading, after, output)?;
        }
        Ok(())
    }
    pub fn select(
        &mut self,
        key: &SeedLinkStationKey,
        connection: &str,
        reading: ClockReading,
        after: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        if let Some(lane) = self.lanes.get_mut(key)
            && lane.connection != connection
        {
            lane.reset(
                Some(connection),
                "confirmed_cold_replacement",
                reading,
                after,
                output,
            )?;
        }
        Ok(())
    }
    pub fn refused(
        &mut self,
        connection: &str,
        frame: Option<&eew_ingest::ExactSeedLinkFrame>,
        reading: ClockReading,
        after: u64,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        if let Some(frame) = frame
            && let Ok(profile) = eew_ingest::inspect_miniseed_profile(
                frame.payload(),
                eew_ingest::MiniSeedLimits::default(),
            )
        {
            for lane in self.lanes.values_mut().filter(|lane| {
                lane.connection == connection && lane.source == profile.source.source().canonical()
            }) {
                lane.reset(
                    None,
                    "vertical_normalization_refusal",
                    reading,
                    after,
                    output,
                )?;
            }
            return Ok(());
        }
        self.loss(
            connection,
            reading,
            after,
            "unattributed_normalization_refusal",
            frame.and_then(|f| f.station_id()),
            output,
        )
    }
    pub fn loss(
        &mut self,
        connection: &str,
        reading: ClockReading,
        after: u64,
        reason: &str,
        wire_station: Option<&str>,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        for (_, lane) in self.lanes.iter_mut().filter(|(key, lane)| {
            lane.connection == connection
                && wire_station
                    .is_none_or(|id| id == format!("{}_{}", key.network(), key.station()))
        }) {
            lane.reset(None, reason, reading, after, output)?;
        }
        Ok(())
    }
}
