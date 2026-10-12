use super::*;
use crate::{
    DecisionAction, DecisionBasis, DecisionDraft, DecisionLifecycleState, DecisionPolicyClass,
    DecisionRevisionCause, DecisionTargetRef, ManualClock,
};
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use std::{error::Error, sync::mpsc as std_mpsc, time::Duration};
use tempfile::TempDir;

fn digest(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}
fn config() -> Result<DecisionLifecycleLedgerConfig, Box<dyn Error>> {
    Ok(DecisionLifecycleLedgerConfig {
        authority_sha256: digest(1),
        evidence_class: EvidenceClass::SyntheticFaultInjection,
        producer: DecisionLifecycleProducer {
            software_sha256: digest(3),
            configuration_sha256: digest(4),
        },
        lifecycle_limits: DecisionLifecycleLimits::new(8, 4, 4, 4)?,
        storage_limits: DecisionLifecycleLedgerLimits::new(64, 4 * 1024 * 1024)?,
    })
}
fn clock(monotonic: u64) -> Result<ManualClock, Box<dyn Error>> {
    Ok(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1000)?),
        MonotonicTimestamp::from_nanos(monotonic),
    ))
}
fn draft(level: u16, targets: &[u8]) -> DecisionDraft {
    DecisionDraft {
        level,
        lease: DurationNanos::from_nanos(100),
        basis: DecisionBasis {
            policy_sha256: digest(5),
            evaluation_sha256: digest(6),
            policy_class: DecisionPolicyClass::Human,
            targets: targets
                .iter()
                .map(|value| DecisionTargetRef {
                    identity_sha256: digest(*value),
                    snapshot_sha256: digest(*value),
                })
                .collect(),
            evidence_refs: vec![digest(7)],
            event_refs: vec![],
        },
    }
}
fn issue() -> DecisionLifecycleCommand {
    DecisionLifecycleCommand::Issue(draft(2, &[8]))
}
type RetainedFiles = Vec<(String, Vec<u8>)>;
fn files(root: &Path) -> Result<RetainedFiles, Box<dyn Error>> {
    let mut result = vec![];
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name() != LOCK_NAME {
            result.push((
                entry.file_name().to_string_lossy().into_owned(),
                fs::read(entry.path())?,
            ));
        }
    }
    result.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(result)
}

#[test]
fn all_action_batches_checkpoints_and_pruning_replay_without_rewriting()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let clock = clock(10)?;
    let mut ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let genesis = ledger.head().ok_or("genesis")?;
    assert_eq!(
        genesis,
        DecisionLifecycleLedger::expected_genesis_head(config, digest(2))?
    );
    let receipt = ledger.apply(issue(), &clock)?;
    assert_eq!(
        receipt.checkpoint().checkpoint_bytes()?,
        ledger.owner().checkpoint_bytes()?
    );
    assert_eq!(receipt.flush_boundary, ledger.flush_boundary());
    #[cfg(not(unix))]
    assert_eq!(
        receipt.flush_boundary,
        DecisionLifecycleLedgerFlushBoundary::FileFlushedDirectoryUnqualified
    );
    let mut expected = receipt.revisions[0].identity;
    for (action, level, targets) in [
        (DecisionAction::Update, 2, vec![8]),
        (DecisionAction::Escalate, 3, vec![8]),
        (DecisionAction::Downgrade, 1, vec![8]),
        (DecisionAction::ExpandTargets, 1, vec![9, 8]),
        (DecisionAction::ContractTargets, 1, vec![9]),
    ] {
        expected = ledger
            .apply(
                DecisionLifecycleCommand::Revise {
                    expected,
                    action,
                    draft: draft(level, &targets),
                },
                &clock,
            )?
            .revisions[0]
            .identity;
    }
    let cancelled = ledger.apply(
        DecisionLifecycleCommand::Cancel {
            expected,
            basis: draft(1, &[9]).basis,
        },
        &clock,
    )?;
    ledger.apply(
        DecisionLifecycleCommand::PruneTerminal {
            expected: cancelled.revisions[0].identity,
        },
        &clock,
    )?;
    let next = ledger.apply(issue(), &clock)?;
    assert_eq!(next.revisions[0].identity.decision_id.sequence, 2);
    clock.advance(DurationNanos::from_nanos(100))?;
    let expired = ledger.apply(DecisionLifecycleCommand::ExpireDue, &clock)?;
    assert_eq!(expired.revisions.len(), 1);
    assert_eq!(expired.revisions[0].state, DecisionLifecycleState::Expired);
    let checkpoint = ledger.owner().checkpoint_bytes()?;
    let original = files(&root)?;
    drop(ledger);
    let snapshot = DecisionLifecycleLedger::read_snapshot(&root, config, genesis)?;
    assert!(snapshot.contains_head(cancelled.head));
    assert!(snapshot.contains_head(expired.head));
    assert_eq!(snapshot.owner().checkpoint_bytes()?, checkpoint);
    assert_eq!(snapshot.head(), expired.head);
    assert_eq!(files(&root)?, original);
    let (mut reopened, recovery) = snapshot.into_writer(digest(2), &clock)?;
    assert!(recovery.is_none());
    assert_eq!(files(&root)?, original);
    assert_eq!(
        reopened.apply(issue(), &clock)?.revisions[0]
            .identity
            .decision_id
            .sequence,
        3
    );
    Ok(())
}

