use super::*;
use eew_core::{
    ClockError, ClockReading, DecisionAction, DecisionBasis, DecisionDraft, DecisionLifecycleState,
    DecisionPolicyClass, DecisionRevisionCause, DecisionTargetRef, ManualClock,
};
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use std::{error::Error, sync::Mutex};
use tempfile::TempDir;

pub(crate) fn digest(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}
pub(crate) fn settings() -> BackendDecisionSettings {
    BackendDecisionSettings {
        evidence_class: EvidenceClass::SyntheticFaultInjection,
        producer: DecisionLifecycleProducer {
            software_sha256: digest(3),
            configuration_sha256: digest(4),
        },
        max_decisions: 8,
        max_targets: 4,
        max_evidence_refs: 4,
        max_event_refs: 4,
        max_commits: 32,
        max_storage_bytes: 1_048_576,
    }
}
pub(crate) fn clock(monotonic: u64) -> Result<Arc<ManualClock>, Box<dyn Error>> {
    Ok(Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_000)?),
        MonotonicTimestamp::from_nanos(monotonic),
    )))
}
pub(crate) fn issue() -> DecisionLifecycleCommand {
    DecisionLifecycleCommand::Issue(DecisionDraft {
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
        level: 2,
        lease: DurationNanos::from_nanos(100),
    })
}
pub(crate) async fn completed(
    manager: &mut BackendDecision,
) -> Result<DecisionLifecycleCommitReceipt, Box<dyn Error>> {
    let wait = async {
        loop {
            if let Some(receipt) = manager.poll()? {
                return Ok::<_, BackendDecisionError>(receipt);
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    };
    Ok(tokio::time::timeout(std::time::Duration::from_secs(5), wait).await??)
}
type RetainedFiles = Vec<(PathBuf, Vec<u8>)>;
fn retained(root: &Path) -> Result<RetainedFiles, Box<dyn Error>> {
    let mut result = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            result.extend(retained(&path)?);
        } else if entry.file_name() != ".eew-local-decision.lock" {
            result.push((path.clone(), fs::read(&path)?));
        }
    }
    result.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(result)
}
fn assert_retained(old: &[(PathBuf, Vec<u8>)]) -> Result<(), Box<dyn Error>> {
    for (path, bytes) in old {
        assert_eq!(&fs::read(path)?, bytes, "{}", path.display());
    }
    Ok(())
}

