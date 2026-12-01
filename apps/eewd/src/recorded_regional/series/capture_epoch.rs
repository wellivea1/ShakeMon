//! Admit original, closed raw capture epochs before advancing a recorded host.

use std::collections::{BTreeMap, BTreeSet};

use crate::recorded_regional::{Protocol, reset_order::VerifiedOrder};
use anyhow::{Context, Result, ensure};
use eew_capture::{CaptureStorage, verify_manifest_file};
use eew_core::ClockReading;
use eew_domain::{MonotonicTimestamp, TransportSessionId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    MAX_DESCRIPTOR_BYTES, RecordedRegionalConfig, hash, loss_journal::OriginalLossJournal,
    read_bounded,
};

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
    ended: bool,
}

#[derive(Default)]
pub(super) struct VerifiedEpochs {
    pub(super) rows: Vec<Value>,
    pub(super) changed: BTreeSet<String>,
    pub(super) session_boundaries: BTreeMap<usize, Vec<SessionBoundary>>,
    pub(super) capture_order: BTreeMap<usize, VerifiedOrder>,
}

#[derive(Serialize)]
pub(super) struct SessionBoundary {
    #[serde(skip)]
    pub(super) connection: String,
    #[serde(skip)]
    pub(super) original_observation: Option<(ClockReading, u64)>,
    prior_session: TransportSessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) original_session: Option<TransportSessionId>,
    prior_receipt_monotonic: MonotonicTimestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_receipt_monotonic: Option<MonotonicTimestamp>,
}