#[test]
fn snapshot_preserves_recorded_leases_and_recovery_is_a_separate_immutable_commit()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let mut ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let first = ledger.apply(issue(), &clock(10)?)?;
    let original = files(&root)?;
    drop(ledger);
    let snapshot = DecisionLifecycleLedger::read_snapshot(&root, config, first.head)?;
    assert_eq!(
        snapshot.owner().records().next().ok_or("record")?.state,
        DecisionLifecycleState::Active
    );
    assert_eq!(files(&root)?, original);
    let (ledger, recovery) = snapshot.into_writer(digest(2), &clock(200)?)?;
    let recovery = recovery.ok_or("recovery")?;
    assert_eq!(recovery.head.sequence, first.head.sequence + 1);
    assert_eq!(
        recovery.revisions[0].cause,
        DecisionRevisionCause::LeaseExpired
    );
    let checkpoint = ledger.owner().checkpoint_bytes()?;
    let later = files(&root)?;
    drop(ledger);
    let snapshot = DecisionLifecycleLedger::read_snapshot(&root, config, first.head)?;
    assert_eq!(snapshot.owner().checkpoint_bytes()?, checkpoint);
    assert_eq!(files(&root)?, later);
    let (mut ledger, epoch_recovery) = snapshot.into_writer(digest(99), &clock(1)?)?;
    assert!(epoch_recovery.is_some());
    assert_eq!(
        ledger.owner().records().next().ok_or("record")?,
        &recovery.revisions[0]
    );
    let new = ledger.apply(issue(), &clock(1)?)?;
    assert_eq!(new.revisions[0].identity.decision_id.sequence, 2);
    drop(ledger);
    let (ledger, reset) =
        DecisionLifecycleLedger::open(&root, config, new.head, digest(100), &clock(0)?)?;
    let reset = reset.ok_or("epoch reset")?;
    assert_eq!(reset.revisions.len(), 1);
    assert_eq!(
        reset.revisions[0].cause,
        DecisionRevisionCause::ClockEpochChanged
    );
    assert_eq!(ledger.owner().records().len(), 2);
    for (name, bytes) in original {
        assert_eq!(fs::read(root.join(name))?, bytes);
    }
    Ok(())
}

#[test]
fn full_capacity_is_inspectable_and_refused_writes_do_not_advance_state()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let mut config = config()?;
    config.storage_limits = DecisionLifecycleLedgerLimits::new(2, 4 * 1024 * 1024)?;
    let mut ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let first = ledger.apply(issue(), &clock(10)?)?;
    let before = ledger.owner().checkpoint_bytes()?;
    let original = files(&root)?;
    assert!(matches!(
        ledger.apply(issue(), &clock(11)?),
        Err(DecisionLifecycleLedgerError::Capacity)
    ));
    assert_eq!(ledger.owner().checkpoint_bytes()?, before);
    assert_eq!(ledger.head(), Some(first.head));
    assert_eq!(files(&root)?, original);
    drop(ledger);
    let snapshot = DecisionLifecycleLedger::read_snapshot(&root, config, first.head)?;
    assert_eq!(snapshot.head(), first.head);
    assert!(snapshot.stored_bytes() > 0);
    assert!(matches!(
        snapshot.into_writer(digest(99), &clock(1)?),
        Err(DecisionLifecycleLedgerError::Capacity)
    ));
    assert_eq!(files(&root)?, original);
    Ok(())
}

