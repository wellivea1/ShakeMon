//! Both independently anchored histories must bind without adoption or rewriting.

use eew_backend::{
    decision::{BackendDecision, BackendDecisionSettings},
    lifecycle::{BackendLifecycle, BackendLifecycleSettings},
};
use eew_core::{
    DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleLedgerHead,
    DecisionLifecycleProducer, DecisionPolicyClass, DecisionTargetRef, EventBirth,
    EventLifecycleCommand, EventLifecycleLedgerHead, EventLifecycleProducer, EventLifecycleRef,
    EventLifecycleState, ManualClock,
};
use eew_domain::{
    ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp,
    UtcTimestamp,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::Arc,
};
use tempfile::TempDir;

fn digest(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}
fn clock() -> Result<Arc<ManualClock>, Box<dyn Error>> {
    Ok(Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1000)?),
        MonotonicTimestamp::from_nanos(10),
    )))
}
async fn event_completed(
    manager: &mut BackendLifecycle,
) -> Result<eew_core::EventLifecycleCommitReceipt, Box<dyn Error>> {
    Ok(
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(receipt) = manager.poll()? {
                    return Ok::<_, eew_backend::lifecycle::BackendLifecycleError>(receipt);
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await??,
    )
}
async fn decision_completed(
    manager: &mut BackendDecision,
) -> Result<eew_core::DecisionLifecycleCommitReceipt, Box<dyn Error>> {
    Ok(
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(receipt) = manager.poll()? {
                    return Ok::<_, eew_backend::decision::BackendDecisionError>(receipt);
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await??,
    )
}
struct Fixture {
    temp: TempDir,
    event_root: PathBuf,
    event_registration: ContentHash,
    event_start: EventLifecycleLedgerHead,
    event_head: EventLifecycleLedgerHead,
    decision_root: PathBuf,
    decision_registration: ContentHash,
    decision_start: DecisionLifecycleLedgerHead,
    decision_head: DecisionLifecycleLedgerHead,
    refs: Vec<EventLifecycleRef>,
    event_predecessors: Vec<PathBuf>,
    decision_predecessors: Vec<PathBuf>,
}
async fn fixture(kind: &str) -> Result<Fixture, Box<dyn Error>> {
    let temp = TempDir::new()?;
    let event_root = temp.path().join("events");
    let decision_root = temp.path().join("decisions");
    let mut events = BackendLifecycle::open_or_create(
        &event_root,
        BackendLifecycleSettings {
            evidence_class: EvidenceClass::SyntheticFaultInjection,
            producer: EventLifecycleProducer {
                software_sha256: digest(3),
                configuration_sha256: digest(4),
            },
            max_events: 4,
            max_evidence_refs: 4,
            max_lineage_refs: 4,
            max_commits: 64,
            max_storage_bytes: 4 * 1024 * 1024,
        },
        digest(1),
        digest(2),
        clock()?,
    )?;
    let event_start = events.head();
    let event_registration = ContentHash::from_bytes(
        Sha256::digest(fs::read(event_root.join("registration.json"))?).into(),
    );
    events.submit(EventLifecycleCommand::Birth(EventBirth {
        evidence_refs: vec![digest(5)],
        lease: DurationNanos::from_nanos(100),
    }))?;
    let birth = event_completed(&mut events).await?.revisions[0].identity;
    events.submit(EventLifecycleCommand::Transition {
        expected: birth,
        state: EventLifecycleState::Cancelled,
    })?;
    let cancelled = event_completed(&mut events).await?.revisions[0].identity;
    events.submit(EventLifecycleCommand::PruneTerminal {
        expected: cancelled,
    })?;
    let event_head = event_completed(&mut events).await?.head;
    assert_eq!(events.records().count(), 0);
    events.close().await?;
    let refs = match kind {
        "empty" => vec![],
        "missing" => vec![
            birth,
            EventLifecycleRef {
                revision: 99,
                ..birth
            },
        ],
        _ => vec![birth, cancelled],
    };
    let mut decisions = BackendDecision::open_or_create(
        &decision_root,
        BackendDecisionSettings {
            evidence_class: EvidenceClass::SyntheticFaultInjection,
            producer: DecisionLifecycleProducer {
                software_sha256: digest(12),
                configuration_sha256: digest(13),
            },
            max_decisions: 4,
            max_targets: 4,
            max_evidence_refs: 4,
            max_event_refs: 4,
            max_commits: 64,
            max_storage_bytes: 4 * 1024 * 1024,
        },
        digest(11),
        digest(2),
        clock()?,
    )?;
    let decision_start = decisions.head();
    let decision_registration = decisions.registration_sha256();
    let basis = DecisionBasis {
        policy_sha256: digest(6),
        evaluation_sha256: digest(7),
        policy_class: DecisionPolicyClass::Human,
        targets: vec![DecisionTargetRef {
            identity_sha256: digest(8),
            snapshot_sha256: digest(9),
        }],
        evidence_refs: vec![digest(10)],
        event_refs: refs.first().copied().into_iter().collect(),
    };
    decisions.submit(DecisionLifecycleCommand::Issue(DecisionDraft {
        basis: basis.clone(),
        level: 1,
        lease: DurationNanos::from_nanos(100),
    }))?;
    let issued = decision_completed(&mut decisions).await?.revisions[0].identity;
    let mut revised_basis = basis;
    revised_basis.event_refs = refs.get(1).copied().into_iter().collect();
    revised_basis.evaluation_sha256 = digest(17);
    decisions.submit(DecisionLifecycleCommand::Revise {
        expected: issued,
        action: eew_core::DecisionAction::Update,
        draft: DecisionDraft {
            basis: revised_basis.clone(),
            level: 1,
            lease: DurationNanos::from_nanos(100),
        },
    })?;
    let revised = decision_completed(&mut decisions).await?.revisions[0].identity;
    decisions.submit(DecisionLifecycleCommand::Cancel {
        expected: revised,
        basis: revised_basis,
    })?;
    let cancelled = decision_completed(&mut decisions).await?.revisions[0].identity;
    decisions.submit(DecisionLifecycleCommand::PruneTerminal {
        expected: cancelled,
    })?;
    let decision_head = decision_completed(&mut decisions).await?.head;
    assert_eq!(decisions.owner().records().count(), 0);
    decisions.close().await?;
    Ok(Fixture {
        temp,
        event_root,
        event_registration,
        event_start,
        event_head,
        decision_root,
        decision_registration,
        decision_start,
        decision_head,
        refs,
        event_predecessors: vec![],
        decision_predecessors: vec![],
    })
}
fn command(f: &Fixture, json: bool, extra: &[&str]) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewctl"));
    command
        .current_dir(f.temp.path())
        .stdin(Stdio::null())
        .args([
            "--config",
            "missing.toml",
            "decision",
            "verify-events",
            "--root",
        ])
        .arg(&f.decision_root)
        .args([
            "--registration-sha256",
            &f.decision_registration.to_hex(),
            "--acknowledged-sequence",
            &f.decision_head.sequence.to_string(),
            "--acknowledged-commit-sha256",
            &f.decision_head.commit_sha256.to_hex(),
            "--event-root",
        ])
        .arg(&f.event_root)
        .args([
            "--event-registration-sha256",
            &f.event_registration.to_hex(),
            "--event-acknowledged-sequence",
            &f.event_head.sequence.to_string(),
            "--event-acknowledged-commit-sha256",
            &f.event_head.commit_sha256.to_hex(),
        ]);
    for path in &f.decision_predecessors {
        command.arg("--predecessor-root").arg(path);
    }
    for path in &f.event_predecessors {
        command.arg("--event-predecessor-root").arg(path);
    }
    if json {
        command.arg("--json");
    }
    command.args(extra);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok(command.output()?)
}
type RetainedFiles = Vec<(PathBuf, Vec<u8>)>;
fn retained(root: &Path) -> Result<RetainedFiles, Box<dyn Error>> {
    let mut result = vec![];
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            result.extend(retained(&entry.path())?);
        } else if !entry.file_name().to_string_lossy().ends_with(".lock") {
            result.push((entry.path(), fs::read(entry.path())?));
        }
    }
    result.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(result)
}

