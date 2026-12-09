//! Recorded regional ingress into separately owned station processors.
//!
//! The initial adapter deliberately keeps one selected delivery per station.
//! Redundant inputs are inspected, never silently added as independent science.

pub(crate) mod assembly;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use eew_backend::live_station::DevelopmentStationProcessor;
use eew_core::{
    Clock, ComponentInputDisposition, DeclaredComponentTriplet, NormalizedWaveformRecord,
};
use eew_ingest::{AdmittedChannelEpoch, SeedLinkStationKey};
use eew_protocol::{ProducerIdentity, ProductEnvelope};
use serde::Serialize;

pub const MAX_REGIONAL_STATIONS: usize = 64;
const MAX_STATION_CHANNELS: usize = 16;

struct Station {
    connection: String,
    processor: DevelopmentStationProcessor,
    declared_triplet: Option<DeclaredComponentTriplet>,
    latest: BTreeMap<String, Arc<NormalizedWaveformRecord>>,
    failure: Option<String>,
    working: Option<WorkingState>,
    // At most one current head per bounded publisher group. A failed batch
    // must withdraw the last returned revision, including its original body.
    admitted_motion: BTreeMap<eew_protocol::OpaqueId, ProductEnvelope>,
    returned_motion_expiries: u64,
    journal_motion: bool,
}

#[derive(Default)]
struct WorkingState {
    current: Vec<(eew_core::ComponentGroupKey, eew_domain::UtcTimestamp)>,
    discarded_refinements: u64,
    discarded_pending_records: u64,
    late_or_duplicate_inputs_withheld: u64,
    restored_frontiers: Option<usize>,
    restored_checkpoint: bool,
    warm_handover: bool,
}

impl Station {
    fn observe_group(&mut self, record: &NormalizedWaveformRecord) -> Result<()> {
        let Some(working) = &mut self.working else {
            return Ok(());
        };
        if self.processor.last_input_observation().is_some_and(|obs| {
            obs.disposition == eew_core::ComponentInputDisposition::OutsideDeclaredTriplet
        }) {
            return Ok(());
        }
        if self
            .processor
            .last_input_observation()
            .is_some_and(|observation| {
                matches!(
                    observation.disposition,
                    eew_core::ComponentInputDisposition::Late { .. }
                        | eew_core::ComponentInputDisposition::Duplicate
                )
            })
        {
            working.late_or_duplicate_inputs_withheld =
                working.late_or_duplicate_inputs_withheld.saturating_add(1);
            return Ok(());
        }
        let group = eew_core::ComponentGroupKey::for_record(record)?;
        let end = record.admitted_miniseed().expected_next_sample_time_utc();
        if let Some((current, last)) = working
            .current
            .iter_mut()
            .find(|(current, _)| current.same_delivery_instrument(&group))
        {
            if end > *last {
                *current = group;
                *last = end;
            }
        } else {
            ensure!(
                working.current.len() < MAX_STATION_CHANNELS,
                "station current instrument capacity"
            );
            working.current.push((group, end));
        }
        Ok(())
    }

    fn retire_metadata(
        &mut self,
        clock: &dyn Clock,
        products: &mut Vec<ProductEnvelope>,
    ) -> Result<Vec<(eew_core::ComponentGroupRetirement, usize)>> {
        let Some(working) = &mut self.working else {
            return Ok(Vec::new());
        };
        let mut retired = Vec::new();
        for (current, _) in &working.current {
            let result = self
                .processor
                .retire_superseded_metadata_at(current, clock, products)?;
            working.discarded_refinements = working.discarded_refinements.saturating_add(
                result
                    .iter()
                    .map(|(_, pending)| *pending as u64)
                    .sum::<u64>(),
            );
            retired.extend(result);
        }
        Ok(retired)
    }

