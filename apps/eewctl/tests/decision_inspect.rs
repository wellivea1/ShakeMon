//! Read-only decision diagnostics require retained anchors and preserve history.

use eew_backend::decision::{BackendDecision, BackendDecisionSettings};
use eew_core::{
    DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleLedgerHead,
    DecisionLifecycleProducer, DecisionPolicyClass, DecisionTargetRef, ManualClock,
};
use eew_domain::{
    ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp,
    UtcTimestamp,
};
use serde_json::Value;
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
struct Fixture {
    temp: TempDir,
    registration: ContentHash,
    before: DecisionLifecycleLedgerHead,
    head: DecisionLifecycleLedgerHead,
    checkpoint: ContentHash,
}
impl Fixture {
    fn root(&self) -> PathBuf {
        self.temp.path().join("decisions")
    }
}
async fn full_fixture() -> Result<Fixture, Box<dyn Error>> {
    let temp = TempDir::new()?;
    let settings = BackendDecisionSettings {
        evidence_class: EvidenceClass::SyntheticFaultInjection,
        producer: DecisionLifecycleProducer {
            software_sha256: digest(3),
            configuration_sha256: digest(4),
        },
        max_decisions: 4,
        max_targets: 4,
        max_evidence_refs: 4,
        max_event_refs: 0,
        max_commits: 3,
        max_storage_bytes: 1_048_576,
    };
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_000)?),
        MonotonicTimestamp::from_nanos(10),
    ));
    let mut manager = BackendDecision::open_or_create(
        temp.path().join("decisions"),
        settings,
        digest(1),
        digest(2),
        clock,
    )?;
    let before = manager.head();
    let registration = manager.registration_sha256();
    manager.submit(DecisionLifecycleCommand::Issue(DecisionDraft {
        basis: DecisionBasis {
            policy_sha256: digest(5),
            evaluation_sha256: digest(6),
            policy_class: DecisionPolicyClass::Human,
            targets: vec![DecisionTargetRef {
                identity_sha256: digest(7),
                snapshot_sha256: digest(8),
            }],
            evidence_refs: vec![digest(9)],
            event_refs: vec![],
        },
        level: 1,
        lease: DurationNanos::from_nanos(100),
    }))?;
    let receipt = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(receipt) = manager.poll()? {
                return Ok::<_, eew_backend::decision::BackendDecisionError>(receipt);
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await??;
    manager.close().await?;
    Ok(Fixture {
        temp,
        registration,
        before,
        head: receipt.head,
        checkpoint: receipt.checkpoint_sha256,
    })
}
type RetainedFiles = Vec<(PathBuf, Vec<u8>)>;
fn retained(root: &Path) -> Result<RetainedFiles, Box<dyn Error>> {
    let mut files = Vec::new();
    for directory in [root.to_owned(), root.join("ledger")] {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                files.push((entry.path(), fs::read(entry.path())?));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}
fn inspect(
    root: &Path,
    registration: ContentHash,
    anchor: DecisionLifecycleLedgerHead,
    json: bool,
) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewctl"));
    command
        .current_dir(root.parent().ok_or("parent")?)
        .stdin(Stdio::null())
        .args(["--config", "missing.toml", "decision", "inspect", "--root"])
        .arg(root)
        .args([
            "--registration-sha256",
            &registration.to_hex(),
            "--acknowledged-sequence",
            &anchor.sequence.to_string(),
            "--acknowledged-commit-sha256",
            &anchor.commit_sha256.to_hex(),
        ]);
    if json {
        command.arg("--json");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok(command.output()?)
}

#[tokio::test]
async fn cli_reads_full_recorded_decisions_without_recovery_and_requires_correct_anchors()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture().await?;
    let original = retained(&fixture.root())?;
    let output = inspect(&fixture.root(), fixture.registration, fixture.head, true)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["schema_version"], "eewctl.decision-snapshot/1");
    assert_eq!(result["verified_head"], serde_json::to_value(fixture.head)?);
    assert_eq!(
        result["acknowledged_head"],
        serde_json::to_value(fixture.head)?
    );
    assert_eq!(
        result["checkpoint_sha256"],
        serde_json::to_value(fixture.checkpoint)?
    );
    assert_eq!(
        result["records_as_recorded"]
            .as_array()
            .ok_or("records")?
            .len(),
        1
    );
    assert_eq!(result["records_as_recorded"][0]["state"], "active");
    assert_eq!(
        result["records_as_recorded"][0]["basis"]["policy_sha256"],
        serde_json::to_value(digest(5))?
    );
    assert_eq!(result["has_unacknowledged_tail"], false);
    assert_eq!(result["read_only"], true);
    for flag in [
        "clock_recovery_applied",
        "current_leases_evaluated",
        "policy_references_verified",
        "scientific_policy_available",
        "warning_capability",
        "protective_action_capability",
    ] {
        assert_eq!(result[flag], false, "{flag}");
    }
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains(&fixture.root().display().to_string())
    );
    assert_eq!(retained(&fixture.root())?, original);
    let text = inspect(&fixture.root(), fixture.registration, fixture.head, false)?;
    assert!(text.status.success());
    assert!(String::from_utf8_lossy(&text.stdout).contains("1 recorded decisions"));
    assert!(String::from_utf8_lossy(&text.stdout).contains("current leases unevaluated"));
    for (registration, anchor) in [
        (digest(99), fixture.head),
        (
            fixture.registration,
            DecisionLifecycleLedgerHead {
                commit_sha256: digest(99),
                ..fixture.head
            },
        ),
    ] {
        let failed = inspect(&fixture.root(), registration, anchor, true)?;
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&failed.stderr)?["status"],
            "error"
        );
        assert_eq!(retained(&fixture.root())?, original);
    }
    Ok(())
}

#[tokio::test]
async fn cli_exposes_unacknowledged_tail_without_adoption_and_never_creates_absent_roots()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture().await?;
    fs::remove_file(fixture.root().join("ack-0002.json"))?;
    let original = retained(&fixture.root())?;
    let output = inspect(&fixture.root(), fixture.registration, fixture.before, true)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["verified_head"], serde_json::to_value(fixture.head)?);
    assert_eq!(
        result["acknowledged_head"],
        serde_json::to_value(fixture.before)?
    );
    assert_eq!(result["has_unacknowledged_tail"], true);
    assert_eq!(retained(&fixture.root())?, original);
    let absent = fixture.temp.path().join("absent");
    assert!(
        !inspect(&absent, fixture.registration, fixture.before, true)?
            .status
            .success()
    );
    assert!(!absent.exists());
    Ok(())
}

#[tokio::test]
async fn cli_refuses_corrupt_history_and_active_writer_without_success_output()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture().await?;
    let held = BackendDecision::read_snapshot(fixture.root(), fixture.registration, fixture.head)?;
    let failed = inspect(&fixture.root(), fixture.registration, fixture.head, true)?;
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    drop(held);
    fs::write(
        fixture.root().join("ack-0001.json"),
        b"corrupt authored control",
    )?;
    let original = retained(&fixture.root())?;
    let failed = inspect(&fixture.root(), fixture.registration, fixture.head, true)?;
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    assert_eq!(retained(&fixture.root())?, original);
    Ok(())
}
