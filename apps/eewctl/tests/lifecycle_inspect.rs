//! Offline CLI reads a full registered ledger without recovery or acknowledgement.

use eew_backend::lifecycle::{BackendLifecycle, BackendLifecycleSettings};
use eew_core::{
    EventBirth, EventLifecycleCommand, EventLifecycleLedgerHead, EventLifecycleProducer,
    ManualClock,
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
    process::{Command, Output},
    sync::Arc,
};
use tempfile::TempDir;

fn digest(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}

struct Fixture {
    temp: TempDir,
    registration: ContentHash,
    before: EventLifecycleLedgerHead,
    head: EventLifecycleLedgerHead,
    checkpoint: ContentHash,
}

impl Fixture {
    fn root(&self) -> PathBuf {
        self.temp.path().join("backend")
    }
}

async fn full_fixture() -> Result<Fixture, Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("backend");
    let settings = BackendLifecycleSettings {
        evidence_class: EvidenceClass::SyntheticFaultInjection,
        producer: EventLifecycleProducer {
            software_sha256: digest(3),
            configuration_sha256: digest(4),
        },
        max_events: 8,
        max_evidence_refs: 4,
        max_lineage_refs: 4,
        max_commits: 3,
        max_storage_bytes: 1_048_576,
    };
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_000)?),
        MonotonicTimestamp::from_nanos(10),
    ));
    let mut manager =
        BackendLifecycle::open_or_create(&root, settings, digest(1), digest(2), clock)?;
    let before = manager.head();
    manager.submit(EventLifecycleCommand::Birth(EventBirth {
        evidence_refs: vec![digest(5)],
        lease: DurationNanos::from_nanos(100),
    }))?;
    let receipt = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(receipt) = manager.poll()? {
                return Ok::<_, eew_backend::lifecycle::BackendLifecycleError>(receipt);
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await??;
    manager.close().await?;
    let registration =
        ContentHash::from_bytes(Sha256::digest(fs::read(root.join("registration.json"))?).into());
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
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

fn inspect(
    root: &Path,
    registration: ContentHash,
    anchor: EventLifecycleLedgerHead,
) -> Result<Output, Box<dyn Error>> {
    Ok(Command::new(env!("CARGO_BIN_EXE_eewctl"))
        .current_dir(root.parent().ok_or("parent")?)
        .args([
            "--config",
            "missing.toml",
            "--json",
            "lifecycle",
            "inspect",
            "--root",
        ])
        .arg(root)
        .args([
            "--registration-sha256",
            &registration.to_hex(),
            "--acknowledged-sequence",
            &anchor.sequence.to_string(),
            "--acknowledged-commit-sha256",
            &anchor.commit_sha256.to_hex(),
        ])
        .output()?)
}

#[tokio::test]
async fn cli_reads_full_recorded_state_and_refuses_wrong_anchors_without_changes()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture().await?;
    let original = retained(&fixture.root())?;
    let output = inspect(&fixture.root(), fixture.registration, fixture.head)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["schema_version"], "eewctl.lifecycle-snapshot/1");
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
    assert_eq!(result["records_as_recorded"][0]["state"], "tentative");
    assert_eq!(result["has_unacknowledged_tail"], false);
    assert_eq!(result["read_only"], true);
    assert_eq!(result["clock_recovery_applied"], false);
    assert_eq!(result["current_leases_evaluated"], false);
    assert_eq!(result["warning_capability"], false);
    assert_eq!(retained(&fixture.root())?, original);
    for (registration, anchor) in [
        (digest(99), fixture.head),
        (
            fixture.registration,
            EventLifecycleLedgerHead {
                sequence: fixture.head.sequence,
                commit_sha256: digest(99),
            },
        ),
    ] {
        let output = inspect(&fixture.root(), registration, anchor)?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(error["status"], "error");
        assert_eq!(retained(&fixture.root())?, original);
    }
    Ok(())
}

#[tokio::test]
async fn cli_exposes_a_lost_ack_tail_without_repair_and_never_initializes_absent_roots()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture().await?;
    fs::remove_file(fixture.root().join("ack-0002.json"))?;
    let original = retained(&fixture.root())?;
    let output = inspect(&fixture.root(), fixture.registration, fixture.before)?;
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
    let refused = inspect(&absent, fixture.registration, fixture.before)?;
    assert!(!refused.status.success());
    assert!(!absent.exists());
    Ok(())
}
