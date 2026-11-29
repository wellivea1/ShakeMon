//! Opt-in measurements of the actual native renderer, never scientific time.

use std::sync::Arc;

use eew_protocol::{BackendMode, CommandStatus, OpaqueId};

use crate::client::{BackendView, Request, delivery::Phase};

pub(super) fn validate_arguments(
    arguments: impl IntoIterator<Item = String>,
) -> Result<(), &'static str> {
    let mut arguments = arguments.into_iter();
    let (mut reports, mut running) = (0, 0);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--frame-report" => {
                reports += 1;
                if arguments
                    .next()
                    .and_then(|s| s.parse::<usize>().ok())
                    .is_none_or(|n| !(1..=100_000).contains(&n))
                {
                    return Err("--frame-report requires a frame count from 1 to 100000");
                }
            }
            "--frame-report-running" => running += 1,
            _ => {}
        }
    }
    if reports > 1 || running > 1 {
        return Err("frame report flags must not be repeated");
    }
    if running > 0 && reports == 0 {
        return Err("--frame-report-running requires --frame-report N");
    }
    Ok(())
}

enum Setup {
    Seek,
    AwaitSeek(OpaqueId),
    Play,
    AwaitPlay(OpaqueId),
    Ready,
}

/// Bounded frame samples and observed backend changes for one native run.
pub(super) struct FrameReport {
    samples: Vec<f32>,
    wanted: usize,
    warmup: usize,
    first_frame: Option<std::time::Duration>,
    running: bool,
    setup: Setup,
    previous: Option<(Arc<BackendView>, bool)>,
    first_sample: Option<Arc<BackendView>>,
    last_sample: Option<Arc<BackendView>>,
    clock_updates: usize,
    product_buffer_changes: usize,
    viewport: String,
    error: Option<&'static str>,
    reported: bool,
    started: std::time::Instant,
}

impl FrameReport {
    const WARMUP: usize = 60;
    const DEADLINE: std::time::Duration = std::time::Duration::from_secs(45);

    pub(super) fn new(wanted: usize) -> Self {
        Self {
            samples: Vec::with_capacity(wanted),
            wanted,
            warmup: Self::WARMUP,
            first_frame: None,
            running: std::env::args().any(|arg| arg == "--frame-report-running"),
            setup: Setup::Seek,
            previous: None,
            first_sample: None,
            last_sample: None,
            clock_updates: 0,
            product_buffer_changes: 0,
            viewport: String::new(),
            error: None,
            reported: false,
            started: std::time::Instant::now(),
        }
    }

    /// Setup uses deliberate backend commands, and waits for their answers.
    /// A full local queue leaves the same action pending for the next frame.
    pub(super) fn prepare(
        &mut self,
        backend: &BackendView,
        mut request: impl FnMut(Request) -> Option<OpaqueId>,
    ) {
        if self.running
            && backend
                .mode
                .is_some_and(|mode| mode != BackendMode::OfflineDemo)
        {
            self.error = Some("running frame reports require the bundled offline demo");
            return;
        }
        if backend.mode == Some(BackendMode::LiveShadow) {
            self.setup = Setup::Ready;
            return;
        }
        if !backend.connection.is_current() || backend.position_s().is_none() {
            return;
        }
        match &self.setup {
            Setup::Seek => {
                let position = if self.running {
                    1_000_000_000
                } else {
                    3_600_000_000_000
                };
                if let Some(id) = request(Request::SeekTo(position)) {
                    self.setup = Setup::AwaitSeek(id);
                }
            }
            Setup::Play => {
                if let Some(id) = request(Request::Play) {
                    self.setup = Setup::AwaitPlay(id);
                }
            }
            Setup::AwaitSeek(id) | Setup::AwaitPlay(id) => match backend.delivery(id) {
                Some(Phase::Acknowledged(CommandStatus::Completed)) => {
                    self.setup = if self.running && matches!(self.setup, Setup::AwaitSeek(_)) {
                        Setup::Play
                    } else {
                        Setup::Ready
                    };
                }
                Some(
                    Phase::Queued | Phase::Sent | Phase::Acknowledged(CommandStatus::Accepted),
                ) => {}
                _ => self.error = Some("frame report setup failed; backend state must be verified"),
            },
            Setup::Ready => {}
        }
    }

