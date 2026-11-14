use super::{
    BackendError,
    tests::{command, service},
};
use eew_core::{Clock, ClockError, ClockReading, ManualClock};
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_protocol::{ClockRunState, CommandArguments, CommandStatus, CommandType, Rate};
use std::sync::{Arc, Mutex};

fn clock() -> ManualClock {
    ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_000_000_000_000).unwrap()),
        MonotonicTimestamp::from_nanos(0),
    )
}

#[test]
fn final_product_cut_reports_paused_without_another_execution_tick() {
    let manual = clock();
    let mut backend = service();
    backend
        .enable_backend_replay(Arc::new(manual.clone()))
        .unwrap();
    let play = backend
        .handle(&command(
            "final.play",
            CommandType::Play,
            Default::default(),
        ))
        .unwrap();
    assert_eq!(
        play.result.status,
        CommandStatus::Completed,
        "{:?}",
        play.result
    );
    let duration = backend.replay_duration_ns();
    manual
        .advance(DurationNanos::from_nanos(duration + 1))
        .unwrap();
    let deltas = backend.drive_execution().unwrap();
    assert_eq!(deltas.len(), 1);
    assert!(!deltas[0].changes.is_empty());
    assert_eq!(backend.run_state(), ClockRunState::Paused);
    assert!(!backend.execution_tick_needed());
    assert_eq!(deltas[0].clock, backend.clock());
    assert!(backend.drive_execution().unwrap().is_empty());
}

#[test]
fn servicing_frequency_changes_neither_target_nor_native_products() {
    let target = 20_005_000_000_u64;
    let mut direct = service();
    direct
        .handle(&command(
            "direct",
            CommandType::Seek,
            CommandArguments {
                seek_position_ns: Some(target),
                ..Default::default()
            },
        ))
        .unwrap();
    let expected = direct.snapshot().products;
    assert!(!expected.is_empty());
    for quantum in [target, 66_666_666, 8_333_333] {
        let manual = clock();
        let mut backend = service();
        backend
            .enable_backend_replay(Arc::new(manual.clone()))
            .unwrap();
        backend
            .handle(&command(
                "play",
                CommandType::Play,
                CommandArguments::default(),
            ))
            .unwrap();
        let mut at = 0;
        while at < target {
            let duration = quantum.min(target - at);
            manual.advance(DurationNanos::from_nanos(duration)).unwrap();
            backend.drive_execution().unwrap();
            at += duration;
        }
        assert_eq!(backend.position_ns(), target);
        assert!(
            backend.snapshot().products == expected,
            "servicing changed native state"
        );
    }
}

#[test]
fn fractional_rates_retain_progress_across_small_ticks() {
    let manual = clock();
    let mut backend = service();
    backend
        .enable_backend_replay(Arc::new(manual.clone()))
        .unwrap();
    backend
        .handle(&command(
            "rate",
            CommandType::SetRate,
            CommandArguments {
                rate: Some(Rate {
                    numerator: 1,
                    denominator: 3,
                }),
                ..Default::default()
            },
        ))
        .unwrap();
    backend
        .handle(&command(
            "play",
            CommandType::Play,
            CommandArguments::default(),
        ))
        .unwrap();
    for _ in 0..300 {
        manual.advance(DurationNanos::from_nanos(1)).unwrap();
        backend.drive_execution().unwrap();
    }
    assert_eq!(backend.position_ns(), 100);
}