#[test]
fn corrupted_chain_trace_checkpoint_and_rollback_anchor_are_refused() -> Result<(), Box<dyn Error>>
{
    for mutation in 0..7 {
        let temp = TempDir::new()?;
        let root = temp.path().join("ledger");
        let config = config()?;
        let mut ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
        let genesis = ledger.head().ok_or("genesis")?;
        let first = ledger.apply(issue(), &clock(10)?)?;
        drop(ledger);
        let path = root.join(name(first.head.sequence));
        let original = fs::read(&path)?;
        let mut commit: Commit = serde_json::from_slice(&original)?;
        match mutation {
            0 => commit.previous_commit_sha256 = Some(digest(99)),
            1 => commit.checkpoint = "{}".to_owned(),
            2 => commit.revisions[0].level = 99,
            3 => commit.authority_sha256 = digest(99),
            4 => commit.lifecycle_limits_sha256 = digest(99),
            5 => commit.schema_version = "eew.event-lifecycle.commit/1".to_owned(),
            _ => {
                if let Operation::Command { command, .. } = &mut commit.operation {
                    *command = DecisionLifecycleCommand::Issue(draft(3, &[8]));
                }
            }
        }
        fs::write(&path, serde_json::to_vec(&commit)?)?;
        assert!(
            DecisionLifecycleLedger::read_snapshot(&root, config, genesis).is_err(),
            "mutation {mutation}"
        );
        fs::write(&path, &original)?;
        assert!(
            DecisionLifecycleLedger::read_snapshot(
                &root,
                config,
                DecisionLifecycleLedgerHead {
                    commit_sha256: digest(99),
                    ..first.head
                }
            )
            .is_err()
        );
        fs::remove_file(&path)?;
        assert!(DecisionLifecycleLedger::read_snapshot(&root, config, first.head).is_err());
    }
    Ok(())
}

#[test]
fn quotas_temporaries_unknown_objects_and_head_tampering_fail_before_adoption()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let mut ledger = DecisionLifecycleLedger::create(&root, config()?, digest(2))?;
    let before = ledger.owner().checkpoint_bytes()?;
    let original = files(&root)?;
    ledger.config.storage_limits = DecisionLifecycleLedgerLimits::new(64, 4096)?;
    assert!(matches!(
        ledger.apply(issue(), &clock(10)?),
        Err(DecisionLifecycleLedgerError::Capacity)
    ));
    assert_eq!(ledger.owner().checkpoint_bytes()?, before);
    assert_eq!(files(&root)?, original);
    ledger.config.storage_limits = config()?.storage_limits;
    let unknown = root.join("unrecognized");
    fs::write(&unknown, b"authored unexpected object")?;
    assert!(ledger.apply(issue(), &clock(10)?).is_err());
    fs::remove_file(unknown)?;
    fs::create_dir(root.join("commit-00000000000000000002.json"))?;
    assert!(ledger.apply(issue(), &clock(10)?).is_err());
    fs::remove_dir(root.join("commit-00000000000000000002.json"))?;
    for index in 0..MAX_UNCOMMITTED_TEMPORARIES {
        fs::write(
            root.join(format!(".eew-object-{index}.tmp")),
            b"uncommitted",
        )?;
    }
    let receipt = ledger.apply(issue(), &clock(10)?)?;
    assert_eq!(
        ledger.uncommitted_temporaries(),
        MAX_UNCOMMITTED_TEMPORARIES
    );
    let current = ledger.owner().checkpoint_bytes()?;
    fs::write(root.join(".eew-object-excess.tmp"), b"uncommitted")?;
    assert!(matches!(
        ledger.apply(issue(), &clock(10)?),
        Err(DecisionLifecycleLedgerError::Capacity)
    ));
    assert_eq!(ledger.owner().checkpoint_bytes()?, current);
    fs::remove_file(root.join(".eew-object-excess.tmp"))?;
    let path = root.join(name(receipt.head.sequence));
    let mut commit: Commit = serde_json::from_slice(&fs::read(&path)?)?;
    commit.producer.configuration_sha256 = digest(99);
    fs::write(path, serde_json::to_vec(&commit)?)?;
    assert!(matches!(
        ledger.apply(issue(), &clock(10)?),
        Err(DecisionLifecycleLedgerError::Integrity)
    ));
    assert_eq!(ledger.owner().checkpoint_bytes()?, current);
    Ok(())
}