#[tokio::test]
async fn cli_binds_pruned_history_with_exact_anchors_and_explicit_limits_without_writes()
-> Result<(), Box<dyn Error>> {
    let mut f = fixture("complete").await?;
    let before = retained(f.temp.path())?;
    let out = command(&f, true, &[])?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let output: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(
        output["schema_version"],
        "eewctl.decision-event-reference-binding/1"
    );
    assert_eq!(output["status"], "all_declared_event_references_matched");
    let report = &output["event_reference_binding"];
    assert_eq!(report["references"].as_array().ok_or("refs")?.len(), 2);
    assert_eq!(report["decision_commits_scanned"], 6);
    assert_eq!(report["event_commits_scanned"], 5);
    assert_eq!(
        report["references"][0]["reference"],
        serde_json::to_value(f.refs[0])?
    );
    assert_eq!(
        report["references"][0]["matched_revision"]["event_commit_head"]["sequence"],
        3
    );
    assert_eq!(
        report["references"][0]["matched_revision"]["record_schema_version"],
        eew_core::EVENT_LIFECYCLE_RECORD_SCHEMA
    );
    assert_eq!(report["all_matches_within_acknowledged_prefixes"], true);
    for field in [
        "clock_recovery_applied",
        "current_leases_evaluated",
        "reference_custody_verified",
        "event_evidence_content_verified",
        "policy_references_verified",
        "scientific_source_available",
        "scientific_policy_available",
        "warning_capability",
        "protective_action_capability",
    ] {
        assert_eq!(output[field], false, "{field}");
    }
    assert_eq!(output["read_only"], true);
    assert!(!String::from_utf8_lossy(&out.stdout).contains(&f.temp.path().display().to_string()));
    let human = command(&f, false, &[])?;
    assert!(human.status.success());
    assert!(String::from_utf8_lossy(&human.stdout).contains("2/2 event references matched"));
    for args in [
        &["--max-unique-event-refs", "1"][..],
        &["--max-output-bytes", "4096"][..],
        &["--deadline-millis", "0"][..],
    ] {
        let refused = command(&f, true, args)?;
        assert!(!refused.status.success());
        assert!(refused.stdout.is_empty());
    }
    let saved = f.event_registration;
    f.event_registration = digest(99);
    assert!(!command(&f, true, &[])?.status.success());
    f.event_registration = saved;
    let saved = f.event_head;
    f.event_head.commit_sha256 = digest(99);
    assert!(!command(&f, true, &[])?.status.success());
    f.event_head = saved;
    let saved = f.decision_registration;
    f.decision_registration = digest(99);
    assert!(!command(&f, true, &[])?.status.success());
    f.decision_registration = saved;
    assert_eq!(retained(f.temp.path())?, before);
    fs::write(
        f.event_root.join("ledger/commit-00000000000000000001.json"),
        b"corrupt fixture",
    )?;
    let corrupt = command(&f, true, &[])?;
    assert!(!corrupt.status.success());
    assert!(corrupt.stdout.is_empty());
    Ok(())
}