    pub(super) fn ready(&self, backend: &BackendView, replay_end: f64) -> bool {
        matches!(self.setup, Setup::Ready)
            && backend.connection.is_current()
            && if self.running {
                backend.mode == Some(BackendMode::OfflineDemo)
                    && backend.is_playing()
                    && backend.may_animate()
            } else {
                backend.mode == Some(BackendMode::LiveShadow)
                    || backend
                        .position_s()
                        .is_some_and(|position| position + f64::EPSILON >= replay_end)
            }
    }

    /// eframe CPU time belongs to the previous completed frame. Keep that
    /// frame's view, and reject pairs crossing a loss, epoch or service change.
    pub(super) fn record(
        &mut self,
        cpu_seconds: Option<f32>,
        backend: &Arc<BackendView>,
        ready: bool,
        size: egui::Vec2,
    ) -> bool {
        if self.reported {
            return false;
        }
        self.first_frame.get_or_insert_with(|| {
            crate::PROCESS_START
                .get()
                .map_or(std::time::Duration::ZERO, std::time::Instant::elapsed)
        });
        let previous = self.previous.replace((Arc::clone(backend), ready));
        if self.started.elapsed() >= Self::DEADLINE && self.error.is_none() {
            self.error =
                Some("frame report exceeded its 45-second deadline; measurement incomplete");
        }
        if let Some(last) = &self.last_sample
            && (!ready
                || last.stream_epoch != backend.stream_epoch
                || last.service_instance_id != backend.service_instance_id
                || last.mode != backend.mode)
        {
            self.error = Some(
                "measured backend state was interrupted; samples do not qualify a continuous run",
            );
        }
        if self.error.is_some() {
            self.reported = true;
            return true;
        }
        let Some((prior, true)) = previous else {
            return false;
        };
        if !ready
            || prior.stream_epoch != backend.stream_epoch
            || prior.service_instance_id != backend.service_instance_id
            || prior.mode != backend.mode
        {
            self.warmup = Self::WARMUP;
            return false;
        }
        if self.warmup > 0 {
            self.warmup -= 1;
            return false;
        }
        let Some(cpu) = cpu_seconds.filter(|cpu| cpu.is_finite() && *cpu >= 0.0) else {
            return false;
        };
        if let Some(last) = &self.last_sample {
            self.clock_updates += usize::from(last.clock != prior.clock);
            self.product_buffer_changes +=
                usize::from(!Arc::ptr_eq(&last.products, &prior.products));
        }
        self.first_sample.get_or_insert_with(|| Arc::clone(&prior));
        self.last_sample = Some(prior);
        if self.viewport.is_empty() {
            self.viewport = format!("{:.0}x{:.0}", size.x, size.y);
        }
        self.samples.push(cpu);
        self.reported = self.samples.len() >= self.wanted;
        self.reported
    }

    pub(super) fn write(&self, out: &mut impl std::io::Write) {
        drop(writeln!(out, "{}", self.render()));
        drop(out.flush());
    }

