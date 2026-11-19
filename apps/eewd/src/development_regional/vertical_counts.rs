//! Opt-in, capture-verified observations of the registered count detector.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result, ensure};
use eew_backend::live_station::vertical_counts::{CountAssembly, SOURCES, Station, Update};
use eew_core::{Clock, DevelopmentSeedLinkFormat, NormalizedWaveformRecord};
use eew_domain::UtcTimestamp;
use eew_ingest::{SeedLinkStationKey, WaveformSourceIdentity};
use eew_protocol::ProducerIdentity;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    sources: Vec<SourceSelection>,
    assembly: CountAssembly,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
enum SourceSelection {
    Default(String),
    Configured {
        source: String,
        assembly: CountAssembly,
    },
}

impl Selection {
    pub fn resolve(
        &self,
        format: DevelopmentSeedLinkFormat,
    ) -> Result<BTreeMap<SeedLinkStationKey, (&'static str, CountAssembly)>> {
        ensure!(
            format == DevelopmentSeedLinkFormat::MiniSeed2,
            "regional registered vertical counts require MiniSEED 2"
        );
        ensure!(
            (1..=SOURCES.len()).contains(&self.sources.len()),
            "regional vertical count selection requires a bounded nonempty source list"
        );
        self.assembly.validate_verified_regional()?;
        let mut stations = BTreeMap::new();
        for selected in &self.sources {
            let (source, assembly) = match selected {
                SourceSelection::Default(source) => (source, self.assembly),
                SourceSelection::Configured { source, assembly } => (source, *assembly),
            };
            assembly.validate_verified_regional()?;
            let registered = SOURCES
                .into_iter()
                .find(|name| *name == source)
                .context("unregistered regional vertical count source")?;
            let identity = WaveformSourceIdentity::from_fdsn_source_id(registered)?;
            let key = SeedLinkStationKey::new(identity.network(), identity.station())?;
            ensure!(
                stations.insert(key, (registered, assembly)).is_none(),
                "duplicate regional vertical count station"
            );
        }
        Ok(stations)
    }
}

pub(super) fn check_subscription(source: &str, selectors: &[String]) -> Result<()> {
    let (_, wire) = source
        .split_once('_')
        .and_then(|(_, remainder)| remainder.split_once('_'))
        .context("regional vertical count source is malformed")?;
    ensure!(
        selectors
            .iter()
            .any(|selector| selector.strip_suffix(".2D") == Some(wire)),
        "registered regional vertical count source is absent from the selected subscription: {source}"
    );
    Ok(())
}

#[derive(Default, Serialize)]
struct Counters {
    frames: u64,
    valid_samples: u64,
    opening_threshold_tests: u64,
    opening_threshold_crossings: u64,
    candidates: u64,
    resets: u64,
    cold_overlap_withheld: u64,
}

pub(super) struct Lane {
    pub source: &'static str,
    processor: Station,
    cold_floor: Option<UtcTimestamp>,
    failure: Option<String>,
    verified_handoffs: bool,
    counters: Counters,
}

impl Lane {
    pub fn new(
        source: &'static str,
        producer: ProducerIdentity,
        assembly: CountAssembly,
        cold_floor: Option<UtcTimestamp>,
        verified_handoffs: bool,
    ) -> Result<Self> {
        let processor = if verified_handoffs {
            Station::with_verified_regional_handoff_assembly(source, producer, assembly)?
        } else {
            Station::with_verified_regional_assembly(source, producer, assembly)?
        };
        Ok(Self {
            source,
            processor,
            cold_floor,
            failure: None,
            verified_handoffs,
            counters: Counters::default(),
        })
    }

    pub fn can_carry_handoff_state(&self) -> bool {
        self.verified_handoffs && self.failure.is_none()
    }

    pub fn ingest(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
        clock: &dyn Clock,
    ) -> Option<Value> {
        let mini = record.admitted_miniseed();
        if self.failure.is_some() || mini.source().source().canonical() != self.source {
            return None;
        }
        if let Some(floor) = self.cold_floor
            && mini.start_time_utc() < floor
        {
            self.counters.cold_overlap_withheld += 1;
            return Some(
                json!({"withheld_before_utc":floor, "reason":"overlaps_cold_native_prefix"}),
            );
        }
        let update = self.processor.ingest(record, clock);
        self.observe(update)
    }

    pub fn advance(&mut self, clock: &dyn Clock, finish: bool) -> Option<Value> {
        if self.failure.is_some() {
            return None;
        }
        let update = self.processor.advance(clock, finish);
        self.observe(update)
    }

    pub fn reset(&mut self, replacement: bool) -> Value {
        self.counters.resets += 1;
        match self.processor.reset(replacement) {
            Ok(discarded) => {
                self.failure = None;
                json!({"discarded_pending_records":discarded,
                    "replacement_withhold_before_utc":self.processor.replacement_floor()})
            }
            Err(error) => {
                self.failure = Some(error.to_string());
                json!({"failure":self.failure})
            }
        }
    }

    fn observe(&mut self, update: Result<Update, eew_backend::BackendError>) -> Option<Value> {
        let update = match update {
            Ok(update) => update,
            Err(error) => {
                self.failure = Some(error.to_string());
                return Some(json!({"failure":self.failure}));
            }
        };
        if update.observation.is_none()
            && update.withheld_before.is_none()
            && update.frames.is_empty()
        {
            return None;
        }
        for frame in &update.frames {
            self.counters.frames += 1;
            self.counters.valid_samples += frame.valid_samples_offered;
            self.counters.opening_threshold_tests +=
                frame.diagnostics.opening_threshold_tests as u64;
            self.counters.opening_threshold_crossings +=
                frame.diagnostics.opening_threshold_crossings as u64;
            self.counters.candidates += frame.candidates.len() as u64;
        }
        Some(
            json!({"input_observation":update.observation,"withheld_before_utc":update.withheld_before,
            "frames":update.frames}),
        )
    }

    pub fn summary(&self) -> Value {
        json!({"canonical_source":self.source,
            "configuration_sha256":self.processor.configuration_sha256(),
            "cold_native_withhold_before_utc":self.cold_floor,"failure":self.failure,
            "counters":self.counters,"warning_capability":false})
    }
}
