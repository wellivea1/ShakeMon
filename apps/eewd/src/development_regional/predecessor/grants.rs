//! Attribute each original receipt to its closed regional capture grant.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use eew_capture::{CaptureReceiptReference, VerifiedCapture};
use eew_core::ClockReading;
use eew_protocol::Sha256Hex;
use serde_json::{Value, json};

use super::super::{
    JournalSummary, MAX_DESCRIPTOR_BYTES, MAX_PROFILES, Profile, RegionalConfig, capture_grants,
    checkpoint, journal_segments, read_bounded,
};

pub(super) struct Grant<'a> {
    pub(super) summary: &'a Value,
    pub(super) root: Option<PathBuf>,
    expected_count: usize,
    started_at: Option<ClockReading>,
    authorization_sha256: Option<Sha256Hex>,
    ends_at: ClockReading,
    captures: BTreeMap<String, CaptureReceiptReference>,
}

pub(super) type GrantRoutes<'a> = BTreeMap<String, Vec<Grant<'a>>>;

pub(super) fn read<'a>(
    primary: &Path,
    result: &'a Value,
    previous: &RegionalConfig,
    verified: &dyn Fn(),
) -> Result<GrantRoutes<'a>> {
    ensure!(
        result["capture_successors_complete"] == true
            && result["execution_mode"] == "development_regional_provider"
            && result["warning_capability"] == false,
        "capture grant predecessor plan is unconfirmed"
    );
    let started: ClockReading = serde_json::from_value(result["started_at"].clone())?;
    let completed: ClockReading = serde_json::from_value(result["completed_at"].clone())?;
    ensure!(
        started.monotonic <= completed.monotonic,
        "capture grant run clock regressed"
    );
    let expected_profiles = previous
        .connections
        .iter()
        .try_fold(0_usize, |count, route| {
            std::iter::once(Ok(route.profiles.len()))
                .chain(
                    route
                        .verified_capture_successors
                        .iter()
                        .map(|item| item.profile_count()),
                )
                .try_fold(count, |count, slots| {
                    let slots = slots?;
                    ensure!(
                        slots > 0 && slots <= MAX_PROFILES - count,
                        "capture grant predecessor profile capacity"
                    );
                    Ok(count + slots)
                })
        })?;
    let summaries = result["connections"]
        .as_array()
        .context("capture grant predecessor connection results")?;
    ensure!(
        summaries.len() <= expected_profiles,
        "capture grant predecessor result capacity"
    );
    let mut results_by_grant = BTreeMap::new();
    for summary in summaries {
        let connection = summary["connection"]
            .as_str()
            .context("capture grant predecessor connection identity")?;
        let ordinal = if let Some(identity) = summary.get("capture_grant") {
            Some(usize::try_from(
                identity["ordinal"]
                    .as_u64()
                    .context("capture grant ordinal")?,
            )?)
        } else {
            None
        };
        ensure!(
            results_by_grant
                .insert((connection, ordinal), summary)
                .is_none(),
            "duplicate capture grant predecessor result"
        );
    }
    let mut routes = BTreeMap::new();
    for route in &previous.connections {
        let chained = !route.verified_capture_successors.is_empty();
        let mut grants = Vec::new();
        for number in 0..=route.verified_capture_successors.len() {
            let summary = results_by_grant
                .remove(&(route.id.as_str(), chained.then_some(number)))
                .context("missing capture grant predecessor result")?;
            ensure!(
                summary.get("failure").is_some_and(Value::is_null)
                    && summary["unresolved_complete_frames"] == 0
                    && summary["read_back_verified_records"].is_u64()
                    && summary["observations"]["captured_frames"]
                        == summary["read_back_verified_records"]
                    && summary["acquisition"]["captured_frames"]
                        == summary["read_back_verified_records"],
                "capture grant predecessor result lacks verified raw accounting"
            );
            let root = if chained {
                let root = PathBuf::from(
                    summary["capture_grant"]["run_directory"]
                        .as_str()
                        .context("missing capture grant predecessor root")?,
                );
                ensure!(
                    root.is_absolute(),
                    "capture grant predecessor root must be absolute"
                );
                Some(root)
            } else {
                None
            };
            grants.push(Grant {
                summary,
                root,
                expected_count: serde_json::from_value(
                    summary["read_back_verified_records"].clone(),
                )?,
                started_at: (number == 0).then_some(started),
                authorization_sha256: None,
                ends_at: completed,
                captures: BTreeMap::new(),
            });
        }
        ensure!(
            routes.insert(route.id.clone(), grants).is_none(),
            "duplicate capture grant predecessor connection"
        );
    }
    ensure!(
        results_by_grant.is_empty(),
        "unexpected capture grant predecessor results"
    );
    let mut current: BTreeMap<String, usize> = previous
        .connections
        .iter()
        .map(|route| (route.id.clone(), 0))
        .collect();
    let mut header = false;
    let mut terminal = None;
    let mut observe = |event: Value| -> Result<()> {
        ensure!(
            terminal.is_none(),
            "capture grant journal has data after finalization"
        );
        if !header {
            ensure!(
                event["record_type"] == "header"
                    && event["descriptor_sha256"] == result["descriptor_sha256"]
                    && event["started_at"] == result["started_at"]
                    && event["warning_capability"] == false,
                "capture grant predecessor journal header differs"
            );
            header = true;
        } else if event["record_type"] == "finalization" {
            terminal = Some(event);
        } else if event["record_type"] == "capture_grant_boundary" {
            let connection = event["connection"]
                .as_str()
                .context("capture grant boundary connection")?;
            let ordinal = current
                .get_mut(connection)
                .context("unknown capture grant boundary connection")?;
            let next = *ordinal + 1;
            let cut: ClockReading = serde_json::from_value(event["observed_at"].clone())?;
            let grants = routes
                .get_mut(connection)
                .context("unknown capture grant boundary route")?;
            ensure!(
                event["previous_grant"] == *ordinal
                    && event["successor_grant"] == next
                    && event["sample_loss"] == "unknown"
                    && event["station_queue_drained"] == true
                    && grants[*ordinal]
                        .started_at
                        .is_some_and(|start| start.monotonic <= cut.monotonic)
                    && cut.monotonic <= completed.monotonic,
                "invalid capture grant predecessor boundary"
            );
            grants[*ordinal].ends_at = cut;
            let grant = grants
                .get_mut(next)
                .context("capture grant boundary exceeds the declared plan")?;
            grant.started_at = Some(cut);
            *ordinal = next;
        } else if let Some(digest) = capture_grants::admission_digest(&event)? {
            let connection = event["connection"]
                .as_str()
                .context("signed capture grant connection")?;
            let ordinal = *current
                .get(connection)
                .context("unknown signed capture grant connection")?;
            let grant = &mut routes
                .get_mut(connection)
                .context("signed capture grant route")?[ordinal];
            let observed: ClockReading = serde_json::from_value(event["observed_at"].clone())?;
            ensure!(
                ordinal > 0
                    && event["successor_grant"] == ordinal
                    && grant
                        .started_at
                        .is_some_and(|start| start.monotonic <= observed.monotonic)
                    && observed.monotonic <= completed.monotonic
                    && grant.captures.is_empty()
                    && grant.authorization_sha256.replace(digest).is_none(),
                "invalid signed capture grant admission"
            );
        } else if event["record_type"] == "capture_event"
            && matches!(
                event["capture_event"]["event"].as_str(),
                Some("captured" | "captured_unrouted")
            )
        {
            let connection = event["connection"]
                .as_str()
                .context("capture receipt connection")?;
            let ordinal = *current
                .get(connection)
                .context("unknown capture receipt connection")?;
            let grant = &mut routes
                .get_mut(connection)
                .context("capture receipt grant")?[ordinal];
            let receipt: CaptureReceiptReference =
                serde_json::from_value(event["capture_event"]["capture"].clone())?;
            receipt.clone().into_capture_receipt()?;
            ensure!(
                grant.captures.len() < grant.expected_count
                    && grant
                        .captures
                        .insert(receipt.record_id.clone(), receipt)
                        .is_none(),
                "capture grant predecessor has excess or duplicate raw receipts"
            );
        }
        verified();
        Ok(())
    };
    let journal: JournalSummary = serde_json::from_value(result["journal"].clone())?;
    if let Some(layout) = result.get("segmented_journal") {
        let bytes = serde_json::from_value(layout["data_segment_bytes"].clone())?;
        ensure!(
            *layout
                == previous
                    .verified_journal_encoding
                    .primary_selection(bytes, previous.verified_journal_maximum_epochs),
            "capture grant predecessor journal layout differs"
        );
        let row = journal_segments::read_closed(
            &journal_segments::directory(&primary.join("regional.jsonl")),
            &journal,
            bytes,
            previous.verified_journal_encoding,
            previous.verified_journal_maximum_epochs,
            &mut observe,
        )?;
        observe(row)?;
    } else {
        let prefix = checkpoint::Prefix {
            lines_written: journal.lines_written,
            bytes_written: journal.bytes_written,
            sha256: journal
                .sha256
                .context("missing capture grant predecessor journal digest")?,
        };
        checkpoint::read_flat(primary, &prefix, true, &mut observe)?;
    }
    let terminal = terminal.context("missing capture grant predecessor journal finalization")?;
    ensure!(
        terminal["completed_at"] == result["completed_at"]
            && terminal["stations"] == result["stations"]
            && terminal
                .get("authority_failure")
                .is_some_and(Value::is_null)
            && terminal["warning_capability"] == false,
        "capture grant predecessor finalization differs"
    );
    for grants in routes.values() {
        for grant in grants {
            ensure!(
                grant.started_at.is_some() && grant.expected_count == grant.captures.len(),
                "capture grant predecessor has missing boundaries or raw receipts"
            );
        }
    }
    Ok(routes)
}