#[tokio::test]
async fn cli_missing_and_direct_motion_event_references_have_distinct_complete_outcomes()
-> Result<(), Box<dyn Error>> {
    let f = fixture("missing").await?;
    let before = retained(f.temp.path())?;
    let out = command(&f, true, &[])?;
    assert!(!out.status.success());
    let output: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(output["status"], "event_reference_binding_incomplete");
    assert_eq!(
        output["event_reference_binding"]["references"][1]["status"],
        "missing_revision"
    );
    assert_eq!(retained(f.temp.path())?, before);
    let f = fixture("empty").await?;
    let out = command(&f, true, &[])?;
    assert!(out.status.success());
    let output: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(output["status"], "no_event_references_recorded");
    assert!(
        output["event_reference_binding"]["references"]
            .as_array()
            .ok_or("refs")?
            .is_empty()
    );
    assert_eq!(output["scientific_source_available"], false);
    Ok(())
}

#[tokio::test]
async fn cli_retains_unacknowledged_predecessor_bindings_and_requires_both_chains()
-> Result<(), Box<dyn Error>> {
    let mut f = fixture("complete").await?;
    for (root, last) in [(&f.event_root, 4), (&f.decision_root, 5)] {
        for ordinal in 2..=last {
            fs::remove_file(root.join(format!("ack-{ordinal:04}.json")))?;
        }
    }
    f.event_head = f.event_start;
    f.decision_head = f.decision_start;
    let out = command(&f, true, &[])?;
    assert!(out.status.success());
    let output: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(output["has_retained_unacknowledged_event_tail"], true);
    assert_eq!(output["has_retained_unacknowledged_decision_tail"], true);
    assert_eq!(
        output["event_reference_binding"]["all_matches_within_acknowledged_prefixes"],
        false
    );
    let event_child = f.temp.path().join("event-child");
    let child = BackendLifecycle::continue_registered(
        &f.event_root,
        f.event_registration,
        f.event_head,
        &[],
        &event_child,
        EventLifecycleProducer {
            software_sha256: digest(20),
            configuration_sha256: digest(21),
        },
    )?;
    f.event_registration = child.registration_sha256();
    f.event_head = child.acknowledged_head();
    drop(child);
    f.event_predecessors.push(f.event_root);
    f.event_root = event_child;
    let decision_child = f.temp.path().join("decision-child");
    let child = BackendDecision::continue_registered(
        &f.decision_root,
        f.decision_registration,
        f.decision_head,
        &[],
        &decision_child,
        DecisionLifecycleProducer {
            software_sha256: digest(22),
            configuration_sha256: digest(23),
        },
    )?;
    f.decision_registration = child.registration_sha256();
    f.decision_head = child.acknowledged_head();
    drop(child);
    f.decision_predecessors.push(f.decision_root);
    f.decision_root = decision_child;
    let before = retained(f.temp.path())?;
    let out = command(&f, true, &[])?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let output: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(output["event_reference_binding"]["decision_journals"], 2);
    assert_eq!(output["event_reference_binding"]["event_journals"], 2);
    assert_eq!(output["has_retained_unacknowledged_event_tail"], true);
    assert_eq!(output["has_retained_unacknowledged_decision_tail"], true);
    assert_eq!(
        output["event_reference_binding"]["references"][0]["matched_revision"]["producer"]["software_sha256"],
        serde_json::to_value(digest(3))?
    );
    assert_eq!(
        output["event_reference_binding"]["all_matches_within_acknowledged_prefixes"],
        false
    );
    assert_eq!(retained(f.temp.path())?, before);
    let predecessors = std::mem::take(&mut f.event_predecessors);
    let refused = command(&f, true, &[])?;
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    f.event_predecessors = predecessors;
    let predecessors = std::mem::take(&mut f.decision_predecessors);
    let refused = command(&f, true, &[])?;
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    f.decision_predecessors = predecessors;
    fs::write(
        f.event_predecessors[0].join("ledger/commit-00000000000000000001.json"),
        b"corrupt ancestor",
    )?;
    let refused = command(&f, true, &[])?;
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    Ok(())
}
