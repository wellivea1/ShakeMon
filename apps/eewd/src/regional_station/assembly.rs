use super::{MAX_REGIONAL_STATIONS, RegionalStationRuntime};
use anyhow::{Context, Result, ensure};
use eew_backend::live_station::{
    DevelopmentStationProcessor, RecordedTripletResponse, RefinementWindowPosition,
    StationProcessorConfig, TripletDetector,
};
use eew_core::{
    DeclaredComponentTriplet, DevelopmentSeedLinkFormat, ResponsePreparationCache, TripletRelease,
};
use eew_domain::UtcTimestamp;
use eew_ingest::{AdmittedStationXmlSnapshot, SeedLinkStationKey, WaveformSourceIdentity};
use eew_protocol::ProducerIdentity;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, num::NonZeroU64};

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PhysicalAssembly {
    maximum_wait_nanos: u64,
    release: eew_core::TripletRelease,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detector: Option<TripletDetector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phase_history_window_nanos: Option<NonZeroU64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refinement_window: Option<RefinementWindowPosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phase_energy_window: Option<RefinementWindowPosition>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    phase_polarization_at_refinement_end: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    secondary_s_during_trigger: bool,
    triplets: Vec<PhysicalTriplet>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(untagged, deny_unknown_fields)]
enum PhysicalTriplet {
    Sources([String; 3]),
    Profiled {
        sources: [String; 3],
        #[serde(default)]
        response_profile: eew_backend::live_station::RecordedTripletResponse,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        maximum_wait_nanos: Option<u64>,
    },
}

#[derive(PartialEq, Eq)]
pub(crate) struct StationTriplet {
    triplet: DeclaredComponentTriplet,
    release: TripletRelease,
    maximum_wait_nanos: u64,
    response: RecordedTripletResponse,
    detector: TripletDetector,
    phase_history_window_nanos: Option<NonZeroU64>,
    refinement_window: RefinementWindowPosition,
    phase_energy_window: Option<RefinementWindowPosition>,
    phase_polarization_at_refinement_end: bool,
    secondary_s_during_trigger: bool,
}

impl PhysicalAssembly {
    pub(crate) fn resolve(&self) -> Result<BTreeMap<SeedLinkStationKey, StationTriplet>> {
        ensure!(
            !self.triplets.is_empty() && self.triplets.len() <= MAX_REGIONAL_STATIONS,
            "physical assembly requires a bounded nonempty triplet selection"
        );
        ensure!(
            self.maximum_wait_nanos <= eew_core::MAX_COMPONENT_REORDER_WINDOW_NANOS,
            "shared physical assembly wait exceeds the five-second ceiling"
        );
        let mut stations = BTreeMap::new();
        for selected in &self.triplets {
            let (sources, response, wait) = match selected {
                PhysicalTriplet::Sources(sources) => (
                    sources,
                    RecordedTripletResponse::default(),
                    self.maximum_wait_nanos,
                ),
                PhysicalTriplet::Profiled {
                    sources,
                    response_profile,
                    maximum_wait_nanos,
                } => (
                    sources,
                    *response_profile,
                    maximum_wait_nanos.unwrap_or(self.maximum_wait_nanos),
                ),
            };
            ensure!(
                wait <= self.release.maximum_wait_nanos(),
                "declared physical triplet wait exceeds the selected release policy ceiling"
            );
            let triplet = DeclaredComponentTriplet::new(sources.clone())?;
            let first = WaveformSourceIdentity::from_fdsn_source_id(&triplet.sources()[0])?;
            let station = SeedLinkStationKey::new(first.network(), first.station())?;
            let selection = StationTriplet {
                triplet,
                release: self.release,
                maximum_wait_nanos: wait,
                response,
                detector: self.detector.unwrap_or_default(),
                phase_history_window_nanos: self.phase_history_window_nanos,
                refinement_window: self.refinement_window.unwrap_or_default(),
                phase_energy_window: self.phase_energy_window,
                phase_polarization_at_refinement_end: self.phase_polarization_at_refinement_end,
                secondary_s_during_trigger: self.secondary_s_during_trigger,
            };
            ensure!(
                stations.insert(station, selection).is_none(),
                "duplicate physical triplet station"
            );
        }
        Ok(stations)
    }
}