impl Grant<'_> {
    pub(super) fn verify_files(
        &self,
        root: &Path,
        connection: &str,
        profiles: &[Profile],
        descriptor: &[u8],
        authorization_sha256: Option<&str>,
    ) -> Result<()> {
        if let Some(registered) = &self.root {
            ensure!(
                registered == root
                    || std::fs::canonicalize(registered)? == std::fs::canonicalize(root)?,
                "capture grant predecessor root differs"
            );
        }
        ensure!(
            self.authorization_sha256.map(Sha256Hex::to_hex).as_deref() == authorization_sha256,
            "retained capture grant authorization differs from the closed journal"
        );
        let start = verify_start(root, connection, profiles, descriptor, authorization_sha256)?;
        let connection_result: Value = serde_json::from_slice(&read_bounded(
            &root.join("connection-result.json"),
            MAX_DESCRIPTOR_BYTES,
        )?)?;
        ensure!(
            &connection_result == self.summary
                && start["started_at"] == json!(self.started_at)
                && start.get("capture_grant") == self.summary.get("capture_grant"),
            "capture grant predecessor start or result differs"
        );
        Ok(())
    }

    pub(super) fn verify_capture(&mut self, capture: &VerifiedCapture) -> Result<()> {
        let receipt = capture.receipt();
        let arrival = capture.record().metadata().arrival_monotonic();
        ensure!(
            self.started_at
                .is_some_and(|start| (start.monotonic..=self.ends_at.monotonic).contains(&arrival))
                && self.captures.remove(&receipt.record_id)
                    == Some(CaptureReceiptReference::from(receipt)),
            "capture grant predecessor receipt differs from its journal owner"
        );
        Ok(())
    }
}

