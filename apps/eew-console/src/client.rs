//! The console's connection to the backend, and the state it projects.
//!
//! Everything scientific the console shows arrives through here. The console
//! owns how things look — which view, which layers, which measure, where the
//! map is — and owns nothing about what is true. Replay time, event identity,
//! lifecycle, cancellation, and every product value belong to the backend, and
//! the console asks rather than decides.
//!
//! The connection runs on its own thread with a small tokio runtime, because a
//! GUI frame must never wait on a socket. What crosses between them is a
//! channel of already-decided state: the frame loop reads the latest projection
//! and never blocks.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, Sender, TryRecvError, channel},
    },
    thread,
    time::{Duration, Instant},
};

use eew_backend::{DEFAULT_MAX_FRAME_BYTES, client_hello, read_frame, write_frame};
use eew_protocol::{
    BuildIdentity, COMMAND_SCHEMA, ClientReducer, ClockRunState, ClockState, Command,
    CommandArguments, CommandStatus, CommandType, Limits, LogicalMessage, OpaqueId,
    PROTOCOL_VERSION, ProtocolTimestamp, Recovery, ReducerState,
};

/// How the console describes its relationship with the backend.
///
/// These are the states §7.4 requires, and they are distinct on purpose. A
/// console that collapsed "connecting" and "disconnected" into "not ready"
/// could not tell a user whether to wait or to act.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Connection {
    /// No backend has been reached yet.
    Connecting,
    /// Coherent: a snapshot has been applied and deltas are being followed.
    Compatible,
    /// Behind the backend, asking to be caught up.
    CatchingUp,
    /// Asking for a fresh coherent snapshot.
    Resnapshotting,
    /// The backend was lost. The last coherent view is frozen.
    Disconnected { since: Instant },
    /// The backend speaks a version this console does not.
    Incompatible { detail: String },
    /// The backend could not be reached or failed outright.
    BackendFailed { detail: String },
}

impl Connection {
    /// Whether scientific values may still be presented as current.
    #[must_use]
    pub const fn is_current(&self) -> bool {
        matches!(self, Self::Compatible)
    }

    /// A short label for the status strip.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Connecting => "CONNECTING",
            Self::Compatible => "CONNECTED",
            Self::CatchingUp => "CATCHING UP",
            Self::Resnapshotting => "RESNAPSHOTTING",
            Self::Disconnected { .. } => "DISCONNECTED",
            Self::Incompatible { .. } => "INCOMPATIBLE",
            Self::BackendFailed { .. } => "BACKEND FAILED",
        }
    }
}

/// What a replay control asks the backend to do.
///
/// Named for what the user meant rather than for the command that carries it,
/// so a panel does not have to know the protocol to offer a button.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    Play,
    Pause,
    /// Advance by a duration.
    StepForward(u64),
    /// Move to a position.
    ///
    /// There is no `StepBack`. Only the backend knows where the position is,
    /// so going back is a seek to a computed target rather than a second kind
    /// of step -- and one route to a place is easier to keep correct than two.
    SeekTo(u64),
    Reset,
    /// Ask for a fresh coherent snapshot after a gap.
    Resnapshot,
    /// Ask the backend to verify and open a session descriptor.
    ///
    /// The path travels to the backend rather than the file's contents: the
    /// backend owns verification, and a console that read the descriptor would
    /// be a second opinion about whether a session is valid.
    OpenSession(String),
    /// Ask for one channel's waveform over an explicit range.
    ///
    /// The range is explicit rather than implied by the current view, so a
    /// request means the same thing whatever the console is showing when the
    /// answer arrives.
    Viewport {
        canonical_source: String,
        start_unix_nanos: i64,
        end_exclusive_unix_nanos: i64,
        maximum_points: u32,
    },
}

