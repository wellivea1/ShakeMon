use std::{error::Error, sync::mpsc as std_mpsc};

use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use tempfile::TempDir;

use super::*;
use crate::{
    EventBirth, EventLifecycleChange, EventLifecycleState, EventReplacementKind, ManualClock,
};

fn digest(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}
fn config() -> Result<EventLifecycleLedgerConfig, Box<dyn Error>> {
    Ok(EventLifecycleLedgerConfig {
        authority_sha256: digest(1),
        evidence_class: EvidenceClass::SyntheticFaultInjection,
        producer: EventLifecycleProducer {
            software_sha256: digest(3),
            configuration_sha256: digest(4),
        },
        lifecycle_limits: EventLifecycleLimits::new(16, 4, 4)?,
        storage_limits: EventLifecycleLedgerLimits::new(64, 4 * 1024 * 1024)?,
    })
}
fn clock(monotonic: u64) -> Result<ManualClock, Box<dyn Error>> {
    Ok(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_000)?),
        MonotonicTimestamp::from_nanos(monotonic),
    ))
}
fn birth(value: u8) -> EventLifecycleCommand {
    EventLifecycleCommand::Birth(EventBirth {
        evidence_refs: vec![digest(value)],
        lease: DurationNanos::from_nanos(100),
    })
}
type RetainedFiles = Vec<(String, Vec<u8>)>;
fn files(root: &Path) -> Result<RetainedFiles, Box<dyn Error>> {
    let mut result = fs::read_dir(root)?
        .filter(|entry| {
            !entry
                .as_ref()
                .is_ok_and(|entry| entry.file_name() == LOCK_NAME)
        })
        .map(|entry| {
            let entry = entry?;
            Ok((
                entry.file_name().to_string_lossy().into_owned(),
                fs::read(entry.path())?,
            ))
        })
        .collect::<Result<Vec<_>, std::io::Error>>()?;
    result.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(result)
}

#[test]
fn split_batches_and_checkpoint_recover_exactly_without_rewriting() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let clock = clock(10)?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let genesis = ledger.head().ok_or("genesis")?;
    let first = ledger.apply(birth(5), &clock)?;
    assert_eq!(first.flush_boundary, ledger.flush_boundary());
    #[cfg(not(unix))]
    assert_eq!(
        first.flush_boundary,
        EventLifecycleLedgerFlushBoundary::FileFlushedDirectoryUnqualified
    );
    let parent = first.revisions[0].identity;
    let children = [6, 7].map(|value| EventBirth {
        evidence_refs: vec![digest(value)],
        lease: DurationNanos::from_nanos(100),
    });
    let split = ledger.apply(
        EventLifecycleCommand::Replace {
            kind: EventReplacementKind::Split,
            parents: vec![parent],
            children: children.to_vec(),
        },
        &clock,
    )?;
    assert_eq!(split.revisions.len(), 3);
    assert_eq!(split.revisions[0].state, EventLifecycleState::Superseded);
    let expected = ledger.owner().checkpoint_bytes()?;
    let original = files(&root)?;
    drop(ledger);
    let (restored, recovery) =
        EventLifecycleLedger::open(&root, config, genesis, digest(2), &clock)?;
    assert!(recovery.is_none());
    assert_eq!(restored.owner().checkpoint_bytes()?, expected);
    assert_eq!(restored.head(), Some(split.head));
    assert_eq!(files(&root)?, original);
    Ok(())
}