    fn observe_motion_cut(
        &mut self,
        update: &mut RegionalStationUpdate,
        clock: &dyn Clock,
    ) -> Result<()> {
        let Some(motion) = self.processor.motion_summary() else {
            return Ok(());
        };
        update.motion_failure.clone_from(&motion.failure);
        if let Some(reason) = update.failure.as_ref().or(update.motion_failure.as_ref()) {
            update
                .products
                .retain(|p| p.product_kind != eew_protocol::ProductKind::StationGroundMotion);
            if !self.admitted_motion.is_empty() {
                update.products.extend(self.withdraw_motion(clock, reason)?);
            } else {
                self.processor.clear_withdrawn_working_motion()?;
            }
        }
        if !self.journal_motion {
            self.admit_motion_products(&update.products);
        }
        Ok(())
    }

    fn admit_motion_products(&mut self, products: &[ProductEnvelope]) {
        for p in products {
            if p.product_kind == eew_protocol::ProductKind::StationGroundMotion {
                if p.lifecycle == eew_protocol::Lifecycle::Active {
                    self.admitted_motion.insert(p.product_id.clone(), p.clone());
                } else {
                    self.admitted_motion.remove(&p.product_id);
                    self.returned_motion_expiries = self.returned_motion_expiries.saturating_add(1);
                }
            }
        }
    }

    fn withdraw_motion(&mut self, clock: &dyn Clock, reason: &str) -> Result<Vec<ProductEnvelope>> {
        if self.processor.motion_summary().is_none() {
            return Ok(Vec::new());
        }
        let cut: Vec<_> = self.admitted_motion.values().cloned().collect();
        let terminals = eew_backend::live_station::motion::withdrawals(&cut, clock.now()?, reason)?;
        self.processor.clear_withdrawn_working_motion()?;
        Ok(terminals)
    }

    fn invalidate(&mut self) -> Result<()> {
        ensure!(
            self.admitted_motion.is_empty(),
            "active recorded motion requires a clocked withdrawal before reset"
        );
        if let Some(working) = &mut self.working {
            let discarded = self.processor.invalidate_preserving_closed_progress()?;
            working.discarded_pending_records = working
                .discarded_pending_records
                .saturating_add(discarded as u64);
            working.current.clear();
        } else {
            self.processor.invalidate()?;
        }
        Ok(())
    }

    fn working_summary(&self) -> Option<serde_json::Value> {
        self.working.as_ref().map(|working| {
            let (retired,watermarks,component_groups,groups) = self.processor.working_state_statistics();
            let (closed,failure) = match self.processor.closed_progress() {
                Ok(progress) => (Some(progress),None),
                Err(error) => (None,Some(error.to_string())),
            };
            let mut summary = serde_json::json!({"policy":"retire_superseded_metadata_v1", "retired_metadata_groups":retired,"retained_watermarks":watermarks,"tracked_component_groups":component_groups,"tracked_station_groups":groups,"discarded_pending_refinements":working.discarded_refinements,"discarded_pending_records":working.discarded_pending_records,"late_or_duplicate_inputs_withheld":working.late_or_duplicate_inputs_withheld,"last_input_observation":self.processor.last_input_observation(),"closed_progress":closed,"progress_failure":failure,"restart_supported":false});
            if let Some(restored) = working.restored_frontiers {
                summary["restart_supported"] = serde_json::json!(true);
                summary["restart_policy"] = serde_json::json!(if working.restored_checkpoint {
                    "cold_confirmed_checkpoint_unknown_tail_withheld_v1"
                } else {
                    "cold_finalized_predecessor_only"
                });
                summary["restored_frontiers"] = serde_json::json!(restored);
                summary["signal_history_restored"] = serde_json::json!(working.warm_handover);
                if working.warm_handover {
                    summary["warm_handover_policy"] =
                        serde_json::json!("contiguous_in_process_v1");
                }
                summary["crash_tail_recovered"] = serde_json::json!(false);
            }
            summary
        })
    }
}

pub struct RegionalStationRuntime {
    stations: BTreeMap<SeedLinkStationKey, Station>,
    last_clock: Option<eew_domain::MonotonicTimestamp>,
    authority_failure: Option<String>,
    cold_failover: bool,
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
    pub motion_failure: Option<String>,
    pub failure: Option<String>,
    pub retired_groups: Vec<(eew_core::ComponentGroupRetirement, usize)>,
    pub input_observation: Option<eew_core::ComponentInputObservation>,
    pub(crate) assembly_started_at: Option<eew_core::ClockReading>,
    pub frames_consumed: u64,
    pub(crate) frame_observations: Vec<eew_backend::live_station::StationFrameObservation>,
}