#[test]
fn registered_genesis_can_finish_an_interruption_but_cannot_reset_history_or_foreign_data()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let anchor = DecisionLifecycleLedger::expected_genesis_head(config, digest(2))?;
    fs::create_dir(&root)?;
    fs::write(root.join(".eew-object-interrupted.tmp"), b"not committed")?;
    let original = files(&root)?;
    assert!(
        DecisionLifecycleLedger::finish_registered_creation(&root, config, digest(99), anchor)
            .is_err()
    );
    assert_eq!(files(&root)?, original);
    let ledger =
        DecisionLifecycleLedger::finish_registered_creation(&root, config, digest(2), anchor)?;
    assert_eq!(ledger.head(), Some(anchor));
    assert_eq!(ledger.uncommitted_temporaries(), 1);
    drop(ledger);
    let retained = files(&root)?;
    assert!(
        DecisionLifecycleLedger::finish_registered_creation(&root, config, digest(2), anchor)
            .is_err()
    );
    assert_eq!(files(&root)?, retained);
    let foreign = temp.path().join("foreign");
    fs::create_dir(&foreign)?;
    fs::write(foreign.join("original"), b"retain")?;
    assert!(
        DecisionLifecycleLedger::finish_registered_creation(&foreign, config, digest(2), anchor)
            .is_err()
    );
    assert_eq!(fs::read_dir(&foreign)?.count(), 1);
    assert!(DecisionLifecycleLedger::create(&root, config, digest(2)).is_err());
    Ok(())
}

struct FailingWriter {
    promote: bool,
}
impl CommitWriter for FailingWriter {
    fn persist(
        &mut self,
        root: &Path,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), DecisionLifecycleLedgerError> {
        if self.promote {
            FileCommitWriter.persist(root, name, bytes)?;
        }
        Err(io(
            "authored writer failure",
            std::io::Error::other("injected"),
        ))
    }
}
#[test]
fn failed_and_promoted_but_unacknowledged_writes_require_reopen() -> Result<(), Box<dyn Error>> {
    for promote in [false, true] {
        let temp = TempDir::new()?;
        let root = temp.path().join("ledger");
        let config = config()?;
        let mut ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
        let anchor = ledger.head().ok_or("head")?;
        let before = ledger.owner().checkpoint_bytes()?;
        ledger.writer = Box::new(FailingWriter { promote });
        assert!(ledger.apply(issue(), &clock(10)?).is_err());
        assert_eq!(ledger.owner().checkpoint_bytes()?, before);
        assert_eq!(ledger.head(), Some(anchor));
        assert!(matches!(
            ledger.apply(issue(), &clock(10)?),
            Err(DecisionLifecycleLedgerError::NeedsRecovery)
        ));
        drop(ledger);
        let snapshot = DecisionLifecycleLedger::read_snapshot(&root, config, anchor)?;
        assert_eq!(snapshot.owner().records().len(), usize::from(promote));
        let (mut ledger, _) = snapshot.into_writer(digest(2), &clock(10)?)?;
        let next = ledger.apply(issue(), &clock(10)?)?;
        assert_eq!(
            next.revisions[0].identity.decision_id.sequence,
            if promote { 2 } else { 1 }
        );
    }
    Ok(())
}