#[test]
fn full_journal_continues_without_namespace_allocator_or_checkpoint_reset()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("original");
    let successor = temp.path().join("successor");
    let mut config = config()?;
    config.storage_limits = EventLifecycleLedgerLimits::new(2, 4 * 1024 * 1024)?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let birth_receipt = ledger.apply(birth(5), &clock(10)?)?;
    let before = ledger.owner().checkpoint_bytes()?;
    let original = files(&root)?;
    drop(ledger);
    let mut parent = EventLifecycleLedger::read_snapshot(&root, config, birth_receipt.head)?;
    let plan = parent.plan_continuation(config.producer)?;
    parent.seal_continuation(&plan, digest(40))?;
    assert!(parent.closed_for_continuation());
    let snapshot = EventLifecycleLedger::finish_registered_continuation(
        &successor,
        &parent,
        &plan,
        digest(40),
    )?;
    assert_eq!(snapshot.owner().checkpoint_bytes()?, before);
    assert_eq!(snapshot.generation(), 1);
    let (mut next, recovery) = snapshot.into_writer(digest(2), &clock(10)?)?;
    assert!(recovery.is_none());
    let new_birth = next.apply(birth(6), &clock(10)?)?;
    assert_eq!(
        new_birth.revisions[0].identity.event_id.authority_sha256,
        digest(1)
    );
    assert_eq!(new_birth.revisions[0].identity.event_id.sequence, 2);
    drop(next);
    for (name, bytes) in original {
        assert_eq!(fs::read(root.join(name))?, bytes);
    }
    assert!(matches!(
        EventLifecycleLedger::read_snapshot(&successor, config, plan.head()),
        Err(EventLifecycleLedgerError::PredecessorRequired)
    ));
    let reopened = EventLifecycleLedger::read_continued_snapshot(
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
        EventLifecycleLedger::open(&root, config, birth_receipt.head, digest(9), &clock(1)?),
        Err(EventLifecycleLedgerError::Sealed)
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
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let receipt = ledger.apply(birth(5), &clock(10)?)?;
    drop(ledger);
    fs::create_dir(root.join(continuation::DIRECTORY))?;
    fs::write(
        root.join(continuation::DIRECTORY)
            .join(".eew-object-interrupted.tmp"),
        b"partial",
    )?;
    let mut parent = EventLifecycleLedger::read_snapshot(&root, config, receipt.head)?;
    assert!(parent.closed_for_continuation());
    let plan = parent.plan_continuation(config.producer)?;
    parent.seal_continuation(&plan, digest(40))?;
    parent.seal_continuation(&plan, digest(40))?;
    assert!(parent.seal_continuation(&plan, digest(41)).is_err());
    let child = EventLifecycleLedger::finish_registered_continuation(
        &successor,
        &parent,
        &plan,
        digest(40),
    )?;
    let (mut child, recovery) = child.into_writer(digest(9), &clock(1)?)?;
    assert_eq!(
        recovery.ok_or("recovery")?.revisions[0].change,
        EventLifecycleChange::ClockEpochChanged
    );
    let next = child.apply(birth(6), &clock(1)?)?;
    assert_eq!(next.revisions[0].identity.event_id.sequence, 2);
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
fn new_clock_recovery_is_itself_an_immutable_replayed_commit() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let first = ledger.apply(birth(5), &clock(10)?)?;
    drop(ledger);
    let original = fs::read(root.join(name(first.head.sequence)))?;
    let (restored, recovery) =
        EventLifecycleLedger::open(&root, config, first.head, digest(9), &clock(1)?)?;
    let recovery = recovery.ok_or("recovery")?;
    assert_eq!(recovery.revisions.len(), 1);
    assert_eq!(
        recovery.revisions[0].identity.event_id,
        first.revisions[0].identity.event_id
    );
    assert_eq!(
        recovery.revisions[0].change,
        EventLifecycleChange::ClockEpochChanged
    );
    assert_eq!(recovery.revisions[0].state, EventLifecycleState::Expired);
    assert_eq!(original, fs::read(root.join(name(first.head.sequence)))?);
    let expected = restored.owner().checkpoint_bytes()?;
    drop(restored);
    let (mut again, recovery) =
        EventLifecycleLedger::open(&root, config, recovery.head, digest(9), &clock(1)?)?;
    assert!(recovery.is_none());
    assert_eq!(again.owner().checkpoint_bytes()?, expected);
    let second = again.apply(birth(8), &clock(1)?)?;
    assert_eq!(second.revisions[0].identity.event_id.sequence, 2);
    Ok(())
}

struct FailWriter {
    after_promotion: bool,
}
impl CommitWriter for FailWriter {
    fn persist(
        &mut self,
        root: &Path,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), EventLifecycleLedgerError> {
        if self.after_promotion {
            FileCommitWriter.persist(root, name, bytes)?;
        }
        Err(io(
            "injected persistence failure",
            std::io::Error::other("injected"),
        ))
    }
}

