//! Explicit offline content inspection leaves released snapshot output unchanged.

use super::{CommandStatus, DecisionSource, RELEASE_STAGE_ID, RELEASE_STAGE_LABEL, write_output};
use anyhow::Result;
use eew_backend::decision::BackendDecision;
use eew_core::{DecisionLifecycleLedgerHead, DecisionReferenceContentLimits};
use eew_domain::ContentHash;
use std::path::Path;

pub(super) fn run(
    json: bool,
    source: &DecisionSource,
    artifact_root: &Path,
    limits: DecisionReferenceContentLimits,
) -> Result<CommandStatus> {
    let anchor = DecisionLifecycleLedgerHead {
        sequence: source.acknowledged_sequence,
        commit_sha256: ContentHash::from_hex(&source.acknowledged_commit_sha256)?,
    };
    let snapshot = BackendDecision::read_snapshot_with_predecessors(
        &source.root,
        ContentHash::from_hex(&source.registration_sha256)?,
        anchor,
        &source.predecessor_root,
    )?;
    let report = snapshot.verify_reference_content(artifact_root, limits)?;
    let verified = report.all_content_digests_match;
    let matched = report
        .references
        .iter()
        .filter(|row| row.status == eew_core::DecisionReferenceContentStatus::Matched)
        .count();
    let output = serde_json::json!({
        "schema_version": if snapshot.ledger().generation() > 0 { "eewctl.decision-content-verification/2" } else { "eewctl.decision-content-verification/1" },
        "release_stage": RELEASE_STAGE_ID,
        "status": if verified {"all_declared_content_bytes_match"} else {"content_verification_incomplete"},
        "registration_sha256": snapshot.registration_sha256(),
        "authority_sha256": snapshot.ledger().owner().authority_sha256(),
        "evidence_class": snapshot.ledger().owner().evidence_class(),
        "supplied_acknowledged_anchor": anchor,
        "acknowledged_head": snapshot.acknowledged_head(),
        "verified_head": snapshot.ledger().head(),
        "has_unacknowledged_tail": snapshot.has_unacknowledged_tail(),
        "reference_content": report,
        "read_only": true,
        "clock_recovery_applied": false,
        "current_leases_evaluated": false,
        "reference_custody_verified": false,
        "policy_validity_verified": false,
        "scientific_policy_available": false,
        "warning_capability": false,
        "protective_action_capability": false,
        "qualification": "raw SHA-256 bytes read from caller-declared local artifacts only; no custody, schema/science/policy validity, target/event identity, tail adoption or power-loss qualification",
    });
    write_output(json, &output, || {
        format!(
            "{RELEASE_STAGE_LABEL}; {matched}/{} declared artifact digests match across {} retained decision commits; byte verification only; custody and policy/science validity unevaluated; unacknowledged tail: {}",
            report.references.len(),
            report.retained_commits,
            snapshot.has_unacknowledged_tail(),
        )
    })?;
    Ok(if verified {
        CommandStatus::Success
    } else {
        CommandStatus::Failure
    })
}
