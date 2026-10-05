use super::*;
use eew_core::{EventBirth, EventLifecycleState, ManualClock};
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use std::error::Error;
use tempfile::TempDir;

fn digest(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}
pub(crate) fn settings() -> BackendLifecycleSettings {
    BackendLifecycleSettings {
        evidence_class: EvidenceClass::SyntheticFaultInjection,
        producer: EventLifecycleProducer {
            software_sha256: digest(3),
            configuration_sha256: digest(4),
        },
        max_events: 8,
        max_evidence_refs: 4,
        max_lineage_refs: 4,
        max_commits: 32,
        max_storage_bytes: 1_048_576,
    }
}
fn clock(monotonic: u64) -> Result<Arc<ManualClock>, Box<dyn Error>> {
    Ok(Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_000)?),
        MonotonicTimestamp::from_nanos(monotonic),
    )))
}
fn birth() -> EventLifecycleCommand {
    EventLifecycleCommand::Birth(EventBirth {
        evidence_refs: vec![digest(5)],
        lease: DurationNanos::from_nanos(100),
    })
}
async fn completed(
    manager: &mut BackendLifecycle,
) -> Result<EventLifecycleCommitReceipt, Box<dyn Error>> {
    let wait = async {
        loop {
            if let Some(receipt) = manager.poll()? {
                return Ok::<_, BackendLifecycleError>(receipt);
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    };
    Ok(tokio::time::timeout(std::time::Duration::from_secs(5), wait).await??)
}

type RetainedFiles = Vec<(PathBuf, Vec<u8>)>;
fn retained_files(root: &Path) -> Result<RetainedFiles, Box<dyn Error>> {
    let mut paths = vec![];
    for directory in [root.to_owned(), root.join("ledger")] {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_file() && entry.file_name() != ".eew-event-lifecycle.lock" {
                paths.push((entry.path(), fs::read(entry.path())?));
            }
        }
    }
    paths.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(paths)
}

#[tokio::test]
async fn full_registered_snapshot_is_anchored_and_does_not_recover_or_acknowledge()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("backend");
    let mut settings = settings();
    settings.max_commits = 3;
    let mut manager = BackendLifecycle::open_or_create(
        &root,
        settings.clone(),
        digest(1),
        digest(2),
        clock(10)?,
    )?;
    manager.submit(birth())?;
    let receipt = completed(&mut manager).await?;
    let record = manager.records().next().ok_or("record")?.clone();
    manager.close().await?;
    let registration = control_hash(&fs::read(root.join("registration.json"))?);
    let original = retained_files(&root)?;
    assert!(matches!(
        BackendLifecycle::open_or_create(&root, settings, digest(1), digest(9), clock(1)?),
        Err(BackendLifecycleError::Ledger(
            EventLifecycleLedgerError::Capacity
        ))
    ));
    let snapshot = BackendLifecycle::read_snapshot(&root, registration, receipt.head)?;
    assert_eq!(snapshot.registration_sha256(), registration);
    assert_eq!(snapshot.authority_sha256(), digest(1));
    assert_eq!(
        snapshot.evidence_class(),
        EvidenceClass::SyntheticFaultInjection
    );
    assert_eq!(snapshot.acknowledged_head(), receipt.head);
    assert_eq!(snapshot.ledger().head(), receipt.head);
    assert!(!snapshot.has_unacknowledged_tail());
    assert_eq!(snapshot.ledger().owner().records().next(), Some(&record));
    assert_eq!(retained_files(&root)?, original);
    assert!(matches!(
        BackendLifecycle::read_snapshot(&root, registration, receipt.head),
        Err(BackendLifecycleError::Ledger(
            EventLifecycleLedgerError::Locked
        ))
    ));
    drop(snapshot);
    for (registered, acknowledged) in [
        (digest(99), receipt.head),
        (
            registration,
            EventLifecycleLedgerHead {
                sequence: receipt.head.sequence,
                commit_sha256: digest(99),
            },
        ),
    ] {
        assert!(matches!(
            BackendLifecycle::read_snapshot(&root, registered, acknowledged),
            Err(BackendLifecycleError::InvalidControl)
        ));
    }
    assert_eq!(retained_files(&root)?, original);
    Ok(())
}