#[test]
fn failed_or_unacknowledged_writes_require_reopen_and_never_reuse_ids() -> Result<(), Box<dyn Error>>
{
    for after_promotion in [false, true] {
        let temp = TempDir::new()?;
        let root = temp.path().join("ledger");
        let config = config()?;
        let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
        let anchor = ledger.head().ok_or("genesis")?;
        let before = ledger.owner().checkpoint_bytes()?;
        ledger.writer = Box::new(FailWriter { after_promotion });
        assert!(ledger.apply(birth(5), &clock(10)?).is_err());
        assert_eq!(ledger.owner().checkpoint_bytes()?, before);
        assert_eq!(ledger.head(), Some(anchor));
        assert!(matches!(
            ledger.apply(birth(6), &clock(10)?),
            Err(EventLifecycleLedgerError::NeedsRecovery)
        ));
        drop(ledger);
        let (mut restored, _) =
            EventLifecycleLedger::open(&root, config, anchor, digest(2), &clock(10)?)?;
        assert_eq!(
            restored.owner().records().len(),
            usize::from(after_promotion)
        );
        let next = restored.apply(birth(6), &clock(10)?)?;
        assert_eq!(
            next.revisions[0].identity.event_id.sequence,
            if after_promotion { 2 } else { 1 }
        );
    }
    Ok(())
}

#[test]
fn invalid_commands_and_capacity_refusal_leave_memory_and_files_unchanged()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let mut config = config()?;
    config.storage_limits = EventLifecycleLedgerLimits::new(2, 4 * 1024 * 1024)?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let first = ledger.apply(birth(5), &clock(10)?)?;
    let before = ledger.owner().checkpoint_bytes()?;
    let original = files(&root)?;
    assert!(
        ledger
            .apply(
                EventLifecycleCommand::Transition {
                    expected: first.revisions[0].identity,
                    state: EventLifecycleState::Finalized,
                },
                &clock(10)?
            )
            .is_err()
    );
    assert!(matches!(
        ledger.apply(birth(6), &clock(10)?),
        Err(EventLifecycleLedgerError::Capacity)
    ));
    assert_eq!(ledger.owner().checkpoint_bytes()?, before);
    assert_eq!(files(&root)?, original);
    drop(ledger);
    assert!(EventLifecycleLedger::open(&root, config, first.head, digest(9), &clock(1)?).is_err());
    assert_eq!(files(&root)?, original);
    Ok(())
}

#[test]
fn full_snapshot_retains_recorded_leases_and_excludes_writers_without_recovery()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let mut config = config()?;
    config.storage_limits = EventLifecycleLedgerLimits::new(2, 4 * 1024 * 1024)?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let receipt = ledger.apply(birth(5), &clock(10)?)?;
    let checkpoint = ledger.owner().checkpoint_bytes()?;
    let original = files(&root)?;
    drop(ledger);
    assert!(matches!(
        EventLifecycleLedger::open(&root, config, receipt.head, digest(9), &clock(1)?),
        Err(EventLifecycleLedgerError::Capacity)
    ));
    let snapshot = EventLifecycleLedger::read_snapshot(&root, config, receipt.head)?;
    assert_eq!(snapshot.head(), receipt.head);
    assert_eq!(snapshot.owner().checkpoint_bytes()?, checkpoint);
    assert_eq!(
        snapshot.owner().records().next().ok_or("record")?.state,
        EventLifecycleState::Tentative
    );
    assert_eq!(snapshot.uncommitted_temporaries(), 0);
    assert_eq!(
        snapshot.stored_bytes(),
        original
            .iter()
            .map(|(_, bytes)| bytes.len() as u64)
            .sum::<u64>()
    );
    assert!(matches!(
        EventLifecycleLedger::read_snapshot(&root, config, receipt.head),
        Err(EventLifecycleLedgerError::Locked)
    ));
    assert!(matches!(
        EventLifecycleLedger::open(&root, config, receipt.head, digest(2), &clock(10)?),
        Err(EventLifecycleLedgerError::Locked)
    ));
    assert_eq!(files(&root)?, original);
    drop(snapshot);
    let (ledger, recovery) =
        EventLifecycleLedger::open(&root, config, receipt.head, digest(2), &clock(10)?)?;
    assert!(recovery.is_none());
    assert_eq!(ledger.owner().checkpoint_bytes()?, checkpoint);
    assert_eq!(files(&root)?, original);
    Ok(())
}

