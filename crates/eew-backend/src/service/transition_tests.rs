use super::*;
use crate::service::tests::{command, service};
use eew_core::{ClockError, ClockReading, ManualClock};
use eew_domain::ServerReceiptTimestamp;
use eew_protocol::CommandArguments;
use std::sync::atomic::{AtomicUsize, Ordering};

fn state(backend: &mut BackendService) -> Snapshot {
    let mut snapshot = backend.snapshot();
    snapshot.message_id = identity("comparison.snapshot").unwrap();
    snapshot
}

#[test]
fn failed_reset_does_not_consume_generation_or_change_old_products() {
    let mut backend = service();
    backend.advance_to(7_000_000_000).unwrap();
    backend.mode = BackendMode::ArchiveReplay;
    let mut first = backend.feed.clone();
    first.revision = Revision::new(2).unwrap();
    backend.archive_baseline = vec![first, backend.feed.clone()];
    let before = state(&mut backend);
    let generation = backend.stream_generation;
    assert!(backend.reset_stream(0).is_err());
    assert_eq!(backend.stream_generation, generation);
    assert_eq!(state(&mut backend), before);
}

#[test]
fn reset_snapshot_capacity_failure_preserves_prior_epoch_and_receipts() {
    let mut backend = service();
    let prior = command("prior.pause", CommandType::Pause, Default::default());
    let receipt = backend.handle(&prior).unwrap();
    backend.limits.maximum_snapshot_products = u32::try_from(backend.store.len()).unwrap();
    let before = state(&mut backend);
    before.validate_publication_draft(backend.limits).unwrap();
    assert!(backend.reset_stream(10_000_000_000).is_err());
    assert_eq!(state(&mut backend), before);
    assert_eq!(backend.handle(&prior).unwrap(), receipt);
}

struct ClockThatFailsAfterEnable {
    clock: ManualClock,
    reads: AtomicUsize,
}
impl Clock for ClockThatFailsAfterEnable {
    fn now(&self) -> Result<ClockReading, ClockError> {
        if self.reads.fetch_add(1, Ordering::SeqCst) == 0 {
            self.clock.now()
        } else {
            Err(ClockError::Poisoned)
        }
    }
}

fn clock_fault_backend() -> BackendService {
    let mut backend = service();
    backend.advance_to(7_000_000_000).unwrap();
    backend
        .enable_backend_replay(Arc::new(ClockThatFailsAfterEnable {
            clock: ManualClock::new(
                ServerReceiptTimestamp::new(backend.origin.utc()),
                MonotonicTimestamp::from_nanos(0),
            ),
            reads: AtomicUsize::new(0),
        }))
        .unwrap();
    backend
}

#[test]
fn failed_control_clock_read_preserves_rate_and_products() {
    let mut backend = clock_fault_backend();
    let before = state(&mut backend);
    assert!(
        backend
            .handle(&command(
                "rate.fault",
                CommandType::SetRate,
                CommandArguments {
                    rate: Some(Rate {
                        numerator: 2,
                        denominator: 1
                    }),
                    ..Default::default()
                }
            ))
            .is_err()
    );
    assert_eq!(backend.rate, Rate::ORIGINAL);
    assert_eq!(state(&mut backend), before);
}

#[test]
fn failed_reset_clock_read_preserves_epoch_cursor_and_products() {
    let mut backend = clock_fault_backend();
    let before = state(&mut backend);
    let generation = backend.stream_generation;
    assert!(
        backend
            .handle(&command(
                "reset.fault",
                CommandType::Reset,
                Default::default()
            ))
            .is_err()
    );
    assert_eq!(state(&mut backend), before);
    assert_eq!(backend.stream_generation, generation);
}

