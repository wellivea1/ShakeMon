//! Cold initialization from an explicitly pinned, finalized development result.
//! Raw coverage witnesses do not replay or certify the predecessor's science.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result, ensure};
use eew_backend::live_station::DevelopmentStationProcessor;
use eew_capture::{FilesystemCaptureStorage, verify_capture_directory_bounded};
use eew_core::{
    ComponentGroupKey, ComponentGroupRetirement, ConfigValidationContext, ValidatedConfig,
    WindowIndex, normalize_verified_seedlink_capture,
};
use eew_domain::UtcTimestamp;
use eew_ingest::{SeedLinkProtocol, SeedLinkStationKey};
use eew_protocol::ProducerIdentity;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    MAX_CONFIGURATION_BYTES, MAX_DESCRIPTOR_BYTES, RegionalConfig, hash, load_snapshots,
    read_bounded, validate_shape,
};

pub struct PredecessorInput {
    pub result: PathBuf,
    pub sha256: String,
}

pub(super) struct RestoredProgress {
    pub stations: BTreeMap<SeedLinkStationKey, Vec<ComponentGroupRetirement>>,
    pub provenance: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FrontierInput {
    group: Value,
    finalized_through: i64,
    finalized_through_start_utc: UtcTimestamp,
}

pub(super) fn load(
    input: &PredecessorInput,
    current: &RegionalConfig,
    context: &ConfigValidationContext,
    producer: &ProducerIdentity,
) -> Result<RestoredProgress> {
    ensure!(
        input.result.is_absolute(),
        "predecessor result must be absolute"
    );
    eew_protocol::Sha256Hex::parse(&input.sha256).map_err(anyhow::Error::msg)?;
    let bytes = read_bounded(&input.result, MAX_DESCRIPTOR_BYTES)?;
    ensure!(
        hash(&bytes) == input.sha256,
        "predecessor result SHA-256 mismatch"
    );
    let result: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        matches!(
            result["schema_version"].as_str(),
            Some("eew.development-regional.result/2" | "eew.development-regional.result/3")
        ),
        "predecessor requires a native working-state result"
    );
    ensure!(
        result["status"] == "stopped" && result.get("authority_failure") == Some(&Value::Null),
        "predecessor did not stop with known authority"
    );
    ensure!(
        result["journal"].get("failure") == Some(&Value::Null),
        "predecessor journal was not finalized"
    );
    let primary = input.result.parent().context("predecessor result parent")?;
    let descriptor = read_bounded(&primary.join("regional-config.json"), MAX_DESCRIPTOR_BYTES)?;
    ensure!(
        result["descriptor_sha256"] == hash(&descriptor),
        "predecessor descriptor SHA-256 mismatch"
    );
    let mut previous: RegionalConfig = serde_json::from_slice(&descriptor)?;
    validate_shape(&previous)?;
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
    let snapshot_refs: Vec<_> = snapshots.iter().collect();
    let expected = DevelopmentStationProcessor::new_with_working_retirement(producer.clone())?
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
    for station in station_results {
        let key = SeedLinkStationKey::new(
            station["network"].as_str().context("predecessor network")?,
            station["station"].as_str().context("predecessor station")?,
        )?;
        let selected = assignments
            .get(&key)
            .context("unknown predecessor station")?;
        ensure!(
            station["selected_connection"] == *selected
                && station["runtime"]["selected_connection"] == *selected,
            "predecessor selected connection differs"
        );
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
    let connection_results = result["connections"]
        .as_array()
        .context("predecessor connection results")?;
    ensure!(
        connection_results.len() == previous.connections.len(),
        "predecessor connection result count differs"
    );
    let mut verified_records = 0_usize;
    for (connection_index, old) in previous.connections.iter().enumerate() {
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
        let mut original_config = None;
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
            let old_config = ValidatedConfig::from_toml_bytes(&old_bytes, context)?;
            let new_config = ValidatedConfig::from_toml_bytes(&new_bytes, context)?;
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
            if original_config.is_none() {
                original_config = Some(old_config);
            }
        }
        let original = original_config.context("predecessor has no profiles")?;
        let summary = connection_results
            .iter()
            .find(|summary| summary["connection"] == old.id)
            .context("missing predecessor connection result")?;
        ensure!(
            summary.get("failure") == Some(&Value::Null)
                && summary["unresolved_complete_frames"] == 0,
            "predecessor connection finalization incomplete"
        );
        let maximum = usize::try_from(
            original
                .capture_run_policy()
                .context("predecessor finite policy")?
                .max_records(),
        )?;
        let storage = FilesystemCaptureStorage::open_existing(original.capture_directory())?;
        let captures = verify_capture_directory_bounded(&storage, maximum)?;
        ensure!(
            summary["read_back_verified_records"].as_u64() == Some(u64::try_from(captures.len())?),
            "predecessor raw count differs"
        );
        verified_records += captures.len();
        let provider = original
            .provider()
            .seedlink()
            .context("predecessor provider")?;
        for capture in captures {
            ensure!(
                capture.record().metadata().identity().provider() == provider.provider_id()
                    && capture.record().metadata().identity().endpoint() == provider.endpoint_id(),
                "predecessor raw delivery identity differs"
            );
            // Unrouted or previously refused input remains verified raw evidence;
            // it cannot witness any native closed frontier.
            let Ok(record) =
                normalize_verified_seedlink_capture(&capture, SeedLinkProtocol::V4, &snapshot_refs)
            else {
                continue;
            };
            let group = ComponentGroupKey::for_record(&record)?;
            let encoded = serde_json::to_string(&serde_json::to_value(&group)?)?;
            if let Some((key, requested)) = wanted.get(&encoded) {
                ensure!(
                    assignments.get(key) == Some(&old.id),
                    "predecessor frontier belongs to a nonselected provider connection"
                );
                let frontier = ComponentGroupRetirement {
                    group,
                    finalized_through: WindowIndex::from_index(requested.finalized_through),
                    finalized_through_start_utc: requested.finalized_through_start_utc,
                };
                if frontier.is_covered_by(&record)? {
                    stations
                        .get_mut(key)
                        .context("predecessor station owner")?
                        .push(frontier);
                    wanted.remove(&encoded);
                }
            }
        }
    }
    ensure!(
        wanted.is_empty(),
        "predecessor closed progress has no verified raw-coverage witness"
    );
    for progress in stations.values() {
        let mut preflight =
            DevelopmentStationProcessor::new_with_working_retirement(producer.clone())?;
        preflight.restore_closed_progress(progress)?;
    }
    let frontier_count: usize = stations.values().map(Vec::len).sum();
    Ok(RestoredProgress {
        stations,
        provenance: json!({"result":input.result,"result_sha256":input.sha256,"verified_raw_records":verified_records,"restored_frontiers":frontier_count,"mode":"cold_finalized_predecessor","signal_history_restored":false,"old_monotonic_clock_restored":false,"provider_resume_restored":false,"pending_refinements_recovered":false,"crash_tail_recovered":false,"qualification":"pinned producer-reported finalized progress with verified original configuration, metadata and raw coverage; no replay certification or continuous/latency qualification"}),
    })
}