#[test]
fn snapshot_replays_recovery_and_retains_a_tail_and_uncommitted_temporary()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let ancestor = ledger.head().ok_or("genesis")?;
    let first = ledger.apply(birth(5), &clock(10)?)?;
    drop(ledger);
    let (ledger, recovery) =
        EventLifecycleLedger::open(&root, config, first.head, digest(9), &clock(1)?)?;
    let recovery = recovery.ok_or("recovery")?;
    let checkpoint = ledger.owner().checkpoint_bytes()?;
    drop(ledger);
    fs::write(root.join(".eew-object-interrupted.tmp"), b"partial")?;
    let original = files(&root)?;
    let snapshot = EventLifecycleLedger::read_snapshot(&root, config, ancestor)?;
    assert_eq!(snapshot.head(), recovery.head);
    assert_eq!(snapshot.owner().checkpoint_bytes()?, checkpoint);
    assert_eq!(snapshot.uncommitted_temporaries(), 1);
    assert_eq!(
        snapshot.owner().records().next().ok_or("record")?.change,
        EventLifecycleChange::ClockEpochChanged
    );
    assert_eq!(files(&root)?, original);
    Ok(())
}

#[test]
fn locks_and_unexpected_objects_are_explicit_and_temporaries_are_retained()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let head = ledger.apply(birth(5), &clock(10)?)?.head;
    assert!(matches!(
        EventLifecycleLedger::open(&root, config, head, digest(2), &clock(10)?),
        Err(EventLifecycleLedgerError::Locked)
    ));
    assert!(EventLifecycleLedger::create(&root, config, digest(2)).is_err());
    drop(ledger);
    let partial = root.join(".eew-object-interrupted.tmp");
    fs::write(&partial, b"partial commit")?;
    let (restored, _) = EventLifecycleLedger::open(&root, config, head, digest(2), &clock(10)?)?;
    assert_eq!(restored.uncommitted_temporaries(), 1);
    assert_eq!(fs::read(&partial)?, b"partial commit");
    drop(restored);
    fs::write(root.join("unexpected"), b"not a ledger commit")?;
    assert!(EventLifecycleLedger::open(&root, config, head, digest(2), &clock(10)?).is_err());
    Ok(())
}

#[test]
fn corrupted_chain_checkpoint_trace_and_rollback_anchor_fail_closed() -> Result<(), Box<dyn Error>>
{
    for defect in [
        "schema",
        "parent_hash",
        "sequence",
        "trace",
        "checkpoint",
        "producer_anchor",
        "missing_tail",
        "wrong_authority",
        "wrong_limits",
    ] {
        let temp = TempDir::new()?;
        let root = temp.path().join("ledger");
        let mut config = config()?;
        let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
        let receipt = ledger.apply(birth(5), &clock(10)?)?;
        drop(ledger);
        let path = root.join(name(receipt.head.sequence));
        let mut commit: Commit = serde_json::from_slice(&fs::read(&path)?)?;
        match defect {
            "schema" => commit.schema_version = "unknown/1".to_owned(),
            "parent_hash" => commit.previous_commit_sha256 = Some(digest(99)),
            "sequence" => commit.sequence += 1,
            "trace" => commit.revisions.clear(),
            "checkpoint" => commit.checkpoint.push(' '),
            "producer_anchor" => commit.producer.software_sha256 = digest(99),
            "missing_tail" => fs::remove_file(&path)?,
            "wrong_authority" => config.authority_sha256 = digest(99),
            "wrong_limits" => config.lifecycle_limits = EventLifecycleLimits::new(8, 4, 4)?,
            _ => return Err("unknown defect".into()),
        }
        if defect != "missing_tail" {
            fs::write(&path, serde_json::to_vec(&commit)?)?;
        }
        assert!(
            EventLifecycleLedger::read_snapshot(&root, config, receipt.head).is_err(),
            "snapshot: {defect}"
        );
        assert!(
            EventLifecycleLedger::open(&root, config, receipt.head, digest(2), &clock(10)?)
                .is_err(),
            "{defect}"
        );
    }
    Ok(())
}

