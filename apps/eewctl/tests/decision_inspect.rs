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
    full_fixture_with_content(false).await
}
fn content_bytes(value: u8) -> Vec<u8> {
    format!("decision-content-fixture-{value}").into_bytes()
}
fn reference_digest(value: u8, content: bool) -> ContentHash {
    if content {
        ContentHash::from_bytes(Sha256::digest(content_bytes(value)).into())
    } else {
        digest(value)
    }
}
async fn full_fixture_with_content(content: bool) -> Result<Fixture, Box<dyn Error>> {
    let temp = TempDir::new()?;
    if content {
        let artifacts = temp.path().join("artifacts");
        fs::create_dir(&artifacts)?;
        for value in [3, 4, 5, 6, 8, 9] {
            fs::write(
                artifacts.join(format!("{}.bin", reference_digest(value, true).to_hex())),
                content_bytes(value),
            )?;
        }
    }
    let settings = BackendDecisionSettings {
        evidence_class: EvidenceClass::SyntheticFaultInjection,
        producer: DecisionLifecycleProducer {
            software_sha256: reference_digest(3, content),
            configuration_sha256: reference_digest(4, content),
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
            policy_sha256: reference_digest(5, content),
            evaluation_sha256: reference_digest(6, content),
            policy_class: DecisionPolicyClass::Human,
            targets: vec![DecisionTargetRef {
                identity_sha256: reference_digest(7, content),
                snapshot_sha256: reference_digest(8, content),
            }],
            evidence_refs: vec![reference_digest(9, content)],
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
fn verify_content(
    fixture: &Fixture,
    anchor: DecisionLifecycleLedgerHead,
    json: bool,
    extra: &[&str],
) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewctl"));
    command
        .current_dir(fixture.temp.path())
        .stdin(Stdio::null())
        .args([
            "--config",
            "missing.toml",
            "decision",
            "verify-content",
            "--root",
        ])
        .arg(fixture.root())
        .args([
            "--registration-sha256",
            &fixture.registration.to_hex(),
            "--acknowledged-sequence",
            &anchor.sequence.to_string(),
            "--acknowledged-commit-sha256",
            &anchor.commit_sha256.to_hex(),
            "--artifact-root",
        ])
        .arg(fixture.temp.path().join("artifacts"))
        .args(extra);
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
async fn content_cli_matches_all_declared_bytes_and_retains_unqualified_logical_identity()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture_with_content(true).await?;
    let original = retained(&fixture.root())?;
    let output = verify_content(&fixture, fixture.head, true, &[])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        result["schema_version"],
        "eewctl.decision-content-verification/1"
    );
    assert_eq!(result["status"], "all_declared_content_bytes_match");
    assert_eq!(
        result["reference_content"]["all_content_digests_match"],
        true
    );
    assert_eq!(
        result["reference_content"]["references"]
            .as_array()
            .ok_or("references")?
            .len(),
        6
    );
    assert_eq!(
        result["reference_content"]["unverified_target_identities"],
        serde_json::to_value(vec![reference_digest(7, true)])?
    );
    assert_eq!(
        result["acknowledged_head"],
        serde_json::to_value(fixture.head)?
    );
    for flag in [
        "reference_custody_verified",
        "policy_validity_verified",
        "clock_recovery_applied",
        "current_leases_evaluated",
        "scientific_policy_available",
        "warning_capability",
        "protective_action_capability",
    ] {
        assert_eq!(result[flag], false, "{flag}");
    }
    assert_eq!(result["read_only"], true);
    assert!(
        !String::from_utf8_lossy(&output.stdout)
            .contains(&fixture.temp.path().display().to_string())
    );
    assert_eq!(retained(&fixture.root())?, original);
    let text = verify_content(&fixture, fixture.head, false, &[])?;
    assert!(text.status.success());
    assert!(String::from_utf8_lossy(&text.stdout).contains("6/6 declared artifact digests match"));
    let bad_limits = verify_content(
        &fixture,
        fixture.head,
        true,
        &["--max-unique-references", "0"],
    )?;
    assert!(!bad_limits.status.success() && bad_limits.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&bad_limits.stderr)?["status"],
        "error"
    );
    assert_eq!(retained(&fixture.root())?, original);
    Ok(())
}

#[tokio::test]
async fn content_cli_reports_each_missing_or_mismatched_artifact_and_fails()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture_with_content(true).await?;
    let artifacts = fixture.temp.path().join("artifacts");
    fs::write(
        artifacts.join(format!("{}.bin", reference_digest(5, true).to_hex())),
        b"tampered policy",
    )?;
    fs::remove_file(artifacts.join(format!("{}.bin", reference_digest(6, true).to_hex())))?;
    let original = retained(&fixture.root())?;
    let output = verify_content(&fixture, fixture.head, true, &[])?;
    assert!(!output.status.success());
    assert!(output.stderr.is_empty());
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["status"], "content_verification_incomplete");
    let references = result["reference_content"]["references"]
        .as_array()
        .ok_or("references")?;
    assert_eq!(references.len(), 6);
    for (value, status) in [(5, "hash_mismatch"), (6, "missing")] {
        let expected = serde_json::to_value(reference_digest(value, true))?;
        assert_eq!(
            references
                .iter()
                .find(|row| row["sha256"] == expected)
                .ok_or("record")?["status"],
            status
        );
    }
    assert_eq!(
        result["reference_content"]["all_content_digests_match"],
        false
    );
    assert_eq!(retained(&fixture.root())?, original);
    Ok(())
}