#[test]
fn controls_settle_elapsed_time_and_rebase_rate_pause_step_and_seek() {
    let manual = clock();
    let mut backend = service();
    backend
        .enable_backend_replay(Arc::new(manual.clone()))
        .unwrap();
    backend
        .handle(&command(
            "play",
            CommandType::Play,
            CommandArguments::default(),
        ))
        .unwrap();
    let original_sequence = backend.store().sequence();
    manual
        .advance(DurationNanos::from_nanos(5_000_000_000))
        .unwrap();
    let pause = backend
        .handle(&command(
            "pause",
            CommandType::Pause,
            CommandArguments::default(),
        ))
        .unwrap();
    assert_eq!(backend.position_ns(), 5_000_000_000);
    assert_eq!(pause.delta.unwrap().previous_sequence, original_sequence);
    manual
        .advance(DurationNanos::from_nanos(5_000_000_000))
        .unwrap();
    assert!(backend.drive_execution().unwrap().is_empty());
    assert_eq!(backend.position_ns(), 5_000_000_000);
    backend
        .handle(&command(
            "rate",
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
    backend
        .handle(&command(
            "resume",
            CommandType::Play,
            CommandArguments::default(),
        ))
        .unwrap();
    manual
        .advance(DurationNanos::from_nanos(3_000_000_000))
        .unwrap();
    backend
        .handle(&command(
            "step",
            CommandType::Step,
            CommandArguments {
                step_duration_ns: Some(2_000_000_000),
                ..Default::default()
            },
        ))
        .unwrap();
    assert_eq!(backend.position_ns(), 13_000_000_000);
    manual
        .advance(DurationNanos::from_nanos(1_000_000_000))
        .unwrap();
    backend.drive_execution().unwrap();
    assert_eq!(backend.position_ns(), 15_000_000_000);
    let seek = backend
        .handle(&command(
            "rewind",
            CommandType::Seek,
            CommandArguments {
                seek_position_ns: Some(0),
                ..Default::default()
            },
        ))
        .unwrap();
    assert_eq!(seek.result.status, CommandStatus::Completed);
    assert!(seek.snapshot.is_some());
    assert!(seek.delta.is_none());
    assert_eq!(backend.position_ns(), 0);
    manual
        .advance(DurationNanos::from_nanos(1_000_000_000))
        .unwrap();
    backend.drive_execution().unwrap();
    assert_eq!(backend.position_ns(), 0);
    assert_eq!(backend.run_state(), ClockRunState::Paused);
    let mut resume = command(
        "resume_after_seek",
        CommandType::Play,
        CommandArguments::default(),
    );
    resume.expected_stream_epoch = backend.stream_epoch().clone();
    assert_eq!(
        backend.handle(&resume).unwrap().result.status,
        CommandStatus::Completed
    );
    manual
        .advance(DurationNanos::from_nanos(1_000_000_000))
        .unwrap();
    backend.drive_execution().unwrap();
    assert_eq!(backend.position_ns(), 2_000_000_000);
    manual
        .advance(DurationNanos::from_nanos(100_000_000_000))
        .unwrap();
    backend.drive_execution().unwrap();
    assert_eq!(backend.position_ns(), crate::scenario::DURATION_NS);
    assert_eq!(backend.run_state(), ClockRunState::Paused);
}

struct MutableClock(Mutex<ClockReading>);
impl Clock for MutableClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        Ok(*self.0.lock().unwrap())
    }
}

#[test]
fn utc_jumps_do_not_drive_replay_and_monotonic_reversal_pauses_it() {
    let mutable = Arc::new(MutableClock(Mutex::new(clock().now().unwrap())));
    let mut backend = service();
    backend.enable_backend_replay(mutable.clone()).unwrap();
    backend
        .handle(&command(
            "play",
            CommandType::Play,
            CommandArguments::default(),
        ))
        .unwrap();
    *mutable.0.lock().unwrap() = ClockReading {
        utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_000).unwrap()),
        monotonic: MonotonicTimestamp::from_nanos(2_000_000_000),
    };
    backend.drive_execution().unwrap();
    assert_eq!(backend.position_ns(), 2_000_000_000);
    mutable.0.lock().unwrap().monotonic = MonotonicTimestamp::from_nanos(1_000_000_000);
    assert!(matches!(
        backend.drive_execution(),
        Err(BackendError::ReplayClockMovedBackwards { .. })
    ));
    assert_eq!(backend.run_state(), ClockRunState::Paused);
    assert_eq!(backend.position_ns(), 2_000_000_000);
    assert!(backend.drive_execution().unwrap().is_empty());
    mutable.0.lock().unwrap().monotonic = MonotonicTimestamp::from_nanos(3_000_000_000);
    backend
        .handle(&command(
            "resume",
            CommandType::Play,
            CommandArguments::default(),
        ))
        .unwrap();
    mutable.0.lock().unwrap().monotonic = MonotonicTimestamp::from_nanos(4_000_000_000);
    backend.drive_execution().unwrap();
    assert_eq!(backend.position_ns(), 3_000_000_000);
}