#[test]
fn semantic_trace_verification_detects_an_unacknowledged_corrupt_tail() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let genesis = ledger.head().ok_or("genesis")?;
    let receipt = ledger.apply(birth(5), &clock(10)?)?;
    drop(ledger);
    let path = root.join(name(receipt.head.sequence));
    let mut commit: Commit = serde_json::from_slice(&fs::read(&path)?)?;
    commit.revisions[0].evidence_refs = vec![digest(99)];
    fs::write(&path, serde_json::to_vec(&commit)?)?;
    assert!(matches!(
        EventLifecycleLedger::read_snapshot(&root, config, genesis),
        Err(EventLifecycleLedgerError::Integrity)
    ));
    assert!(matches!(
        EventLifecycleLedger::open(&root, config, genesis, digest(2), &clock(10)?),
        Err(EventLifecycleLedgerError::Integrity)
    ));
    Ok(())
}

struct BlockWriter {
    started: Option<std_mpsc::SyncSender<()>>,
    release: Option<std_mpsc::Receiver<()>>,
}
impl CommitWriter for BlockWriter {
    fn persist(
        &mut self,
        root: &Path,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), EventLifecycleLedgerError> {
        if let Some(started) = self.started.take() {
            started
                .send(())
                .map_err(|_| EventLifecycleLedgerError::Closed)?;
            self.release
                .take()
                .ok_or(EventLifecycleLedgerError::Closed)?
                .recv()
                .map_err(|_| EventLifecycleLedgerError::Closed)?;
        }
        FileCommitWriter.persist(root, name, bytes)
    }
}

#[test]
fn worker_queue_pressure_never_waits_for_disk_and_dropped_acks_still_commit()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let (started_sender, started) = std_mpsc::sync_channel(1);
    let (release, release_receiver) = std_mpsc::sync_channel(1);
    ledger.writer = Box::new(BlockWriter {
        started: Some(started_sender),
        release: Some(release_receiver),
    });
    let worker = ledger.into_worker(1)?;
    let first = worker.client.try_submit(birth(5), &clock(10)?)?;
    started.recv_timeout(std::time::Duration::from_secs(5))?;
    let second = worker.client.try_submit(birth(6), &clock(11)?)?;
    assert!(matches!(
        worker.client.try_submit(birth(7), &clock(12)?),
        Err(EventLifecycleLedgerError::QueueFull { capacity: 1 })
    ));
    drop(first);
    release.send(())?;
    let second = second.blocking_recv()??;
    assert_eq!(second.revisions[0].generated_at_monotonic.nanos(), 11);
    let oversized = EventLifecycleCommand::Birth(EventBirth {
        evidence_refs: vec![digest(8); 65],
        lease: DurationNanos::from_nanos(100),
    });
    assert!(worker.client.try_submit(oversized, &clock(12)?).is_err());
    drop(worker.client);
    worker.completion.blocking_recv()?;
    let (restored, _) =
        EventLifecycleLedger::open(&root, config, second.head, digest(2), &clock(11)?)?;
    assert_eq!(restored.owner().records().len(), 2);
    Ok(())
}

#[test]
fn deterministic_commands_produce_identical_commit_bytes() -> Result<(), Box<dyn Error>> {
    let first = TempDir::new()?;
    let second = TempDir::new()?;
    let config = config()?;
    let mut a = EventLifecycleLedger::create(first.path().join("ledger"), config, digest(2))?;
    let mut b = EventLifecycleLedger::create(second.path().join("ledger"), config, digest(2))?;
    for command in [birth(5), birth(6), EventLifecycleCommand::ExpireDue] {
        assert_eq!(
            a.apply(command.clone(), &clock(10)?)?,
            b.apply(command, &clock(10)?)?
        );
    }
    assert_eq!(files(&a.root)?, files(&b.root)?);
    Ok(())
}