#[tokio::test]
async fn cache_adopts_exact_acknowledged_batches_and_recovery_keeps_identity()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("decisions");
    let mut manager =
        BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let initial = manager.owner().clone();
    let head = manager.head();
    let registration = manager.registration_sha256();
    manager.submit(issue())?;
    assert_eq!(manager.owner(), &initial);
    assert_eq!(manager.head(), head);
    assert!(matches!(
        manager.submit(issue()),
        Err(BackendDecisionError::Busy)
    ));
    let receipt = completed(&mut manager).await?;
    assert_eq!(manager.owner(), receipt.checkpoint());
    assert_eq!(manager.checkpoint_sha256(), receipt.checkpoint_sha256);
    let ack: Acknowledgement = serde_json::from_slice(&read_control(&root.join("ack-0002.json"))?)?;
    assert_eq!(ack.head, receipt.head);
    let old = retained(&root)?;
    manager.close().await?;
    let mut changed = settings();
    changed.producer.software_sha256 = digest(99);
    let mut manager =
        BackendDecision::open_or_create(&root, changed.clone(), digest(77), digest(90), clock(1)?)?;
    assert_eq!(manager.registration_sha256(), registration);
    let record = manager.records().next().ok_or("decision")?;
    assert_eq!(record.identity.decision_id.authority_sha256, digest(1));
    assert_eq!(record.state, DecisionLifecycleState::Expired);
    assert_eq!(record.cause, DecisionRevisionCause::ClockEpochChanged);
    assert_eq!(record.basis, receipt.revisions[0].basis);
    assert_retained(&old)?;
    let recovery: serde_json::Value = serde_json::from_slice(&fs::read(
        root.join("ledger/commit-00000000000000000004.json"),
    )?)?;
    assert_eq!(
        recovery["producer"],
        serde_json::to_value(changed.producer)?
    );
    manager.submit(issue())?;
    assert_eq!(
        completed(&mut manager).await?.revisions[0]
            .identity
            .decision_id
            .sequence,
        2
    );
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn publication_verifies_both_durable_objects_without_taking_writer_lock()
-> Result<(), Box<dyn Error>> {
    use eew_protocol::BackendMode;

    let temp = TempDir::new()?;
    let root = temp.path().join("decisions");
    let mut manager =
        BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let startup = manager.view(BackendMode::LiveShadow)?;
    BackendDecision::verify_fresh_publication(&root, &startup, None, &[])?;
    manager.submit(issue())?;
    let receipt = completed(&mut manager).await?;
    let published = manager.view(BackendMode::LiveShadow)?;
    let preceding = Some(startup.acknowledged_head);
    BackendDecision::verify_fresh_publication(&root, &published, preceding, &receipt.revisions)?;
    assert!(BackendDecision::verify_fresh_publication(&root, &published, preceding, &[]).is_err());
    let mut changed = published.clone();
    changed.checkpoint_sha256 = digest(81);
    assert!(
        BackendDecision::verify_fresh_publication(&root, &changed, preceding, &receipt.revisions)
            .is_err()
    );
    manager.close().await?;

    let ack = root.join("ack-0002.json");
    let bytes = fs::read(&ack)?;
    fs::remove_file(&ack)?;
    assert!(
        BackendDecision::verify_fresh_publication(&root, &published, preceding, &receipt.revisions)
            .is_err()
    );
    fs::write(&ack, bytes)?;
    let commit = root.join("ledger/commit-00000000000000000003.json");
    fs::remove_file(commit)?;
    assert!(
        BackendDecision::verify_fresh_publication(&root, &published, preceding, &receipt.revisions)
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn terminal_prune_publication_binds_exact_stamped_command_and_preserves_allocator()
-> Result<(), Box<dyn Error>> {
    use eew_protocol::BackendMode;

    let temp = TempDir::new()?;
    let root = temp.path().join("decisions");
    let time = clock(10)?;
    let mut manager =
        BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), time.clone())?;
    manager.submit(issue())?;
    let original = completed(&mut manager).await?.revisions[0].identity;
    time.advance(DurationNanos::from_nanos(100))?;
    manager.submit(DecisionLifecycleCommand::ExpireDue)?;
    let terminal = completed(&mut manager).await?.revisions[0].identity;
    let preceding = manager.head();
    let old = retained(&root)?;
    let at = time.now()?;
    manager.submit(DecisionLifecycleCommand::PruneTerminal { expected: terminal })?;
    assert!(completed(&mut manager).await?.revisions.is_empty());
    let pruned = manager.view(BackendMode::OfflineDemo)?;

    BackendDecision::verify_fresh_terminal_prune(&root, &pruned, preceding, terminal, at)?;
    assert!(
        BackendDecision::verify_fresh_terminal_prune(&root, &pruned, preceding, original, at)
            .is_err()
    );
    time.advance(DurationNanos::from_nanos(1))?;
    assert!(
        BackendDecision::verify_fresh_terminal_prune(
            &root,
            &pruned,
            preceding,
            terminal,
            time.now()?
        )
        .is_err()
    );
    let owner = pruned.recorded_owner()?.ok_or("pruned checkpoint")?;
    assert!(owner.record(original.decision_id).is_none());
    assert_eq!(
        owner.next_decision_sequence(),
        original.decision_id.sequence + 1
    );
    manager.submit(issue())?;
    let next = completed(&mut manager).await?.revisions[0].identity;
    assert_eq!(next.decision_id.sequence, owner.next_decision_sequence());
    assert_retained(&old)?;
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn acknowledgement_failure_holds_cache_then_verified_reopen_adopts_tail()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("decisions");
    let mut manager =
        BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let head = manager.head();
    let registration = manager.registration_sha256();
    let bytes = fs::read(root.join("registration.json"))?;
    fs::write(root.join("registration.json"), b"authored corruption")?;
    manager.submit(issue())?;
    assert!(completed(&mut manager).await.is_err());
    assert!(manager.faulted());
    assert_eq!(manager.head(), head);
    assert_eq!(manager.records().len(), 0);
    assert!(matches!(
        manager.submit(issue()),
        Err(BackendDecisionError::NeedsRecovery)
    ));
    manager.close().await?;
    fs::write(root.join("registration.json"), &bytes)?;
    let old = retained(&root)?;
    let snapshot = BackendDecision::read_snapshot(&root, registration, head)?;
    assert!(snapshot.has_unacknowledged_tail());
    assert_eq!(
        snapshot
            .ledger()
            .owner()
            .records()
            .next()
            .ok_or("tail")?
            .state,
        DecisionLifecycleState::Active
    );
    assert_retained(&old)?;
    drop(snapshot);
    let mut manager =
        BackendDecision::open_or_create(&root, settings(), digest(77), digest(2), clock(10)?)?;
    assert!(!manager.faulted());
    assert_eq!(manager.head().sequence, 3);
    assert_eq!(manager.records().len(), 1);
    manager.submit(issue())?;
    assert_eq!(
        completed(&mut manager).await?.revisions[0]
            .identity
            .decision_id
            .sequence,
        2
    );
    assert_retained(&old)?;
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn earlier_acknowledgement_loss_is_refused_before_receipt_adoption()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("decisions");
    let mut manager =
        BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    manager.submit(issue())?;
    completed(&mut manager).await?;
    let owner = manager.owner().clone();
    let head = manager.head();
    let original = fs::read(root.join("ack-0001.json"))?;
    fs::remove_file(root.join("ack-0001.json"))?;
    manager.submit(issue())?;
    assert!(completed(&mut manager).await.is_err());
    assert_eq!(manager.owner(), &owner);
    assert_eq!(manager.head(), head);
    assert!(manager.faulted());
    manager.close().await?;
    fs::write(root.join("ack-0001.json"), original)?;
    let manager =
        BackendDecision::open_or_create(&root, settings(), digest(99), digest(2), clock(10)?)?;
    assert_eq!(manager.records().len(), 2);
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn invalid_producer_commands_preserve_cache_and_do_not_poison_storage()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("decisions");
    let mut manager =
        BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    manager.submit(issue())?;
    let receipt = completed(&mut manager).await?;
    let owner = manager.owner().clone();
    let old = retained(&root)?;
    let record = &receipt.revisions[0];
    manager.submit(DecisionLifecycleCommand::Revise {
        expected: record.identity,
        action: DecisionAction::Escalate,
        draft: DecisionDraft {
            basis: record.basis.clone(),
            level: record.level,
            lease: DurationNanos::from_nanos(100),
        },
    })?;
    assert!(completed(&mut manager).await.is_err());
    assert!(!manager.faulted());
    assert_eq!(manager.owner(), &owner);
    assert_eq!(retained(&root)?, old);
    manager.submit(DecisionLifecycleCommand::Cancel {
        expected: record.identity,
        basis: record.basis.clone(),
    })?;
    assert_eq!(
        completed(&mut manager).await?.revisions[0].state,
        DecisionLifecycleState::Cancelled
    );
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn registered_genesis_interruption_finishes_without_reinitializing_history()
-> Result<(), Box<dyn Error>> {
    for partial in [false, true] {
        let temp = TempDir::new()?;
        let root = temp.path().join("decisions");
        fs::create_dir(&root)?;
        let settings = settings();
        let registration = Registration {
            schema_version: BACKEND_DECISION_REGISTRATION_SCHEMA.to_owned(),
            authority_sha256: digest(1),
            genesis_epoch_sha256: digest(2),
            settings: settings.clone(),
            genesis: DecisionLifecycleLedger::expected_genesis_head(
                settings.config(digest(1))?,
                digest(2),
            )?,
            continuation: None,
        };
        write_control(
            &root,
            "registration.json",
            &serde_json::to_vec(&registration)?,
        )?;
        if partial {
            fs::create_dir(root.join("ledger"))?;
            fs::write(root.join("ledger/.eew-object-interrupted.tmp"), b"partial")?;
            fs::write(root.join(".eew-object-control.tmp"), b"partial control")?;
        }
        let old = retained(&root)?;
        let manager = BackendDecision::open_or_create(
            &root,
            settings.clone(),
            digest(77),
            digest(9),
            clock(1)?,
        )?;
        assert_eq!(manager.owner().authority_sha256(), digest(1));
        assert_retained(&old)?;
        manager.close().await?;
        fs::remove_file(root.join("ledger/commit-00000000000000000001.json"))?;
        let missing = retained(&root)?;
        assert!(
            BackendDecision::open_or_create(&root, settings, digest(1), digest(2), clock(10)?)
                .is_err()
        );
        assert_eq!(retained(&root)?, missing);
    }
    Ok(())
}

#[tokio::test]
async fn full_ledger_remains_inspectable_and_refuses_recovery_or_cache_adoption()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("decisions");
    let mut settings = settings();
    settings.max_commits = 3;
    let mut manager =
        BackendDecision::open_or_create(&root, settings.clone(), digest(1), digest(2), clock(10)?)?;
    manager.submit(issue())?;
    completed(&mut manager).await?;
    let head = manager.head();
    let registration = manager.registration_sha256();
    let owner = manager.owner().clone();
    manager.submit(issue())?;
    assert!(completed(&mut manager).await.is_err());
    assert!(manager.faulted());
    assert_eq!(manager.owner(), &owner);
    manager.close().await?;
    let old = retained(&root)?;
    let snapshot = BackendDecision::read_snapshot(&root, registration, head)?;
    assert_eq!(snapshot.ledger().owner(), &owner);
    assert!(!snapshot.has_unacknowledged_tail());
    assert_retained(&old)?;
    drop(snapshot);
    assert!(
        BackendDecision::open_or_create(&root, settings, digest(99), digest(90), clock(1)?)
            .is_err()
    );
    assert_eq!(retained(&root)?, old);
    Ok(())
}