impl RegionalStationRuntime {
    pub fn new(
        assignments: Vec<(SeedLinkStationKey, String)>,
        producer: ProducerIdentity,
    ) -> Result<Self> {
        Self::new_profile(assignments, producer, false)
    }

    fn new_profile(
        assignments: Vec<(SeedLinkStationKey, String)>,
        producer: ProducerIdentity,
        working_retirement: bool,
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
                    processor: if working_retirement {
                        DevelopmentStationProcessor::new_with_working_retirement(producer.clone())?
                    } else {
                        DevelopmentStationProcessor::new(producer.clone())?
                    },
                    declared_triplet: None,
                    latest: BTreeMap::new(),
                    failure: None,
                    working: working_retirement.then(WorkingState::default),
                    admitted_motion: BTreeMap::new(),
                    returned_motion_expiries: 0,
                    journal_motion: false,
                },
            );
        }
        Ok(Self {
            stations,
            last_clock: None,
            authority_failure: None,
            cold_failover: false,
        })
    }

    /// Explicit native-only working policy; the finite constructor is unchanged.
    /// Original raw captures/products remain caller-owned immutable history.
    pub fn new_with_working_retirement(
        assignments: Vec<(SeedLinkStationKey, String)>,
        producer: ProducerIdentity,
    ) -> Result<Self> {
        Self::new_profile(assignments, producer, true)
    }

    pub(crate) fn enable_cold_failover(&mut self) {
        self.cold_failover = true;
    }

    pub(crate) fn enable_frame_observations(&mut self) {
        for station in self.stations.values_mut() {
            station.processor.enable_frame_observations();
        }
    }

    pub(crate) fn enable_displacement_observations(
        &mut self,
        startup: eew_core::DisplacementStartup,
    ) -> Result<()> {
        for station in self.stations.values_mut() {
            station
                .processor
                .enable_displacement_observations_with_startup(startup)?;
        }
        Ok(())
    }

    pub(crate) fn enable_prepared_displacement_observations(
        &mut self,
        startup: eew_core::DisplacementStartup,
    ) -> Result<()> {
        for station in self.stations.values_mut() {
            station
                .processor
                .enable_prepared_displacement_observations(startup)?;
        }
        Ok(())
    }

    /// Select independently observed motion once for a fresh recorded series.
    pub fn enable_recorded_motion(
        &mut self,
        authority: &str,
        start: eew_domain::UtcTimestamp,
    ) -> Result<()> {
        ensure!(
            self.last_clock.is_none()
                && self.authority_failure.is_none()
                && self.stations.values().all(|s| s.working.is_some()
                    && s.processor.motion_summary().is_none()
                    && s.processor.summary().records_consumed == 0),
            "recorded motion requires fresh working station processors"
        );
        for station in self.stations.values_mut() {
            station.processor.enable_motion(authority, start)?;
        }
        Ok(())
    }

    pub(crate) fn enable_local_magnitude_waveforms(&mut self) -> Result<()> {
        for station in self.stations.values_mut() {
            station.processor.enable_local_magnitude_waveforms()?;
        }
        Ok(())
    }

    pub(crate) fn take_local_magnitude_waveforms(
        &mut self,
        station: &SeedLinkStationKey,
    ) -> Result<Vec<eew_backend::station_motion::MagnitudeWaveformWindow>, String> {
        self.stations.get_mut(station).map_or_else(
            || Ok(Vec::new()),
            |station| station.processor.take_local_magnitude_waveforms(),
        )
    }

    /// The live regional worker can withhold computed work when its generation
    /// changes. Only products admitted to the ordered journal can become heads.
    pub(crate) fn enable_journal_motion(
        &mut self,
        authority: &str,
        start: eew_domain::UtcTimestamp,
    ) -> Result<()> {
        self.enable_recorded_motion(authority, start)?;
        for station in self.stations.values_mut() {
            station.journal_motion = true;
        }
        Ok(())
    }

    pub(crate) fn admit_journal_motion(
        &mut self,
        key: &SeedLinkStationKey,
        products: &[ProductEnvelope],
    ) -> Result<()> {
        let station = self
            .stations
            .get_mut(key)
            .context("missing journal motion station")?;
        ensure!(
            station.journal_motion,
            "journal motion requires explicit selection"
        );
        station.admit_motion_products(products);
        Ok(())
    }

    pub(crate) fn admitted_motion_heads(&self, key: &SeedLinkStationKey) -> usize {
        self.stations
            .get(key)
            .map_or(0, |station| station.admitted_motion.len())
    }

    /// Publish terminal revisions at the declared loss boundary, while the
    /// selected connection's exact overlap witnesses still exist for failover.
    pub fn withdraw_recorded_motion(
        &mut self,
        connection: &str,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>> {
        self.withdraw_connection_motion(
            connection,
            clock,
            "recorded connection loss invalidated station motion",
        )
    }

    pub(crate) fn withdraw_connection_motion(
        &mut self,
        connection: &str,
        clock: &dyn Clock,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>> {
        let clock = ProcessingClock::new(clock, self.last_clock);
        self.observe_clock(&clock)?;
        let result = self
            .stations
            .values_mut()
            .filter(|s| s.connection == connection)
            .try_fold(Vec::new(), |mut products, station| -> Result<_> {
                let terminals = station.withdraw_motion(&clock, reason)?;
                if !station.journal_motion {
                    station.admit_motion_products(&terminals);
                }
                products.extend(terminals);
                Ok(products)
            });
        self.complete_clock(&clock)?;
        result
    }

    /// An unusable forward input on a declared component ends this station's
    /// selected physical state. Previously admitted sample time stays closed.
    pub(crate) fn refuse_recorded_station_epoch(
        &mut self,
        key: &SeedLinkStationKey,
        connection: &str,
        source: &str,
        end: eew_domain::UtcTimestamp,
        clock: &dyn Clock,
        reason: &str,
    ) -> Result<Option<Vec<ProductEnvelope>>> {
        let Some(station) = self.stations.get(key) else {
            return Ok(None);
        };
        let affects_native = station.connection == connection
            && station
                .declared_triplet
                .as_ref()
                .is_some_and(|triplet| triplet.sources().iter().any(|item| item == source))
            && station.latest.get(source).is_none_or(|latest| {
                latest.admitted_miniseed().expected_next_sample_time_utc() < end
            });
        if !affects_native {
            return Ok(None);
        }
        let clock = ProcessingClock::new(clock, self.last_clock);
        self.observe_clock(&clock)?;
        let station = self
            .stations
            .get_mut(key)
            .context("declared station disappeared")?;
        let terminals = station.withdraw_motion(&clock, reason)?;
        station.admit_motion_products(&terminals);
        station.invalidate()?;
        station.latest.clear();
        station.failure = None;
        self.complete_clock(&clock)?;
        Ok(Some(terminals))
    }

    pub(crate) fn selected_connection(&self, key: &SeedLinkStationKey) -> Option<&str> {
        self.stations
            .get(key)
            .map(|station| station.connection.as_str())
    }

    pub(crate) fn selected_stations<'a>(
        &'a self,
        connection: &'a str,
    ) -> impl Iterator<Item = &'a SeedLinkStationKey> + 'a {
        self.stations
            .iter()
            .filter(move |(_, station)| station.connection == connection)
            .map(|(key, _)| key)
    }

    pub(crate) fn latest_selected_inputs(
        &self,
        key: &SeedLinkStationKey,
    ) -> Option<&BTreeMap<String, Arc<NormalizedWaveformRecord>>> {
        self.stations.get(key).map(|station| &station.latest)
    }

    pub(crate) fn closed_progress_for_replacement(
        &self,
        key: &SeedLinkStationKey,
    ) -> Result<Vec<eew_core::ComponentGroupRetirement>> {
        let station = self
            .stations
            .get(key)
            .ok_or_else(|| anyhow::anyhow!("unknown replacement station"))?;
        ensure!(
            self.cold_failover && station.working.is_some() && self.authority_failure.is_none(),
            "cold replacement requires healthy working-state authority"
        );
        Ok(station.processor.closed_progress()?)
    }

    pub(crate) fn select_cold_replacement(
        &mut self,
        key: &SeedLinkStationKey,
        connection: &str,
    ) -> Result<()> {
        let station = self
            .stations
            .get_mut(key)
            .ok_or_else(|| anyhow::anyhow!("unknown replacement station"))?;
        ensure!(
            self.cold_failover && station.working.is_some() && self.authority_failure.is_none(),
            "cold replacement requires healthy working-state authority"
        );
        station.invalidate()?;
        station.latest.clear();
        station.failure = None;
        station.connection = connection.to_owned();
        Ok(())
    }

    pub fn restore_closed_progress(
        &mut self,
        key: &SeedLinkStationKey,
        progress: &[eew_core::ComponentGroupRetirement],
    ) -> Result<()> {
        ensure!(
            self.last_clock.is_none() && self.authority_failure.is_none(),
            "regional restore requires fresh clock authority"
        );
        ensure!(
            progress
                .iter()
                .all(|frontier| frontier.group.network() == key.network()
                    && frontier.group.station() == key.station()),
            "regional progress belongs to another station"
        );
        let station = self
            .stations
            .get_mut(key)
            .ok_or_else(|| anyhow::anyhow!("unknown regional restore station"))?;
        let working = station
            .working
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("regional restore requires working-state profile"))?;
        ensure!(
            working.restored_frontiers.is_none() && station.latest.is_empty(),
            "regional station was already initialized"
        );
        station.processor.restore_closed_progress(progress)?;
        working.restored_frontiers = Some(progress.len());
        Ok(())
    }

    pub fn restore_checkpoint_progress(
        &mut self,
        key: &SeedLinkStationKey,
        progress: &[eew_core::ComponentGroupRetirement],
    ) -> Result<()> {
        self.restore_closed_progress(key, progress)?;
        self.stations
            .get_mut(key)
            .and_then(|station| station.working.as_mut())
            .ok_or_else(|| anyhow::anyhow!("checkpoint restore station unavailable"))?
            .restored_checkpoint = true;
        Ok(())
    }

    /// Rebinds a cleanly finalized single-station runtime for a contiguous
    /// in-process rolling successor run when its closed progress matches the
    /// verified predecessor frontier on disk.
    pub(crate) fn rebind_for_warm_successor(
        &mut self,
        key: &SeedLinkStationKey,
        selected_connection: &str,
        motion_authority: Option<&str>,
        start: eew_domain::UtcTimestamp,
        expected_progress: &[eew_core::ComponentGroupRetirement],
        checkpoint: bool,
    ) -> Result<()> {
        ensure!(
            self.authority_failure.is_none(),
            "warm station handover refused after authority failure"
        );
        let station = self
            .stations
            .get_mut(key)
            .context("warm handover station unavailable")?;
        ensure!(
            station.connection == selected_connection
                && station.failure.is_none()
                && station.admitted_motion.is_empty()
                && station.journal_motion == motion_authority.is_some(),
            "warm station handover requires matching cleanly finalized station"
        );
        let actual_progress = station.processor.closed_progress()?;
        ensure!(
            actual_progress == expected_progress,
            "warm station closed progress differs from verified predecessor frontier"
        );
        station
            .processor
            .rebind_for_warm_successor(motion_authority, start)?;
        station.returned_motion_expiries = 0;
        let working = station
            .working
            .as_mut()
            .context("warm station handover requires working retirement")?;
        working.discarded_refinements = 0;
        working.discarded_pending_records = 0;
        working.late_or_duplicate_inputs_withheld = 0;
        working.restored_frontiers = Some(expected_progress.len());
        working.restored_checkpoint = checkpoint;
        working.warm_handover = true;
        self.last_clock = None;
        Ok(())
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
                motion_failure: None,
                disposition,
                products: Vec::new(),
                failure: None,
                retired_groups: Vec::new(),
                assembly_started_at: None,
                input_observation: None,
                frames_consumed: 0,
                frame_observations: Vec::new(),
            });
        }
        if !station.latest.contains_key(&channel) && station.latest.len() >= MAX_STATION_CHANNELS {
            station.failure = Some("station channel capacity".to_owned());
        }
        let mut update = if let Some(reason) = &station.failure {
            station_failure(reason)
        } else {
            let frames_before = station.processor.summary().frames_consumed;
            match station.processor.ingest(&record, &clock) {
                Ok(mut products) => {
                    let assembly_started_at = station.processor.working_input_clock();
                    match station
                        .observe_group(&record)
                        .and_then(|()| station.retire_metadata(&clock, &mut products))
                    {
                        Ok(retired_groups) => {
                            let observation = station.processor.last_input_observation().cloned();
                            let retain_latest = match observation
                                .as_ref()
                                .map(|input| &input.disposition)
                            {
                                // Preserve auxiliary capture and timing diagnostics without
                                // consuming the capacity for selected station inputs.
                                Some(ComponentInputDisposition::OutsideDeclaredTriplet) => false,
                                _ if !self.cold_failover => true,
                                // An old packet on a new transport sequence cannot replace
                                // the actually admitted overlap used to authorize handover.
                                Some(ComponentInputDisposition::AcceptedPending) => {
                                    station.latest.get(&channel).is_none_or(|old| {
                                        old.admitted_miniseed().expected_next_sample_time_utc()
                                            <= record
                                                .admitted_miniseed()
                                                .expected_next_sample_time_utc()
                                    })
                                }
                                _ => false,
                            };
                            if retain_latest {
                                station.latest.insert(channel, record);
                            }
                            RegionalStationUpdate {
                                motion_failure: None,
                                disposition: RegionalDeliveryDisposition::Processed,
                                products,
                                failure: None,
                                retired_groups,
                                assembly_started_at,
                                input_observation: observation,
                                frames_consumed: station.processor.summary().frames_consumed
                                    - frames_before,
                                frame_observations: station.processor.take_frame_observations(),
                            }
                        }
                        Err(error) => {
                            station.failure = Some(error.to_string());
                            station.latest.clear();
                            station_failure(&error.to_string())
                        }
                    }
                }
                Err(error) => {
                    station.failure = Some(error.to_string());
                    station.latest.clear();
                    station_failure(&error.to_string())
                }
            }
        };
        let cut = station.observe_motion_cut(&mut update, &clock);
        self.complete_clock(&clock)?;
        cut?;
        Ok(update)
    }

    /// A delivery failure invalidates only stations selected from that connection.
    /// This is not automatic failover: an unproved secondary cannot replace it.
    pub fn invalidate_connection(&mut self, connection: &str) -> Result<()> {
        ensure!(
            self.stations
                .values()
                .filter(|s| s.connection == connection)
                .all(|s| s.admitted_motion.is_empty()),
            "active recorded motion requires a clocked withdrawal before reset"
        );
        for station in self
            .stations
            .values_mut()
            .filter(|s| s.connection == connection)
        {
            station.invalidate()?;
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
                    let mut failed = station_failure(reason);
                    station.observe_motion_cut(&mut failed, &clock)?;
                    return Ok((key.clone(), failed));
                }
                let frames_before = station.processor.summary().frames_consumed;
                let result = if finish {
                    station.processor.finish_measured(&clock)
                } else {
                    station.processor.advance_measured(&clock)
                };
                let mut update = match result {
                    Ok((started, mut products)) => {
                        match station.retire_metadata(&clock, &mut products) {
                            Ok(retired_groups) => RegionalStationUpdate {
                                motion_failure: None,
                                disposition: RegionalDeliveryDisposition::Processed,
                                products,
                                failure: None,
                                retired_groups,
                                assembly_started_at: station.working.as_ref().map(|_| started),
                                input_observation: None,
                                frames_consumed: station.processor.summary().frames_consumed
                                    - frames_before,
                                frame_observations: station.processor.take_frame_observations(),
                            },
                            Err(error) => {
                                station.failure = Some(error.to_string());
                                station.latest.clear();
                                station_failure(&error.to_string())
                            }
                        }
                    }
                    Err(error) => {
                        station.failure = Some(error.to_string());
                        station.latest.clear();
                        station_failure(&error.to_string())
                    }
                };
                station.observe_motion_cut(&mut update, &clock)?;
                Ok((key.clone(), update))
            })
            .collect::<Result<Vec<_>>>();
        self.complete_clock(&clock)?;
        updates
    }

    pub(crate) fn detector_configurations(
        &self,
    ) -> impl Iterator<
        Item = (
            &SeedLinkStationKey,
            &str,
            eew_core::ResponseCorrectionProfile,
        ),
    > {
        self.stations.iter().map(|(key, station)| {
            (
                key,
                station.processor.summary().configuration_sha256.as_str(),
                station.processor.configured_response_profile(),
            )
        })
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
                motion: station
                    .processor
                    .motion_summary()
                    .cloned()
                    .map(|mut summary| {
                        summary.expiry_products = station.returned_motion_expiries;
                        summary
                    }),
                working_state: station.working_summary(),
            })
            .collect()
    }

    pub(crate) fn processing_summary(
        &self,
        key: &SeedLinkStationKey,
    ) -> Option<&eew_backend::live_station::Summary> {
        self.stations
            .get(key)
            .map(|station| station.processor.summary())
    }
}