#[test]
fn abrupt_process_exit_recovers_committed_state_and_releases_the_writer_lock()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let anchor = ledger.head().ok_or("genesis")?;
    drop(ledger);
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "event_lifecycle_ledger::tests::process_exit_child",
            "--nocapture",
        ])
        .env("EEW_EVENT_LEDGER_EXIT_TEST_ROOT", &root)
        .env(
            "EEW_EVENT_LEDGER_EXIT_TEST_ANCHOR",
            serde_json::to_string(&anchor)?,
        )
        .output()?;
    assert_eq!(
        output.status.code(),
        Some(29),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let original = files(&root)?;
    let (restored, recovery) =
        EventLifecycleLedger::open(&root, config, anchor, digest(9), &clock(1)?)?;
    assert_eq!(restored.owner().records().len(), 1);
    assert_eq!(
        recovery.ok_or("recovery")?.revisions[0].state,
        EventLifecycleState::Expired
    );
    for (name, bytes) in original {
        assert_eq!(fs::read(root.join(name))?, bytes);
    }
    Ok(())
}

#[test]
fn relative_snapshot_writer_keeps_the_verified_directory() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let original = temp.path().join("original");
    let other = temp.path().join("other");
    fs::create_dir(&original)?;
    fs::create_dir(&other)?;
    let mut ledger = EventLifecycleLedger::create(original.join("ledger"), config()?, digest(2))?;
    let anchor = ledger.apply(birth(5), &clock(10)?)?.head;
    drop(ledger);
    fs::create_dir(other.join("ledger"))?;
    for entry in fs::read_dir(original.join("ledger"))? {
        let entry = entry?;
        fs::copy(entry.path(), other.join("ledger").join(entry.file_name()))?;
    }
    let other_before = files(&other.join("ledger"))?;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "event_lifecycle_ledger::tests::relative_snapshot_writer_child",
            "--nocapture",
        ])
        .env("EEW_LEDGER_CWD_ORIGINAL", &original)
        .env("EEW_LEDGER_CWD_OTHER", &other)
        .env("EEW_LEDGER_CWD_ANCHOR", serde_json::to_string(&anchor)?)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(files(&other.join("ledger"))?, other_before);
    let snapshot = EventLifecycleLedger::read_snapshot(original.join("ledger"), config()?, anchor)?;
    assert_eq!(snapshot.head().sequence, anchor.sequence + 1);
    assert_eq!(snapshot.owner().records().len(), 2);
    Ok(())
}

#[test]
fn relative_snapshot_writer_child() -> Result<(), Box<dyn Error>> {
    let Some(original) = std::env::var_os("EEW_LEDGER_CWD_ORIGINAL") else {
        return Ok(());
    };
    let other = std::env::var_os("EEW_LEDGER_CWD_OTHER").ok_or("other directory")?;
    let anchor = serde_json::from_str(&std::env::var("EEW_LEDGER_CWD_ANCHOR")?)?;
    std::env::set_current_dir(original)?;
    let snapshot = EventLifecycleLedger::read_snapshot("ledger", config()?, anchor)?;
    std::env::set_current_dir(other)?;
    let (mut ledger, _) = snapshot.into_writer(digest(2), &clock(10)?)?;
    let _receipt = ledger.apply(birth(6), &clock(10)?)?;
    Ok(())
}

#[test]
fn process_exit_child() -> Result<(), Box<dyn Error>> {
    let Some(root) = std::env::var_os("EEW_EVENT_LEDGER_EXIT_TEST_ROOT") else {
        return Ok(());
    };
    let anchor: EventLifecycleLedgerHead =
        serde_json::from_str(&std::env::var("EEW_EVENT_LEDGER_EXIT_TEST_ANCHOR")?)?;
    let (mut ledger, _) = EventLifecycleLedger::open(
        PathBuf::from(root),
        config()?,
        anchor,
        digest(2),
        &clock(10)?,
    )?;
    let _unacknowledged = ledger.apply(birth(5), &clock(10)?)?;
    // Intentionally bypass Drop: the OS, rather than Rust destructors, releases
    // the writer lock. The parent retains only its last acknowledged anchor.
    std::process::exit(29);
}