#[tokio::test]
async fn worker_barrier_queue_bounds_stamp_once_and_dropped_receivers_are_preserved()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let clock = clock(10)?;
    let ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let anchor = ledger.head().ok_or("genesis")?;
    let (entered, entered_receiver) = std_mpsc::channel();
    let (release, release_receiver) = std_mpsc::channel();
    let mut first = true;
    let worker = ledger.into_worker_with_acknowledger(1, move |_| {
        if first {
            first = false;
            entered
                .send(())
                .map_err(|_| DecisionLifecycleLedgerError::Closed)?;
            release_receiver
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| DecisionLifecycleLedgerError::Closed)?;
        }
        Ok(())
    })?;
    let mut receipt = worker.client.try_submit(issue(), &clock)?;
    entered_receiver.recv_timeout(Duration::from_secs(5))?;
    assert!(matches!(
        receipt.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    clock.advance(DurationNanos::from_nanos(1))?;
    let dropped = worker.client.try_submit(issue(), &clock)?;
    drop(dropped);
    assert!(matches!(
        worker.client.try_submit(issue(), &clock),
        Err(DecisionLifecycleLedgerError::QueueFull { capacity: 1 })
    ));
    let mut oversized = draft(2, &[8]);
    oversized.basis.targets = vec![oversized.basis.targets[0]; 5];
    assert!(matches!(
        worker
            .client
            .try_submit(DecisionLifecycleCommand::Issue(oversized), &clock),
        Err(DecisionLifecycleLedgerError::Lifecycle(
            DecisionLifecycleError::CapacityExceeded
        ))
    ));
    release.send(())?;
    let receipt = tokio::time::timeout(Duration::from_secs(5), receipt).await???;
    assert_eq!(receipt.revisions[0].generated_at_monotonic.nanos(), 10);
    assert_eq!(receipt.checkpoint().records().len(), 1);
    drop(worker.client);
    tokio::time::timeout(Duration::from_secs(5), worker.completion).await??;
    let snapshot = DecisionLifecycleLedger::read_snapshot(&root, config, anchor)?;
    assert_eq!(snapshot.owner().records().len(), 2);
    assert_eq!(
        snapshot
            .owner()
            .records()
            .last()
            .ok_or("record")?
            .generated_at_monotonic
            .nanos(),
        11
    );
    Ok(())
}

#[tokio::test]
async fn acknowledgement_failure_blocks_later_commands_and_retains_the_verified_tail()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let clock = clock(10)?;
    let ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let anchor = ledger.head().ok_or("genesis")?;
    let worker = ledger
        .into_worker_with_acknowledger(1, |_| Err(DecisionLifecycleLedgerError::Integrity))?;
    let first = worker.client.try_submit(issue(), &clock)?;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), first).await??,
        Err(DecisionLifecycleLedgerError::Integrity)
    ));
    let later = worker.client.try_submit(issue(), &clock)?;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), later).await??,
        Err(DecisionLifecycleLedgerError::NeedsRecovery)
    ));
    drop(worker.client);
    tokio::time::timeout(Duration::from_secs(5), worker.completion).await??;
    let snapshot = DecisionLifecycleLedger::read_snapshot(&root, config, anchor)?;
    assert_eq!(snapshot.head().sequence, 2);
    assert_eq!(snapshot.owner().records().len(), 1);
    Ok(())
}

#[test]
fn writer_lock_and_configured_identity_limits_refuse_conflicting_openers()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let anchor = ledger.head().ok_or("genesis")?;
    assert!(matches!(
        DecisionLifecycleLedger::read_snapshot(&root, config, anchor),
        Err(DecisionLifecycleLedgerError::Locked)
    ));
    drop(ledger);
    for changed in [
        DecisionLifecycleLedgerConfig {
            authority_sha256: digest(99),
            ..config
        },
        DecisionLifecycleLedgerConfig {
            evidence_class: EvidenceClass::ComponentOnly,
            ..config
        },
        DecisionLifecycleLedgerConfig {
            lifecycle_limits: DecisionLifecycleLimits::new(7, 4, 4, 4)?,
            ..config
        },
    ] {
        assert!(DecisionLifecycleLedger::read_snapshot(&root, changed, anchor).is_err());
    }
    let snapshot = DecisionLifecycleLedger::read_snapshot(&root, config, anchor)?;
    assert!(matches!(
        DecisionLifecycleLedger::read_snapshot(&root, config, anchor),
        Err(DecisionLifecycleLedgerError::Locked)
    ));
    drop(snapshot);
    assert!(DecisionLifecycleLedgerLimits::new(4097, 4096).is_err());
    assert!(DecisionLifecycleLedgerLimits::new(2, 4095).is_err());
    Ok(())
}

#[test]
fn process_exit_releases_the_lock_and_recovers_an_unacknowledged_tail() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let anchor = ledger.head().ok_or("genesis")?;
    drop(ledger);
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args([
            "--exact",
            "decision_lifecycle_ledger::tests::process_exit_child",
        ])
        .env("EEW_DECISION_LEDGER_EXIT_ROOT", &root)
        .env(
            "EEW_DECISION_LEDGER_EXIT_ANCHOR",
            serde_json::to_string(&anchor)?,
        );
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
    let snapshot = DecisionLifecycleLedger::read_snapshot(&root, config, anchor)?;
    assert_eq!(snapshot.head().sequence, 3);
    assert_eq!(snapshot.owner().records().len(), 1);
    let (mut ledger, _) = snapshot.into_writer(digest(2), &clock(10)?)?;
    assert_eq!(
        ledger.apply(issue(), &clock(10)?)?.revisions[0]
            .identity
            .decision_id
            .sequence,
        2
    );
    Ok(())
}
#[test]
fn process_exit_child() -> Result<(), Box<dyn Error>> {
    let Some(root) = std::env::var_os("EEW_DECISION_LEDGER_EXIT_ROOT") else {
        return Ok(());
    };
    let anchor = serde_json::from_str(&std::env::var("EEW_DECISION_LEDGER_EXIT_ANCHOR")?)?;
    let (mut ledger, _) = DecisionLifecycleLedger::open(
        PathBuf::from(root),
        config()?,
        anchor,
        digest(2),
        &clock(10)?,
    )?;
    let _unacknowledged = ledger.apply(issue(), &clock(10)?)?;
    std::process::exit(37);
}

