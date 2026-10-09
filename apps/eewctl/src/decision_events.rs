//! Explicit stopped-storage cross-ledger binding; no clock recovery or adoption.

use super::{CommandStatus, DecisionSource, RELEASE_STAGE_ID, RELEASE_STAGE_LABEL, write_output};
use anyhow::Result;
use eew_backend::{decision::BackendDecision, lifecycle::BackendLifecycle};
use eew_core::{DecisionEventBindingLimits, DecisionLifecycleLedgerHead, EventLifecycleLedgerHead};
use eew_domain::ContentHash;
use std::path::PathBuf;

#[derive(Debug, clap::Args)]
pub(super) struct EventSource {
    /// Stopped registered event root, separate from decision storage.
    #[arg(long)]
    event_root: PathBuf,
    /// Event registration hash retained independently outside this root.
    #[arg(long)]
    event_registration_sha256: String,
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    event_acknowledged_sequence: u64,
    /// Exact independently retained acknowledged event commit hash.
    #[arg(long)]
    event_acknowledged_commit_sha256: String,
    /// Retained event predecessor roots, repeated oldest-to-newest (at most seven).
    #[arg(long)]
    event_predecessor_root: Vec<PathBuf>,
}

pub(super) fn run(
    json: bool,
    source: &DecisionSource,
    event_source: &EventSource,
    limits: DecisionEventBindingLimits,
    max_output_bytes: u64,
) -> Result<CommandStatus> {
    anyhow::ensure!(
        (4096..=67_108_864).contains(&max_output_bytes),
        "unsupported event-binding output bound"
    );
    let decision_anchor = DecisionLifecycleLedgerHead {
        sequence: source.acknowledged_sequence,
        commit_sha256: ContentHash::from_hex(&source.acknowledged_commit_sha256)?,
    };
    let event_anchor = EventLifecycleLedgerHead {
        sequence: event_source.event_acknowledged_sequence,
        commit_sha256: ContentHash::from_hex(&event_source.event_acknowledged_commit_sha256)?,
    };
    let decisions = BackendDecision::read_snapshot_with_predecessors(
        &source.root,
        ContentHash::from_hex(&source.registration_sha256)?,
        decision_anchor,
        &source.predecessor_root,
    )?;
    let events = BackendLifecycle::read_snapshot_with_predecessors(
        &event_source.event_root,
        ContentHash::from_hex(&event_source.event_registration_sha256)?,
        event_anchor,
        &event_source.event_predecessor_root,
    )?;
    let report = decisions.verify_event_references(&events, limits)?;
    let matched = report.all_event_references_matched;
    let count = report.references.len();
    let output = serde_json::json!({
        "schema_version": "eewctl.decision-event-reference-binding/1",
        "release_stage": RELEASE_STAGE_ID,
        "status": if count == 0 { "no_event_references_recorded" } else if matched { "all_declared_event_references_matched" } else { "event_reference_binding_incomplete" },
        "decision_registration_sha256": decisions.registration_sha256(),
        "supplied_decision_acknowledged_anchor": decision_anchor,
        "decision_acknowledged_head": decisions.acknowledged_head(),
        "decision_verified_head": decisions.ledger().head(),
        "has_retained_unacknowledged_decision_tail": decisions.has_retained_unacknowledged_tail(),
        "event_registration_sha256": events.registration_sha256(),
        "supplied_event_acknowledged_anchor": event_anchor,
        "event_acknowledged_head": events.acknowledged_head(),
        "event_verified_head": events.ledger().head(),
        "has_retained_unacknowledged_event_tail": events.has_retained_unacknowledged_tail(),
        "event_reference_binding": report,
        "max_output_bytes": max_output_bytes,
        "deadline_scope": "reference_binding_after_both_bounded_chains_are_replay_verified",
        "read_only": true,
        "clock_recovery_applied": false,
        "current_leases_evaluated": false,
        "reference_custody_verified": false,
        "event_evidence_content_verified": false,
        "policy_references_verified": false,
        "scientific_source_available": false,
        "scientific_policy_available": false,
        "warning_capability": false,
        "protective_action_capability": false,
        "qualification": "recorded event identity/schema binding; acknowledgement prefixes shown separately; custody, scientific source/policy validity and current leases unevaluated",
    });
    anyhow::ensure!(
        (serde_json::to_vec_pretty(&output)?.len() as u64) < max_output_bytes,
        "event-binding result exceeds its output byte bound"
    );
    write_output(json, &output, || {
        format!(
            "{RELEASE_STAGE_LABEL}; {}/{} event references matched across {} decision and {} event journals; all matches within acknowledged prefixes: {}; recorded identity binding only; current leases unevaluated",
            report
                .references
                .iter()
                .filter(|row| row.matched_revision.is_some())
                .count(),
            count,
            report.decision_journals,
            report.event_journals,
            report.all_matches_within_acknowledged_prefixes,
        )
    })?;
    Ok(if matched {
        CommandStatus::Success
    } else {
        CommandStatus::Failure
    })
}