pub(super) fn verify(
    config: &RecordedRegionalConfig,
    storages: &BTreeMap<String, Box<dyn CaptureStorage>>,
    pins: &BTreeMap<String, Pin>,
    previous: &mut BTreeMap<String, Epoch>,
    journal: Option<&OriginalLossJournal>,
) -> Result<VerifiedEpochs> {
    let delivered: BTreeSet<_> = config
        .deliveries
        .iter()
        .map(|row| &row.connection)
        .collect();
    ensure!(
        delivered.iter().copied().eq(pins.keys()),
        "closed capture epoch pins must match the delivered connections"
    );
    let mut verified_epochs = VerifiedEpochs::default();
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
        if let Some(journal) = journal {
            journal.verify_connection(&start, &result)?;
        }
        let profiles = start["original_profile_sha256"]
            .as_array()
            .context("missing original station profiles")?;
        let deliveries: Vec<_> = config
            .deliveries
            .iter()
            .enumerate()
            .filter(|(_, row)| row.connection == connection.id)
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
        let ingress = (journal.is_some() && matches!(connection.protocol, Protocol::V4))
            .then(|| connection.ingress())
            .transpose()?;
        let mut last_capture_line = None;
        let mut objects = BTreeSet::new();
        let mut sessions = BTreeSet::new();
        let mut first = None;
        let mut last: Option<(TransportSessionId, MonotonicTimestamp)> = None;
        for &(index, delivery) in &deliveries {
            let verified = verify_manifest_file(storage.as_ref(), &delivery.manifest_file)?;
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
            let session = identity.session();
            let arrival = raw.arrival_monotonic();
            if journal.is_some() {
                ensure!(
                    delivery.processing_clock.monotonic == arrival
                        && delivery.processing_clock.utc == raw.arrival_utc(),
                    "loss journal replay requires the original receipt reading for every delivery"
                );
            }
            if let (Some(journal), Some(ingress)) = (journal, &ingress)
                && let Some((line, event)) =
                    journal.capture(&connection.id, &receipt.manifest_sha256)
            {
                ensure!(
                    last_capture_line.is_none_or(|last| line > last),
                    "recorded deliveries regress in original captured journal order"
                );
                last_capture_line = Some(line);
                verified_epochs.capture_order.insert(
                    index,
                    VerifiedOrder::bind(
                        journal.original_run().result_sha256,
                        line,
                        event,
                        &verified,
                        ingress.session(),
                    )?,
                );
            }
            if let Some((prior, previous_arrival)) = &last {
                ensure!(
                    *previous_arrival <= arrival,
                    "closed capture receipts regress in original arrival order"
                );
                if prior != session {
                    ensure!(
                        *previous_arrival < arrival && sessions.insert(session.clone()),
                        "closed capture transport session repeats or has an ambiguous boundary"
                    );
                    let original_observation = journal
                        .map(|journal| {
                            journal.loss(&connection.id, prior.as_str()).context(
                                "missing original loss observation for the verified reconnect",
                            )
                        })
                        .transpose()?;
                    let apply_at = if let Some((observed, _)) = original_observation {
                        ensure!(
                            *previous_arrival < observed.monotonic && observed.monotonic <= arrival,
                            "original loss observation is outside its verified receipt boundary"
                        );
                        config.deliveries.partition_point(|delivery| {
                            delivery.processing_clock.monotonic < observed.monotonic
                        })
                    } else {
                        index
                    };
                    verified_epochs
                        .session_boundaries
                        .entry(apply_at)
                        .or_default()
                        .push(SessionBoundary {
                            connection: connection.id.clone(),
                            original_observation,
                            prior_session: prior.clone(),
                            original_session: Some(session.clone()),
                            prior_receipt_monotonic: *previous_arrival,
                            next_receipt_monotonic: Some(arrival),
                        });
                }
            } else {
                sessions.insert(session.clone());
                first = Some((session.clone(), arrival));
            }
            last = Some((session.clone(), arrival));
        }
        ensure!(
            storage
                .list_file_names()?
                .into_iter()
                .collect::<BTreeSet<_>>()
                == objects,
            "closed capture epoch has omitted or unexpected raw objects"
        );
        let (session, first_arrival) = first.context("missing closed transport session")?;
        let (last_session, last_arrival) = last.context("missing closed arrival clock")?;
        let terminal_loss =
            journal.and_then(|journal| journal.loss(&connection.id, last_session.as_str()));
        if let Some((observed, _)) = terminal_loss {
            ensure!(
                last_arrival < observed.monotonic,
                "original terminal loss does not follow the last verified receipt"
            );
            let apply_at = config.deliveries.partition_point(|delivery| {
                delivery.processing_clock.monotonic < observed.monotonic
            });
            verified_epochs
                .session_boundaries
                .entry(apply_at)
                .or_default()
                .push(SessionBoundary {
                    connection: connection.id.clone(),
                    original_observation: terminal_loss,
                    prior_session: last_session.clone(),
                    original_session: None,
                    prior_receipt_monotonic: last_arrival,
                    next_receipt_monotonic: None,
                });
        }
        if sessions.len() > 1 {
            let session_count = u64::try_from(sessions.len())?;
            ensure!(
                result["observations"]["connection_attempts"]
                    .as_u64()
                    .is_some_and(|count| count >= session_count)
                    && result["observations"]["transport_failures"]
                        .as_u64()
                        .is_some_and(|count| count >= session_count - 1)
                    && result["acquisition"]["reconnects_scheduled"]
                        .as_u64()
                        .is_some_and(|count| count >= session_count - 1),
                "closed capture transport sessions exceed the pinned reconnect accounting"
            );
        }
        let prior = previous.get(&connection.id);
        let session_changed = prior.is_some_and(|old| old.session != session);
        if session_changed {
            if prior.is_some_and(|old| !old.ended) {
                verified_epochs.changed.insert(connection.id.clone());
            }
        } else if let Some(old) = prior {
            ensure!(
                !old.ended
                    && (old.start_sha256 != pin.start_sha256
                        || old.result_sha256 != pin.result_sha256)
                    && first_arrival >= old.last_arrival,
                "closed capture epoch repeats or regresses within the original transport session"
            );
        }
        let mut row = json!({
            "record_type":"capture_epoch", "connection":connection.id, "provider_id":connection.provider_id,
            "endpoint_id":endpoint, "original_session":session, "start_sha256":pin.start_sha256,
            "result_sha256":pin.result_sha256, "records_verified":deliveries.len(),
            "prior_session":prior.map(|old| &old.session), "prior_start_sha256":prior.map(|old| &old.start_sha256),
            "prior_result_sha256":prior.map(|old| &old.result_sha256),
            "session_changed":session_changed, "warning_capability":false,
        });
        if sessions.len() > 1 {
            row["last_original_session"] = json!(last_session);
            row["original_session_count"] = json!(sessions.len());
        }
        verified_epochs.rows.push(row);
        previous.insert(
            connection.id.clone(),
            Epoch {
                session: last_session,
                last_arrival,
                start_sha256: pin.start_sha256.clone(),
                result_sha256: pin.result_sha256.clone(),
                ended: terminal_loss.is_some(),
            },
        );
    }
    for boundaries in verified_epochs.session_boundaries.values_mut() {
        boundaries.sort_by_key(|boundary| {
            boundary
                .original_observation
                .map(|(reading, line)| (reading.monotonic, line))
        });
    }
    Ok(verified_epochs)
}