#[test]
fn snapshot_writer_stays_bound_to_its_resolved_directory_after_cwd_changes()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let original = temp.path().join("original");
    let other = temp.path().join("other");
    fs::create_dir(&original)?;
    fs::create_dir(&other)?;
    let mut first = DecisionLifecycleLedger::create(original.join("ledger"), config()?, digest(2))?;
    let anchor = first.apply(issue(), &clock(10)?)?.head;
    drop(first);
    let mut mirror = DecisionLifecycleLedger::create(other.join("ledger"), config()?, digest(2))?;
    mirror.apply(issue(), &clock(10)?)?;
    drop(mirror);
    let before = files(&other.join("ledger"))?;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args([
            "--exact",
            "decision_lifecycle_ledger::tests::relative_writer_child",
        ])
        .env("EEW_DECISION_LEDGER_CWD_ORIGINAL", &original)
        .env("EEW_DECISION_LEDGER_CWD_OTHER", &other)
        .env(
            "EEW_DECISION_LEDGER_CWD_ANCHOR",
            serde_json::to_string(&anchor)?,
        );
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(files(&other.join("ledger"))?, before);
    let snapshot =
        DecisionLifecycleLedger::read_snapshot(original.join("ledger"), config()?, anchor)?;
    assert_eq!(snapshot.head().sequence, anchor.sequence + 1);
    assert_eq!(snapshot.owner().records().len(), 2);
    Ok(())
}
#[test]
fn relative_writer_child() -> Result<(), Box<dyn Error>> {
    let Some(original) = std::env::var_os("EEW_DECISION_LEDGER_CWD_ORIGINAL") else {
        return Ok(());
    };
    let other = std::env::var_os("EEW_DECISION_LEDGER_CWD_OTHER").ok_or("other directory")?;
    let anchor = serde_json::from_str(&std::env::var("EEW_DECISION_LEDGER_CWD_ANCHOR")?)?;
    std::env::set_current_dir(original)?;
    let snapshot = DecisionLifecycleLedger::read_snapshot("ledger", config()?, anchor)?;
    std::env::set_current_dir(other)?;
    let (mut ledger, _) = snapshot.into_writer(digest(2), &clock(10)?)?;
    ledger.apply(issue(), &clock(10)?)?;
    Ok(())
}

#[test]
fn per_object_byte_bound_refuses_oversized_input_before_decode() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let anchor = ledger.head().ok_or("head")?;
    drop(ledger);
    let path = root.join(name(2));
    File::create(&path)?.set_len(MAX_DECISION_LIFECYCLE_COMMIT_BYTES as u64 + 1)?;
    assert!(matches!(
        DecisionLifecycleLedger::read_snapshot(&root, config, anchor),
        Err(DecisionLifecycleLedgerError::Capacity)
    ));
    Ok(())
}

