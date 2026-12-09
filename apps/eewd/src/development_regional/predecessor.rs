//! Cold initialization from an explicitly pinned, finalized development result.
//! Raw coverage witnesses do not replay or certify the predecessor's science.

mod grants;
#[cfg(test)]
mod natural;

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use anyhow::{Context, Result, ensure};
use eew_backend::live_station::DevelopmentStationProcessor;
use eew_capture::{
    CaptureReceiptReference, CaptureStorage, VerifiedCapture,
    verify_capture_directory_bounded_with_progress, verify_manifest_file,
};
use eew_core::{
    ComponentGroupKey, ComponentGroupRetirement, ConfigValidationContext, NormalizedWaveformRecord,
    SeedLinkIngressConnection, ValidatedConfig, ValidatedSeedLinkProvider, WindowIndex,
    normalize_verified_seedlink_capture,
};
use eew_domain::UtcTimestamp;
use eew_ingest::{AdmittedStationXmlSnapshot, SeedLinkProtocol, SeedLinkStationKey};
use eew_protocol::ProducerIdentity;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    MAX_CONFIGURATION_BYTES, MAX_DESCRIPTOR_BYTES, MAX_RESULT_BYTES, RegionalConfig,
    capture_grants, checkpoint, hash, load_snapshots, read_bounded, standby, validate_shape,
};
use crate::recorded_regional::failover;

#[derive(Clone)]
pub struct PredecessorInput {
    pub result: PathBuf,
    pub sha256: String,
}

pub(super) struct RestoredProgress {
    pub stations: BTreeMap<SeedLinkStationKey, Vec<ComponentGroupRetirement>>,
    pub standbys: BTreeMap<SeedLinkStationKey, RestoredStandby>,
    pub provenance: Value,
    pub witnesses: Vec<ClosedProgressWitness>,
    pub unknown_tail: Vec<UnknownTailFloor>,
    pub owner: Option<Arc<std::fs::File>>,
}

pub(super) struct RestoredStandby {
    pub connection: String,
    pub selection: Option<standby::CheckpointSelection>,
    pub originals: BTreeMap<String, Arc<NormalizedWaveformRecord>>,
    witnesses: Vec<RawCaptureWitness>,
}

impl RestoredStandby {
    fn consider(
        &mut self,
        key: &SeedLinkStationKey,
        raw_directory: &std::path::Path,
        capture: &VerifiedCapture,
        snapshots: &[&AdmittedStationXmlSnapshot],
        ingress: &mut SeedLinkIngressConnection,
    ) {
        let Some(pin) = self.selection.as_ref().and_then(|selection| {
            selection.channels.iter().find(|pin| {
                pin.capture_record_id == capture.receipt().record_id
                    && pin.capture_manifest_sha256 == capture.receipt().manifest_sha256
            })
        }) else {
            return;
        };
        let Ok(admission) = ingress.admit_verified(capture, snapshots) else {
            return;
        };
        if admission.station == *key
            && pin.matches(&admission.record)
            && !self.originals.contains_key(&pin.canonical_source)
        {
            self.originals
                .insert(pin.canonical_source.clone(), Arc::new(admission.record));
            self.witnesses.push(RawCaptureWitness {
                raw_directory: raw_directory.to_path_buf(),
                capture: capture.receipt().into(),
            });
        }
    }

    fn complete(&mut self, configured_channels: Option<usize>) {
        let complete = self.selection.as_ref().is_some_and(|selection| {
            configured_channels == Some(selection.channels.len())
                && selection.channels.len() == self.originals.len()
        });
        if !complete {
            self.selection = None;
            self.originals.clear();
            self.witnesses.clear();
        }
    }
}

impl RestoredProgress {
    pub(super) fn standby_witnesses(&self) -> Vec<RawCaptureWitness> {
        self.standbys
            .values()
            .flat_map(|standby| standby.witnesses.iter().cloned())
            .collect()
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct FrontierInput {
    group: Value,
    finalized_through: i64,
    finalized_through_start_utc: UtcTimestamp,
}

/// One original raw object per retained frontier, independent of run depth.
/// This proves input coverage, not the producer's reported scientific result.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClosedProgressWitness {
    frontier: FrontierInput,
    raw_directory: PathBuf,
    capture: CaptureReceiptReference,
}

#[derive(Clone)]
pub(super) struct CaptureSource {
    pub connection: String,
    pub raw_directory: PathBuf,
    pub maximum: usize,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawCaptureWitness {
    raw_directory: PathBuf,
    capture: CaptureReceiptReference,
}

#[derive(Clone, Serialize)]
pub(super) struct UnknownTailFloor {
    pub group: ComponentGroupKey,
    pub sample_end_utc: UtcTimestamp,
    pub withhold_before_utc: UtcTimestamp,
    pub confirmed_before_utc: Option<UtcTimestamp>,
    pub witness: RawCaptureWitness,
}

impl UnknownTailFloor {
    fn for_record(record: &NormalizedWaveformRecord, witness: RawCaptureWitness) -> Result<Self> {
        let end = record.admitted_miniseed().expected_next_sample_time_utc();
        let nanos = end.unix_nanos();
        let second = 1_000_000_000_i64;
        let rounded = nanos
            .div_euclid(second)
            .checked_add(i64::from(nanos.rem_euclid(second) != 0))
            .and_then(|seconds| seconds.checked_mul(second))
            .context("unknown-tail UTC bound overflow")?;
        Ok(Self {
            group: ComponentGroupKey::for_record(record)?,
            sample_end_utc: end,
            withhold_before_utc: UtcTimestamp::from_unix_nanos(rounded)?,
            confirmed_before_utc: None,
            witness,
        })
    }

    pub fn withholds(&self, record: &NormalizedWaveformRecord) -> Result<bool> {
        overlaps_unknown_input(
            &self.group,
            self.withhold_before_utc,
            self.confirmed_before_utc,
            record,
        )
    }