#[derive(Debug, Serialize)]
pub struct RegionalStationSummary {
    pub network: String,
    pub station: String,
    pub selected_connection: String,
    pub processing: eew_backend::live_station::Summary,
    pub runtime_failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion: Option<eew_backend::live_station::motion::Summary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_state: Option<serde_json::Value>,
}

pub(crate) type DetectorBindings =
    BTreeMap<SeedLinkStationKey, eew_backend::source::live::StationDetectorConfiguration>;

pub(crate) fn station_detector_bindings<'a>(
    stations: impl Iterator<
        Item = (
            &'a SeedLinkStationKey,
            &'a str,
            eew_core::ResponseCorrectionProfile,
        ),
    >,
) -> Result<DetectorBindings> {
    stations
        .map(|(key, hash, response_profile)| {
            Ok((
                key.clone(),
                eew_backend::source::live::StationDetectorConfiguration {
                    configuration_sha256: eew_protocol::Sha256Hex::parse(hash)
                        .map_err(anyhow::Error::msg)?,
                    response_profile,
                },
            ))
        })
        .collect()
}

pub(crate) fn station_detector_pins(bindings: &DetectorBindings) -> Vec<serde_json::Value> {
    bindings.iter().map(|(station, configuration)| serde_json::json!({
        "network":station.network(),"station":station.station(),"configuration_sha256":configuration.configuration_sha256,
        "response_profile":configuration.response_profile,
    })).collect()
}

