//! Opt-in, capture-verified observations of the registered count detector.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result, ensure};
use eew_backend::live_station::{
    count_window::CompletedBatch,
    vertical_counts::{CountAssembly, SOURCES, Station, Update},
};
use eew_core::{
    Clock, DevelopmentSeedLinkFormat, NormalizedWaveformRecord, QUALIFIED_COUNT_PASC_SOURCE,
};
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
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pasc_correction_continuity: bool,
    },
}

#[derive(Clone, Copy)]
pub(super) struct ResolvedSource {
    pub source: &'static str,
    assembly: CountAssembly,
    pasc_correction_continuity: bool,
}

impl Selection {
    pub fn resolve(
        &self,
        format: DevelopmentSeedLinkFormat,
    ) -> Result<BTreeMap<SeedLinkStationKey, ResolvedSource>> {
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
            let (source, assembly, pasc_correction_continuity) = match selected {
                SourceSelection::Default(source) => (source, self.assembly, false),
                SourceSelection::Configured {
                    source,
                    assembly,
                    pasc_correction_continuity,
                } => (source, *assembly, *pasc_correction_continuity),
            };
            assembly.validate_verified_regional()?;
            let registered = SOURCES
                .into_iter()
                .find(|name| *name == source)
                .context("unregistered regional vertical count source")?;
            ensure!(
                !pasc_correction_continuity || registered == QUALIFIED_COUNT_PASC_SOURCE,
                "Blockette 1001 correction continuity requires the original PASC vertical"
            );
            let identity = WaveformSourceIdentity::from_fdsn_source_id(registered)?;
            let key = SeedLinkStationKey::new(identity.network(), identity.station())?;
            ensure!(
                stations
                    .insert(
                        key,
                        ResolvedSource {
                            source: registered,
                            assembly,
                            pasc_correction_continuity,
                        }
                    )
                    .is_none(),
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

#[cfg(test)]
mod tests {
    use super::{DevelopmentSeedLinkFormat, QUALIFIED_COUNT_PASC_SOURCE, Selection};

    #[test]
    fn pasc_correction_is_explicit_and_cannot_select_gsc() -> anyhow::Result<()> {
        let assembly = serde_json::json!({"release":"deadline","maximum_wait_nanos":250_000_000});
        let resolve = |sources| -> anyhow::Result<_> {
            let selection: Selection = serde_json::from_value(serde_json::json!({
                "sources": sources, "assembly": assembly,
            }))?;
            selection.resolve(DevelopmentSeedLinkFormat::MiniSeed2)
        };
        let scope = resolve(serde_json::json!([QUALIFIED_COUNT_PASC_SOURCE]))?;
        assert!(
            !scope
                .values()
                .next()
                .ok_or(anyhow::anyhow!("missing source"))?
                .pasc_correction_continuity
        );
        let scope = resolve(serde_json::json!([{
            "source": QUALIFIED_COUNT_PASC_SOURCE, "assembly": assembly, "pasc_correction_continuity": true,
        }]))?;
        assert!(
            scope
                .values()
                .next()
                .ok_or(anyhow::anyhow!("missing source"))?
                .pasc_correction_continuity
        );
        assert!(resolve(serde_json::json!([{
            "source":"FDSN:CI_GSC__H_N_Z", "assembly": assembly, "pasc_correction_continuity": true,
        }])).is_err());
        Ok(())
    }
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

pub(super) enum WindowChange {
    Unchanged,
    Withheld,
    Completed(Box<CompletedBatch>),
}

pub(super) struct Report {
    pub journal: Value,
    pub window: WindowChange,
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
        selection: ResolvedSource,
        producer: ProducerIdentity,
        cold_floor: Option<UtcTimestamp>,
        verified_handoffs: bool,
    ) -> Result<Self> {
        let ResolvedSource {
            source,
            assembly,
            pasc_correction_continuity,
        } = selection;
        let processor = if pasc_correction_continuity {
            Station::with_verified_regional_pasc_correction_assembly(
                producer,
                assembly,
                verified_handoffs,
            )?
        } else if verified_handoffs {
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
    ) -> Option<Report> {
        let mini = record.admitted_miniseed();
        if self.failure.is_some() || mini.source().source().canonical() != self.source {
            return None;
        }
        if let Some(floor) = self.cold_floor
            && mini.start_time_utc() < floor
        {
            self.counters.cold_overlap_withheld += 1;
            return Some(Report {
                journal: json!({"withheld_before_utc":floor, "reason":"overlaps_cold_native_prefix"}),
                window: WindowChange::Unchanged,
            });
        }
        let update = self.processor.ingest(record, clock);
        self.observe(update)
    }

    pub fn advance(&mut self, clock: &dyn Clock, finish: bool) -> Option<Report> {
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

    fn observe(&mut self, update: Result<Update, eew_backend::BackendError>) -> Option<Report> {
        let update = match update {
            Ok(update) => update,
            Err(error) => {
                self.failure = Some(error.to_string());
                return Some(Report {
                    journal: json!({"failure":self.failure}),
                    window: WindowChange::Withheld,
                });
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
        let window = match update.frames.split_last() {
            Some((frame, earlier)) => {
                frame
                    .count_window
                    .clone()
                    .map_or(WindowChange::Withheld, |window| {
                        let earlier = earlier
                            .iter()
                            .filter_map(|frame| frame.count_window.as_ref());
                        WindowChange::Completed(Box::new(CompletedBatch::from_windows(
                            window, earlier,
                        )))
                    })
            }
            None => WindowChange::Unchanged,
        };
        Some(Report {
            journal: json!({"input_observation":update.observation,"withheld_before_utc":update.withheld_before,
                "frames":update.frames}),
            window,
        })
    }

    pub fn summary(&self) -> Value {
        json!({"canonical_source":self.source,
            "configuration_sha256":self.processor.configuration_sha256(),
            "cold_native_withhold_before_utc":self.cold_floor,"failure":self.failure,
            "counters":self.counters,"warning_capability":false})
    }
}