#[test]
fn full_journal_continues_without_namespace_allocator_or_checkpoint_reset()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("original");
    let successor = temp.path().join("successor");
    let mut config = config()?;
    config.storage_limits = DecisionLifecycleLedgerLimits::new(2, 4 * 1024 * 1024)?;
    let mut ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let birth_receipt = ledger.apply(issue(), &clock(10)?)?;
    let before = ledger.owner().checkpoint_bytes()?;
    let original = files(&root)?;
    drop(ledger);
    let mut parent = DecisionLifecycleLedger::read_snapshot(&root, config, birth_receipt.head)?;
    let plan = parent.plan_continuation(config.producer)?;
    parent.seal_continuation(&plan, digest(40))?;
    assert!(parent.closed_for_continuation());
    let snapshot = DecisionLifecycleLedger::finish_registered_continuation(
        &successor,
        &parent,
        &plan,
        digest(40),
    )?;
    assert_eq!(snapshot.owner().checkpoint_bytes()?, before);
    assert_eq!(snapshot.generation(), 1);
    let (mut next, recovery) = snapshot.into_writer(digest(2), &clock(10)?)?;
    assert!(recovery.is_none());
    let new_birth = next.apply(issue(), &clock(10)?)?;
    assert_eq!(
        new_birth.revisions[0].identity.decision_id.authority_sha256,
        digest(1)
    );
    assert_eq!(new_birth.revisions[0].identity.decision_id.sequence, 2);
    drop(next);
    for (name, bytes) in original {
        assert_eq!(fs::read(root.join(name))?, bytes);
    }
    assert!(matches!(
        DecisionLifecycleLedger::read_snapshot(&successor, config, plan.head()),
        Err(DecisionLifecycleLedgerError::PredecessorRequired)
    ));
    let reopened = DecisionLifecycleLedger::read_continued_snapshot(
        &successor,
        config,
        plan.head(),
        &parent,
        digest(40),
    )?;
    assert_eq!(reopened.head(), new_birth.head);
    drop(reopened);
    drop(parent);
    assert!(matches!(
        DecisionLifecycleLedger::open(&root, config, birth_receipt.head, digest(9), &clock(1)?),
        Err(DecisionLifecycleLedgerError::Sealed)
    ));
    Ok(())
}

#[test]
fn continuation_intent_retry_and_new_clock_recovery_preserve_history() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new()?;
    let root = temp.path().join("original");
    let successor = temp.path().join("successor");
    let config = config()?;
    let mut ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let receipt = ledger.apply(issue(), &clock(10)?)?;
    drop(ledger);
    fs::create_dir(root.join(continuation::DIRECTORY))?;
    fs::write(
        root.join(continuation::DIRECTORY)
            .join(".eew-object-interrupted.tmp"),
        b"partial",
    )?;
    let mut parent = DecisionLifecycleLedger::read_snapshot(&root, config, receipt.head)?;
    assert!(parent.closed_for_continuation());
    let plan = parent.plan_continuation(config.producer)?;
    parent.seal_continuation(&plan, digest(40))?;
    parent.seal_continuation(&plan, digest(40))?;
    assert!(parent.seal_continuation(&plan, digest(41)).is_err());
    let child = DecisionLifecycleLedger::finish_registered_continuation(
        &successor,
        &parent,
        &plan,
        digest(40),
    )?;
    let (mut child, recovery) = child.into_writer(digest(9), &clock(1)?)?;
    assert_eq!(
        recovery.ok_or("recovery")?.revisions[0].cause,
        DecisionRevisionCause::ClockEpochChanged
    );
    let next = child.apply(issue(), &clock(1)?)?;
    assert_eq!(next.revisions[0].identity.decision_id.sequence, 2);
    assert_eq!(
        fs::read(
            root.join(continuation::DIRECTORY)
                .join(".eew-object-interrupted.tmp")
        )?,
        b"partial"
    );
    Ok(())
}

#[test]
fn malformed_or_excessive_continuation_controls_close_without_writing() -> Result<(), Box<dyn Error>>
{
    for defect in ["unknown", "oversized", "too_many", "seal_binding"] {
        let temp = TempDir::new()?;
        let root = temp.path().join("ledger");
        let ledger = DecisionLifecycleLedger::create(&root, config()?, digest(2))?;
        let head = ledger.head().ok_or("head")?;
        drop(ledger);
        let mut snapshot = DecisionLifecycleLedger::read_snapshot(&root, config()?, head)?;
        let plan = snapshot.plan_continuation(config()?.producer)?;
        let directory = root.join("continuation");
        match defect {
            "seal_binding" => {
                snapshot.seal_continuation(&plan, digest(40))?;
                let path = directory.join("seal.json");
                let mut seal: continuation::Seal = serde_json::from_slice(&fs::read(&path)?)?;
                seal.successor_registration_sha256 = digest(99);
                fs::write(path, serde_json::to_vec(&seal)?)?;
            }
            _ => {
                fs::create_dir(&directory)?;
                match defect {
                    "unknown" => fs::write(directory.join("unexpected.json"), b"unknown")?,
                    "oversized" => {
                        fs::write(directory.join(".eew-object-large.tmp"), vec![0; 4097])?
                    }
                    "too_many" => {
                        for index in 0..17 {
                            fs::write(
                                directory.join(format!(".eew-object-{index}.tmp")),
                                b"partial",
                            )?;
                        }
                    }
                    _ => return Err("defect".into()),
                }
            }
        }
        let original = files(&directory)?;
        assert!(
            snapshot.seal_continuation(&plan, digest(40)).is_err(),
            "{defect}"
        );
        assert!(
            snapshot.into_writer(digest(9), &clock(1)?).is_err(),
            "{defect}"
        );
        assert_eq!(files(&directory)?, original);
        assert!(!root.join(name(2)).exists());
    }
    Ok(())
}