#[tokio::test]
async fn registered_snapshot_preserves_a_verified_unacknowledged_tail() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new()?;
    let root = temp.path().join("backend");
    let settings = settings();
    let manager = BackendLifecycle::open_or_create(
        &root,
        settings.clone(),
        digest(1),
        digest(2),
        clock(10)?,
    )?;
    let acknowledged = manager.head();
    manager.close().await?;
    let registration = control_hash(&fs::read(root.join("registration.json"))?);
    let injected_clock = clock(10)?;
    let (mut ledger, recovery) = EventLifecycleLedger::open(
        root.join("ledger"),
        settings.config(digest(1))?,
        acknowledged,
        digest(2),
        injected_clock.as_ref(),
    )?;
    assert!(recovery.is_none());
    let tail = ledger.apply(birth(), injected_clock.as_ref())?;
    drop(ledger);
    let original = retained_files(&root)?;
    let snapshot = BackendLifecycle::read_snapshot(&root, registration, acknowledged)?;
    assert_eq!(snapshot.acknowledged_head(), acknowledged);
    assert_eq!(snapshot.ledger().head(), tail.head);
    assert!(snapshot.has_unacknowledged_tail());
    assert_eq!(snapshot.ledger().owner().records().len(), 1);
    assert_eq!(retained_files(&root)?, original);
    drop(snapshot);
    // A caller cannot promote that tail to an acknowledged anchor by assertion.
    assert!(matches!(
        BackendLifecycle::read_snapshot(&root, registration, tail.head),
        Err(BackendLifecycleError::InvalidControl)
    ));
    assert_eq!(retained_files(&root)?, original);
    Ok(())
}

#[tokio::test]
async fn an_intermediate_acknowledgement_must_name_an_actual_verified_commit()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("backend");
    let mut manager =
        BackendLifecycle::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let anchor = manager.head();
    for _ in 0..2 {
        manager.submit(birth())?;
        let _receipt = completed(&mut manager).await?;
    }
    manager.close().await?;
    let registration = control_hash(&fs::read(root.join("registration.json"))?);
    let middle_path = root.join("ack-0002.json");
    let mut middle: Acknowledgement = serde_json::from_slice(&read_control(&middle_path)?)?;
    middle.head.commit_sha256 = digest(99);
    fs::write(&middle_path, serde_json::to_vec(&middle)?)?;
    let last_path = root.join("ack-0003.json");
    let mut last: Acknowledgement = serde_json::from_slice(&read_control(&last_path)?)?;
    last.previous_head = middle.head;
    fs::write(&last_path, serde_json::to_vec(&last)?)?;
    let original = retained_files(&root)?;
    assert!(matches!(
        BackendLifecycle::read_snapshot(&root, registration, anchor),
        Err(BackendLifecycleError::InvalidControl)
    ));
    assert!(matches!(
        BackendLifecycle::open_or_create(&root, settings(), digest(1), digest(9), clock(1)?),
        Err(BackendLifecycleError::InvalidControl)
    ));
    assert_eq!(retained_files(&root)?, original);
    Ok(())
}

