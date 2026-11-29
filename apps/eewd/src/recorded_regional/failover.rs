//! Bounded verified overlap evidence for cold regional station handovers.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use eew_core::{
    ClockReading, ComponentGroupRetirement, NormalizedWaveformRecord, WaveformNormalizationSummary,
};
use eew_domain::UtcTimestamp;
use eew_ingest::{SeedLinkSessionConfig, SeedLinkStationKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Topology;
use crate::regional_station::{
    RegionalDeliveryDisposition, RegionalStationRuntime, equivalent, same_interval,
};

pub(crate) const MAX_CHANNELS: usize = 16;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replacement {
    pub network: String,
    pub station: String,
    pub connection: String,
}

#[derive(Default)]
pub(crate) struct ColdFailover {
    // One observation per configured alternative and channel. Only its summary
    // is retained here. The native owner already retains each selected input.
    observations: BTreeMap<(SeedLinkStationKey, String), BTreeMap<String, Comparison>>,
    active: BTreeMap<SeedLinkStationKey, ReplacementBasis>,
}

struct Comparison {
    selected: Option<ReceiptEpoch>,
    alternative: Witness,
    disposition: RegionalDeliveryDisposition,
}

#[derive(Eq, PartialEq)]
struct ReceiptEpoch {
    manifest_sha256: String,
    epoch_sha256: String,
}

impl ReceiptEpoch {
    fn of(input: &NormalizedWaveformRecord) -> Option<Self> {
        Some(Self {
            manifest_sha256: input.capture()?.manifest_sha256.clone(),
            epoch_sha256: input.metadata().epoch().epoch_sha256().to_hex(),
        })
    }
}

#[derive(Clone, Serialize)]
struct Witness {
    canonical_source: String,
    sample_start: UtcTimestamp,
    sample_end: UtcTimestamp,
    sample_bits_sha256: String,
    provider: String,
    endpoint: String,
    transport_session: String,
    transport_sequence: u64,
    transport_source: String,
    record_id: String,
    payload_sha256: String,
    manifest_sha256: String,
    metadata_snapshot_sha256: String,
    metadata_epoch_sha256: String,
    metadata_provider: String,
    metadata_endpoint: String,
    metadata_session: String,
    metadata_parser_identity: &'static str,
}

impl From<&WaveformNormalizationSummary> for Witness {
    fn from(input: &WaveformNormalizationSummary) -> Self {
        Self {
            canonical_source: input.canonical_source.clone(),
            sample_start: input.record_start_utc,
            sample_end: input.record_end_exclusive_utc,
            sample_bits_sha256: input.original_sample_bits_sha256.clone(),
            provider: input.provider_id.clone(),
            endpoint: input.endpoint_id.clone(),
            transport_session: input.session_id.clone(),
            transport_sequence: input.transport_sequence,
            transport_source: input.transport_source_original.clone(),
            record_id: input.capture_record_id.clone(),
            payload_sha256: input.capture_payload_sha256.clone(),
            manifest_sha256: input.capture_manifest_sha256.clone(),
            metadata_snapshot_sha256: input.metadata_snapshot_sha256.clone(),
            metadata_epoch_sha256: input.metadata_epoch_sha256.clone(),
            metadata_provider: input.metadata_provider_id.clone(),
            metadata_endpoint: input.metadata_endpoint_id.clone(),
            metadata_session: input.metadata_session_id.clone(),
            metadata_parser_identity: input.metadata_parser_identity,
        }
    }
}

impl Witness {
    fn same_metadata(&self, input: &WaveformNormalizationSummary) -> bool {
        self.metadata_epoch_sha256 == input.metadata_epoch_sha256
            && self.metadata_snapshot_sha256 == input.metadata_snapshot_sha256
            && self.metadata_parser_identity == input.metadata_parser_identity
            && self.metadata_provider == input.metadata_provider_id
            && self.metadata_endpoint == input.metadata_endpoint_id
            && self.metadata_session == input.metadata_session_id
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StandbyChannelPin {
    pub canonical_source: String,
    pub capture_record_id: String,
    pub capture_manifest_sha256: String,
    pub original_sample_bits_sha256: String,
    pub metadata_epoch_sha256: String,
    pub transport_session: String,
}

impl From<&Witness> for StandbyChannelPin {
    fn from(witness: &Witness) -> Self {
        Self {
            canonical_source: witness.canonical_source.clone(),
            capture_record_id: witness.record_id.clone(),
            capture_manifest_sha256: witness.manifest_sha256.clone(),
            original_sample_bits_sha256: witness.sample_bits_sha256.clone(),
            metadata_epoch_sha256: witness.metadata_epoch_sha256.clone(),
            transport_session: witness.transport_session.clone(),
        }
    }
}

impl StandbyChannelPin {
    pub(crate) fn matches(&self, record: &NormalizedWaveformRecord) -> bool {
        let original = Witness::from(&record.summary());
        self == &Self::from(&original)
    }
}

#[derive(Serialize)]
struct ChannelProof {
    selected: Witness,
    replacement: Witness,
}

struct ReplacementBasis {
    witnesses: BTreeMap<String, Witness>,
    closed_before: BTreeMap<(String, String), UtcTimestamp>,
    renewal: Option<SessionRenewal>,
}

#[derive(Default)]
struct SessionRenewal {
    previous: BTreeMap<String, Arc<NormalizedWaveformRecord>>,
    replacements: BTreeMap<String, Witness>,
    session: Option<String>,
    conflicting: bool,
}

impl ColdFailover {
    pub(crate) fn checkpoint_pins(
        &self,
        runtime: &RegionalStationRuntime,
        station: &SeedLinkStationKey,
    ) -> Option<Vec<StandbyChannelPin>> {
        let basis = self.active.get(station)?;
        if let Some(recent) = runtime.latest_selected_inputs(station)
            && recent.keys().eq(basis.witnesses.keys())
        {
            let mut pins = Vec::with_capacity(recent.len());
            for (source, record) in recent {
                let current = record.summary();
                let prior = &basis.witnesses[source];
                if current.session_id != prior.transport_session || !prior.same_metadata(&current) {
                    break;
                }
                pins.push(StandbyChannelPin::from(&Witness::from(&current)));
            }
            if pins.len() == recent.len() {
                return Some(pins);
            }
        }
        Some(
            basis
                .witnesses
                .values()
                .map(StandbyChannelPin::from)
                .collect(),
        )
    }

    pub(crate) fn restore_live_renewal(
        &mut self,
        runtime: &RegionalStationRuntime,
        station: &SeedLinkStationKey,
        original: BTreeMap<String, Arc<NormalizedWaveformRecord>>,
    ) -> Result<()> {
        let mut closed_before = BTreeMap::new();
        retain_physical_progress(
            &mut closed_before,
            &runtime.closed_progress_for_replacement(station)?,
        )?;
        let witnesses = original
            .iter()
            .map(|(source, record)| (source.clone(), Witness::from(&record.summary())))
            .collect();
        self.active.insert(
            station.clone(),
            ReplacementBasis {
                witnesses,
                closed_before,
                renewal: Some(SessionRenewal {
                    previous: original,
                    ..SessionRenewal::default()
                }),
            },
        );
        Ok(())
    }

    pub(super) fn admit_topology(topology: &Topology) -> Result<()> {
        ensure!(
            topology.connections.values().all(|(_, ingress)| {
                ingress
                    .session()
                    .subscriptions()
                    .iter()
                    .all(|sub| sub.selectors().len() <= MAX_CHANNELS)
            }),
            "recorded failover exceeds its station channel capacity"
        );
        Ok(())
    }

    pub(crate) fn observe(
        &mut self,
        runtime: &RegionalStationRuntime,
        station: &SeedLinkStationKey,
        connection: &str,
        input: &WaveformNormalizationSummary,
        disposition: RegionalDeliveryDisposition,
    ) {
        if !matches!(
            disposition,
            RegionalDeliveryDisposition::EquivalentRedundant
                | RegionalDeliveryDisposition::ConflictingRedundant
                | RegionalDeliveryDisposition::UnprovedRedundant
        ) {
            return;
        }
        let series = self
            .observations
            .entry((station.clone(), connection.to_owned()))
            .or_default();
        let source = &input.canonical_source;
        let selected = runtime
            .latest_selected_inputs(station)
            .and_then(|latest| latest.get(source))
            .and_then(|primary| ReceiptEpoch::of(primary));
        if series.get(source).is_some_and(|old| {
            let exact_comparison = |disposition| {
                matches!(
                    disposition,
                    RegionalDeliveryDisposition::EquivalentRedundant
                        | RegionalDeliveryDisposition::ConflictingRedundant
                )
            };
            let same_standby = old.alternative.provider == input.provider_id
                && old.alternative.endpoint == input.endpoint_id
                && old.alternative.transport_session == input.session_id
                && old.alternative.same_metadata(input);
            // Exact comparisons for the current primary receipt take priority
            // over disjoint, newer sample time on the same standby route.
            let ahead_preserves_overlap = same_standby
                && selected.is_some()
                && old.selected == selected
                && exact_comparison(old.disposition)
                && disposition == RegionalDeliveryDisposition::UnprovedRedundant
                && old.alternative.sample_end <= input.record_start_utc;
            // The ahead packet may have arrived before the primary advanced.
            let late_overlap_replaces_ahead = same_standby
                && old.disposition == RegionalDeliveryDisposition::UnprovedRedundant
                && exact_comparison(disposition)
                && input.record_end_exclusive_utc <= old.alternative.sample_start;
            ahead_preserves_overlap
                || (old.alternative.sample_end > input.record_end_exclusive_utc
                    && !late_overlap_replaces_ahead)
                || (old.disposition == RegionalDeliveryDisposition::ConflictingRedundant
                    && old.selected == selected
                    && old.alternative.sample_start == input.record_start_utc
                    && old.alternative.sample_end == input.record_end_exclusive_utc)
        }) {
            return;
        }
        series.insert(
            source.clone(),
            Comparison {
                selected,
                alternative: Witness::from(input),
                disposition,
            },
        );
    }

    pub(crate) fn withhold(
        &self,
        runtime: &RegionalStationRuntime,
        station: &SeedLinkStationKey,
        connection: &str,
        record: &NormalizedWaveformRecord,
        input: &WaveformNormalizationSummary,
    ) -> Result<Option<Value>> {
        let Some(basis) = self
            .active
            .get(station)
            .filter(|_| runtime.selected_connection(station) == Some(connection))
        else {
            return Ok(None);
        };
        let group = eew_core::ComponentGroupKey::for_record(record)?;
        let physical = (
            group.location().to_owned(),
            group.channel_family().to_owned(),
        );
        if let Some(closed) = basis.closed_before.get(&physical)
            && input.record_start_utc < *closed
        {
            return Ok(Some(
                json!({"reason":"overlaps_closed_physical_progress","withhold_before_utc":closed}),
            ));
        }
        if !basis
            .witnesses
            .get(&input.canonical_source)
            .is_some_and(|entry| {
                entry.same_metadata(input) && entry.transport_session == input.session_id
            })
        {
            return Ok(Some(
                json!({"reason":"replacement_session_or_epoch_unproved"}),
            ));
        }
        Ok(None)
    }

    pub(crate) fn begin_live_renewal(
        &mut self,
        runtime: &RegionalStationRuntime,
        station: &SeedLinkStationKey,
        transport_loss: bool,
    ) -> Result<bool> {
        let Some(basis) = self.active.get_mut(station) else {
            return Ok(false);
        };
        if basis.renewal.is_none() && !transport_loss {
            return Ok(false);
        }
        let closed = runtime.closed_progress_for_replacement(station)?;
        retain_physical_progress(&mut basis.closed_before, &closed)?;
        let mut renewal = basis.renewal.take().unwrap_or_default();
        if let Some(latest) = runtime
            .latest_selected_inputs(station)
            .filter(|latest| latest.keys().eq(basis.witnesses.keys()))
        {
            renewal.previous.clone_from(latest);
        }
        renewal.replacements.clear();
        renewal.session = None;
        renewal.conflicting = false;
        basis.renewal = Some(renewal);
        Ok(true)
    }

    /// Renewal packets are withheld from station processing, including the
    /// packet that completes the proof. Only later input can warm the station.
    pub(crate) fn observe_live_renewal(
        &mut self,
        station: &SeedLinkStationKey,
        record: &NormalizedWaveformRecord,
        input: &WaveformNormalizationSummary,
    ) -> Option<Value> {
        let basis = self.active.get_mut(station)?;
        let renewal = basis.renewal.as_mut()?;
        let mut observation = json!({
            "status":"withheld", "reason":"standby_session_overlap_unproved",
            "confirmed_channels":renewal.replacements.len(),
        });
        let source = &input.canonical_source;
        let Some(pin) = basis.witnesses.get(source) else {
            return Some(observation);
        };
        let Some(previous) = renewal.previous.get(source) else {
            observation["reason"] = json!("previous_session_overlap_unavailable");
            return Some(observation);
        };
        if !pin.same_metadata(input)
            || pin.provider != input.provider_id
            || pin.endpoint != input.endpoint_id
            || pin.transport_session == input.session_id
            || renewal
                .session
                .as_ref()
                .is_some_and(|session| *session != input.session_id)
            || !same_interval(previous, record)
        {
            return Some(observation);
        }
        renewal
            .session
            .get_or_insert_with(|| input.session_id.clone());
        renewal.conflicting |= !equivalent(previous, record);
        if renewal.conflicting {
            observation["reason"] = json!("standby_session_overlap_conflicts");
            return Some(observation);
        }
        renewal
            .replacements
            .insert(source.clone(), Witness::from(input));
        observation["reason"] = json!("standby_overlap_confirmed_input_withheld");
        observation["confirmed_channels"] = json!(renewal.replacements.len());
        if renewal.replacements.len() == basis.witnesses.len() {
            let proofs = renewal
                .replacements
                .iter()
                .map(|(source, witness)| ChannelProof {
                    selected: Witness::from(&renewal.previous[source].summary()),
                    replacement: witness.clone(),
                })
                .collect::<Vec<_>>();
            basis.witnesses = std::mem::take(&mut renewal.replacements);
            basis.renewal = None;
            observation["status"] = json!("renewed");
            observation["channel_proofs"] = json!(proofs);
            observation["signal_history_restored"] = json!(false);
            observation["sample_loss"] = json!("unknown");
        }
        Some(observation)
    }

    pub(super) fn validate_controls(
        topology: &Topology,
        runtime: &RegionalStationRuntime,
        losses: &[String],
        replacements: &[Replacement],
    ) -> Result<()> {
        ensure!(
            replacements.len() <= super::MAX_REGIONAL_STATIONS,
            "recorded replacement count exceeds station capacity"
        );
        let mut seen = BTreeSet::new();
        for request in replacements {
            let key = SeedLinkStationKey::new(&request.network, &request.station)?;
            let current = runtime
                .selected_connection(&key)
                .context("recorded replacement has an unknown station")?;
            ensure!(seen.insert(key), "duplicate recorded replacement station");
            ensure!(
                losses.iter().any(|loss| loss == current),
                "recorded replacement requires declared loss of the selected connection"
            );
            ensure!(
                request.connection != current
                    && topology.connections.contains_key(&request.connection),
                "recorded replacement connection is unchanged or unknown"
            );
            ensure!(
                !losses.contains(&request.connection),
                "recorded replacement connection is also declared lost"
            );
        }
        Ok(())
    }

    pub(super) fn select(
        &mut self,
        topology: &Topology,
        runtime: &mut RegionalStationRuntime,
        request: &Replacement,
        clock: ClockReading,
    ) -> Result<Value> {
        let key = SeedLinkStationKey::new(&request.network, &request.station)?;
        let current = runtime
            .selected_connection(&key)
            .context("recorded replacement station disappeared")?
            .to_owned();
        let proof = self.prove_recorded(topology, runtime, &key, &current, &request.connection);
        self.apply_selection(runtime, &key, &request.connection, clock, "authored", proof)
    }

    /// The live caller establishes distinct configured provider/endpoint
    /// custody and keeps the standby transport generation current.
    pub(crate) fn select_live(
        &mut self,
        runtime: &mut RegionalStationRuntime,
        station: &SeedLinkStationKey,
        replacement: &str,
        sessions: (&SeedLinkSessionConfig, &SeedLinkSessionConfig),
        clock: ClockReading,
    ) -> Result<Value> {
        let proof = self.prove_overlap(runtime, station, replacement, sessions);
        self.apply_selection(
            runtime,
            station,
            replacement,
            clock,
            "component_only",
            proof,
        )
    }

    fn apply_selection(
        &mut self,
        runtime: &mut RegionalStationRuntime,
        key: &SeedLinkStationKey,
        replacement: &str,
        clock: ClockReading,
        evidence_class: &str,
        proof: std::result::Result<Vec<ChannelProof>, &'static str>,
    ) -> Result<Value> {
        let current = runtime
            .selected_connection(key)
            .context("replacement station disappeared")?;
        let mut event = json!({
            "record_type": "connection_replacement", "network": key.network(), "station": key.station(),
            "previous_connection": current, "replacement_connection": replacement,
            "processing_clock": clock, "evidence_class": evidence_class, "signal_history_restored": false,
        });
        let proof = match proof {
            Ok(proof) => proof,
            Err(reason) => {
                event["status"] = json!("withheld");
                event["reason"] = json!(reason);
                return Ok(event);
            }
        };
        let closed = runtime.closed_progress_for_replacement(key)?;
        let mut closed_before = self
            .active
            .get(key)
            .map_or_else(BTreeMap::new, |old| old.closed_before.clone());
        retain_physical_progress(&mut closed_before, &closed)?;
        let witnesses = proof
            .iter()
            .map(|channel| {
                (
                    channel.replacement.canonical_source.clone(),
                    channel.replacement.clone(),
                )
            })
            .collect();
        runtime.select_cold_replacement(key, replacement)?;
        self.active.insert(
            key.clone(),
            ReplacementBasis {
                witnesses,
                closed_before,
                renewal: None,
            },
        );
        self.observations.retain(|(station, _), _| station != key);
        event["status"] = json!("selected");
        event["channel_proofs"] = json!(proof);
        event["original_closed_progress"] = json!(closed);
        Ok(event)
    }

    pub(crate) fn clear_loss(&mut self, runtime: &RegionalStationRuntime, connection: &str) {
        self.observations.retain(|(station, alternate), _| {
            alternate != connection && runtime.selected_connection(station) != Some(connection)
        });
    }

    fn prove_recorded(
        &self,
        topology: &Topology,
        runtime: &RegionalStationRuntime,
        station: &SeedLinkStationKey,
        current: &str,
        alternate: &str,
    ) -> std::result::Result<Vec<ChannelProof>, &'static str> {
        let (primary_id, primary) = topology
            .connections
            .get(current)
            .ok_or("selected_subscription_unavailable")?;
        let (alternate_id, alternative) = topology
            .connections
            .get(alternate)
            .ok_or("replacement_subscription_unavailable")?;
        if primary_id == alternate_id
            && primary.session().endpoint() == alternative.session().endpoint()
        {
            return Err("replacement_connection_aliases_selected_delivery");
        }
        self.prove_overlap(
            runtime,
            station,
            alternate,
            (primary.session(), alternative.session()),
        )
    }

    fn prove_overlap(
        &self,
        runtime: &RegionalStationRuntime,
        station: &SeedLinkStationKey,
        alternate: &str,
        (primary, replacement): (&SeedLinkSessionConfig, &SeedLinkSessionConfig),
    ) -> std::result::Result<Vec<ChannelProof>, &'static str> {
        let expected_channels = validate_replacement_subscriptions(station, primary, replacement)?;
        let selected = runtime
            .latest_selected_inputs(station)
            .ok_or("selected_overlap_unproved")?;
        if selected.len() != expected_channels {
            return Err("selected_overlap_unproved");
        }
        let seen = self
            .observations
            .get(&(station.clone(), alternate.to_owned()))
            .ok_or("replacement_overlap_unproved")?;
        let mut proof = Vec::with_capacity(selected.len());
        for (channel, input) in selected {
            let candidate = seen.get(channel).ok_or("replacement_overlap_unproved")?;
            if candidate.selected != ReceiptEpoch::of(input) || candidate.selected.is_none() {
                return Err("replacement_overlap_superseded");
            }
            match candidate.disposition {
                RegionalDeliveryDisposition::EquivalentRedundant => {
                    proof.push(ChannelProof {
                        selected: Witness::from(&input.summary()),
                        replacement: candidate.alternative.clone(),
                    });
                }
                RegionalDeliveryDisposition::ConflictingRedundant => {
                    return Err("replacement_occurrence_conflicts");
                }
                _ => return Err("replacement_overlap_unproved"),
            }
        }
        if let Some(first) = proof.first()
            && proof.iter().any(|channel| {
                channel.replacement.transport_session != first.replacement.transport_session
            })
        {
            return Err("replacement_overlap_spans_transport_sessions");
        }
        Ok(proof)
    }
}

pub(crate) fn validate_replacement_subscriptions(
    station: &SeedLinkStationKey,
    primary: &SeedLinkSessionConfig,
    replacement: &SeedLinkSessionConfig,
) -> std::result::Result<usize, &'static str> {
    let selectors = |session: &SeedLinkSessionConfig| {
        session
            .subscriptions()
            .iter()
            .find(|row| row.key() == station)
            .map(|row| row.selectors().iter().cloned().collect::<BTreeSet<_>>())
    };
    let from = selectors(primary).ok_or("selected_subscription_unavailable")?;
    if primary.protocol() != replacement.protocol()
        || selectors(replacement).as_ref() != Some(&from)
    {
        return Err("replacement_subscriptions_differ");
    }
    if from.len() > MAX_CHANNELS {
        return Err("replacement_subscription_channel_capacity");
    }
    Ok(from.len())
}

fn retain_physical_progress(
    closed_before: &mut BTreeMap<(String, String), UtcTimestamp>,
    frontiers: &[ComponentGroupRetirement],
) -> Result<()> {
    for frontier in frontiers {
        let group = &frontier.group;
        let end = frontier
            .finalized_through_start_utc
            .unix_nanos()
            .checked_add(eew_core::WINDOW_DURATION_NANOS)
            .context("recorded replacement frontier UTC overflow")?;
        let end = UtcTimestamp::from_unix_nanos(end)?;
        let previous = closed_before
            .entry((
                group.location().to_owned(),
                group.channel_family().to_owned(),
            ))
            .or_insert(end);
        *previous = (*previous).max(end);
    }
    ensure!(
        closed_before.len() <= MAX_CHANNELS,
        "recorded replacement physical frontier capacity"
    );
    Ok(())
}