#[test]
fn continuation_preserves_revisions_policy_targets_and_pruned_allocator()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("original");
    let config = config()?;
    let clock = clock(10)?;
    let mut ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let first = ledger.apply(issue(), &clock)?.revisions[0].clone();
    let cancelled = ledger.apply(
        DecisionLifecycleCommand::Cancel {
            expected: first.identity,
            basis: first.basis,
        },
        &clock,
    )?;
    ledger.apply(
        DecisionLifecycleCommand::PruneTerminal {
            expected: cancelled.revisions[0].identity,
        },
        &clock,
    )?;
    let second = ledger.apply(issue(), &clock)?.revisions[0].clone();
    let second = ledger
        .apply(
            DecisionLifecycleCommand::Revise {
                expected: second.identity,
                action: DecisionAction::Escalate,
                draft: draft(3, &[8]),
            },
            &clock,
        )?
        .revisions[0]
        .clone();
    let head = ledger.head().ok_or("head")?;
    let checkpoint = ledger.owner().checkpoint_bytes()?;
    drop(ledger);
    let mut parent = DecisionLifecycleLedger::read_snapshot(&root, config, head)?;
    let plan = parent.plan_continuation(config.producer)?;
    parent.seal_continuation(&plan, digest(40))?;
    let child = DecisionLifecycleLedger::finish_registered_continuation(
        temp.path().join("successor"),
        &parent,
        &plan,
        digest(40),
    )?;
    assert_eq!(child.owner().checkpoint_bytes()?, checkpoint);
    let (mut child, recovery) = child.into_writer(digest(2), &clock)?;
    assert!(recovery.is_none());
    let revised = child
        .apply(
            DecisionLifecycleCommand::Revise {
                expected: second.identity,
                action: DecisionAction::ExpandTargets,
                draft: draft(3, &[8, 9]),
            },
            &clock,
        )?
        .revisions[0]
        .clone();
    assert_eq!(revised.identity.decision_id, second.identity.decision_id);
    assert_eq!(revised.identity.revision, second.identity.revision + 1);
    assert_eq!(revised.basis.policy_sha256, second.basis.policy_sha256);
    assert_eq!(revised.basis.targets.len(), 2);
    let third = child.apply(issue(), &clock)?;
    assert_eq!(third.revisions[0].identity.decision_id.sequence, 3);
    assert_eq!(
        third.revisions[0].identity.decision_id.authority_sha256,
        digest(1)
    );
    Ok(())
}

#[test]
fn saturated_byte_quota_has_separate_bounded_seal_controls() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let mut config = config()?;
    config.storage_limits = DecisionLifecycleLedgerLimits::new(64, 4096)?;
    let ledger = DecisionLifecycleLedger::create(&root, config, digest(2))?;
    let head = ledger.head().ok_or("head")?;
    let checkpoint = ledger.owner().checkpoint_bytes()?;
    drop(ledger);
    let committed = fs::metadata(root.join(name(1)))?.len();
    fs::write(
        root.join(".eew-object-retained.tmp"),
        vec![0; usize::try_from(4096 - committed)?],
    )?;
    let original = files(&root)?;
    let mut parent = DecisionLifecycleLedger::read_snapshot(&root, config, head)?;
    assert_eq!(parent.stored_bytes(), 4096);
    let plan = parent.plan_continuation(config.producer)?;
    parent.seal_continuation(&plan, digest(40))?;
    assert!(parent.stored_bytes() > 4096);
    assert!(parent.stored_bytes() <= 4096 + 69632);
    let child = DecisionLifecycleLedger::finish_registered_continuation(
        temp.path().join("child"),
        &parent,
        &plan,
        digest(40),
    )?;
    assert_eq!(child.owner().checkpoint_bytes()?, checkpoint);
    for (name, bytes) in original {
        assert_eq!(fs::read(root.join(name))?, bytes);
    }
    Ok(())
}