#[tokio::test]
async fn relative_backend_writer_keeps_ledger_and_controls_in_the_registered_directory()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let original = temp.path().join("original");
    let other = temp.path().join("other");
    fs::create_dir(&original)?;
    fs::create_dir(&other)?;
    let manager = BackendLifecycle::open_or_create(
        original.join("backend"),
        settings(),
        digest(1),
        digest(2),
        clock(10)?,
    )?;
    let anchor = manager.head();
    manager.close().await?;
    fs::create_dir(other.join("backend"))?;
    fs::create_dir(other.join("backend/ledger"))?;
    for directory in [PathBuf::new(), PathBuf::from("ledger")] {
        for entry in fs::read_dir(original.join("backend").join(&directory))? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                fs::copy(
                    entry.path(),
                    other
                        .join("backend")
                        .join(&directory)
                        .join(entry.file_name()),
                )?;
            }
        }
    }
    let other_before = retained_files(&other.join("backend"))?;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "lifecycle::tests::relative_backend_writer_child",
            "--nocapture",
        ])
        .env("EEW_BACKEND_CWD_ORIGINAL", &original)
        .env("EEW_BACKEND_CWD_OTHER", &other)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(retained_files(&other.join("backend"))?, other_before);
    let root = original.join("backend");
    let registration = control_hash(&fs::read(root.join("registration.json"))?);
    let snapshot = BackendLifecycle::read_snapshot(&root, registration, anchor)?;
    assert_eq!(snapshot.ledger().head().sequence, anchor.sequence + 1);
    assert_eq!(snapshot.acknowledged_head(), snapshot.ledger().head());
    assert_eq!(snapshot.ledger().owner().records().len(), 1);
    Ok(())
}