    pub(super) fn withholds_across_routes(
        &self,
        record: &NormalizedWaveformRecord,
    ) -> Result<bool> {
        let group = ComponentGroupKey::for_record(record)?;
        Ok(group.network() == self.group.network()
            && group.station() == self.group.station()
            && group.location() == self.group.location()
            && group.channel_family() == self.group.channel_family()
            && overlaps_unknown_time(self.withhold_before_utc, self.confirmed_before_utc, record))
    }
}

fn overlaps_unknown_input(
    instrument: &ComponentGroupKey,
    withhold_before: UtcTimestamp,
    confirmed_before: Option<UtcTimestamp>,
    record: &NormalizedWaveformRecord,
) -> Result<bool> {
    let group = ComponentGroupKey::for_record(record)?;
    Ok(instrument.same_delivery_instrument(&group)
        && overlaps_unknown_time(withhold_before, confirmed_before, record))
}

fn overlaps_unknown_time(
    withhold_before: UtcTimestamp,
    confirmed_before: Option<UtcTimestamp>,
    record: &NormalizedWaveformRecord,
) -> bool {
    record.admitted_miniseed().start_time_utc() < withhold_before
        && confirmed_before.is_none_or(|closed| {
            record.admitted_miniseed().expected_next_sample_time_utc() > closed
        })
}

fn retain_unknown(floors: &mut Vec<UnknownTailFloor>, candidate: UnknownTailFloor) -> Result<()> {
    if let Some(previous) = floors
        .iter_mut()
        .find(|floor| floor.group.same_delivery_instrument(&candidate.group))
    {
        if candidate.sample_end_utc > previous.sample_end_utc {
            *previous = candidate;
        }
    } else {
        ensure!(
            floors
                .iter()
                .filter(|floor| floor.group.network() == candidate.group.network()
                    && floor.group.station() == candidate.group.station())
                .count()
                < 32,
            "unknown-tail station instrument bound"
        );
        floors.push(candidate);
    }
    Ok(())
}

/// Raw directories opened during one verification pass. Opening a directory
/// verifies every closed raw epoch, and the witnesses of one run usually share
/// a single directory, so each is opened once per pass rather than per witness.
#[derive(Default)]
struct RawStores(BTreeMap<PathBuf, Box<dyn CaptureStorage>>);

impl RawStores {
    fn verify(
        &mut self,
        directory: &std::path::Path,
        receipt: &CaptureReceiptReference,
        verified: &dyn Fn(),
    ) -> Result<VerifiedCapture> {
        ensure!(
            directory.is_absolute(),
            "frontier witness raw directory must be absolute"
        );
        let expected = receipt.clone().into_capture_receipt()?;
        let storage = match self.0.entry(directory.to_path_buf()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(
                super::raw_epochs::open_recorded_with_progress(directory, verified)
                    .context("frontier witness raw capture unavailable or corrupt")?,
            ),
        };
        let capture = verify_manifest_file(storage.as_ref(), &expected.manifest_file)
            .context("frontier witness raw capture unavailable or corrupt")?;
        ensure!(
            capture.receipt() == &expected,
            "frontier witness capture receipt differs"
        );
        verified();
        Ok(capture)
    }
}

fn prove_coverage(
    frontier: &FrontierInput,
    capture: &VerifiedCapture,
    snapshots: &[&AdmittedStationXmlSnapshot],
) -> Result<Option<ComponentGroupRetirement>> {
    let Ok(record) = normalize_verified_seedlink_capture(capture, SeedLinkProtocol::V4, snapshots)
    else {
        return Ok(None);
    };
    let group = ComponentGroupKey::for_record(&record)?;
    if serde_json::to_value(&group)? != frontier.group {
        return Ok(None);
    }
    let progress = ComponentGroupRetirement {
        group,
        finalized_through: WindowIndex::from_index(frontier.finalized_through),
        finalized_through_start_utc: frontier.finalized_through_start_utc,
    };
    Ok(progress.is_covered_by(&record)?.then_some(progress))
}

impl ClosedProgressWitness {
    fn verify(
        &self,
        raw: &mut RawStores,
        snapshots: &[&AdmittedStationXmlSnapshot],
        verified: &dyn Fn(),
    ) -> Result<ComponentGroupRetirement> {
        let capture = raw.verify(&self.raw_directory, &self.capture, verified)?;
        prove_coverage(&self.frontier, &capture, snapshots)?
            .context("frontier witness has no verified raw-coverage witness")
    }
}

pub(super) fn load(
    input: &PredecessorInput,
    current: &RegionalConfig,
    context: &ConfigValidationContext,
    producer: &ProducerIdentity,
    allow_checkpoint: bool,
    finalized_only: bool,
    verified: &dyn Fn(),
) -> Result<RestoredProgress> {
    ensure!(
        input.result.is_absolute(),
        "predecessor result must be absolute"
    );
    eew_protocol::Sha256Hex::parse(&input.sha256).map_err(anyhow::Error::msg)?;
    let bytes = read_bounded(&input.result, MAX_RESULT_BYTES)?;
    ensure!(
        hash(&bytes) == input.sha256,
        "predecessor result SHA-256 mismatch"
    );
    let result: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        matches!(
            result["schema_version"].as_str(),
            Some(
                "eew.development-regional.result/2"
                    | "eew.development-regional.result/3"
                    | "eew.development-regional.result/4"
                    | "eew.development-regional.result/5"
                    | checkpoint::SCHEMA
                    | checkpoint::SEGMENTED_SCHEMA
                    | checkpoint::GZIP_SEGMENTED_SCHEMA
                    | checkpoint::EPOCH_SCHEMA
                    | checkpoint::COMPACT_EPOCH_SCHEMA
                    | checkpoint::SCOPED_EPOCH_SCHEMA
            )
        ),
        "predecessor requires a native working-state result"
    );
    let interrupted = matches!(
        result["schema_version"].as_str(),
        Some(
            checkpoint::SCHEMA
                | checkpoint::SEGMENTED_SCHEMA
                | checkpoint::GZIP_SEGMENTED_SCHEMA
                | checkpoint::EPOCH_SCHEMA
                | checkpoint::COMPACT_EPOCH_SCHEMA
                | checkpoint::SCOPED_EPOCH_SCHEMA
        )
    );
    ensure!(
        !finalized_only || !interrupted,
        "regional station monitor requires a finalized predecessor"
    );
    ensure!(
        (!interrupted && result["schema_version"] != "eew.development-regional.result/5")
            || allow_checkpoint,
        "checkpoint predecessor requires explicit regional checkpoint mode"
    );
    if result["schema_version"] == "eew.development-regional.result/5" {
        ensure!(
            result["checkpoint_policy"] == "cold_confirmed_prefix_unknown_tail_withheld_v1",
            "predecessor checkpoint policy differs"
        );
    }
    ensure!(
        (if interrupted {
            result["state"] == "confirmed_native_progress"
        } else {
            result["status"] == "stopped"
        }) && result.get("authority_failure") == Some(&Value::Null),
        "predecessor did not stop with known authority"
    );
    ensure!(
        interrupted || result["journal"].get("failure") == Some(&Value::Null),
        "predecessor journal was not finalized"
    );
    verified();
    let primary = input.result.parent().context("predecessor result parent")?;
    let prefix = if interrupted {
        Some(checkpoint::verify_prefix(primary, &result, verified)?)
    } else {
        None
    };
    let owner = if let Some(prefix) = &prefix {
        Some(prefix.owner.clone())
    } else if result["schema_version"] == "eew.development-regional.result/5" {
        Some(checkpoint::acquire_owner(primary, false)?)
    } else {
        None
    };
    if owner.is_some() {
        ensure!(
            read_bounded(&input.result, MAX_RESULT_BYTES)? == bytes,
            "checkpoint changed before ownership acquisition"
        );
    }
    let descriptor = read_bounded(&primary.join("regional-config.json"), MAX_DESCRIPTOR_BYTES)?;
    ensure!(
        result["descriptor_sha256"] == hash(&descriptor),
        "predecessor descriptor SHA-256 mismatch"
    );
    let mut previous: RegionalConfig = serde_json::from_slice(&descriptor)?;
    validate_shape(&previous)?;
    verified();
    ensure!(
        previous.format == current.format,
        "predecessor wire format differs"
    );
    let assignments = |config: &RegionalConfig| -> Result<BTreeMap<SeedLinkStationKey, String>> {
        let assigned: BTreeMap<_, _> = config
            .stations
            .iter()
            .map(|station| {
                Ok((
                    SeedLinkStationKey::new(&station.network, &station.station)?,
                    station.selected_connection.clone(),
                ))
            })
            .collect::<Result<_>>()?;
        ensure!(
            assigned.len() == config.stations.len(),
            "duplicate predecessor/current station assignment"
        );
        Ok(assigned)
    };
    let assignments = assignments(&previous).and_then(|old| {
        ensure!(
            old == assignments(current)?,
            "predecessor station assignments differ"
        );
        Ok(old)
    })?;
    let standby_assignments = |config: &RegionalConfig| -> Result<BTreeMap<_, _>> {
        config
            .verified_standbys
            .iter()
            .map(|standby| {
                Ok((
                    SeedLinkStationKey::new(&standby.network, &standby.station)?,
                    standby.connection.clone(),
                ))
            })
            .collect()
    };
    let alternate = standby_assignments(&previous)?;
    ensure!(
        alternate == standby_assignments(current)?,
        "predecessor standby assignments differ"
    );
    let owns = |key: &SeedLinkStationKey, connection: &str| {
        assignments.get(key).is_some_and(|id| id == connection)
            || alternate.get(key).is_some_and(|id| id == connection)
    };
    ensure!(
        previous.metadata.len() == current.metadata.len(),
        "predecessor metadata set differs"
    );
    for (index, (old, new)) in previous
        .metadata
        .iter_mut()
        .zip(&current.metadata)
        .enumerate()
    {
        ensure!(
            old.sha256 == new.sha256
                && old.provider_id == new.provider_id
                && old.endpoint_id == new.endpoint_id
                && old.session_id == new.session_id
                && old.retrieved_at == new.retrieved_at
                && old.source_url == new.source_url
                && old.parser_identity == new.parser_identity,
            "predecessor metadata pins or provenance differ"
        );
        old.path = primary.join(format!("metadata-{index}.xml"));
    }
    let snapshots = load_snapshots(&previous.metadata)?;
    verified();
    let snapshot_refs: Vec<_> = snapshots.iter().collect();
    let mut raw = RawStores::default();
    let triplets = current.triplets()?;
    ensure!(
        triplets == previous.triplets()?,
        "predecessor physical triplet configuration differs"
    );
    let default_expected =
        DevelopmentStationProcessor::new_with_working_retirement(producer.clone())?
            .summary()
            .configuration_sha256
            .clone();
    let station_results = result["stations"]
        .as_array()
        .context("predecessor station results")?;
    ensure!(
        station_results.len() == assignments.len(),
        "predecessor station result count differs"
    );
    let mut wanted = BTreeMap::new();
    let mut stations = BTreeMap::new();
    let mut standbys = BTreeMap::new();
    for station in station_results {
        let key = SeedLinkStationKey::new(
            station["network"].as_str().context("predecessor network")?,
            station["station"].as_str().context("predecessor station")?,
        )?;
        let primary = assignments
            .get(&key)
            .context("unknown predecessor station")?;
        let selected = station["selected_connection"]
            .as_str()
            .context("predecessor selected connection")?;
        ensure!(
            station["runtime"]["selected_connection"] == selected && owns(&key, selected),
            "predecessor selected connection differs"
        );
        if selected != primary {
            ensure!(
                allow_checkpoint,
                "predecessor standby requires checkpoint mode"
            );
            let selection = serde_json::from_value::<standby::CheckpointSelection>(
                station["checkpoint_standby_selection"].clone(),
            )
            .ok()
            .filter(|selection| {
                !selection.channels.is_empty()
                    && selection.channels.len() <= failover::MAX_CHANNELS
                    && selection.channels.iter().all(|channel| {
                        channel.transport_session == selection.channels[0].transport_session
                    })
            });
            standbys.insert(
                key.clone(),
                RestoredStandby {
                    connection: selected.to_owned(),
                    selection,
                    originals: BTreeMap::new(),
                    witnesses: Vec::new(),
                },
            );
        }
        ensure!(
            stations.insert(key.clone(), Vec::new()).is_none(),
            "duplicate predecessor station result"
        );
        let runtime = &station["runtime"];
        ensure!(
            runtime["network"] == key.network() && runtime["station"] == key.station(),
            "predecessor runtime station differs"
        );
        ensure!(
            runtime.get("runtime_failure") == Some(&Value::Null),
            "predecessor station failed"
        );
        let processing: eew_backend::live_station::Summary =
            serde_json::from_value(runtime["processing"].clone())?;
        let expected = if let Some(triplet) = triplets.get(&key) {
            triplet
                .processor(producer.clone())?
                .summary()
                .configuration_sha256
                .clone()
        } else {
            default_expected.clone()
        };
        ensure!(
            processing.configuration_sha256 == expected
                && processing.failure.is_none()
                && !processing.warning_capability,
            "predecessor native configuration or status differs"
        );
        let working = &runtime["working_state"];
        ensure!(
            working["policy"] == "retire_superseded_metadata_v1"
                && working.get("progress_failure") == Some(&Value::Null),
            "predecessor working progress unavailable"
        );
        let frontiers = working["closed_progress"]
            .as_array()
            .context("predecessor closed progress")?;
        ensure!(
            processing.frames_consumed == 0 || !frontiers.is_empty(),
            "predecessor frame progress is missing"
        );
        ensure!(
            working["retained_watermarks"]
                .as_u64()
                .is_some_and(|retained| retained <= frontiers.len() as u64),
            "predecessor retired frontier count disagrees"
        );
        ensure!(
            frontiers.len() <= 32,
            "predecessor exceeds the /5 native frontier bound"
        );
        for frontier in frontiers {
            let frontier: FrontierInput = serde_json::from_value(frontier.clone())?;
            ensure!(
                frontier.group["network"] == key.network()
                    && frontier.group["station"] == key.station(),
                "predecessor progress belongs to another station"
            );
            let group = serde_json::to_string(&frontier.group)?;
            ensure!(
                wanted.insert(group, (key.clone(), frontier)).is_none(),
                "duplicate predecessor group progress"
            );
        }
    }
    ensure!(
        previous.connections.len() == current.connections.len(),
        "predecessor provider connection count differs"
    );
    let chained = capture_grants::configured(&previous.connections);
    let interrupted_grants = prefix
        .as_ref()
        .and_then(|prefix| prefix.grant_roots.as_ref());
    ensure!(
        !interrupted
            || (chained == interrupted_grants.is_some()
                && interrupted_grants
                    .is_none_or(|roots| roots.len() == previous.connections.len())),
        "checkpoint capture grant plan differs from the original descriptor"
    );
    let mut grant_routes = (chained && !interrupted)
        .then(|| grants::read(primary, &result, &previous, verified))
        .transpose()?;
    let connection_results = if interrupted || grant_routes.is_some() {
        None
    } else {
        let connections = result["connections"]
            .as_array()
            .context("predecessor connection results")?;
        ensure!(
            connections.len() == previous.connections.len(),
            "predecessor connection result count differs"
        );
        Some(connections)
    };
    let direct_witnesses = if matches!(
        result["schema_version"].as_str(),
        Some("eew.development-regional.result/4" | "eew.development-regional.result/5")
    ) {
        let entries = result["closed_progress_witnesses"]
            .as_array()
            .context("predecessor closed progress witnesses are missing")?;
        ensure!(
            entries.len() == wanted.len(),
            "predecessor frontier witness count differs"
        );
        let mut witnesses = BTreeMap::new();
        for entry in entries {
            let witness: ClosedProgressWitness = serde_json::from_value(entry.clone())?;
            let encoded = serde_json::to_string(&witness.frontier.group)?;
            let (_, frontier) = wanted
                .get(&encoded)
                .context("unknown predecessor frontier witness")?;
            ensure!(
                frontier == &witness.frontier,
                "predecessor frontier witness progress differs"
            );
            ensure!(
                witnesses.insert(encoded, witness).is_none(),
                "duplicate predecessor frontier witness"
            );
        }
        Some(witnesses)
    } else {
        None
    };
    let mut verified_records = 0_usize;
    let mut witnesses = Vec::new();
    let mut unknown_tail = Vec::new();
    let mut unknown_tail_records = 0_usize;
    let mut matched_unknown_witnesses = std::collections::BTreeSet::new();
    let mut confirmed_captures = prefix
        .as_ref()
        .map_or_else(BTreeMap::new, |prefix| prefix.captures.clone());
    let inherited: Vec<ClosedProgressWitness> = if interrupted {
        serde_json::from_value(result["inherited_closed_progress_witnesses"].clone())?
    } else {
        Vec::new()
    };
    ensure!(
        inherited.len() <= 32 * assignments.len(),
        "inherited frontier witness bound"
    );
    let unknown_witnesses: Vec<RawCaptureWitness> =
        if interrupted || result["schema_version"] == "eew.development-regional.result/5" {
            serde_json::from_value(result["unknown_tail_witnesses"].clone())?
        } else {
            Vec::new()
        };
    ensure!(
        unknown_witnesses.len() <= 32 * assignments.len(),
        "inherited unknown-tail witness bound"
    );
    let inherited_standbys: Vec<RawCaptureWitness> = result
        .get("inherited_standby_witnesses")
        .map(|witnesses| serde_json::from_value(witnesses.clone()))
        .transpose()?
        .unwrap_or_default();
    ensure!(
        inherited_standbys.len() <= failover::MAX_CHANNELS * standbys.len(),
        "inherited standby witness bound"
    );
    for (connection_index, old) in previous.connections.iter().enumerate() {
        let registered = interrupted_grants
            .map(|roots| {
                let roots = roots
                    .get(&old.id)
                    .context("missing checkpoint capture grant registration")?;
                ensure!(
                    roots.len() == old.verified_capture_successors.len() + 1,
                    "checkpoint capture grant count differs from the original descriptor"
                );
                Ok(roots)
            })
            .transpose()?;
        let mut owned_grants = grant_routes
            .as_mut()
            .map(|routes| {
                routes
                    .remove(&old.id)
                    .context("missing predecessor capture grant route")
            })
            .transpose()?;
        let new = current
            .connections
            .iter()
            .find(|new| new.id == old.id)
            .context("predecessor connection was removed")?;
        ensure!(
            old.profiles.len() == new.profiles.len(),
            "predecessor station-profile count differs"
        );
        let mut root = if connection_index == 0 {
            Some(primary.to_path_buf())
        } else if let Some(root) = owned_grants
            .as_ref()
            .and_then(|grants| grants[0].root.clone())
        {
            Some(root)
        } else {
            result["capture_roots"]
                .get(&old.id)
                .and_then(Value::as_str)
                .map(PathBuf::from)
        };
        ensure!(
            root.as_ref().is_none_or(|root| root.is_absolute()),
            "predecessor capture root must be absolute"
        );
        let mut original_profiles = Vec::new();
        for (index, (old_profile, new_profile)) in
            old.profiles.iter().zip(&new.profiles).enumerate()
        {
            let old_path = root.as_ref().map_or_else(
                || old_profile.path.clone(),
                |root| root.join(format!("station-profile-{index}.toml")),
            );
            let old_bytes = read_bounded(&old_path, MAX_CONFIGURATION_BYTES)?;
            let new_bytes = read_bounded(&new_profile.path, MAX_CONFIGURATION_BYTES)?;
            ensure!(
                hash(&old_bytes) == old_profile.sha256 && hash(&new_bytes) == new_profile.sha256,
                "predecessor or current profile SHA-256 mismatch"
            );
            let old_config = ValidatedConfig::from_regional_station_profile(&old_bytes, context)?;
            let new_config = ValidatedConfig::from_regional_station_profile(&new_bytes, context)?;
            let old_provider = old_config
                .provider()
                .seedlink()
                .context("predecessor provider disabled")?;
            let new_provider = new_config
                .provider()
                .seedlink()
                .context("current provider disabled")?;
            ensure!(
                old_provider.provider_id() == new_provider.provider_id()
                    && old_provider.endpoint_id() == new_provider.endpoint_id()
                    && old_provider.session().endpoint() == new_provider.session().endpoint()
                    && old_provider.session().protocol() == new_provider.session().protocol()
                    && old_provider.session().subscriptions()
                        == new_provider.session().subscriptions(),
                "predecessor delivery identity or subscriptions differ"
            );
            let run = old_config
                .development_capture()
                .context("predecessor development profile")?
                .run_directory();
            if index == 0 {
                if root.is_none() {
                    root = Some(run.to_path_buf());
                }
                ensure!(
                    std::fs::canonicalize(root.as_ref().context("predecessor root")?)?
                        == std::fs::canonicalize(run)?,
                    "predecessor capture root differs from original profile"
                );
            }
            let retained = read_bounded(
                &root
                    .as_ref()
                    .context("predecessor root")?
                    .join(format!("station-profile-{index}.toml")),
                MAX_CONFIGURATION_BYTES,
            )?;
            ensure!(
                retained == old_bytes,
                "retained predecessor profile differs"
            );
            original_profiles.push(old_config);
            verified();
        }
        let original = original_profiles
            .first()
            .context("predecessor has no profiles")?;
        let mut grant_starts = Vec::new();
        if let Some(registered) = registered {
            let primary = root.as_deref().context("predecessor capture root")?;
            ensure!(
                primary.canonicalize()? == registered[0].canonicalize()?,
                "checkpoint original capture root differs"
            );
            grant_starts.push(grants::verify_checkpoint_start(
                &registered[0],
                &old.id,
                &old.profiles,
                &descriptor,
                (!old.verified_capture_successors.is_empty()).then_some(0),
                prefix
                    .as_ref()
                    .and_then(|prefix| prefix.grant_starts[&old.id].first())
                    .copied(),
                None,
            )?);
        }
        let mut successor_configs = Vec::new();
        if let Some(grants) = &owned_grants {
            grants[0].verify_files(
                root.as_deref().context("predecessor capture root")?,
                &old.id,
                &old.profiles,
                &descriptor,
                None,
            )?;
        }
        if !old.verified_capture_successors.is_empty() {
            let pooled = ValidatedSeedLinkProvider::multiplexed_development(
                &original_profiles,
                previous.format,
            )?;
            for (index, registration) in old.verified_capture_successors.iter().enumerate() {
                let ordinal = index + 1;
                let root = if let Some(grants) = &owned_grants {
                    grants[ordinal]
                        .root
                        .as_deref()
                        .context("predecessor successor root")?
                } else {
                    let root =
                        &registered.context("missing checkpoint successor registration")?[ordinal];
                    match std::fs::symlink_metadata(root.join("raw")) {
                        Ok(metadata) => ensure!(
                            metadata.is_dir() && grant_starts.len() == ordinal,
                            "checkpoint capture grant raw root is invalid or follows an unopened grant"
                        ),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            match std::fs::symlink_metadata(root.join("start.json")) {
                                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                    continue;
                                }
                                Err(error) => return Err(error.into()),
                                Ok(_) => anyhow::bail!(
                                    "checkpoint capture grant started but its raw root is missing"
                                ),
                            }
                        }
                        Err(error) => return Err(error.into()),
                    }
                    root
                };
                let (profiles, authorization_sha256) =
                    registration.retained_pins(root, &hash(&descriptor), &old.id, ordinal)?;
                if let Some(grants) = &owned_grants {
                    grants[ordinal].verify_files(
                        root,
                        &old.id,
                        &profiles,
                        &descriptor,
                        authorization_sha256.as_deref(),
                    )?;
                } else {
                    let prefix = prefix
                        .as_ref()
                        .context("missing confirmed checkpoint prefix")?;
                    let confirmed_authorization = prefix
                        .grant_authorizations
                        .get(&(old.id.clone(), ordinal))
                        .map(|digest| digest.to_hex());
                    if confirmed_authorization.is_some()
                        || authorization_sha256.is_some()
                            && prefix.captures.iter().any(|((connection, _), (grant, _))| {
                                connection == &old.id && *grant == ordinal
                            })
                    {
                        ensure!(
                            confirmed_authorization == authorization_sha256,
                            "retained capture grant authorization differs from the confirmed checkpoint"
                        );
                    }
                    let confirmed_start = prefix.grant_starts[&old.id].get(ordinal).copied();
                    let clock = grants::verify_checkpoint_start(
                        root,
                        &old.id,
                        &profiles,
                        &descriptor,
                        Some(ordinal),
                        confirmed_start,
                        authorization_sha256.as_deref(),
                    )?;
                    ensure!(
                        grant_starts
                            .last()
                            .is_some_and(|prior| prior.monotonic <= clock.monotonic),
                        "checkpoint capture grant start clock regressed"
                    );
                    grant_starts.push(clock);
                }
                let configs = profiles
                    .iter()
                    .enumerate()
                    .map(|(index, profile)| {
                        let bytes = read_bounded(
                            &root.join(format!("station-profile-{index}.toml")),
                            MAX_CONFIGURATION_BYTES,
                        )?;
                        ensure!(
                            hash(&bytes) == profile.sha256,
                            "retained predecessor successor profile differs"
                        );
                        Ok(ValidatedConfig::from_regional_station_profile(
                            &bytes, context,
                        )?)
                    })
                    .collect::<Result<Vec<_>>>()?;
                let successor =
                    ValidatedSeedLinkProvider::multiplexed_development(&configs, previous.format)?;
                capture_grants::verify_successor_registration(
                    &pooled,
                    original,
                    &successor,
                    &configs[0],
                )?;
                let run = configs[0]
                    .development_capture()
                    .context("predecessor successor profile")?
                    .run_directory();
                ensure!(
                    root == run,
                    "predecessor successor capture root differs from original profile"
                );
                if let Some(deferred) = &registration.deferred {
                    deferred.verify(&configs[0])?;
                }
                successor_configs.push(configs);
                verified();
            }
        }
        let mut standby_ingress = if standbys
            .values()
            .any(|standby| standby.connection == old.id)
        {
            let pooled = ValidatedSeedLinkProvider::multiplexed_development(
                &original_profiles,
                previous.format,
            )?;
            Some(SeedLinkIngressConnection::new(
                pooled.provider_id().clone(),
                pooled.endpoint_id().clone(),
                pooled.session().clone(),
            )?)
        } else {
            None
        };
        let legacy_summary = connection_results
            .map(|connections| {
                connections
                    .iter()
                    .find(|summary| summary["connection"] == old.id)
                    .context("missing predecessor connection result")
            })
            .transpose()?;
        let provider = original
            .provider()
            .seedlink()
            .context("predecessor provider")?;
        for (ordinal, original) in std::iter::once(original)
            .chain(successor_configs.iter().map(|configs| &configs[0]))
            .enumerate()
        {
            let mut grant = owned_grants.as_mut().map(|grants| &mut grants[ordinal]);
            let summary = grant.as_ref().map(|grant| grant.summary).or(legacy_summary);
            ensure!(
                summary.is_none_or(|summary| summary.get("failure") == Some(&Value::Null)
                    && summary["unresolved_complete_frames"] == 0),
                "predecessor connection finalization incomplete"
            );
            let maximum = usize::try_from(
                original
                    .capture_run_policy()
                    .context("predecessor finite policy")?
                    .max_records(),
            )?;
            let storage = super::raw_epochs::open_recorded_with_progress(
                original.capture_directory(),
                verified,
            )?;
            let captures = verify_capture_directory_bounded_with_progress(
                storage.as_ref(),
                maximum,
                verified,
            )?;
            ensure!(
                summary.is_none_or(|summary| summary["read_back_verified_records"].as_u64()
                    == Some(captures.len() as u64)),
                "predecessor raw count differs"
            );
            verified_records += captures.len();
            for capture in &captures {
                verified();
                if let Some(grant) = &mut grant {
                    grant.verify_capture(capture)?;
                }
                ensure!(
                    capture.record().metadata().identity().provider() == provider.provider_id()
                        && capture.record().metadata().identity().endpoint()
                            == provider.endpoint_id(),
                    "predecessor raw delivery identity differs"
                );
                if let Some(start) = grant_starts.get(ordinal) {
                    let arrival = capture.record().metadata().arrival_monotonic();
                    ensure!(
                        arrival >= start.monotonic
                            && grant_starts
                                .get(ordinal + 1)
                                .is_none_or(|next| arrival <= next.monotonic),
                        "checkpoint capture receipt falls outside its grant clocks"
                    );
                }
                let confirmed = if prefix.is_some() {
                    if let Some((owner, reference)) = confirmed_captures
                        .remove(&(old.id.clone(), capture.receipt().record_id.clone()))
                    {
                        ensure!(
                            owner == ordinal
                                && reference == CaptureReceiptReference::from(capture.receipt()),
                            "checkpoint confirmed receipt differs from its raw capture grant"
                        );
                        true
                    } else {
                        unknown_tail_records += 1;
                        false
                    }
                } else {
                    true
                };
                if confirmed && let Some(ingress) = &mut standby_ingress {
                    for (key, standby) in &mut standbys {
                        if standby.connection == old.id {
                            standby.consider(
                                key,
                                original.capture_directory(),
                                capture,
                                &snapshot_refs,
                                ingress,
                            );
                        }
                    }
                }
                // Unrouted or previously refused input remains verified raw evidence;
                // it cannot witness any native closed frontier.
                if direct_witnesses.is_some() {
                    continue;
                }
                let Ok(record) = normalize_verified_seedlink_capture(
                    capture,
                    SeedLinkProtocol::V4,
                    &snapshot_refs,
                ) else {
                    continue;
                };
                let group = ComponentGroupKey::for_record(&record)?;
                if prefix.is_some() {
                    if owns(
                        &SeedLinkStationKey::new(group.network(), group.station())?,
                        &old.id,
                    ) {
                        retain_unknown(
                            &mut unknown_tail,
                            UnknownTailFloor::for_record(
                                &record,
                                RawCaptureWitness {
                                    raw_directory: original.capture_directory().to_path_buf(),
                                    capture: capture.receipt().into(),
                                },
                            )?,
                        )?;
                    }
                    if !confirmed {
                        continue;
                    }
                }
                let encoded = serde_json::to_string(&serde_json::to_value(&group)?)?;
                if let Some((key, requested)) = wanted.get(&encoded) {
                    ensure!(
                        owns(key, &old.id),
                        "predecessor frontier belongs to a nonselected provider connection"
                    );
                    let frontier = ComponentGroupRetirement {
                        group,
                        finalized_through: WindowIndex::from_index(requested.finalized_through),
                        finalized_through_start_utc: requested.finalized_through_start_utc,
                    };
                    if frontier.is_covered_by(&record)? {
                        witnesses.push(ClosedProgressWitness {
                            frontier: requested.clone(),
                            raw_directory: original.capture_directory().to_path_buf(),
                            capture: capture.receipt().into(),
                        });
                        stations
                            .get_mut(key)
                            .context("predecessor station owner")?
                            .push(frontier);
                        wanted.remove(&encoded);
                    }
                }
            }
        }
        for (key, standby) in &mut standbys {
            if standby.connection != old.id {
                continue;
            }
            let ingress = standby_ingress
                .as_mut()
                .context("predecessor standby connection")?;
            for witness in &inherited_standbys {
                if standby.selection.as_ref().is_some_and(|selection| {
                    selection.channels.iter().any(|pin| {
                        pin.capture_record_id == witness.capture.record_id
                            && pin.capture_manifest_sha256 == witness.capture.manifest_sha256
                    })
                }) {
                    let Ok(capture) =
                        raw.verify(&witness.raw_directory, &witness.capture, verified)
                    else {
                        continue;
                    };
                    let identity = capture.record().metadata().identity();
                    if identity.provider() == provider.provider_id()
                        && identity.endpoint() == provider.endpoint_id()
                    {
                        standby.consider(
                            key,
                            &witness.raw_directory,
                            &capture,
                            &snapshot_refs,
                            ingress,
                        );
                    }
                }
            }
            standby.complete(
                ingress
                    .session()
                    .subscriptions()
                    .iter()
                    .find(|subscription| subscription.key() == key)
                    .map(|subscription| subscription.selectors().len()),
            );
        }
        for witness in &inherited {
            let encoded = serde_json::to_string(&witness.frontier.group)?;
            if let Some((key, requested)) = wanted.get(&encoded)
                && owns(key, &old.id)
                && requested == &witness.frontier
                && requested.group["waveform_provider"] == provider.provider_id().as_str()
                && requested.group["waveform_endpoint"] == provider.endpoint_id().as_str()
            {
                let frontier = witness.verify(&mut raw, &snapshot_refs, verified)?;
                ensure!(
                    frontier.group.waveform_provider() == provider.provider_id()
                        && frontier.group.waveform_endpoint() == provider.endpoint_id(),
                    "inherited frontier delivery identity differs"
                );
                stations
                    .get_mut(key)
                    .context("inherited frontier station")?
                    .push(frontier);
                witnesses.push(witness.clone());
                wanted.remove(&encoded);
            }
        }
        for (index, witness) in unknown_witnesses.iter().enumerate() {
            let capture = raw.verify(&witness.raw_directory, &witness.capture, verified)?;
            let record = normalize_verified_seedlink_capture(
                &capture,
                SeedLinkProtocol::V4,
                &snapshot_refs,
            )?;
            let group = ComponentGroupKey::for_record(&record)?;
            if group.waveform_provider() == provider.provider_id()
                && group.waveform_endpoint() == provider.endpoint_id()
            {
                ensure!(
                    owns(
                        &SeedLinkStationKey::new(group.network(), group.station())?,
                        &old.id
                    ),
                    "unknown-tail witness station or connection differs"
                );
                retain_unknown(
                    &mut unknown_tail,
                    UnknownTailFloor::for_record(&record, witness.clone())?,
                )?;
                matched_unknown_witnesses.insert(index);
            }
        }
        if let Some(direct) = &direct_witnesses {
            let selected: Vec<_> = wanted
                .iter()
                .filter(|(_, (key, frontier))| {
                    owns(key, &old.id)
                        && frontier.group["waveform_provider"] == provider.provider_id().as_str()
                        && frontier.group["waveform_endpoint"] == provider.endpoint_id().as_str()
                })
                .map(|(group, (key, _))| (group.clone(), key.clone()))
                .collect();
            for (group, key) in selected {
                let witness = direct
                    .get(&group)
                    .context("missing predecessor frontier witness")?;
                let frontier = witness.verify(&mut raw, &snapshot_refs, verified)?;
                // The normalized full group retains waveform and metadata delivery
                // identity. It must belong to the selected current connection.
                ensure!(
                    frontier.group.waveform_provider() == provider.provider_id()
                        && frontier.group.waveform_endpoint() == provider.endpoint_id(),
                    "predecessor frontier witness delivery identity differs"
                );
                stations
                    .get_mut(&key)
                    .context("predecessor witness station owner")?
                    .push(frontier);
                witnesses.push(witness.clone());
                wanted.remove(&group);
            }
        }
    }
    ensure!(
        wanted.is_empty(),
        "predecessor closed progress has no verified raw-coverage witness"
    );
    ensure!(
        matched_unknown_witnesses.len() == unknown_witnesses.len(),
        "unknown-tail witness has no selected provider owner"
    );
    ensure!(
        confirmed_captures.is_empty(),
        "checkpoint confirmed raw capture is missing"
    );
    for progress in stations.values() {
        let mut preflight =
            DevelopmentStationProcessor::new_with_working_retirement(producer.clone())?;
        preflight.restore_closed_progress(progress)?;
    }
    let frontier_count: usize = stations.values().map(Vec::len).sum();
    unknown_tail.retain_mut(|floor| {
        let closed = stations
            .values()
            .flatten()
            .filter(|progress| progress.group.same_delivery_instrument(&floor.group))
            .filter_map(|progress| {
                progress
                    .finalized_through_start_utc
                    .unix_nanos()
                    .checked_add(1_000_000_000)
            })
            .max();
        floor.confirmed_before_utc =
            closed.and_then(|nanos| UtcTimestamp::from_unix_nanos(nanos).ok());
        closed.is_none_or(|closed| floor.sample_end_utc.unix_nanos() > closed)
    });
    ensure!(
        allow_checkpoint || unknown_tail.is_empty(),
        "unknown-tail predecessor requires explicit regional checkpoint mode"
    );
    Ok(RestoredProgress {
        stations,
        standbys,
        witnesses,
        provenance: json!({"result":input.result,"result_sha256":input.sha256,"verified_raw_records":verified_records,"restored_frontiers":frontier_count,"mode":if interrupted {"cold_confirmed_checkpoint"} else {"cold_finalized_predecessor"},"raw_records_outside_confirmed_prefix":unknown_tail_records,"unknown_tail_instruments":unknown_tail.len(),"signal_history_restored":false,"old_monotonic_clock_restored":false,"provider_resume_restored":false,"pending_refinements_recovered":false,"crash_tail_recovered":false,"qualification":"pinned producer-reported progress with verified original configuration, metadata and raw coverage; interrupted unknown input is conservatively withheld, never declared finalized; no replay certification or continuous/latency qualification"}),
        unknown_tail,
        owner,
    })
}