#[test]
fn failed_bundled_load_preserves_open_archive_and_old_feed() {
    let mut backend = service();
    let directory = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(directory.path()).unwrap();
    backend.open_session(&written.descriptor, None).unwrap();
    backend.feed_revision = Revision::new(u64::MAX).unwrap();
    backend.feed.revision = backend.feed_revision;
    backend
        .store
        .apply(Operation::Upsert, backend.feed.clone())
        .unwrap();
    let before = state(&mut backend);
    let mut load = command(
        "load.fault",
        CommandType::LoadBundledScenario,
        Default::default(),
    );
    load.expected_stream_epoch = backend.stream_epoch.clone();
    let outcome = backend.handle(&load);
    assert!(
        outcome.is_err()
            || outcome.is_ok_and(|outcome| outcome.result.status == CommandStatus::Rejected)
    );
    assert_eq!(state(&mut backend), before);
    assert!(backend.session.is_some());
}

#[test]
fn rejected_reset_returns_the_valid_preceding_backend_cut_and_exact_retry() {
    let mut backend = service();
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(backend.origin.utc()),
        MonotonicTimestamp::from_nanos(0),
    );
    backend
        .enable_backend_replay(Arc::new(clock.clone()))
        .unwrap();
    backend
        .handle(&command(
            "play.before-failed-reset",
            CommandType::Play,
            Default::default(),
        ))
        .unwrap();
    backend.stream_generation = u64::MAX;
    let epoch = backend.stream_epoch.clone();
    let before_sequence = backend.store.sequence();
    clock
        .advance(eew_domain::DurationNanos::from_nanos(7_000_000_000))
        .unwrap();
    let reset = command(
        "reset.after-elapsed",
        CommandType::Reset,
        Default::default(),
    );
    let outcome = backend.handle(&reset).unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    let delta = outcome.delta.as_ref().unwrap();
    assert_eq!(delta.previous_sequence, before_sequence);
    assert_eq!(delta.sequence, backend.store.sequence());
    assert_eq!(delta.clock.replay_position_ns, Some(7_000_000_000));
    assert_eq!(backend.position_ns, 7_000_000_000);
    assert_eq!(backend.run_state, ClockRunState::Running);
    assert_eq!(backend.stream_epoch, epoch);
    assert_eq!(backend.handle(&reset).unwrap(), outcome);
}

#[test]
fn snapshot_step_has_no_sequence_gap_delta_before_the_complete_cut() {
    let mut backend = service();
    backend.limits.maximum_delta_changes = 1;
    let outcome = backend
        .handle(&command(
            "large.step",
            CommandType::Step,
            CommandArguments {
                step_duration_ns: Some(7_000_000_000),
                ..Default::default()
            },
        ))
        .unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Completed);
    assert!(outcome.delta.is_none());
    let snapshot = outcome.snapshot.unwrap();
    snapshot.validate_publication_draft(backend.limits).unwrap();
    assert_eq!(snapshot.clock.replay_position_ns, Some(7_000_000_000));
}

struct LimitedReadClock {
    clock: ManualClock,
    reads: Arc<AtomicUsize>,
}
impl Clock for LimitedReadClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        if self.reads.fetch_add(1, Ordering::SeqCst) < 3 {
            self.clock.now()
        } else {
            Err(ClockError::Poisoned)
        }
    }
}

#[test]
fn running_rate_control_uses_one_sample_for_settlement_and_anchor() {
    let mut backend = service();
    let reads = Arc::new(AtomicUsize::new(0));
    backend
        .enable_backend_replay(Arc::new(LimitedReadClock {
            clock: ManualClock::new(
                ServerReceiptTimestamp::new(backend.origin.utc()),
                MonotonicTimestamp::from_nanos(0),
            ),
            reads: reads.clone(),
        }))
        .unwrap();
    backend
        .handle(&command(
            "play.one-sample",
            CommandType::Play,
            Default::default(),
        ))
        .unwrap();
    let outcome = backend
        .handle(&command(
            "rate.one-sample",
            CommandType::SetRate,
            CommandArguments {
                rate: Some(Rate {
                    numerator: 2,
                    denominator: 1,
                }),
                ..Default::default()
            },
        ))
        .unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Completed);
    assert_eq!(
        backend.rate,
        Rate {
            numerator: 2,
            denominator: 1
        }
    );
    assert_eq!(backend.run_state, ClockRunState::Running);
    assert_eq!(reads.load(Ordering::SeqCst), 3);
}
