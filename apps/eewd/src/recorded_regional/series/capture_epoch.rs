//! Admit original, closed raw capture epochs before advancing a recorded host.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use eew_capture::{CaptureStorage, FilesystemCaptureStorage, verify_manifest_file};
use eew_domain::{MonotonicTimestamp, TransportSessionId};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{MAX_DESCRIPTOR_BYTES, RecordedRegionalConfig, hash, read_bounded};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pin {
    start_sha256: String,
    result_sha256: String,
}

pub(super) struct Epoch {
    session: TransportSessionId,
    last_arrival: MonotonicTimestamp,
    start_sha256: String,
    result_sha256: String,
}

pub(super) fn verify(
    config: &RecordedRegionalConfig,
    storages: &BTreeMap<String, FilesystemCaptureStorage>,
    pins: &BTreeMap<String, Pin>,
    previous: &mut BTreeMap<String, Epoch>,
) -> Result<(Vec<Value>, BTreeSet<String>)> {
    let delivered: BTreeSet<_> = config
        .deliveries
        .iter()
        .map(|row| &row.connection)
        .collect();
    ensure!(
        delivered.iter().copied().eq(pins.keys()),
        "closed capture epoch pins must match the delivered connections"
    );
    let mut rows = Vec::with_capacity(pins.len());
    let mut changed = BTreeSet::new();
    for connection in config
        .connections
        .iter()
        .filter(|conn| pins.contains_key(&conn.id))
    {
        let pin = &pins[&connection.id];
        let raw = &connection.capture_directory;
        ensure!(
            raw.is_absolute() && raw.file_name().is_some_and(|name| name == "raw"),
            "closed capture epoch requires an absolute original raw directory"
        );
        let root = raw.parent().context("missing original capture root")?;
        let start_bytes = read_bounded(&root.join("start.json"), MAX_DESCRIPTOR_BYTES)?;
        let result_bytes =
            read_bounded(&root.join("connection-result.json"), MAX_DESCRIPTOR_BYTES)?;
        ensure!(
            hash(&start_bytes) == pin.start_sha256 && hash(&result_bytes) == pin.result_sha256,
            "original capture epoch start or result SHA-256 differs"
        );
        let start: Value = serde_json::from_slice(&start_bytes)?;
        let result: Value = serde_json::from_slice(&result_bytes)?;
        let profiles = start["original_profile_sha256"]
            .as_array()
            .context("missing original station profiles")?;
        let deliveries: Vec<_> = config
            .deliveries
            .iter()
            .filter(|row| row.connection == connection.id)
            .collect();
        let subscriptions: Vec<_> = connection
            .subscriptions
            .iter()
            .map(|entry| {
                json!({"station":format!("{}_{}", entry.network, entry.station),
                       "selectors":entry.selectors})
            })
            .collect();
        ensure!(
            (1..=super::super::MAX_REGIONAL_STATIONS).contains(&profiles.len())
                && start["connection"] == connection.id
                && start["provider_id"] == connection.provider_id
                && start["execution_mode"] == "development_regional_provider"
                && start["warning_capability"] == false
                && start["subscriptions"] == json!(subscriptions)
                && result["connection"] == connection.id
                && result.get("failure").is_some_and(Value::is_null)
                && result["unresolved_complete_frames"] == 0
                && result["original_profiles"] == profiles.len()
                && result["read_back_verified_records"] == deliveries.len()
                && result["observations"]["captured_frames"] == deliveries.len()
                && result["acquisition"]["captured_frames"] == deliveries.len()
                && result["acquisition"]["warning_capability"] == false,
            "closed capture epoch identity or read-back accounting differs"
        );
        let descriptor = read_bounded(&root.join("regional-config.json"), MAX_DESCRIPTOR_BYTES)?;
        ensure!(
            start["descriptor_sha256"] == hash(&descriptor),
            "original capture descriptor SHA-256 differs"
        );
        for (index, expected) in profiles.iter().enumerate() {
            let profile = read_bounded(
                &root.join(format!("station-profile-{index}.toml")),
                MAX_DESCRIPTOR_BYTES,
            )?;
            ensure!(
                *expected == hash(&profile),
                "original station profile SHA-256 differs"
            );
        }
        let endpoint = start["endpoint_id"]
            .as_str()
            .context("missing original capture endpoint")?;
        let storage = &storages[&connection.id];
        let mut objects = BTreeSet::new();
        let mut session = None;
        let mut first = None;
        let mut last = None;
        for delivery in &deliveries {
            let verified = verify_manifest_file(storage, &delivery.manifest_file)?;
            let receipt = verified.receipt();
            let raw = verified.record().metadata();
            let identity = raw.identity();
            ensure!(
                receipt.manifest_sha256 == delivery.manifest_sha256
                    && identity.provider().as_str() == connection.provider_id
                    && identity.endpoint().as_str() == endpoint
                    && objects.insert(receipt.manifest_file.clone()),
                "closed capture epoch receipt or transport identity differs"
            );
            objects.insert(receipt.chunk_file.clone());
            ensure!(
                session
                    .as_ref()
                    .is_none_or(|known| known == identity.session())
                    && last.is_none_or(|arrival| arrival <= raw.arrival_monotonic()),
                "closed capture epoch requires one original transport session in arrival order"
            );
            session.get_or_insert_with(|| identity.session().clone());
            first.get_or_insert(raw.arrival_monotonic());
            last = Some(raw.arrival_monotonic());
        }
        ensure!(
            storage
                .list_file_names()?
                .into_iter()
                .collect::<BTreeSet<_>>()
                == objects,
            "closed capture epoch has omitted or unexpected raw objects"
        );
        let session = session.context("missing closed transport session")?;
        let last_arrival = last.context("missing closed arrival clock")?;
        let prior = previous.get(&connection.id);
        let session_changed = prior.is_some_and(|old| old.session != session);
        if session_changed {
            changed.insert(connection.id.clone());
        } else if let Some(old) = prior {
            ensure!(
                (old.start_sha256 != pin.start_sha256 || old.result_sha256 != pin.result_sha256)
                    && first.is_some_and(|arrival| arrival >= old.last_arrival),
                "closed capture epoch repeats or regresses within the original transport session"
            );
        }
        rows.push(json!({
            "record_type":"capture_epoch", "connection":connection.id, "provider_id":connection.provider_id,
            "endpoint_id":endpoint, "original_session":session, "start_sha256":pin.start_sha256,
            "result_sha256":pin.result_sha256, "records_verified":deliveries.len(),
            "prior_session":prior.map(|old| &old.session), "prior_start_sha256":prior.map(|old| &old.start_sha256),
            "prior_result_sha256":prior.map(|old| &old.result_sha256),
            "session_changed":session_changed, "warning_capability":false,
        }));
        previous.insert(
            connection.id.clone(),
            Epoch {
                session,
                last_arrival,
                start_sha256: pin.start_sha256.clone(),
                result_sha256: pin.result_sha256.clone(),
            },
        );
    }
    Ok((rows, changed))
}