fn composed_control_response(maximum_changes: u32, padding: usize, expect_snapshot: bool) {
    use eew_protocol::{BackendMode, BackendPublication, ClientReducer, Operation, Revision};
    let manual = clock();
    let mut backend = service();
    backend.mode = BackendMode::ArchiveReplay;
    backend.limits.maximum_delta_changes = maximum_changes;
    backend.limits.maximum_message_bytes = 40_000;
    let mut first = backend.feed.clone();
    first.product_id = crate::identity("control.burst").unwrap();
    first.payload = serde_json::json!({"padding": "x".repeat(padding), "value": 1});
    let mut second = first.clone();
    second.revision = Revision::new(2).unwrap();
    second.payload["value"] = serde_json::json!(2);
    let envelope_bytes = serde_json::to_vec(&first).unwrap().len();
    let message_bytes = usize::try_from(backend.limits.maximum_message_bytes).unwrap();
    assert!(envelope_bytes + 8192 < message_bytes);
    if padding != 0 && expect_snapshot {
        assert!(2 * envelope_bytes > message_bytes);
    }
    backend.archive_detections = crate::replay_schedule::retain(
        vec![
            crate::ScheduledProduct {
                at_ns: 1,
                operation: Operation::Upsert,
                envelope: first,
            },
            crate::ScheduledProduct {
                at_ns: 2,
                operation: Operation::Upsert,
                envelope: second.clone(),
            },
        ],
        &|| false,
    )
    .unwrap();
    backend
        .enable_backend_replay(Arc::new(manual.clone()))
        .unwrap();
    backend
        .handle(&command(
            "burst.play",
            CommandType::Play,
            Default::default(),
        ))
        .unwrap();
    let mut before = backend.snapshot();
    before.backend_publication = Some(BackendPublication::host_unqualified(
        before.generated_utc,
        MonotonicTimestamp::from_nanos(0),
    ));
    let mut reducer = ClientReducer::new(backend.limits);
    reducer.apply_snapshot(&before).unwrap();
    manual.advance(DurationNanos::from_nanos(1)).unwrap();
    let request = command(
        "burst.step",
        CommandType::Step,
        CommandArguments {
            step_duration_ns: Some(1),
            ..Default::default()
        },
    );
    let outcome = backend.handle(&request).unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Completed);
    assert_eq!(backend.position_ns(), 2);
    assert_eq!(backend.store().get(&second.product_id), Some(&second));
    assert_eq!(backend.sequence().get(), before.sequence.get() + 2);
    assert_eq!(outcome.snapshot.is_some(), expect_snapshot);
    if let Some(mut snapshot) = outcome.snapshot.clone() {
        assert!(outcome.delta.is_none());
        snapshot.validate_publication_draft(backend.limits).unwrap();
        assert_eq!(snapshot.stream_epoch, before.stream_epoch);
        snapshot.backend_publication = Some(BackendPublication::host_unqualified(
            snapshot.generated_utc,
            MonotonicTimestamp::from_nanos(1),
        ));
        assert!(serde_json::to_vec(&snapshot).unwrap().len() < 40_000);
        reducer.apply_snapshot(&snapshot).unwrap();
    } else {
        let mut delta = outcome.delta.clone().unwrap();
        delta.validate_publication_draft(backend.limits).unwrap();
        assert_eq!(delta.changes.len(), 2);
        assert_eq!(delta.changes[0].product.revision, Revision::FIRST);
        assert_eq!(delta.changes[1].product, second);
        delta.backend_publication = Some(BackendPublication::host_unqualified(
            delta.generated_utc,
            MonotonicTimestamp::from_nanos(1),
        ));
        reducer.apply_delta(&delta).unwrap();
    }
    assert_eq!(reducer.applied_sequence(), backend.sequence());
    assert_eq!(
        backend.handle(&request).unwrap(),
        outcome,
        "retry must preserve the bounded outcome"
    );
}

#[test]
fn composed_replay_control_respects_change_limit() {
    composed_control_response(1, 0, true);
}

#[test]
fn composed_replay_control_respects_message_limit() {
    composed_control_response(32, 22_000, true);
}

#[test]
fn composed_replay_control_keeps_ordered_changes_when_they_fit() {
    composed_control_response(32, 0, false);
}
