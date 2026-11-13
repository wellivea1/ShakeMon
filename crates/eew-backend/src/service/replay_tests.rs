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