#[tokio::test]
async fn registration_acknowledgement_chain_and_external_anchors_fail_closed()
-> Result<(), Box<dyn Error>> {
    for defect in [
        "registration",
        "schema",
        "namespace",
        "limits",
        "gap",
        "head",
        "old_anchor",
        "foreign_registration",
        "ledger_tail",
        "unknown",
        "nonregular",
        "oversized",
        "producer_mode",
    ] {
        let temp = TempDir::new()?;
        let root = temp.path().join("decisions");
        let mut manager =
            BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
        manager.submit(issue())?;
        completed(&mut manager).await?;
        let mut head = manager.head();
        let mut registration_hash = manager.registration_sha256();
        manager.close().await?;
        let mut configuration = settings();
        match defect {
            "registration" => {
                fs::remove_file(root.join("registration.json"))?;
            }
            "schema" | "namespace" | "limits" => {
                let mut record = read_registration(&root)?;
                match defect {
                    "schema" => {
                        record.schema_version =
                            super::super::lifecycle::BACKEND_LIFECYCLE_REGISTRATION_SCHEMA
                                .to_owned()
                    }
                    "namespace" => record.authority_sha256 = digest(99),
                    _ => record.settings.max_decisions = 4,
                }
                fs::write(root.join("registration.json"), serde_json::to_vec(&record)?)?;
            }
            "gap" => {
                fs::remove_file(root.join("ack-0001.json"))?;
            }
            "head" => {
                let mut ack: Acknowledgement =
                    serde_json::from_slice(&fs::read(root.join("ack-0001.json"))?)?;
                ack.head.commit_sha256 = digest(99);
                fs::write(root.join("ack-0001.json"), serde_json::to_vec(&ack)?)?;
            }
            "old_anchor" => head.commit_sha256 = digest(99),
            "foreign_registration" => registration_hash = digest(99),
            "ledger_tail" => {
                fs::write(
                    root.join("ledger/commit-00000000000000000003.json"),
                    b"corrupt",
                )?;
            }
            "unknown" => {
                fs::write(root.join("unrecognized"), b"retained")?;
            }
            "nonregular" => {
                fs::create_dir(root.join(".eew-object-directory.tmp"))?;
            }
            "oversized" => {
                fs::write(
                    root.join(".eew-object-large.tmp"),
                    vec![0; usize::try_from(MAX_CONTROL_BYTES)? + 1],
                )?;
            }
            "producer_mode" => {
                configuration.evidence_class = EvidenceClass::HistoricalScientificReplay
            }
            _ => return Err("defect".into()),
        }
        let old = retained(&root)?;
        if defect != "producer_mode" {
            assert!(
                BackendDecision::read_snapshot(&root, registration_hash, head).is_err(),
                "{defect}"
            );
        }
        if !["old_anchor", "foreign_registration"].contains(&defect) {
            assert!(
                BackendDecision::open_or_create(
                    &root,
                    configuration,
                    digest(99),
                    digest(2),
                    clock(10)?
                )
                .is_err(),
                "{defect}"
            );
        }
        assert_eq!(retained(&root)?, old, "{defect}");
    }
    Ok(())
}

