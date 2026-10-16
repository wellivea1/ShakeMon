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
#[ignore = "opt-in production preparation memory probe: EEW_REPLAY_RELEASE_SESSION required"]
fn retained_schedule_preparation_memory_probe() -> Result<(), Box<dyn std::error::Error>> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    fn emit(value: serde_json::Value) {
        writeln!(std::io::stdout(), "EEW_VIEWPORT_MEMORY {value}").unwrap();
        std::io::stdout().flush().unwrap();
    }
    let path = std::env::var("EEW_REPLAY_RELEASE_SESSION")?;
    // Match the already recorded stage probe's producer exactly, so the whole
    // native-envelope hash comparison includes the same original identities.
    let mut producer = crate::test_support::producer();
    producer.component = "viewport-memory-test".to_owned();
    producer.build.build_id = identity("build.viewport-memory")?;
    producer.build.version = "component-test".to_owned();
    producer.build.target = "local-test".to_owned();
    emit(
        serde_json::json!({"event":"start","pid":std::process::id(),"scope":"production historical preparation before activation"}),
    );
    emit(serde_json::json!({"event":"phase_start","phase":"production_preparation"}));
    let mut prepared = None;
    let started = std::time::Instant::now();
    let counts = allocation_counter::measure(|| {
        prepared = Some(PreparedReplay::prepare(&producer, Path::new(&path)));
    });
    let prepared = prepared.ok_or("preparation did not return")??;
    emit(
        serde_json::json!({"event":"phase_finish","phase":"production_preparation",
        "elapsed_seconds":started.elapsed().as_secs_f64(),"bytes_total":counts.bytes_total,
        "bytes_retained":counts.bytes_current,"bytes_peak":counts.bytes_max,
        "allocation_scope":"synchronous actual production preparation including retained verified archive; excludes receipt decoding; not process RSS"}),
    );
    let mut digest = Sha256::new();
    let mut encoded_body_bytes = 0_usize;
    for product in prepared.scheduled.iter() {
        digest.update(product.at_ns.to_le_bytes());
        let (operation, envelope) = product.decode()?;
        digest.update(serde_json::to_vec(&operation)?);
        let bytes = serde_json::to_vec(&envelope)?;
        encoded_body_bytes += bytes.len();
        digest.update(bytes);
    }
    emit(
        serde_json::json!({"event":"finish","pid":std::process::id(),
        "scheduled_products":prepared.scheduled.len(),"schedule_sha256":format!("{:x}",digest.finalize()),
        "original_envelope_json_bytes":encoded_body_bytes,
        "retained_schedule_bytes":2 * size_of::<usize>() + prepared.scheduled.iter().map(crate::replay_schedule::RetainedProduct::retained_bytes).sum::<usize>(),
        "detection_summary":prepared.summary,"evidence_class":"retained private development engineering probe; no scientific performance or warning qualification"}),
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok(())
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
            .map(|p| (p.at_ns, p.decode().unwrap()))
            .collect::<Vec<_>>(),
        cooperative
            .scheduled
            .iter()
            .map(|p| (p.at_ns, p.decode().unwrap()))
            .collect::<Vec<_>>()
    );
    assert_eq!(normal.summary, cooperative.summary);
}
