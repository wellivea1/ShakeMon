use super::*;
use crate::identity;
use crate::service::tests::{command, service};
use eew_core::{Clock, ClockError, ClockReading, ManualClock};
use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp};
use eew_protocol::{ClockRunState, CommandType, Revision, Snapshot};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn snapshot(backend: &mut BackendService) -> Snapshot {
    let mut snapshot = backend.snapshot();
    snapshot.message_id = identity("comparison.snapshot").unwrap();
    snapshot
}

fn prepared(backend: &BackendService, directory: &Path) -> PreparedReplay {
    let written = crate::demo_session::write(directory).unwrap();
    PreparedReplay::prepare(&backend.producer, &written.descriptor).unwrap()
}

#[test]
fn feed_revision_failure_restores_cursor_epoch_store_and_session() {
    let mut backend = service();
    backend.advance_to(7_000_000_000).unwrap();
    backend.feed_revision = Revision::new(u64::MAX).unwrap();
    backend.feed.revision = backend.feed_revision;
    backend
        .store
        .apply(Operation::Upsert, backend.feed.clone())
        .unwrap();
    let before = snapshot(&mut backend);
    before.validate_publication_draft(backend.limits).unwrap();
    let generation = backend.stream_generation;
    let dir = tempfile::tempdir().unwrap();
    let pending = prepared(&backend, dir.path());
    assert!(matches!(
        backend.activate_prepared_replay(pending),
        Err(BackendError::StreamEpochExhausted)
    ));
    assert_eq!(snapshot(&mut backend), before);
    assert_eq!(backend.stream_generation, generation);
    assert!(backend.session.is_none());
    assert_eq!(backend.feed_revision.get(), u64::MAX);
}

#[test]
fn late_snapshot_capacity_failure_restores_previous_replay_and_retry_receipt() {
    let mut backend = service();
    let prior_command = command("prior.pause", CommandType::Pause, Default::default());
    let prior_result = backend.handle(&prior_command).unwrap();
    backend.limits.maximum_snapshot_products =
        u32::try_from(backend.store.products().len()).unwrap();
    let before = snapshot(&mut backend);
    before.validate_publication_draft(backend.limits).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut pending = prepared(&backend, dir.path());
    pending.baseline.extend(
        backend
            .scenario
            .due_through(10_000_000_000)
            .into_iter()
            .map(|p| p.envelope.clone()),
    );
    assert!(backend.activate_prepared_replay(pending).is_err());
    assert_eq!(snapshot(&mut backend), before);
    assert_eq!(backend.handle(&prior_command).unwrap(), prior_result);
    assert!(backend.session.is_none());
}

struct FaultClock {
    clock: ManualClock,
    failed: Arc<AtomicBool>,
}
impl Clock for FaultClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        if self.failed.load(Ordering::SeqCst) {
            Err(ClockError::Poisoned)
        } else {
            self.clock.now()
        }
    }
}

#[test]
fn activation_clock_fault_after_rebuild_restores_running_replay() {
    let mut backend = service();
    let failed = Arc::new(AtomicBool::new(false));
    backend
        .enable_backend_replay(Arc::new(FaultClock {
            clock: ManualClock::new(
                ServerReceiptTimestamp::new(backend.origin.utc()),
                MonotonicTimestamp::from_nanos(0),
            ),
            failed: failed.clone(),
        }))
        .unwrap();
    backend
        .handle(&command("play", CommandType::Play, Default::default()))
        .unwrap();
    let before = snapshot(&mut backend);
    let dir = tempfile::tempdir().unwrap();
    let pending = prepared(&backend, dir.path());
    failed.store(true, Ordering::SeqCst);
    assert!(matches!(
        backend.activate_prepared_replay(pending),
        Err(BackendError::ReplayClock(ClockError::Poisoned))
    ));
    assert_eq!(snapshot(&mut backend), before);
    assert_eq!(backend.run_state, ClockRunState::Running);
    assert!(backend.session.is_none());
    assert!(backend.replay_motor.is_some());
}

#[test]
fn cancelled_preparation_returns_no_session_and_disabled_cancellation_preserves_native_output() {
    let backend = service();
    let dir = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(dir.path()).unwrap();
    let called = std::cell::Cell::new(0);
    let stopped =
        PreparedReplay::prepare_cancellable(&backend.producer, &written.descriptor, &|| {
            let next = called.get() + 1;
            called.set(next);
            next >= 5
        });
    assert!(stopped.is_err());
    assert_eq!(called.get(), 5);
    let normal = PreparedReplay::prepare(&backend.producer, &written.descriptor).unwrap();
    let cooperative =
        PreparedReplay::prepare_cancellable(&backend.producer, &written.descriptor, &|| false)
            .unwrap();
    assert_eq!(normal.baseline, cooperative.baseline);
    assert_eq!(
        normal
            .scheduled
            .iter()
            .map(|p| (p.at_ns, p.operation, &p.envelope))
            .collect::<Vec<_>>(),
        cooperative
            .scheduled
            .iter()
            .map(|p| (p.at_ns, p.operation, &p.envelope))
            .collect::<Vec<_>>()
    );
    assert_eq!(normal.summary, cooperative.summary);
}