/// The state a frame reads. Replaced whole, never edited in place.
#[derive(Clone, Debug)]
pub struct BackendView {
    pub connection: Connection,
    /// Every product the backend currently holds, as envelopes.
    pub products: Vec<eew_protocol::ProductEnvelope>,
    /// The backend's clock as of the last message.
    pub clock: Option<ClockState>,
    /// When that clock was received, for deciding whether it may be animated.
    pub received_at: Instant,
    /// The journal position the console has applied.
    pub sequence: u64,
    /// What the backend called itself, so a restart is visible.
    pub service_instance_id: Option<String>,
    /// The qualification the backend stated.
    pub qualification: Option<String>,
    /// Commands still waiting for an answer.
    pub pending_commands: usize,
    /// The most recent command that failed, with its reason.
    pub last_command_error: Option<String>,
}

impl Default for BackendView {
    fn default() -> Self {
        Self {
            connection: Connection::Connecting,
            products: Vec::new(),
            clock: None,
            received_at: Instant::now(),
            sequence: 0,
            service_instance_id: None,
            qualification: None,
            pending_commands: 0,
            last_command_error: None,
        }
    }
}

impl BackendView {
    /// Replay position in seconds, or `None` when the backend has not said.
    ///
    /// Returns what the backend last reported. The console does not extrapolate
    /// it: a position advanced locally is a position the console invented, and
    /// under §7.4 that is exactly what must not happen when contact is lost.
    #[must_use]
    pub fn position_s(&self) -> Option<f64> {
        let clock = self.clock?;
        let position = clock.replay_position_ns?;
        // Nanoseconds to seconds through an exact integer split, so a long
        // replay does not lose the fractional part to float magnitude.
        let whole = position / 1_000_000_000;
        let fraction = position % 1_000_000_000;
        Some(as_f64(whole) + as_f64(fraction) / 1.0e9)
    }

    /// Whether the backend says its clock is running.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.clock
            .is_some_and(|clock| matches!(clock.state, ClockRunState::Running))
    }

    /// Whether the view may still be animated against the backend clock.
    ///
    /// False once the clock is older than the uncertainty the backend stated.
    /// Past that the position is not merely stale, it is unknown, and moving
    /// anything against it would be inventing scientific time.
    #[must_use]
    pub fn may_animate(&self) -> bool {
        let Some(clock) = self.clock else {
            return false;
        };
        if !self.connection.is_current() {
            return false;
        }
        let elapsed = self.received_at.elapsed().as_nanos();
        u64::try_from(elapsed).is_ok_and(|elapsed| clock.may_animate_after(elapsed))
    }
}

/// Converts a small whole number for display arithmetic.
#[expect(
    clippy::cast_precision_loss,
    reason = "replay positions are bounded well inside exact f64 integers"
)]
const fn as_f64(value: u64) -> f64 {
    value as f64
}

/// The console's half of the connection.
pub struct BackendClient {
    view: Arc<Mutex<BackendView>>,
    requests: Sender<Request>,
    /// Counts requests, so each command carries a distinct identity.
    issued: Arc<AtomicU64>,
}

impl BackendClient {
    /// Starts connecting to `endpoint` on a background thread.
    ///
    /// Returns immediately. The first frames render a connecting console rather
    /// than a blank one, which is the honest thing to show while there is
    /// nothing to say.
    #[must_use]
    pub fn connect(endpoint: String) -> Self {
        let view = Arc::new(Mutex::new(BackendView::default()));
        let (requests, incoming) = channel();
        let issued = Arc::new(AtomicU64::new(0));
        let worker_view = Arc::clone(&view);
        let worker_issued = Arc::clone(&issued);
        thread::Builder::new()
            .name("eew-console-backend".to_owned())
            .spawn(move || run_worker(&endpoint, &worker_view, &incoming, &worker_issued))
            .map_or_else(
                |error| {
                    set_failed(
                        &view,
                        format!("the backend thread could not start: {error}"),
                    );
                },
                drop,
            );
        Self {
            view,
            requests,
            issued,
        }
    }