#[tokio::test]
async fn bounded_control_temporaries_refuse_ack_and_preserve_tail() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("decisions");
    let mut manager =
        BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let head = manager.head();
    let registration = manager.registration_sha256();
    for index in 0..MAX_CONTROL_TEMPORARIES {
        fs::write(root.join(format!(".eew-object-{index}.tmp")), b"retained")?;
    }
    manager.submit(issue())?;
    assert!(completed(&mut manager).await.is_err());
    assert!(manager.faulted());
    assert_eq!(manager.head(), head);
    manager.close().await?;
    let old = retained(&root)?;
    let snapshot = BackendDecision::read_snapshot(&root, registration, head)?;
    assert!(snapshot.has_unacknowledged_tail());
    drop(snapshot);
    assert!(
        BackendDecision::open_or_create(&root, settings(), digest(99), digest(2), clock(10)?)
            .is_err()
    );
    assert_eq!(retained(&root)?, old);
    fs::write(root.join(".eew-object-overflow.tmp"), b"retained")?;
    assert!(BackendDecision::read_snapshot(&root, registration, head).is_err());
    Ok(())
}

#[tokio::test]
async fn close_drains_accepted_work_and_snapshot_locks_are_exclusive() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new()?;
    let root = temp.path().join("decisions");
    let mut manager =
        BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let registration = manager.registration_sha256();
    let head = manager.head();
    manager.submit(issue())?;
    assert!(BackendDecision::read_snapshot(&root, registration, head).is_err());
    manager.close().await?;
    let snapshot = BackendDecision::read_snapshot(&root, registration, head)?;
    assert_eq!(snapshot.ledger().owner().records().len(), 1);
    assert_eq!(snapshot.acknowledged_head(), snapshot.ledger().head());
    assert!(!snapshot.has_unacknowledged_tail());
    assert!(
        BackendDecision::open_or_create(&root, settings(), digest(99), digest(2), clock(10)?)
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn relative_controls_stay_bound_and_process_exit_releases_the_registered_writer()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let original = temp.path().join("original");
    let other = temp.path().join("other");
    fs::create_dir(&original)?;
    fs::create_dir(&other)?;
    let root = original.join("decisions");
    let manager =
        BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let registration = manager.registration_sha256();
    let head = manager.head();
    manager.close().await?;
    fs::create_dir(other.join("decisions"))?;
    fs::create_dir(other.join("decisions/ledger"))?;
    let old = retained(&root)?;
    for (path, bytes) in &old {
        fs::write(
            other.join("decisions").join(path.strip_prefix(&root)?),
            bytes,
        )?;
    }
    let mirror = retained(&other.join("decisions"))?;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args(["--exact", "decision::tests::relative_registered_exit_child"])
        .env("EEW_BACKEND_DECISION_ORIGINAL", &original)
        .env("EEW_BACKEND_DECISION_OTHER", &other);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output()?;
    assert_eq!(
        output.status.code(),
        Some(37),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(retained(&other.join("decisions"))?, mirror);
    assert_retained(&old)?;
    let snapshot = BackendDecision::read_snapshot(&root, registration, head)?;
    assert_eq!(snapshot.ledger().head().sequence, head.sequence + 1);
    assert_eq!(snapshot.acknowledged_head(), snapshot.ledger().head());
    assert_eq!(snapshot.ledger().owner().records().len(), 1);
    drop(snapshot);
    let mut manager =
        BackendDecision::open_or_create(&root, settings(), digest(99), digest(90), clock(1)?)?;
    assert_eq!(
        manager.records().next().ok_or("decision")?.state,
        DecisionLifecycleState::Expired
    );
    manager.submit(issue())?;
    assert_eq!(
        completed(&mut manager).await?.revisions[0]
            .identity
            .decision_id
            .sequence,
        2
    );
    manager.close().await?;
    Ok(())
}
#[tokio::test]
async fn relative_registered_exit_child() -> Result<(), Box<dyn Error>> {
    let Some(original) = std::env::var_os("EEW_BACKEND_DECISION_ORIGINAL") else {
        return Ok(());
    };
    let other = std::env::var_os("EEW_BACKEND_DECISION_OTHER").ok_or("other")?;
    std::env::set_current_dir(original)?;
    let mut manager = BackendDecision::open_or_create(
        "decisions",
        settings(),
        digest(77),
        digest(2),
        clock(10)?,
    )?;
    std::env::set_current_dir(other)?;
    manager.submit(issue())?;
    completed(&mut manager).await?;
    std::process::exit(37);
}

struct ControlledClock(Mutex<Result<ClockReading, ClockError>>);
impl Clock for ControlledClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        self.0.lock().map_err(|_| ClockError::Poisoned)?.clone()
    }
}
#[tokio::test]
async fn expiry_uses_monotonic_time_and_keeps_clock_failure_visible() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new()?;
    let reading = clock(10)?.now()?;
    let clock = Arc::new(ControlledClock(Mutex::new(Ok(reading))));
    let mut manager = BackendDecision::open_or_create(
        temp.path().join("decisions"),
        settings(),
        digest(1),
        digest(2),
        clock.clone(),
    )?;
    manager.submit(issue())?;
    completed(&mut manager).await?;
    let owner = manager.owner().clone();
    let head = manager.head();
    for at in [
        Err(ClockError::Overflow),
        Ok(ClockReading {
            monotonic: MonotonicTimestamp::from_nanos(9),
            ..reading
        }),
    ] {
        *clock.0.lock().map_err(|_| "clock")? = at;
        manager.submit_expiry_if_due()?;
        assert!(manager.lease_clock_faulted());
        assert_eq!(manager.owner(), &owner);
        assert_eq!(manager.head(), head);
        assert!(!manager.faulted());
    }
    *clock.0.lock().map_err(|_| "clock")? = Ok(reading);
    manager.submit_expiry_if_due()?;
    assert!(!manager.lease_clock_faulted());
    assert!(manager.poll()?.is_none());
    *clock.0.lock().map_err(|_| "clock")? = Ok(ClockReading {
        utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1)?),
        monotonic: MonotonicTimestamp::from_nanos(110),
    });
    manager.submit_expiry_if_due()?;
    assert_eq!(manager.owner(), &owner);
    let expired = completed(&mut manager).await?;
    assert_eq!(
        expired.revisions[0].cause,
        DecisionRevisionCause::LeaseExpired
    );
    assert_eq!(expired.revisions[0].state, DecisionLifecycleState::Expired);
    let terminal_head = manager.head();
    for _ in 0..3 {
        manager.submit_expiry_if_due()?;
        assert!(manager.poll()?.is_none());
    }
    assert_eq!(manager.head(), terminal_head);
    manager.close().await?;
    Ok(())
}