pub(crate) fn motion_configurations(
    summaries: &[RegionalStationSummary],
    station_scoped: bool,
) -> Result<eew_backend::live_station::nowcast::MotionConfigurations> {
    use eew_backend::live_station::nowcast::MotionConfigurations;
    let mut by_station = BTreeMap::new();
    for station in summaries {
        let motion = station
            .motion
            .as_ref()
            .context("regional direct motion requires observed station motion")?;
        let hash = eew_protocol::Sha256Hex::parse(&motion.configuration_sha256)
            .map_err(anyhow::Error::msg)?;
        by_station.insert(format!("{}.{}", station.network, station.station), hash);
    }
    let first = by_station
        .values()
        .next()
        .context("regional direct motion requires station inputs")?;
    if station_scoped {
        Ok(MotionConfigurations::ByStation(by_station))
    } else {
        ensure!(
            by_station.values().all(|hash| hash == first),
            "regional direct motion requires a common station motion configuration"
        );
        Ok(MotionConfigurations::Common(first.to_hex()))
    }
}

fn station_failure(reason: &str) -> RegionalStationUpdate {
    RegionalStationUpdate {
        disposition: RegionalDeliveryDisposition::StationFailed,
        motion_failure: None,
        products: Vec::new(),
        failure: Some(reason.to_owned()),
        retired_groups: Vec::new(),
        assembly_started_at: None,
        input_observation: None,
        frames_consumed: 0,
        frame_observations: Vec::new(),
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

pub(crate) fn same_interval(a: &NormalizedWaveformRecord, b: &NormalizedWaveformRecord) -> bool {
    let (a, b) = (a.admitted_miniseed(), b.admitted_miniseed());
    a.start_time_utc() == b.start_time_utc()
        && a.expected_next_sample_time_utc() == b.expected_next_sample_time_utc()
        && a.effective_sample_rate_hz() == b.effective_sample_rate_hz()
}

pub(crate) fn equivalent(a: &NormalizedWaveformRecord, b: &NormalizedWaveformRecord) -> bool {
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

#[cfg(test)]
mod motion_journal_tests {
    use super::*;
    use eew_protocol::{
        BuildIdentity, Lifecycle, OpaqueId, ProductKind, ProtocolTimestamp, Revision, Sha256Hex,
    };

    #[test]
    fn a_withheld_generation_never_revises_the_last_journal_admitted_motion_body() -> Result<()> {
        let producer = ProducerIdentity {
            component: "regional.motion.test".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build_id", "authored.journal")?,
                commit_sha: "0".repeat(40),
                version: "test".to_owned(),
                target: "local".to_owned(),
                dirty: true,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).map_err(anyhow::Error::msg)?,
        };
        let key = SeedLinkStationKey::new("XF", "REG01")?;
        let start = eew_domain::UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
        let clock = eew_core::ManualClock::new(
            eew_domain::ServerReceiptTimestamp::new(start),
            eew_domain::MonotonicTimestamp::from_nanos(1),
        );
        let mut runtime = RegionalStationRuntime::new_with_working_retirement(
            vec![(key.clone(), "a".to_owned())],
            producer.clone(),
        )?;
        runtime.enable_journal_motion("authored.journal", start)?;
        // The journal stores envelopes opaquely. Numerical checks use verified frames.
        let mut sent = eew_backend::scenario::feed_envelope(
            &producer,
            ProtocolTimestamp::from_utc(start),
            Revision::FIRST,
            &eew_backend::FeedHealth::bundled(),
        )?;
        sent.product_kind = ProductKind::StationGroundMotion;
        sent.payload_schema_version = "eew.product.station-observation/2".to_owned();
        sent.payload = serde_json::json!({"opaque_test_body":1});
        runtime.admit_journal_motion(&key, std::slice::from_ref(&sent))?;
        let mut computed = sent.clone();
        computed.revision = sent.revision.next().context("revision")?;
        computed.payload = serde_json::json!({"opaque_test_body":2});
        // The station finished revision two after its worker generation changed.
        let station = runtime.stations.get_mut(&key).context("station")?;
        let mut update = RegionalStationUpdate {
            disposition: RegionalDeliveryDisposition::Processed,
            products: vec![computed],
            motion_failure: None,
            failure: None,
            retired_groups: Vec::new(),
            assembly_started_at: None,
            input_observation: None,
            frames_consumed: 1,
            frame_observations: Vec::new(),
        };
        station.observe_motion_cut(&mut update, &clock)?;
        let terminals = runtime.withdraw_connection_motion("a", &clock, "generation changed")?;
        ensure!(terminals.len() == 1);
        assert_eq!(
            terminals[0].revision,
            sent.revision.next().context("revision")?
        );
        assert_eq!(terminals[0].payload, sent.payload);
        assert_eq!(terminals[0].lifecycle, Lifecycle::Expired);
        assert_eq!(
            runtime.admitted_motion_heads(&key),
            1,
            "a queued withdrawal can also be refused"
        );
        assert!(runtime.invalidate_connection("a").is_err());
        runtime.admit_journal_motion(&key, &terminals)?;
        runtime.invalidate_connection("a")?;
        assert_eq!(runtime.admitted_motion_heads(&key), 0);
        Ok(())
    }
}