#[test]
fn all_command_variants_replay_with_historical_lineage_after_pruning() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let clock = clock(10)?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let mut reference = ledger.apply(birth(5), &clock)?.revisions[0].identity;
    reference = ledger
        .apply(
            EventLifecycleCommand::Transition {
                expected: reference,
                state: EventLifecycleState::Active,
            },
            &clock,
        )?
        .revisions[0]
        .identity;
    reference = ledger
        .apply(
            EventLifecycleCommand::Revise {
                expected: reference,
                evidence_refs: vec![digest(5), digest(6)],
                lease: DurationNanos::from_nanos(200),
            },
            &clock,
        )?
        .revisions[0]
        .identity;
    let seed = EventBirth {
        evidence_refs: vec![digest(7)],
        lease: DurationNanos::from_nanos(100),
    };
    let split = ledger.apply(
        EventLifecycleCommand::Replace {
            kind: EventReplacementKind::Split,
            parents: vec![reference],
            children: vec![seed.clone(), seed.clone()],
        },
        &clock,
    )?;
    let retired_parent = split.revisions[0].identity;
    let merged = ledger.apply(
        EventLifecycleCommand::Replace {
            kind: EventReplacementKind::Merge,
            parents: vec![split.revisions[1].identity, split.revisions[2].identity],
            children: vec![seed.clone()],
        },
        &clock,
    )?;
    let replaced = ledger.apply(
        EventLifecycleCommand::Replace {
            kind: EventReplacementKind::Supersession,
            parents: vec![merged.revisions[2].identity],
            children: vec![seed],
        },
        &clock,
    )?;
    let cancelled = ledger
        .apply(
            EventLifecycleCommand::Transition {
                expected: replaced.revisions[1].identity,
                state: EventLifecycleState::Cancelled,
            },
            &clock,
        )?
        .revisions[0]
        .identity;
    for expected in [retired_parent, cancelled] {
        let receipt = ledger.apply(EventLifecycleCommand::PruneTerminal { expected }, &clock)?;
        assert!(receipt.revisions.is_empty());
    }
    ledger.apply(EventLifecycleCommand::ExpireDue, &clock)?;
    let anchor = ledger.head().ok_or("head")?;
    let checkpoint = ledger.owner().checkpoint_bytes()?;
    let original = files(&root)?;
    drop(ledger);
    let (mut recovered, receipt) =
        EventLifecycleLedger::open(&root, config, anchor, digest(2), &clock)?;
    assert!(receipt.is_none());
    assert_eq!(recovered.owner().checkpoint_bytes()?, checkpoint);
    assert_eq!(files(&root)?, original);
    assert_eq!(
        recovered.apply(birth(8), &clock)?.revisions[0]
            .identity
            .event_id
            .sequence,
        6
    );
    let anchor = recovered.head().ok_or("head")?;
    let checkpoint = recovered.owner().checkpoint_bytes()?;
    drop(recovered);
    let mut parent = EventLifecycleLedger::read_snapshot(&root, config, anchor)?;
    let plan = parent.plan_continuation(config.producer)?;
    parent.seal_continuation(&plan, digest(40))?;
    let child = temp.path().join("successor");
    let snapshot =
        EventLifecycleLedger::finish_registered_continuation(&child, &parent, &plan, digest(40))?;
    assert_eq!(snapshot.owner().checkpoint_bytes()?, checkpoint);
    let (mut continued, recovery) = snapshot.into_writer(digest(2), &clock)?;
    assert!(recovery.is_none());
    assert_eq!(
        continued.apply(birth(9), &clock)?.revisions[0]
            .identity
            .event_id
            .sequence,
        7
    );
    let head = continued.head().ok_or("head")?;
    let checkpoint = continued.owner().checkpoint_bytes()?;
    drop(continued);
    let replayed =
        EventLifecycleLedger::read_continued_snapshot(&child, config, head, &parent, digest(40))?;
    assert_eq!(replayed.owner().checkpoint_bytes()?, checkpoint);
    Ok(())
}