    /// The latest state, copied for this frame.
    #[must_use]
    pub fn view(&self) -> BackendView {
        self.view.lock().map_or_else(
            |poisoned| poisoned.into_inner().clone(),
            |view| view.clone(),
        )
    }

    /// Asks the backend for something.
    ///
    /// Never blocks and never fails visibly: a request that cannot be queued
    /// means the connection is gone, which the view already says.
    pub fn request(&self, request: Request) {
        self.issued.fetch_add(1, Ordering::Relaxed);
        if self.requests.send(request).is_err() {
            set_failed(&self.view, "the backend connection is gone".to_owned());
        }
    }
}

fn set_failed(view: &Arc<Mutex<BackendView>>, detail: String) {
    if let Ok(mut view) = view.lock() {
        view.connection = Connection::BackendFailed { detail };
    }
}

/// The connection thread.
fn run_worker(
    endpoint: &str,
    view: &Arc<Mutex<BackendView>>,
    requests: &Receiver<Request>,
    issued: &Arc<AtomicU64>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            set_failed(view, format!("no runtime for the connection: {error}"));
            return;
        }
    };
    runtime.block_on(async {
        loop {
            match session(endpoint, view, requests, issued).await {
                Ok(()) => {}
                Err(detail) => {
                    if let Ok(mut view) = view.lock() {
                        // The last coherent view is kept and frozen. Discarding
                        // it would leave an operator with nothing to read at the
                        // moment they most need to know what was true.
                        view.connection = Connection::Disconnected {
                            since: Instant::now(),
                        };
                        let _ = detail;
                    }
                }
            }
            // Reconnect, rather than leaving the console dark. Bounded so a
            // backend that is not coming back does not become a busy loop.
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
}

/// One connection, from handshake to loss.
async fn session(
    endpoint: &str,
    view: &Arc<Mutex<BackendView>>,
    requests: &Receiver<Request>,
    issued: &Arc<AtomicU64>,
) -> Result<(), String> {
    let mut stream = connect_stream(endpoint).await?;
    let mut reducer = ClientReducer::new(client_limits());

    let hello = client_hello(
        "console.1",
        console_build(),
        ProtocolTimestamp::parse("2026-08-20T00:00:00Z").map_err(|error| error.to_string())?,
        u64::from(DEFAULT_MAX_FRAME_BYTES),
    )
    .map_err(|error| error.to_string())?;
    write_frame(
        &mut stream,
        &LogicalMessage::ClientHello(Box::new(hello)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await
    .map_err(|error| error.to_string())?;

    let server: LogicalMessage = read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES)
        .await
        .map_err(|error| error.to_string())?;
    let (service_instance_id, stream_epoch) = match server {
        LogicalMessage::ServerHello(hello) => {
            if hello.selected_protocol_version != PROTOCOL_VERSION {
                let detail = format!(
                    "the backend selected {}, which this console does not speak",
                    hello.selected_protocol_version
                );
                if let Ok(mut view) = view.lock() {
                    view.connection = Connection::Incompatible {
                        detail: detail.clone(),
                    };
                }
                return Err(detail);
            }
            (hello.service_instance_id, hello.stream_epoch)
        }
        LogicalMessage::ProtocolError(error) => {
            let detail = error.error.message.clone();
            if let Ok(mut view) = view.lock() {
                view.connection = Connection::Incompatible {
                    detail: detail.clone(),
                };
            }
            return Err(detail);
        }
        _ => return Err("the backend did not begin with a hello".to_owned()),
    };

    loop {
        // Anything the user asked for since the last pass, sent before waiting
        // on the backend so a control never appears to do nothing.
        while let Some(request) = next_request(requests)? {
            let command = build_command(
                request,
                issued.load(Ordering::Relaxed),
                &service_instance_id,
                &stream_epoch,
            )?;
            write_frame(
                &mut stream,
                &LogicalMessage::Command(Box::new(command)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .map_err(|error| error.to_string())?;
            if let Ok(mut view) = view.lock() {
                view.pending_commands = view.pending_commands.saturating_add(1);
            }
        }

        let message: LogicalMessage = match tokio::time::timeout(
            Duration::from_millis(50),
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES),
        )
        .await
        {
            // Nothing arrived in this window. That is ordinary: the backend
            // only speaks when something changed.
            Err(_elapsed) => continue,
            Ok(Ok(message)) => message,
            Ok(Err(error)) => return Err(error.to_string()),
        };

        apply(message, &mut reducer, view, &service_instance_id)?;
    }
}

fn next_request(requests: &Receiver<Request>) -> Result<Option<Request>, String> {
    match requests.try_recv() {
        Ok(request) => Ok(Some(request)),
        Err(TryRecvError::Empty) => Ok(None),
        Err(TryRecvError::Disconnected) => Err("the console closed the connection".to_owned()),
    }
}

/// Applies one backend message to the reducer and publishes the result.
fn apply(
    message: LogicalMessage,
    reducer: &mut ClientReducer,
    view: &Arc<Mutex<BackendView>>,
    service_instance_id: &OpaqueId,
) -> Result<(), String> {
    match message {
        LogicalMessage::Snapshot(snapshot) => {
            let qualification = snapshot.qualification.clone();
            reducer
                .apply_snapshot(&snapshot)
                .map_err(|error| error.to_string())?;
            publish(view, reducer, service_instance_id, |view| {
                view.connection = Connection::Compatible;
                view.qualification = qualification;
            });
        }
        LogicalMessage::Delta(delta) => match reducer.apply_delta(&delta) {
            Ok(()) => publish(view, reducer, service_instance_id, |view| {
                view.connection = Connection::Compatible;
            }),
            Err(error) => {
                // The reducer refused and said what to do about it. The console
                // reports that state rather than guessing at the missing
                // entries, which is the whole point of carrying a recovery.
                let recovery = error.recovery();
                publish(view, reducer, service_instance_id, |view| {
                    view.connection = match recovery {
                        Some(Recovery::CatchUp) => Connection::CatchingUp,
                        Some(Recovery::Resnapshot) => Connection::Resnapshotting,
                        Some(Recovery::Reconnect) | None => Connection::Disconnected {
                            since: Instant::now(),
                        },
                    };
                });
                if matches!(recovery, Some(Recovery::Reconnect)) {
                    return Err(error.to_string());
                }
            }
        },
        LogicalMessage::CommandResult(result) => {
            let failed = matches!(
                result.status,
                CommandStatus::Rejected | CommandStatus::Failed
            );
            let detail = result.error.as_ref().map(|error| error.message.clone());
            publish(view, reducer, service_instance_id, |view| {
                view.pending_commands = view.pending_commands.saturating_sub(1);
                if failed {
                    view.last_command_error = detail;
                }
            });
        }
        LogicalMessage::ProtocolError(error) => {
            let detail = error.error.message.clone();
            publish(view, reducer, service_instance_id, |view| {
                view.last_command_error = Some(detail);
            });
        }
        LogicalMessage::ClientHello(_)
        | LogicalMessage::ServerHello(_)
        | LogicalMessage::Command(_) => {
            return Err("the backend sent a message only a client may send".to_owned());
        }
    }
    Ok(())
}

/// Copies the reducer's state into the shared view.
fn publish(
    view: &Arc<Mutex<BackendView>>,
    reducer: &ClientReducer,
    service_instance_id: &OpaqueId,
    adjust: impl FnOnce(&mut BackendView),
) {
    let Ok(mut view) = view.lock() else {
        return;
    };
    if matches!(reducer.state(), ReducerState::Coherent) {
        view.products = reducer.products().into_iter().cloned().collect();
        view.sequence = reducer.applied_sequence().get();
    }
    view.clock = reducer.clock();
    view.received_at = Instant::now();
    view.service_instance_id = Some(service_instance_id.as_str().to_owned());
    adjust(&mut view);
}

fn build_command(
    request: Request,
    counter: u64,
    service_instance_id: &OpaqueId,
    stream_epoch: &OpaqueId,
) -> Result<Command, String> {
    let identity = |value: String| {
        OpaqueId::new("console identifier", value).map_err(|error| error.to_string())
    };
    let (command_type, arguments) = match request {
        Request::Play => (CommandType::Play, CommandArguments::default()),
        Request::Pause => (CommandType::Pause, CommandArguments::default()),
        Request::StepForward(step) => (
            CommandType::Step,
            CommandArguments {
                step_duration_ns: Some(step),
                ..CommandArguments::default()
            },
        ),
        Request::SeekTo(position) => (
            CommandType::Seek,
            CommandArguments {
                seek_position_ns: Some(position),
                ..CommandArguments::default()
            },
        ),
        Request::Reset => (CommandType::Reset, CommandArguments::default()),
        Request::Resnapshot => (CommandType::RequestResnapshot, CommandArguments::default()),
        Request::OpenSession(path) => (
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                session_id: Some(identity(path)?),
                ..CommandArguments::default()
            },
        ),
        Request::Viewport {
            canonical_source,
            start_unix_nanos,
            end_exclusive_unix_nanos,
            maximum_points,
        } => (
            CommandType::RequestWaveformViewport,
            CommandArguments {
                viewport: Some(eew_protocol::WaveformViewportRequest {
                    request_id: identity(format!("viewport.{counter}"))?,
                    canonical_source,
                    representation: eew_protocol::WaveformRepresentation::RawCounts,
                    start_utc: timestamp(start_unix_nanos)?,
                    end_utc: timestamp(end_exclusive_unix_nanos)?,
                    maximum_points,
                }),
                ..CommandArguments::default()
            },
        ),
    };
    Ok(Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: identity(format!("message.console.{counter}"))?,
        command_id: identity(format!("command.console.{counter}"))?,
        generated_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")
            .map_err(|error| error.to_string())?,
        client_instance_id: identity("console.1".to_owned())?,
        expected_service_instance_id: service_instance_id.clone(),
        expected_stream_epoch: stream_epoch.clone(),
        command_type,
        arguments,
    })
}

/// A protocol timestamp from whole nanoseconds.
fn timestamp(unix_nanos: i64) -> Result<ProtocolTimestamp, String> {
    eew_domain::UtcTimestamp::from_unix_nanos(unix_nanos)
        .map(ProtocolTimestamp::from_utc)
        .map_err(|error| error.to_string())
}

const fn client_limits() -> Limits {
    Limits {
        maximum_message_bytes: 16_777_216,
        maximum_snapshot_products: 10_000,
        maximum_delta_changes: 1_024,
        maximum_waveform_viewport_samples: 262_144,
        journal_capacity: 100_000,
    }
}

fn console_build() -> BuildIdentity {
    BuildIdentity {
        build_id: OpaqueId::new("build_id", format!("build.{}", env!("CARGO_PKG_VERSION")))
            .unwrap_or_else(|_| fallback_identity()),
        commit_sha: option_env!("EEW_COMMIT_SHA")
            .unwrap_or("unknown")
            .to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        target: std::env::consts::ARCH.to_owned(),
        dirty: false,
    }
}

/// A build identity that always exists, so a hello is never unsendable.
fn fallback_identity() -> OpaqueId {
    OpaqueId::new("build_id", "build.unknown").unwrap_or_else(|_| {
        // The literal above satisfies every rule the type enforces; this arm
        // exists because the constructor is fallible, not because it can fail.
        OpaqueId::new("build_id", "x").unwrap_or_else(|_| unreachable!("one letter is an identity"))
    })
}

/// Opens the platform-local endpoint.
#[cfg(windows)]
async fn connect_stream(
    endpoint: &str,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient, String> {
    tokio::net::windows::named_pipe::ClientOptions::new()
        .open(endpoint)
        .map_err(|error| format!("the backend endpoint {endpoint} is not open: {error}"))
}

/// Opens the platform-local endpoint.
#[cfg(not(windows))]
async fn connect_stream(endpoint: &str) -> Result<tokio::net::UnixStream, String> {
    tokio::net::UnixStream::connect(endpoint)
        .await
        .map_err(|error| format!("the backend endpoint {endpoint} is not open: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{BackendView, Connection, as_f64};
    use eew_protocol::{ClockRunState, ClockState, ProtocolTimestamp, Rate};
    use std::time::Instant;

    fn clock(state: ClockRunState, position_ns: u64, uncertainty_ns: u64) -> ClockState {
        ClockState {
            state,
            observed_at_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z").expect("valid"),
            data_time_utc: None,
            replay_position_ns: Some(position_ns),
            clock_uncertainty_ns: uncertainty_ns,
            rate: Rate::ORIGINAL,
        }
    }

    #[test]
    fn a_console_with_no_clock_reports_no_position_rather_than_zero() {
        let view = BackendView::default();
        // Zero is a position. "The backend has not said" is not, and showing
        // the first as the second would put a console at the start of a replay
        // it has never heard of.
        assert_eq!(view.position_s(), None);
        assert!(!view.is_playing());
        assert!(!view.may_animate());
    }

    #[test]
    fn a_position_survives_the_conversion_to_seconds() {
        let view = BackendView {
            clock: Some(clock(ClockRunState::Paused, 7_600_000_000, 0)),
            ..BackendView::default()
        };
        let position = view.position_s().expect("a position");
        assert!((position - 7.6).abs() < 1.0e-9, "got {position}");
    }

    #[test]
    fn a_disconnected_console_stops_animating_and_says_so() {
        let view = BackendView {
            connection: Connection::Disconnected {
                since: Instant::now(),
            },
            clock: Some(clock(ClockRunState::Running, 0, u64::MAX)),
            ..BackendView::default()
        };
        // The clock says running and its uncertainty is unbounded, and it still
        // does not animate: the connection state overrides, because a frozen
        // view that keeps moving is the exact failure §7.4 forbids.
        assert!(!view.may_animate());
        assert!(!view.connection.is_current());
        assert_eq!(view.connection.label(), "DISCONNECTED");
    }

    #[test]
    fn animation_stops_once_the_clock_is_older_than_its_uncertainty() {
        let view = BackendView {
            connection: Connection::Compatible,
            clock: Some(clock(ClockRunState::Running, 0, 0)),
            received_at: Instant::now(),
            ..BackendView::default()
        };
        // Zero uncertainty: by the time this is read, any elapsed time at all
        // is too much.
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(!view.may_animate());
    }

    #[test]
    fn every_connection_state_has_a_distinct_label() {
        let states = [
            Connection::Connecting,
            Connection::Compatible,
            Connection::CatchingUp,
            Connection::Resnapshotting,
            Connection::Disconnected {
                since: Instant::now(),
            },
            Connection::Incompatible {
                detail: String::new(),
            },
            Connection::BackendFailed {
                detail: String::new(),
            },
        ];
        let mut labels: Vec<&str> = states.iter().map(Connection::label).collect();
        labels.sort_unstable();
        let count = labels.len();
        labels.dedup();
        // A state that shares a label with another is a state the user cannot
        // distinguish, which is the same as not having it.
        assert_eq!(labels.len(), count);
        assert!(states.iter().filter(|state| state.is_current()).count() == 1);
    }

    #[test]
    fn whole_and_fractional_seconds_convert_exactly() {
        assert!((as_f64(40) - 40.0).abs() < f64::EPSILON);
        assert!((as_f64(0) - 0.0).abs() < f64::EPSILON);
    }
}