    fn render(&self) -> String {
        let mut sorted = self.samples.clone();
        sorted.sort_by(f32::total_cmp);
        let at = |fraction: f64| -> f64 {
            if sorted.is_empty() {
                return 0.0;
            }
            #[expect(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "bounded requested sample count"
            )]
            let index =
                ((fraction * sorted.len() as f64).ceil().max(1.0) as usize).min(sorted.len()) - 1;
            f64::from(sorted[index]) * 1000.0
        };
        let mode = self.last_sample.as_ref().and_then(|view| view.mode);
        let state = match (mode, self.running) {
            (Some(BackendMode::OfflineDemo), true) => "bundled_replay_running_context_on",
            (Some(BackendMode::OfflineDemo), false) => "bundled_replay_end_context_on",
            (Some(BackendMode::ArchiveReplay), _) => "archive_replay_end_context_on",
            (Some(BackendMode::LiveShadow), _) => "live_shadow_context_on",
            (None, _) => "unmeasured",
        };
        serde_json::json!({
            "schema_version": "eew.frame-report/2",
            "measurement_cadence": "report-driven continuous repaint; not a reactive repaint test",
            "measurement_boundary": "eframe previous-frame CPU seconds; excludes GPU completion, present, display and input latency",
            "renderer": "eframe/wgpu; selected adapter unverified",
            "debug_assertions": cfg!(debug_assertions),
            "setup_phase": match &self.setup { Setup::Seek => "seek_admission", Setup::AwaitSeek(_) => "seek_completion", Setup::Play => "play_admission", Setup::AwaitPlay(_) => "play_completion", Setup::Ready => "ready" },
            "deadline_seconds": Self::DEADLINE.as_secs(),
            "qualification": self.first_sample.as_ref().and_then(|v| v.qualification.as_ref()),
            "frames_measured": sorted.len(),
            "warmup_frames_discarded": Self::WARMUP - self.warmup,
            "representative_state": state,
            "error": self.error,
            "frame_cpu_ms": {"p50": at(0.50), "p95": at(0.95),
                "max": sorted.last().map_or(0.0, |value| f64::from(*value) * 1000.0)},
            "viewport": self.viewport,
            "backend_observations": {
                "service_instance_id": self.first_sample.as_ref().and_then(|v| v.service_instance_id.as_ref()),
                "stream_epoch": self.first_sample.as_ref().and_then(|v| v.stream_epoch.as_ref()),
                "sequence_first": self.first_sample.as_ref().map(|v| v.sequence),
                "sequence_last": self.last_sample.as_ref().map(|v| v.sequence),
                "product_count_first": self.first_sample.as_ref().map(|v| v.products.len()),
                "product_count_last": self.last_sample.as_ref().map(|v| v.products.len()),
                "replay_position_first_s": self.first_sample.as_ref().and_then(|v| v.position_s()),
                "replay_position_last_s": self.last_sample.as_ref().and_then(|v| v.position_s()),
                "clock_updates": self.clock_updates,
                "product_buffer_changes": self.product_buffer_changes,
            },
            "cold_start_to_first_frame_ms": self.first_frame.map(|elapsed| elapsed.as_secs_f64() * 1000.0),
        }).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{Connection, delivery::Delivery};
    use eew_protocol::{ClockRunState, ClockState, ProtocolTimestamp, Rate};

    fn view(mode: BackendMode, position_ns: u64) -> BackendView {
        BackendView {
            mode: Some(mode),
            connection: Connection::Compatible,
            service_instance_id: Some("service.test".to_owned()),
            stream_epoch: Some("epoch.test".to_owned()),
            clock: Some(ClockState {
                state: ClockRunState::Running,
                observed_at_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z").expect("UTC"),
                data_time_utc: None,
                replay_position_ns: Some(position_ns),
                clock_uncertainty_ns: u64::MAX,
                rate: Rate::ORIGINAL,
            }),
            ..BackendView::default()
        }
    }

    fn id(n: u64) -> OpaqueId {
        OpaqueId::new("command", format!("command.console.test.{n}")).expect("id")
    }

    fn completed(view: &mut BackendView, n: u64) {
        view.deliveries.push_back(Delivery {
            id: n,
            phase: Phase::Acknowledged(CommandStatus::Completed),
        });
    }

    #[test]
    fn invalid_measurement_flags_are_rejected_before_launch() {
        for (args, valid) in [
            ("", true),
            ("--frame-report 300", true),
            ("--frame-report 100000 --frame-report-running", true),
            ("--frame-report-running", false),
            ("--frame-report 0", false),
            ("--frame-report 100001", false),
            ("--frame-report invalid", false),
            ("--frame-report", false),
            ("--frame-report 300 --frame-report 200", false),
            (
                "--frame-report 300 --frame-report-running --frame-report-running",
                false,
            ),
        ] {
            assert_eq!(
                validate_arguments(args.split_whitespace().map(str::to_owned)).is_ok(),
                valid,
                "{args}"
            );
        }
    }

    #[test]
    fn unavailable_backend_ends_with_a_partial_error_report_at_deadline() {
        let mut report = FrameReport::new(300);
        report.started = std::time::Instant::now() - FrameReport::DEADLINE;
        let backend = Arc::new(BackendView::default());
        assert!(report.record(None, &backend, false, egui::vec2(1280.0, 800.0)));
        let result: serde_json::Value = serde_json::from_str(&report.render()).expect("JSON");
        assert!(
            result["error"]
                .as_str()
                .is_some_and(|s| s.contains("deadline"))
        );
        assert_eq!(result["frames_measured"], 0);
        assert_eq!(result["schema_version"], "eew.frame-report/2");
    }

    #[test]
    fn running_clock_does_not_qualify_after_expiry_or_disconnect() {
        let mut report = FrameReport::new(1);
        report.running = true;
        report.setup = Setup::Ready;
        let mut backend = view(BackendMode::OfflineDemo, 2_000_000_000);
        assert!(report.ready(&backend, 40.0));
        backend.publication_received_at =
            std::time::Instant::now() - std::time::Duration::from_secs(1);
        if let Some(clock) = &mut backend.clock {
            clock.clock_uncertainty_ns = 0;
        }
        assert!(backend.is_playing());
        assert!(!report.ready(&backend, 40.0));
        backend.connection = Connection::Disconnected {
            since: std::time::Instant::now(),
        };
        assert!(!report.ready(&backend, 40.0));
    }

    #[test]
    fn setup_retries_admission_and_waits_for_seek_then_play_completion() {
        let mut report = FrameReport::new(1);
        report.running = true;
        let mut backend = view(BackendMode::OfflineDemo, 0);
        let mut unexpected = 0;
        report.prepare(&backend, |request| {
            assert!(matches!(request, Request::SeekTo(1_000_000_000)));
            None
        });
        assert!(matches!(report.setup, Setup::Seek));
        report.prepare(&backend, |_| Some(id(1)));
        backend.deliveries.push_back(Delivery {
            id: 1,
            phase: Phase::Sent,
        });
        report.prepare(&backend, |_| {
            unexpected += 1;
            None
        });
        assert!(!report.ready(&backend, 40.0));
        backend.deliveries.clear();
        completed(&mut backend, 1);
        report.prepare(&backend, |_| {
            unexpected += 1;
            None
        });
        assert!(matches!(report.setup, Setup::Play));
        report.prepare(&backend, |request| {
            assert!(matches!(request, Request::Play));
            None
        });
        assert!(matches!(report.setup, Setup::Play));
        report.prepare(&backend, |_| Some(id(2)));
        completed(&mut backend, 2);
        report.prepare(&backend, |_| {
            unexpected += 1;
            None
        });
        assert!(report.ready(&backend, 40.0));
        assert_eq!(unexpected, 0);
    }

    #[test]
    fn failed_setup_reports_failure_instead_of_an_empty_success() {
        let mut report = FrameReport::new(1);
        let mut backend = view(BackendMode::OfflineDemo, 0);
        let mut unexpected = 0;
        report.prepare(&backend, |_| Some(id(1)));
        backend.deliveries.push_back(Delivery {
            id: 1,
            phase: Phase::Failed,
        });
        report.prepare(&backend, |_| {
            unexpected += 1;
            None
        });
        assert_eq!(unexpected, 0);
        assert!(report.record(
            Some(0.001),
            &Arc::new(backend),
            false,
            egui::vec2(1280.0, 800.0)
        ));
        let result: serde_json::Value = serde_json::from_str(&report.render()).expect("JSON");
        assert!(result["error"].is_string());
        assert_eq!(result["frames_measured"], 0);
        assert_eq!(result["representative_state"], "unmeasured");
    }

    #[test]
    fn cpu_samples_use_the_previous_complete_frame_and_observe_actual_updates() {
        let mut report = FrameReport::new(2);
        report.running = true;
        report.warmup = 0;
        let first = Arc::new(view(BackendMode::OfflineDemo, 2_000_000_000));
        let size = egui::vec2(1440.0, 900.0);
        assert!(!report.record(Some(0.020), &first, false, size));
        assert!(!report.record(Some(0.020), &first, true, size));
        let mut next = view(BackendMode::OfflineDemo, 3_000_000_000);
        next.sequence = 8;
        let next = Arc::new(next);
        assert!(!report.record(Some(0.001), &next, true, size));
        assert!(report.record(Some(0.002), &next, true, size));
        assert_eq!(report.samples, [0.001, 0.002]);
        let result: serde_json::Value = serde_json::from_str(&report.render()).expect("JSON");
        assert_eq!(
            result["representative_state"],
            "bundled_replay_running_context_on"
        );
        assert_eq!(result["viewport"], "1440x900");
        assert_eq!(
            result["backend_observations"]["replay_position_first_s"],
            2.0
        );
        assert_eq!(
            result["backend_observations"]["replay_position_last_s"],
            3.0
        );
        assert_eq!(result["backend_observations"]["clock_updates"], 1);
        assert_eq!(result["backend_observations"]["product_buffer_changes"], 1);
    }

    #[test]
    fn measurement_discards_warmup_only_after_both_frames_are_ready() {
        let mut report = FrameReport::new(1);
        let backend = Arc::new(view(BackendMode::OfflineDemo, 40_000_000_000));
        let size = egui::vec2(1280.0, 800.0);
        assert!(!report.record(Some(0.001), &backend, false, size));
        assert!(!report.record(Some(0.001), &backend, true, size));
        assert_eq!(report.warmup, FrameReport::WARMUP);
        for _ in 0..FrameReport::WARMUP {
            assert!(!report.record(Some(0.001), &backend, true, size));
        }
        assert!(report.record(Some(0.002), &backend, true, size));
    }

    #[test]
    fn reconnect_cannot_combine_measurements_from_different_epochs() {
        let mut report = FrameReport::new(2);
        report.warmup = 0;
        let backend = Arc::new(view(BackendMode::OfflineDemo, 40_000_000_000));
        let size = egui::vec2(1280.0, 800.0);
        report.record(Some(0.001), &backend, true, size);
        report.record(Some(0.001), &backend, true, size);
        let mut restarted = view(BackendMode::OfflineDemo, 40_000_000_000);
        restarted.stream_epoch = Some("epoch.new".to_owned());
        assert!(report.record(Some(0.001), &Arc::new(restarted), true, size));
        assert!(report.error.is_some());
        assert_eq!(report.samples.len(), 1);
    }

    #[test]
    fn live_reports_are_labelled_live_and_running_mode_refuses_live_commands() {
        let backend = Arc::new(view(BackendMode::LiveShadow, 0));
        let mut unexpected = 0;
        let mut report = FrameReport::new(1);
        report.warmup = 0;
        report.prepare(&backend, |_| {
            unexpected += 1;
            None
        });
        let size = egui::vec2(1280.0, 800.0);
        report.record(Some(0.001), &backend, true, size);
        report.record(Some(0.001), &backend, true, size);
        let result: serde_json::Value = serde_json::from_str(&report.render()).expect("JSON");
        assert_eq!(result["representative_state"], "live_shadow_context_on");
        let mut running = FrameReport::new(1);
        running.running = true;
        running.prepare(&backend, |_| {
            unexpected += 1;
            None
        });
        assert!(running.error.is_some());
        assert_eq!(unexpected, 0);
    }
}