fn verify_start(
    root: &Path,
    connection: &str,
    profiles: &[Profile],
    descriptor: &[u8],
    authorization_sha256: Option<&str>,
) -> Result<Value> {
    let stored = read_bounded(&root.join("regional-config.json"), MAX_DESCRIPTOR_BYTES)?;
    ensure!(
        stored == descriptor,
        "capture grant predecessor descriptor differs"
    );
    let start: Value = serde_json::from_slice(&read_bounded(
        &root.join("start.json"),
        MAX_DESCRIPTOR_BYTES,
    )?)?;
    ensure!(
        start["connection"] == connection
            && start["descriptor_sha256"] == super::hash(descriptor)
            && start["original_profile_sha256"]
                == json!(
                    profiles
                        .iter()
                        .map(|profile| &profile.sha256)
                        .collect::<Vec<_>>()
                )
            && start.get(capture_grants::AUTHORIZATION_SHA256)
                == authorization_sha256.map(|digest| json!(digest)).as_ref()
            && start["execution_mode"] == "development_regional_provider"
            && start["warning_capability"] == false,
        "capture grant predecessor start differs"
    );
    Ok(start)
}

pub(super) fn verify_checkpoint_start(
    root: &Path,
    connection: &str,
    profiles: &[Profile],
    descriptor: &[u8],
    ordinal: Option<usize>,
    confirmed_start: Option<ClockReading>,
    authorization_sha256: Option<&str>,
) -> Result<ClockReading> {
    let start = verify_start(root, connection, profiles, descriptor, authorization_sha256)?;
    let clock: ClockReading = serde_json::from_value(start["started_at"].clone())?;
    let identity = ordinal.map(|ordinal| capture_grants::Identity {
        ordinal,
        run_directory: root.to_path_buf(),
    });
    let stored_identity = start
        .get("capture_grant")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .context("retained capture grant identity")?;
    ensure!(
        stored_identity == identity
            && start["schema_version"] == "eew.development-regional.start/5"
            && start["checkpoint_policy"] == "cold_confirmed_prefix_unknown_tail_withheld_v1"
            && confirmed_start.is_none_or(|confirmed| confirmed == clock),
        "checkpoint capture grant start differs"
    );
    Ok(clock)
}