#[test]
fn byte_inventory_limits_and_head_tampering_refuse_without_advancing_state()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let mut ledger = EventLifecycleLedger::create(&root, config()?, digest(2))?;
    let before = ledger.owner().checkpoint_bytes()?;
    let original = files(&root)?;
    ledger.config.storage_limits = EventLifecycleLedgerLimits::new(64, 4096)?;
    assert!(matches!(
        ledger.apply(birth(5), &clock(10)?),
        Err(EventLifecycleLedgerError::Capacity)
    ));
    assert_eq!(ledger.owner().checkpoint_bytes()?, before);
    assert_eq!(files(&root)?, original);
    ledger.config.storage_limits = config()?.storage_limits;
    let head = ledger.head().ok_or("genesis")?;
    let path = root.join(name(head.sequence));
    let mut commit: Commit = serde_json::from_slice(&fs::read(&path)?)?;
    commit.producer.configuration_sha256 = digest(99);
    fs::write(path, serde_json::to_vec(&commit)?)?;
    assert!(matches!(
        ledger.apply(birth(5), &clock(10)?),
        Err(EventLifecycleLedgerError::Integrity)
    ));
    assert_eq!(ledger.owner().checkpoint_bytes()?, before);
    assert_eq!(ledger.head(), Some(head));
    Ok(())
}

#[test]
fn acknowledgement_barrier_failure_blocks_later_worker_commands() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let config = config()?;
    let ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    let anchor = ledger.head().ok_or("genesis")?;
    assert_eq!(
        anchor,
        EventLifecycleLedger::expected_genesis_head(config, digest(2))?
    );
    let worker =
        ledger.into_worker_with_acknowledger(1, |_| Err(EventLifecycleLedgerError::Integrity))?;
    assert!(matches!(
        worker
            .client
            .try_submit(birth(5), &clock(10)?)?
            .blocking_recv()?,
        Err(EventLifecycleLedgerError::Integrity)
    ));
    assert!(matches!(
        worker
            .client
            .try_submit(birth(6), &clock(10)?)?
            .blocking_recv()?,
        Err(EventLifecycleLedgerError::NeedsRecovery)
    ));
    drop(worker.client);
    worker.completion.blocking_recv()?;
    let (recovered, _) = EventLifecycleLedger::open(&root, config, anchor, digest(2), &clock(10)?)?;
    assert_eq!(recovered.owner().records().len(), 1);
    Ok(())
}

#[test]
fn byte_quota_exhaustion_still_allows_bounded_seal_and_exact_successor()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let mut config = config()?;
    config.storage_limits = EventLifecycleLedgerLimits::new(64, 4096)?;
    let mut ledger = EventLifecycleLedger::create(&root, config, digest(2))?;
    for value in 5..21 {
        match ledger.apply(birth(value), &clock(10)?) {
            Ok(_) => {}
            Err(EventLifecycleLedgerError::Capacity) => break,
            Err(error) => return Err(error.into()),
        }
    }
    let head = ledger.head().ok_or("head")?;
    assert!(head.sequence < 64);
    let checkpoint = ledger.owner().checkpoint_bytes()?;
    assert!(matches!(
        ledger.apply(birth(22), &clock(10)?),
        Err(EventLifecycleLedgerError::Capacity)
    ));
    assert_eq!(ledger.owner().checkpoint_bytes()?, checkpoint);
    drop(ledger);
    let mut parent = EventLifecycleLedger::read_snapshot(&root, config, head)?;
    let before = parent.stored_bytes();
    assert!(before <= 4096);
    let plan = parent.plan_continuation(config.producer)?;
    parent.seal_continuation(&plan, digest(40))?;
    assert!(parent.stored_bytes() > before);
    assert!(parent.stored_bytes() <= before + 69632);
    let child = EventLifecycleLedger::finish_registered_continuation(
        temp.path().join("successor"),
        &parent,
        &plan,
        digest(40),
    )?;
    assert_eq!(child.owner().checkpoint_bytes()?, checkpoint);
    assert!(child.stored_bytes() <= 4096);
    Ok(())
}

#[test]
fn malformed_or_excessive_continuation_controls_close_without_writing() -> Result<(), Box<dyn Error>>
{
    for defect in ["unknown", "oversized", "too_many", "seal_binding"] {
        let temp = TempDir::new()?;
        let root = temp.path().join("ledger");
        let ledger = EventLifecycleLedger::create(&root, config()?, digest(2))?;
        let head = ledger.head().ok_or("head")?;
        drop(ledger);
        let mut snapshot = EventLifecycleLedger::read_snapshot(&root, config()?, head)?;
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