#[tokio::test]
async fn relative_backend_writer_child() -> Result<(), Box<dyn Error>> {
    let Some(original) = std::env::var_os("EEW_BACKEND_CWD_ORIGINAL") else {
        return Ok(());
    };
    let other = std::env::var_os("EEW_BACKEND_CWD_OTHER").ok_or("other directory")?;
    std::env::set_current_dir(original)?;
    let mut manager =
        BackendLifecycle::open_or_create("backend", settings(), digest(1), digest(2), clock(10)?)?;
    std::env::set_current_dir(other)?;
    manager.submit(birth())?;
    let _receipt = completed(&mut manager).await?;
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn cache_adopts_only_acknowledged_batches_and_restart_keeps_namespace()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("backend");
    let mut manager =
        BackendLifecycle::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let initial = manager.head();
    manager.submit(birth())?;
    assert_eq!(manager.records().len(), 0);
    assert_eq!(manager.head(), initial);
    assert!(matches!(
        manager.submit(birth()),
        Err(BackendLifecycleError::Busy)
    ));
    let receipt = completed(&mut manager).await?;
    assert_eq!(manager.records().len(), 1);
    let ack: Acknowledgement = serde_json::from_slice(&read_control(&root.join("ack-0002.json"))?)?;
    assert_eq!(ack.head, receipt.head);
    let old = fs::read(root.join("ledger/commit-00000000000000000003.json"))?;
    manager.close().await?;
    let mut changed = settings();
    changed.producer.software_sha256 = digest(99);
    let mut manager =
        BackendLifecycle::open_or_create(&root, changed, digest(77), digest(9), clock(1)?)?;
    assert_eq!(
        manager
            .records()
            .next()
            .ok_or("record")?
            .identity
            .event_id
            .authority_sha256,
        digest(1)
    );
    assert_eq!(
        manager.records().next().ok_or("record")?.state,
        EventLifecycleState::Expired
    );
    assert_eq!(
        old,
        fs::read(root.join("ledger/commit-00000000000000000003.json"))?
    );
    manager.submit(birth())?;
    assert_eq!(
        completed(&mut manager).await?.revisions[0]
            .identity
            .event_id
            .sequence,
        2
    );
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn acknowledgement_failure_never_adopts_and_recovers_the_unacknowledged_tail()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("backend");
    let mut manager =
        BackendLifecycle::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let head = manager.head();
    fs::create_dir(root.join("ack-0002.json"))?;
    manager.submit(birth())?;
    assert!(completed(&mut manager).await.is_err());
    assert!(manager.faulted());
    assert_eq!(manager.head(), head);
    assert_eq!(manager.records().len(), 0);
    assert!(matches!(
        manager.submit(birth()),
        Err(BackendLifecycleError::NeedsRecovery)
    ));
    manager.close().await?;
    fs::remove_dir(root.join("ack-0002.json"))?;
    let manager =
        BackendLifecycle::open_or_create(&root, settings(), digest(66), digest(9), clock(1)?)?;
    assert_eq!(manager.records().len(), 1);
    assert_eq!(
        manager.records().next().ok_or("record")?.state,
        EventLifecycleState::Expired
    );
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn registered_initialization_finishes_empty_or_interrupted_genesis()
-> Result<(), Box<dyn Error>> {
    for partial_ledger in [false, true] {
        let temp = TempDir::new()?;
        let root = temp.path().join("backend");
        fs::create_dir(&root)?;
        let settings = settings();
        let config = settings.config(digest(1))?;
        let registration = Registration {
            schema_version: BACKEND_LIFECYCLE_REGISTRATION_SCHEMA.to_owned(),
            authority_sha256: digest(1),
            genesis_epoch_sha256: digest(2),
            settings: settings.clone(),
            genesis: EventLifecycleLedger::expected_genesis_head(config, digest(2))?,
        };
        write_control(
            &root,
            "registration.json",
            &serde_json::to_vec(&registration)?,
        )?;
        if partial_ledger {
            fs::create_dir(root.join("ledger"))?;
            fs::write(root.join("ledger/.eew-object-interrupted.tmp"), b"partial")?;
        }
        let manager =
            BackendLifecycle::open_or_create(&root, settings, digest(77), digest(9), clock(1)?)?;
        assert_eq!(manager.records().len(), 0);
        if partial_ledger {
            assert_eq!(
                fs::read(root.join("ledger/.eew-object-interrupted.tmp"))?,
                b"partial"
            );
        }
        manager.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn missing_registration_anchor_corruption_and_policy_drift_fail_closed()
-> Result<(), Box<dyn Error>> {
    for defect in ["registration", "anchor", "policy", "ledger_tail"] {
        let temp = TempDir::new()?;
        let root = temp.path().join("backend");
        let mut manager =
            BackendLifecycle::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
        manager.submit(birth())?;
        let receipt = completed(&mut manager).await?;
        manager.close().await?;
        let mut config = settings();
        match defect {
            "registration" => fs::remove_file(root.join("registration.json"))?,
            "anchor" => {
                let path = root.join("ack-0002.json");
                let mut ack: Acknowledgement = serde_json::from_slice(&read_control(&path)?)?;
                ack.head.commit_sha256 = digest(99);
                fs::write(path, serde_json::to_vec(&ack)?)?;
            }
            "policy" => config.max_events = 9,
            "ledger_tail" => fs::remove_file(
                root.join("ledger")
                    .join(format!("commit-{:020}.json", receipt.head.sequence)),
            )?,
            _ => return Err("unknown defect".into()),
        }
        assert!(
            BackendLifecycle::open_or_create(&root, config, digest(77), digest(9), clock(1)?)
                .is_err(),
            "{defect}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn closing_before_poll_drains_and_retains_the_anchor() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("backend");
    let mut manager =
        BackendLifecycle::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    manager.submit(birth())?;
    manager.close().await?;
    let manager =
        BackendLifecycle::open_or_create(&root, settings(), digest(77), digest(9), clock(1)?)?;
    assert_eq!(manager.records().len(), 1);
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn runtime_anchor_tampering_refuses_adoption() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("backend");
    let mut manager =
        BackendLifecycle::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let before = manager.head();
    fs::write(root.join("ack-0001.json"), b"corrupt anchor")?;
    manager.submit(birth())?;
    assert!(completed(&mut manager).await.is_err());
    assert_eq!(manager.head(), before);
    assert_eq!(manager.records().len(), 0);
    assert!(manager.faulted());
    manager.close().await?;
    Ok(())
}