#[tokio::test]
async fn live_continuation_preserves_the_lease_clock_and_exact_acknowledged_state()
-> Result<(), Box<dyn Error>> {
    use eew_protocol::BackendMode;

    let temp = TempDir::new()?;
    let root = temp.path().join("decisions");
    let child = temp.path().join("decisions-01");
    let time = clock(10)?;
    let mut settings = settings();
    settings.evidence_class = EvidenceClass::ComponentOnly;
    let mut manager =
        BackendDecision::open_or_create(&root, settings, digest(1), digest(2), time.clone())?;
    let genesis_bytes = manager.ledger_stored_bytes();
    manager.submit(issue())?;
    let issue = completed(&mut manager).await?;
    assert_eq!(manager.ledger_stored_bytes(), issue.stored_bytes());
    assert!(issue.stored_bytes() > genesis_bytes);
    let first = issue.revisions[0].identity;
    let original = retained(&root)?;
    let previous = manager.view(BackendMode::LiveShadow)?;
    let child_path = child.clone();

    time.advance(DurationNanos::from_nanos(100))?;
    let mut manager =
        tokio::task::spawn_blocking(move || manager.continue_live(child_path, &[])).await??;
    assert_eq!(manager.head().sequence, 1);
    assert_eq!(manager.owner(), issue.checkpoint());
    assert_eq!(manager.checkpoint_sha256(), issue.checkpoint_sha256);
    let linked = manager.view(BackendMode::LiveShadow)?;
    BackendDecision::verify_live_publication_continuation(&root, &previous, &child, &linked)?;
    let mut substituted = linked.clone();
    substituted.checkpoint_sha256 = digest(9);
    assert!(
        BackendDecision::verify_live_publication_continuation(
            &root,
            &previous,
            &child,
            &substituted
        )
        .is_err()
    );
    assert_eq!(
        manager.ledger_stored_bytes(),
        fs::metadata(child.join("ledger/commit-00000000000000000001.json"))?.len()
    );
    assert_retained(&original)?;

    manager.submit_expiry_if_due()?;
    let expired = completed(&mut manager).await?;
    assert_eq!(expired.head.sequence, 2);
    assert_eq!(expired.revisions[0].identity.decision_id, first.decision_id);
    assert_eq!(
        expired.revisions[0].cause,
        eew_core::DecisionRevisionCause::LeaseExpired
    );
    let registration = manager.registration_sha256();
    let active = manager.view(BackendMode::LiveShadow)?;
    BackendDecision::verify_fresh_publication(
        &child,
        &active,
        Some(linked.acknowledged_head),
        &expired.revisions,
    )?;
    manager.close().await?;
    let recovered = BackendDecision::read_snapshot_with_predecessors(
        &child,
        registration,
        expired.head,
        std::slice::from_ref(&root),
    )?;
    assert_eq!(recovered.ledger().owner(), expired.checkpoint());
    drop(recovered);

    let staged_ancestor = temp.path().join("staged-ancestor");
    let staged = temp.path().join("staged");
    fs::create_dir(&staged_ancestor)?;
    fs::create_dir(&staged)?;
    BackendDecision::stage_published_prefix_with_predecessors(
        &child,
        &staged,
        &active,
        &[root],
        std::slice::from_ref(&staged_ancestor),
    )?;
    let staged = BackendDecision::read_snapshot_with_predecessors(
        staged,
        registration,
        expired.head,
        &[staged_ancestor],
    )?;
    assert_eq!(staged.ledger().owner(), expired.checkpoint());
    assert_retained(&original)?;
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
    let mut manager =
        BackendDecision::open_or_create(&root, settings.clone(), digest(1), digest(2), clock(10)?)?;
    let acknowledged = manager.head();
    manager.submit(issue())?;
    let tail = completed(&mut manager).await?;
    let record = manager.records().next().ok_or("record")?.clone();
    manager.close().await?;
    // Authored loss of an acknowledgement leaves the verified tail visible.
    fs::remove_file(root.join("ack-0002.json"))?;
    let registration = control_hash(&fs::read(root.join("registration.json"))?);
    let original = retained(&root)?;
    let producer = DecisionLifecycleProducer {
        software_sha256: digest(7),
        configuration_sha256: digest(8),
    };
    let snapshot = BackendDecision::continue_registered(
        &root,
        registration,
        acknowledged,
        &[],
        &child,
        producer,
    )?;
    assert_eq!(snapshot.ledger().generation(), 1);
    assert_eq!(snapshot.ledger().owner().authority_sha256(), digest(1));
    assert_eq!(snapshot.ledger().owner().records().next(), Some(&record));
    assert_eq!(
        control_hash(&snapshot.ledger().owner().checkpoint_bytes()?),
        tail.checkpoint_sha256
    );
    let child_registration = snapshot.registration_sha256();
    let first = snapshot.ledger().head();
    assert_eq!(first.sequence, 1);
    drop(snapshot);
    assert_retained(&original)?;
    assert!(BackendDecision::read_snapshot(&child, child_registration, first).is_err());
    assert!(matches!(
        BackendDecision::open_or_create(&root, settings.clone(), digest(1), digest(9), clock(1)?),
        Err(BackendDecisionError::Ledger(
            DecisionLifecycleLedgerError::Sealed
        ))
    ));
    let predecessors = [root.clone()];
    let snapshot = BackendDecision::read_snapshot_with_predecessors(
        &child,
        child_registration,
        first,
        &predecessors,
    )?;
    assert_eq!(snapshot.ledger().owner().records().next(), Some(&record));
    drop(snapshot);
    // Compatible caller-supplied producer changes apply only to new commits.
    settings.producer.software_sha256 = digest(11);
    let mut manager = BackendDecision::open_or_create_with_predecessors(
        &child,
        settings.clone(),
        digest(77),
        digest(9),
        clock(1)?,
        &predecessors,
    )?;
    assert_eq!(manager.head().sequence, 2);
    let view = manager.view(eew_protocol::BackendMode::OfflineDemo)?;
    assert_eq!(
        view.recorded_owner()?
            .ok_or("view owner")?
            .checkpoint_bytes()?,
        manager.owner().checkpoint_bytes()?
    );
    assert_eq!(
        manager.records().next().ok_or("expired")?.state,
        DecisionLifecycleState::Expired
    );
    manager.submit(issue())?;
    let receipt = completed(&mut manager).await?;
    assert_eq!(receipt.head.sequence, 3);
    assert_eq!(
        receipt.revisions[0].identity.decision_id.authority_sha256,
        digest(1)
    );
    assert_eq!(receipt.revisions[0].identity.decision_id.sequence, 2);
    manager.close().await?;
    let retry = BackendDecision::continue_registered(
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
        BackendDecision::continue_registered(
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
        BackendDecision::continue_registered(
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
    assert_retained(&original)?;
    // The child's anchor cannot excuse corruption in retained predecessor bytes.
    fs::write(
        root.join("ledger/commit-00000000000000000002.json"),
        b"corrupt fixture",
    )?;
    assert!(
        BackendDecision::read_snapshot_with_predecessors(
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
        let manager = BackendDecision::open_or_create(
            &root,
            settings.clone(),
            digest(1),
            digest(2),
            clock(10)?,
        )?;
        let head = manager.head();
        manager.close().await?;
        let registration = control_hash(&fs::read(root.join("registration.json"))?);
        let parent = BackendDecision::read_snapshot(&root, registration, head)?;
        let plan = parent.ledger().plan_continuation(settings.producer)?;
        let next: Registration = serde_json::from_value(serde_json::json!({
            "schema_version": BACKEND_DECISION_CONTINUATION_SCHEMA,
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
        let original = retained(&root)?;
        if partial_seal {
            fs::create_dir(root.join("ledger/continuation"))?;
            fs::write(
                root.join("ledger/continuation/.eew-object-interrupted.tmp"),
                b"partial",
            )?;
        }
        drop(parent);
        assert!(
            BackendDecision::open_or_create(
                &child,
                settings.clone(),
                digest(77),
                digest(9),
                clock(1)?,
            )
            .is_err()
        );
        assert!(!child.join("ledger").exists());
        let manager = BackendDecision::open_or_create_with_predecessors(
            &child,
            settings,
            digest(77),
            digest(9),
            clock(1)?,
            std::slice::from_ref(&root),
        )?;
        assert_eq!(manager.head().sequence, 2);
        manager.close().await?;
        assert_retained(&original)?;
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
        BackendDecision::open_or_create(&root, settings(), digest(1), digest(2), clock(10)?)?;
    let mut head = manager.head();
    manager.close().await?;
    let mut registration = control_hash(&fs::read(root.join("registration.json"))?);
    let mut predecessors = Vec::new();
    for generation in 1..eew_core::MAX_DECISION_LIFECYCLE_JOURNALS {
        let child = temp.path().join(format!("successor-{generation}"));
        let snapshot = BackendDecision::continue_registered(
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
        BackendDecision::continue_registered(
            &root,
            registration,
            head,
            &predecessors,
            &overflow,
            settings().producer,
        ),
        Err(BackendDecisionError::Ledger(
            DecisionLifecycleLedgerError::Capacity
        ))
    ));
    assert!(!overflow.exists());
    let final_snapshot =
        BackendDecision::read_snapshot_with_predecessors(&root, registration, head, &predecessors)?;
    let earliest = read_registration(&predecessors[0])?;
    assert!(matches!(
        BackendDecision::read_snapshot(
            &predecessors[0],
            control_hash(&fs::read(predecessors[0].join("registration.json"))?),
            earliest.genesis
        ),
        Err(BackendDecisionError::Ledger(
            DecisionLifecycleLedgerError::Locked
        ))
    ));
    let audit = final_snapshot.verify_reference_content(
        temp.path(),
        eew_core::DecisionReferenceContentLimits::new(128, 1024, 65536, 60000)?,
    )?;
    assert_eq!(audit.retained_journals, Some(8));
    assert_eq!(audit.retained_commits, 9);
    assert!(!audit.all_content_digests_match);
    assert!(audit.references.iter().all(
        |row| row.first_journal_generation == Some(0) && row.last_journal_generation == Some(7)
    ));
    drop(final_snapshot);
    let mut wrong_order = predecessors.clone();
    wrong_order.reverse();
    assert!(
        BackendDecision::read_snapshot_with_predecessors(&root, registration, head, &wrong_order,)
            .is_err()
    );
    fs::remove_file(predecessors[0].join("ledger/continuation/seal.json"))?;
    assert!(
        BackendDecision::read_snapshot_with_predecessors(&root, registration, head, &predecessors,)
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn published_recovery_expires_only_the_pinned_revision_and_withholds_the_tail()
-> Result<(), Box<dyn Error>> {
    use eew_protocol::BackendMode;

    let temp = TempDir::new()?;
    let root = temp.path().join("original");
    let mut settings = settings();
    settings.evidence_class = EvidenceClass::ComponentOnly;
    let mut original =
        BackendDecision::open_or_create(&root, settings.clone(), digest(1), digest(2), clock(10)?)?;
    let empty = original.view(BackendMode::LiveShadow)?;
    original.submit(issue())?;
    let issued = completed(&mut original).await?.revisions[0].clone();
    let published = original.view(BackendMode::LiveShadow)?;
    let DecisionLifecycleCommand::Issue(mut draft) = issue() else {
        return Err("expected issue command".into());
    };
    draft.basis.evaluation_sha256 = digest(83);
    original.submit(DecisionLifecycleCommand::Revise {
        expected: issued.identity,
        action: DecisionAction::Update,
        draft,
    })?;
    assert_eq!(
        completed(&mut original).await?.revisions[0]
            .identity
            .revision,
        2
    );
    original.submit(issue())?;
    assert_eq!(
        completed(&mut original).await?.revisions[0]
            .identity
            .decision_id
            .sequence,
        2
    );
    let live_copy = temp.path().join("live-copy");
    fs::create_dir(&live_copy)?;
    assert!(matches!(
        BackendDecision::stage_published_prefix(&root, &live_copy, &published),
        Err(BackendDecisionError::Ledger(
            DecisionLifecycleLedgerError::Locked
        ))
    ));
    original.close().await?;
    let before = retained(&root)?;
    settings.producer.software_sha256 = digest(90);

    for (name, prior) in [("published", published), ("empty", empty)] {
        let staged = temp.path().join(format!("{name}-stage"));
        let successor = temp.path().join(format!("{name}-retirement"));
        fs::create_dir(&staged)?;
        BackendDecision::stage_published_prefix(&root, &staged, &prior)?;
        drop(BackendDecision::continue_registered(
            &staged,
            prior.registration_sha256,
            prior.acknowledged_head,
            &[],
            &successor,
            settings.producer,
        )?);
        let recovered = BackendDecision::open_or_create_with_predecessors(
            &successor,
            settings.clone(),
            digest(1),
            digest(91),
            clock(1)?,
            std::slice::from_ref(&staged),
        )?;
        let view = recovered.view(BackendMode::LiveShadow)?;
        recovered.close().await?;
        BackendDecision::verify_published_recovery(&staged, &prior, &successor, &view)?;
        let records = view.recorded_owner()?.ok_or("recovered owner")?;
        if name == "published" {
            assert_eq!(records.records().len(), 1);
            let expired = records
                .records()
                .next()
                .ok_or("recovered published issue")?;
            assert_eq!(expired.identity.decision_id, issued.identity.decision_id);
            assert_eq!(expired.identity.revision, 2);
            assert_eq!(expired.basis, issued.basis);
            assert_eq!(expired.state, DecisionLifecycleState::Expired);
            assert_eq!(expired.cause, DecisionRevisionCause::ClockEpochChanged);
        } else {
            assert_eq!(records.records().len(), 0);
        }
        let mut changed = view;
        changed.acknowledged_head.commit_sha256 = digest(254);
        assert!(
            BackendDecision::verify_published_recovery(&staged, &prior, &successor, &changed)
                .is_err()
        );
    }
    assert_eq!(retained(&root)?, before);
    Ok(())
}