#[tokio::test]
async fn content_cli_checks_verified_tail_without_acknowledgement_or_adoption()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture_with_content(true).await?;
    fs::remove_file(fixture.root().join("ack-0002.json"))?;
    let original = retained(&fixture.root())?;
    let output = verify_content(&fixture, fixture.before, true, &[])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["has_unacknowledged_tail"], true);
    assert_eq!(
        result["acknowledged_head"],
        serde_json::to_value(fixture.before)?
    );
    assert_eq!(result["verified_head"], serde_json::to_value(fixture.head)?);
    assert_eq!(
        result["reference_content"]["all_content_digests_match"],
        true
    );
    assert!(
        result["reference_content"]["scope"]
            .as_str()
            .ok_or("scope")?
            .contains("verified_tail")
    );
    assert_eq!(retained(&fixture.root())?, original);
    let corrupt_anchor = DecisionLifecycleLedgerHead {
        commit_sha256: digest(99),
        ..fixture.before
    };
    let failed = verify_content(&fixture, corrupt_anchor, true, &[])?;
    assert!(!failed.status.success() && failed.stdout.is_empty());
    assert_eq!(retained(&fixture.root())?, original);
    Ok(())
}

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

fn stopped_command(
    root: &Path,
    registration: ContentHash,
    head: DecisionLifecycleLedgerHead,
    operation: &str,
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewctl"));
    command
        .stdin(Stdio::null())
        .args([
            "--json",
            "--config",
            "missing.toml",
            "decision",
            operation,
            "--root",
        ])
        .arg(root)
        .args([
            "--registration-sha256",
            &registration.to_hex(),
            "--acknowledged-sequence",
            &head.sequence.to_string(),
            "--acknowledged-commit-sha256",
            &head.commit_sha256.to_hex(),
        ]);
    command
}

#[tokio::test]
async fn continuation_cli_retains_full_history_and_audits_predecessor_bytes()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture_with_content(true).await?;
    let original = retained(&fixture.root())?;
    let child = fixture.temp.path().join("successor");
    let mut continuation = stopped_command(
        &fixture.root(),
        fixture.registration,
        fixture.before,
        "continue",
    );
    continuation.arg("--destination").arg(&child).args([
        "--software-sha256",
        &reference_digest(3, true).to_hex(),
        "--configuration-sha256",
        &reference_digest(4, true).to_hex(),
    ]);
    let result = continuation.output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(output["schema_version"], "eewctl.decision-continuation/1");
    assert_eq!(output["generation"], 1);
    assert_eq!(
        output["checkpoint_sha256"],
        serde_json::to_value(fixture.checkpoint)?
    );
    assert_eq!(output["source_closed_for_continuation"], true);
    assert_eq!(output["clock_recovery_applied"], false);
    assert_eq!(output["warning_capability"], false);
    let registration: ContentHash = serde_json::from_value(output["registration_sha256"].clone())?;
    let head: DecisionLifecycleLedgerHead =
        serde_json::from_value(output["acknowledged_head"].clone())?;
    for (path, bytes) in &original {
        assert_eq!(fs::read(path)?, *bytes);
    }
    let source_after = retained(&fixture.root())?;
    let child_before = retained(&child)?;
    let retry = continuation.output()?;
    assert!(retry.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&retry.stdout)?, output);
    let refusal = stopped_command(&child, registration, head, "inspect").output()?;
    assert!(!refusal.status.success());
    assert!(refusal.stdout.is_empty());
    let inspected = stopped_command(&child, registration, head, "inspect")
        .arg("--predecessor-root")
        .arg(fixture.root())
        .output()?;
    assert!(inspected.status.success());
    let inspected: Value = serde_json::from_slice(&inspected.stdout)?;
    assert_eq!(inspected["schema_version"], "eewctl.decision-snapshot/2");
    assert_eq!(inspected["generation"], 1);
    assert_eq!(inspected["checkpoint_sha256"], output["checkpoint_sha256"]);
    let mut audit = stopped_command(&child, registration, head, "verify-content");
    audit
        .arg("--predecessor-root")
        .arg(fixture.root())
        .arg("--artifact-root")
        .arg(fixture.temp.path().join("artifacts"));
    let result = audit.output()?;
    assert!(result.status.success());
    let result: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(
        result["schema_version"],
        "eewctl.decision-content-verification/2"
    );
    assert_eq!(result["reference_content"]["retained_commits"], 4);
    assert_eq!(result["reference_content"]["retained_journals"], 2);
    assert_eq!(
        result["reference_content"]["all_content_digests_match"],
        true
    );
    assert_eq!(retained(&fixture.root())?, source_after);
    assert_eq!(retained(&child)?, child_before);
    fs::write(
        fixture
            .root()
            .join("ledger/commit-00000000000000000001.json"),
        b"corrupt old journal",
    )?;
    let corrupt = audit.output()?;
    assert!(!corrupt.status.success());
    assert!(corrupt.stdout.is_empty());
    Ok(())
}