/// Retain only a direct proof for each current frontier. Old proofs are reused
/// only for unchanged progress; advancing progress needs a current raw witness.
pub(super) fn retain_witnesses(
    station_results: &[Value],
    sources: &[CaptureSource],
    snapshots: &[AdmittedStationXmlSnapshot],
    inherited: &[ClosedProgressWitness],
    verified: &dyn Fn(),
) -> Result<Vec<ClosedProgressWitness>> {
    let snapshot_refs: Vec<_> = snapshots.iter().collect();
    let mut raw = RawStores::default();
    let mut wanted = BTreeMap::new();
    for station in station_results {
        let selected = station["selected_connection"]
            .as_str()
            .context("frontier owner")?;
        let sole_owner = (station.get("checkpoint_standby_selection").is_none()
            && station.get("standby_recovery").is_none())
        .then(|| selected.to_owned());
        let frontiers = station["runtime"]["working_state"]["closed_progress"]
            .as_array()
            .context("finalized native progress")?;
        ensure!(
            frontiers.len() <= 32,
            "finalized native frontier bound exceeded"
        );
        for frontier in frontiers {
            let frontier: FrontierInput = serde_json::from_value(frontier.clone())?;
            let encoded = serde_json::to_string(&frontier.group)?;
            ensure!(
                wanted
                    .insert(encoded, (sole_owner.clone(), frontier))
                    .is_none(),
                "duplicate finalized native frontier"
            );
        }
    }
    let mut witnesses = Vec::new();
    for witness in inherited {
        let encoded = serde_json::to_string(&witness.frontier.group)?;
        if wanted
            .get(&encoded)
            .is_some_and(|(_, frontier)| frontier == &witness.frontier)
        {
            witness.verify(&mut raw, &snapshot_refs, verified)?;
            wanted.remove(&encoded);
            witnesses.push(witness.clone());
        }
    }
    for source in sources {
        if !wanted
            .values()
            .any(|(selected, _)| selected.as_ref().is_none_or(|id| id == &source.connection))
        {
            continue;
        }
        let storage =
            super::raw_epochs::open_recorded_with_progress(&source.raw_directory, verified)?;
        for capture in verify_capture_directory_bounded_with_progress(
            storage.as_ref(),
            source.maximum,
            verified,
        )? {
            let normalized =
                normalize_verified_seedlink_capture(&capture, SeedLinkProtocol::V4, &snapshot_refs);
            verified();
            let Ok(record) = normalized else {
                continue;
            };
            let group = serde_json::to_string(&serde_json::to_value(
                ComponentGroupKey::for_record(&record)?,
            )?)?;
            if let Some((selected, frontier)) = wanted.get(&group)
                && selected.as_ref().is_none_or(|id| id == &source.connection)
                && prove_coverage(frontier, &capture, &snapshot_refs)?.is_some()
            {
                witnesses.push(ClosedProgressWitness {
                    frontier: frontier.clone(),
                    raw_directory: source.raw_directory.clone(),
                    capture: capture.receipt().into(),
                });
                wanted.remove(&group);
            }
        }
    }
    ensure!(
        wanted.is_empty(),
        "finalized native progress has no verified raw-coverage witness"
    );
    witnesses.sort_by(|left, right| left.capture.record_id.cmp(&right.capture.record_id));
    Ok(witnesses)
}

pub(super) fn retain_unknown_witnesses(
    floors: &[UnknownTailFloor],
    witnesses: &[ClosedProgressWitness],
    snapshots: &[AdmittedStationXmlSnapshot],
    verified: &dyn Fn(),
) -> Result<Vec<RawCaptureWitness>> {
    if floors.is_empty() {
        return Ok(Vec::new());
    }
    let snapshot_refs: Vec<_> = snapshots.iter().collect();
    let mut raw = RawStores::default();
    let progress = witnesses
        .iter()
        .map(|witness| witness.verify(&mut raw, &snapshot_refs, verified))
        .collect::<Result<Vec<_>>>()?;
    Ok(floors
        .iter()
        .filter(|floor| {
            !progress.iter().any(|closed| {
                closed.group.same_delivery_instrument(&floor.group)
                    && closed
                        .finalized_through_start_utc
                        .unix_nanos()
                        .checked_add(1_000_000_000)
                        .is_some_and(|end| end >= floor.sample_end_utc.unix_nanos())
            })
        })
        .map(|floor| floor.witness.clone())
        .collect())
}
