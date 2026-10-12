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
pub(crate) async fn completed(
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

#[tokio::test]
async fn recorded_view_is_exact_preack_excluded_and_refuses_false_qualifications()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("backend");
    let manual = clock(10)?;
    let mut manager =
        BackendLifecycle::open_or_create(&root, settings(), digest(1), digest(2), manual.clone())?;
    let before = manager.view(eew_protocol::BackendMode::OfflineDemo)?;
    assert_eq!(before.recorded_owner()?.ok_or("owner")?.records().len(), 0);
    manager.submit(birth())?;
    assert_eq!(
        manager.view(eew_protocol::BackendMode::OfflineDemo)?,
        before
    );
    let receipt = completed(&mut manager).await?;
    let view = manager.view(eew_protocol::BackendMode::OfflineDemo)?;
    let owner = view.recorded_owner()?.ok_or("owner")?;
    assert_eq!(owner, *receipt.checkpoint());
    assert_eq!(view.acknowledged_head, receipt.head);
    assert_eq!(view.checkpoint_sha256, receipt.checkpoint_sha256);
    let encoded = serde_json::to_vec(&view)?;
    let roundtrip: LifecycleView = serde_json::from_slice(&encoded)?;
    assert_eq!(roundtrip.recorded_owner()?, Some(owner));
    for defect in [
        "hash",
        "namespace",
        "canonical",
        "warning",
        "age",
        "lease",
        "source",
        "generation",
    ] {
        let mut invalid = view.clone();
        match defect {
            "hash" => invalid.checkpoint_sha256 = digest(99),
            "namespace" => invalid.authority_sha256 = digest(99),
            "canonical" => {
                let data = invalid.data.as_mut().ok_or("data")?;
                data.checkpoint.push(' ');
                invalid.checkpoint_sha256 = control_hash(data.checkpoint.as_bytes());
            }
            "warning" => invalid.warning_capability = true,
            "age" => invalid.data_age_nanos = Some(0),
            "lease" => invalid.current_leases_evaluated = true,
            "source" => invalid.scientific_source_available = true,
            "generation" => invalid.journal_generation = eew_core::MAX_EVENT_LIFECYCLE_JOURNALS,
            _ => return Err("defect".into()),
        }
        assert!(invalid.recorded_owner().is_err(), "{defect}");
    }
    let mismatch = manager.view(eew_protocol::BackendMode::ArchiveReplay)?;
    assert_eq!(mismatch.scope, LifecycleViewScope::ModeMismatch);
    assert!(mismatch.recorded_owner()?.is_none());
    let head = manager.head();
    for _ in 0..3 {
        manager.submit_expiry_if_due()?;
        assert!(manager.poll()?.is_none());
    }
    assert_eq!(manager.head(), head);
    manual.advance(DurationNanos::from_nanos(200))?;
    manager.submit_expiry_if_due()?;
    assert_eq!(manager.head(), head);
    completed(&mut manager).await?;
    assert_eq!(
        manager.records().next().ok_or("expired")?.state,
        EventLifecycleState::Expired
    );
    let expired = manager.head();
    for _ in 0..3 {
        manager.submit_expiry_if_due()?;
        assert!(manager.poll()?.is_none());
    }
    assert_eq!(manager.head(), expired);
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn full_continuation_preserves_recorded_state_then_acknowledges_new_clock_recovery()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("backend");
    let child = temp.path().join("successor");
    let mut settings = settings();
    settings.max_commits = 3;
    let mut manager = BackendLifecycle::open_or_create(
        &root,
        settings.clone(),
        digest(1),
        digest(2),
        clock(10)?,
    )?;
    let acknowledged = manager.head();
    manager.submit(birth())?;
    let tail = completed(&mut manager).await?;
    let record = manager.records().next().ok_or("record")?.clone();
    manager.close().await?;
    // Authored loss of an acknowledgement leaves the verified tail visible.
    fs::remove_file(root.join("ack-0002.json"))?;
    let registration = control_hash(&fs::read(root.join("registration.json"))?);
    let original = retained_files(&root)?;
    let producer = EventLifecycleProducer {
        software_sha256: digest(7),
        configuration_sha256: digest(8),
    };
    let snapshot = BackendLifecycle::continue_registered(
        &root,
        registration,
        acknowledged,
        &[],
        &child,
        producer,
    )?;
    assert_eq!(snapshot.ledger().generation(), 1);
    assert_eq!(snapshot.authority_sha256(), digest(1));
    assert_eq!(snapshot.ledger().owner().records().next(), Some(&record));
    assert_eq!(
        control_hash(&snapshot.ledger().owner().checkpoint_bytes()?),
        tail.checkpoint_sha256
    );
    let child_registration = snapshot.registration_sha256();
    let first = snapshot.ledger().head();
    assert_eq!(first.sequence, 1);
    drop(snapshot);
    assert_eq!(retained_files(&root)?, original);
    assert!(BackendLifecycle::read_snapshot(&child, child_registration, first).is_err());
    assert!(matches!(
        BackendLifecycle::open_or_create(&root, settings.clone(), digest(1), digest(9), clock(1)?),
        Err(BackendLifecycleError::Ledger(
            EventLifecycleLedgerError::Sealed
        ))
    ));
    let predecessors = [root.clone()];
    let snapshot = BackendLifecycle::read_snapshot_with_predecessors(
        &child,
        child_registration,
        first,
        &predecessors,
    )?;
    assert_eq!(snapshot.ledger().owner().records().next(), Some(&record));
    drop(snapshot);
    // Compatible caller-supplied producer changes apply only to new commits.
    settings.producer.software_sha256 = digest(11);
    let mut manager = BackendLifecycle::open_or_create_with_predecessors(
        &child,
        settings.clone(),
        digest(77),
        digest(9),
        clock(1)?,
        &predecessors,
    )?;
    assert_eq!(manager.head().sequence, 2);
    assert_eq!(
        manager.records().next().ok_or("expired")?.state,
        EventLifecycleState::Expired
    );
    manager.submit(birth())?;
    let receipt = completed(&mut manager).await?;
    assert_eq!(receipt.head.sequence, 3);
    assert_eq!(
        receipt.revisions[0].identity.event_id.authority_sha256,
        digest(1)
    );
    assert_eq!(receipt.revisions[0].identity.event_id.sequence, 2);
    manager.close().await?;
    let retry = BackendLifecycle::continue_registered(
        &root,
        registration,
        acknowledged,
        &[],
        &child,
        producer,
    )?;
    assert_eq!(retry.ledger().head(), receipt.head);
    drop(retry);
    let duplicate = temp.path().join("duplicate-identity");
    assert!(
        BackendLifecycle::continue_registered(
            &root,
            registration,
            acknowledged,
            &[],
            &duplicate,
            producer,
        )
        .is_err()
    );
    assert!(!duplicate.exists());
    let conflict = temp.path().join("conflict");
    assert!(
        BackendLifecycle::continue_registered(
            &root,
            registration,
            acknowledged,
            &[],
            &conflict,
            settings.producer,
        )
        .is_err()
    );
    assert!(!conflict.exists());
    assert_eq!(retained_files(&root)?, original);
    // The child's anchor cannot excuse corruption in retained predecessor bytes.
    fs::write(
        root.join("ledger/commit-00000000000000000002.json"),
        b"corrupt fixture",
    )?;
    assert!(
        BackendLifecycle::read_snapshot_with_predecessors(
            &child,
            child_registration,
            first,
            &predecessors,
        )
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn registered_interrupted_handoff_resumes_only_with_verified_predecessors()
-> Result<(), Box<dyn Error>> {
    for partial_seal in [false, true] {
        let temp = TempDir::new()?;
        let root = temp.path().join("backend");
        let child = temp.path().join("successor");
        let settings = settings();
        let manager = BackendLifecycle::open_or_create(
            &root,
            settings.clone(),
            digest(1),
            digest(2),
            clock(10)?,
        )?;
        let head = manager.head();
        manager.close().await?;
        let registration = control_hash(&fs::read(root.join("registration.json"))?);
        let parent = BackendLifecycle::read_snapshot(&root, registration, head)?;
        let plan = parent.ledger().plan_continuation(settings.producer)?;
        let next: Registration = serde_json::from_value(serde_json::json!({
            "schema_version": BACKEND_LIFECYCLE_CONTINUATION_SCHEMA,
            "authority_sha256": digest(1),
            "genesis_epoch_sha256": digest(2),
            "settings": settings,
            "genesis": plan.head(),
            "continuation": {
                "generation": 1,
                "registration_sha256": registration,
                "head": head,
                "checkpoint_sha256": control_hash(&parent.ledger().owner().checkpoint_bytes()?),
            },
        }))?;
        fs::create_dir(&child)?;
        write_control(&child, "registration.json", &serde_json::to_vec(&next)?)?;
        let original = retained_files(&root)?;
        if partial_seal {
            fs::create_dir(root.join("ledger/continuation"))?;
            fs::write(
                root.join("ledger/continuation/.eew-object-interrupted.tmp"),
                b"partial",
            )?;
        }
        drop(parent);
        assert!(
            BackendLifecycle::open_or_create(
                &child,
                settings.clone(),
                digest(77),
                digest(9),
                clock(1)?,
            )
            .is_err()
        );
        assert!(!child.join("ledger").exists());
        let manager = BackendLifecycle::open_or_create_with_predecessors(
            &child,
            settings,
            digest(77),
            digest(9),
            clock(1)?,
            std::slice::from_ref(&root),
        )?;
        assert_eq!(manager.head().sequence, 2);
        manager.close().await?;
        assert_eq!(retained_files(&root)?, original);
        if partial_seal {
            assert_eq!(
                fs::read(root.join("ledger/continuation/.eew-object-interrupted.tmp"))?,
                b"partial"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn retained_chain_is_bounded_and_wrong_order_or_missing_seal_is_refused()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let mut root = temp.path().join("base");
    let manager =
        BackendLifecycle::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let mut head = manager.head();
    manager.close().await?;
    let mut registration = control_hash(&fs::read(root.join("registration.json"))?);
    let mut predecessors = Vec::new();
    for generation in 1..eew_core::MAX_EVENT_LIFECYCLE_JOURNALS {
        let child = temp.path().join(format!("successor-{generation}"));
        let snapshot = BackendLifecycle::continue_registered(
            &root,
            registration,
            head,
            &predecessors,
            &child,
            settings().producer,
        )?;
        assert_eq!(snapshot.ledger().generation(), generation);
        registration = snapshot.registration_sha256();
        head = snapshot.ledger().head();
        drop(snapshot);
        predecessors.push(root);
        root = child;
    }
    let overflow = temp.path().join("overflow");
    assert!(matches!(
        BackendLifecycle::continue_registered(
            &root,
            registration,
            head,
            &predecessors,
            &overflow,
            settings().producer,
        ),
        Err(BackendLifecycleError::Ledger(
            EventLifecycleLedgerError::Capacity
        ))
    ));
    assert!(!overflow.exists());
    let snapshot = BackendLifecycle::read_snapshot_with_predecessors(
        &root,
        registration,
        head,
        &predecessors,
    )?;
    assert_eq!(snapshot.retained_event_journals().count(), 8);
    let first = read_registration(&predecessors[0])?;
    assert!(matches!(
        BackendLifecycle::read_snapshot(
            &predecessors[0],
            control_hash(&fs::read(predecessors[0].join("registration.json"))?),
            first.genesis
        ),
        Err(BackendLifecycleError::Ledger(
            EventLifecycleLedgerError::Locked
        ))
    ));
    drop(snapshot);
    let mut wrong_order = predecessors.clone();
    wrong_order.reverse();
    assert!(
        BackendLifecycle::read_snapshot_with_predecessors(&root, registration, head, &wrong_order,)
            .is_err()
    );
    fs::remove_file(predecessors[0].join("ledger/continuation/seal.json"))?;
    assert!(BackendLifecycle::read_snapshot_with_predecessors(
        &root, registration, head, &predecessors,
    ).is_err());
    Ok(())
}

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
            continuation: None,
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