impl StationTriplet {
    pub(crate) fn sources(&self) -> &[String; 3] {
        self.triplet.sources()
    }

    #[cfg(test)]
    pub(crate) const fn response(&self) -> RecordedTripletResponse {
        self.response
    }

    pub(crate) fn processor(
        &self,
        producer: ProducerIdentity,
    ) -> Result<DevelopmentStationProcessor> {
        let mut config = StationProcessorConfig::unselected();
        config.phase_history_window_nanos = self.phase_history_window_nanos;
        config.refinement.window_position = self.refinement_window;
        config.phase_energy_window = self.phase_energy_window;
        config.phase_polarization_at_refinement_end = self.phase_polarization_at_refinement_end;
        config.secondary_s_during_trigger = self.secondary_s_during_trigger;
        Ok(DevelopmentStationProcessor::new_with_triplet_processing(
            producer,
            self.triplet.clone(),
            self.release,
            self.maximum_wait_nanos,
            self.response,
            self.detector,
            config,
        )?)
    }

    pub(crate) fn check_subscription(
        &self,
        key: &SeedLinkStationKey,
        selectors: &[String],
        format: DevelopmentSeedLinkFormat,
    ) -> Result<()> {
        let prefix = format!("FDSN:{}_{}_", key.network(), key.station());
        let suffix = match format {
            DevelopmentSeedLinkFormat::MiniSeed2 => ".2D",
            DevelopmentSeedLinkFormat::MiniSeed3 => ".3D",
        };
        for source in self.triplet.sources() {
            let wire = source
                .strip_prefix(&prefix)
                .context("triplet station identity differs")?;
            ensure!(
                selectors
                    .iter()
                    .any(|selector| selector.strip_suffix(suffix) == Some(wire)),
                "declared physical triplet source is absent from the selected subscription: {source}"
            );
        }
        Ok(())
    }
}

impl RegionalStationRuntime {
    pub(crate) fn prepare_triplet_responses(
        &mut self,
        key: &SeedLinkStationKey,
        selection: &StationTriplet,
        snapshots: &[AdmittedStationXmlSnapshot],
        sample_utc: UtcTimestamp,
        cache: &mut ResponsePreparationCache,
    ) -> Result<Vec<Value>> {
        let processor = &mut self
            .stations
            .get_mut(key)
            .context("declared physical triplet station is unassigned")?
            .processor;
        selection
            .triplet
            .sources()
            .iter()
            .map(|source| {
                let mut matches = snapshots
                    .iter()
                    .filter_map(|snapshot| snapshot.catalog().resolve(source, sample_utc));
                let Some(epoch) = matches.next() else {
                    return Ok(json!({"source":source, "status":"missing_epoch"}));
                };
                if matches.next().is_some() {
                    return Ok(json!({"source":source, "status":"ambiguous_epoch"}));
                }
                let mut outcome =
                    serde_json::to_value(processor.prepare_response_with_cache(epoch, cache)?)?;
                outcome["source"] = json!(source);
                outcome["snapshot_sha256"] = json!(epoch.snapshot_sha256().to_hex());
                outcome["epoch_sha256"] = json!(epoch.epoch_sha256().to_hex());
                outcome["sample_rate_hz"] = json!(epoch.sample_rate_hz());
                if let Some(displacement) =
                    processor.prepare_displacement_response_with_cache(epoch, cache)?
                {
                    outcome["displacement"] = serde_json::to_value(displacement)?;
                }
                Ok(outcome)
            })
            .collect()
    }

    pub(crate) fn configure_triplet(
        &mut self,
        key: &SeedLinkStationKey,
        producer: ProducerIdentity,
        selection: &StationTriplet,
    ) -> Result<()> {
        ensure!(
            self.last_clock.is_none(),
            "physical triplet requires a fresh station"
        );
        let station = self
            .stations
            .get_mut(key)
            .context("declared physical triplet station is unassigned")?;
        ensure!(
            station.working.is_some()
                && station.processor.summary().records_consumed == 0
                && station.processor.motion_summary().is_none(),
            "physical triplet requires fresh working station processing"
        );
        station.processor = selection.processor(producer)?;
        station.declared_triplet = Some(selection.triplet.clone());
        Ok(())
    }
}
