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
//! shared reference to already-decided state: the frame loop takes a brief
//! reference lock and performs payload decoding outside that lock.

use std::{
    collections::VecDeque,
    process,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use eew_backend::{
    DEFAULT_MAX_FRAME_BYTES, client_hello,
    decision::{
        DECISION_VIEW_SCHEMA, REGIONAL_DECISION_HEARTBEAT_INTERVAL, regional_decision_declaration,
    },
    read_frame,
    session::HANDSHAKE_TIMEOUT,
    write_frame,
};
use eew_protocol::signed::{
    ReceiveClock, SignedMessage, SignedReceiver, SignedSessionRequest, TrustedBackendKey,
    VerifiedMessage, signed_frame_limit,
};
use eew_protocol::{
    BackendMode, BackendPublication, BuildIdentity, COMMAND_SCHEMA, ClientReducer, ClockRunState,
    ClockState, Command, CommandArguments, CommandResult, CommandStatus, CommandType,
    DeleteMonitoredSite, Limits, LogicalMessage, MessageTransitTiming, MonitoredSiteDraft,
    OpaqueId, PROTOCOL_VERSION, ProductEnvelope, ProductKind, ProtocolTimestamp, Recovery,
    ReducerState, ReplaceMonitoredSite, Sequence, Sha256Hex, Snapshot,
};
use tokio::io::AsyncRead;

/// User requests waiting for the connection worker.
const REQUEST_CAPACITY: usize = 64;
pub(crate) mod delivery;
mod queue;
/// Decoded backend frames waiting for the connection worker.
const INCOMING_CAPACITY: usize = 8;
// The interval is two seconds and a local writer can wait up to five more.
// Allow the next publication that interval plus bounded write time and slack.
const REGIONAL_HEARTBEAT_DEADLINE: Duration =
    REGIONAL_DECISION_HEARTBEAT_INTERVAL.saturating_mul(4);
/// Requests drained per pass, so a resize storm cannot starve backend replies.
const REQUEST_BURST: usize = 16;
/// Maximum handshake delay accepted for the initial local site-clock anchor.
/// If `eewd` bound its named pipe while still finishing startup negotiation,
/// the initial `ClientHello -> Snapshot` round-trip can take seconds and bake
/// that entire startup delay into `writer_age` for the rest of the connection.
/// Reconnecting once the daemon is serving establishes a tight (< 10 ms) anchor
/// without weakening the causal upper bound.
const MAX_SITE_CLOCK_HANDSHAKE_LAG: Duration = Duration::from_millis(500);
/// Completed answers retained for UI workflows waiting on an explicit mutation.
const COMMAND_RESULT_CAPACITY: usize = 64;

#[derive(Debug)]
struct QueuedRequest {
    id: u64,
    request: Request,
    replay_generation: Option<u64>,
}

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

    pub(crate) const fn description(&self) -> &'static str {
        match self {
            Self::Connecting => "Connecting",
            Self::Compatible => "Connected",
            Self::CatchingUp => "Catching up",
            Self::Resnapshotting => "Refreshing data",
            Self::Disconnected { .. } => "Disconnected",
            Self::Incompatible { .. } => "Incompatible service",
            Self::BackendFailed { .. } => "Service unavailable",
        }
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
#[derive(Clone, Debug, PartialEq)]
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
    /// Ask for journal entries after this applied sequence.
    CatchUp(u64),
    /// Ask the backend to verify and open a session descriptor.
    ///
    /// The path travels to the backend rather than the file's contents: the
    /// backend owns verification, and a console that read the descriptor would
    /// be a second opinion about whether a session is valid.
    OpenSession(String),
    OpenPinnedSession {
        path: String,
        expected_descriptor_sha256: eew_protocol::Sha256Hex,
    },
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
        /// A display-only filter the backend applies before reduction.
        display_filter: Option<eew_protocol::WaveformDisplayFilter>,
    },
    /// Explicitly persist one complete private monitored-site draft.
    CreateMonitoredSite(MonitoredSiteDraft),
    /// Explicitly replace one site at the revision the editor opened.
    ReplaceMonitoredSite(ReplaceMonitoredSite),
    /// Explicitly delete one site after UI confirmation.
    DeleteMonitoredSite(DeleteMonitoredSite),
    /// Verify that a presentation-only site selection still exists.
    SelectSite(OpaqueId),
}

impl Request {
    fn uses_replay_frame(&self) -> bool {
        matches!(
            self,
            Self::Play
                | Self::Pause
                | Self::StepForward(_)
                | Self::SeekTo(_)
                | Self::Reset
                | Self::OpenPinnedSession { .. }
                | Self::Viewport { .. }
        )
    }
}

/// The state a frame reads. Replaced whole, never edited in place.
#[derive(Clone, Debug)]
pub struct BackendView {
    pub mode: Option<eew_protocol::BackendMode>,
    /// The latest coherent snapshot explicitly offers waveform reads.
    pub(crate) waveform_viewport_supported: bool,
    /// The snapshot offers exact retained sample bounds and buffer revisions.
    pub(crate) live_waveform_support_advertised: bool,
    /// The latest applied snapshot explicitly offers opening a verified replay.
    pub(crate) replay_open_supported: bool,
    pub connection: Connection,
    /// Local identity of the connection and stream behind replay requests.
    pub(crate) replay_generation: u64,
    pub(crate) snapshot_generation: u64,
    /// Verified development sender fingerprint; no operator/science qualification.
    pub authentication_sha256: Option<eew_protocol::Sha256Hex>,
    /// Every product the backend currently holds, as envelopes.
    pub products: Arc<[eew_protocol::ProductEnvelope]>,
    /// The backend's clock as of the last applied state message.
    pub clock: Option<ClockState>,
    /// The journal position the console has applied.
    pub sequence: u64,
    /// The stream this position is a position in.
    ///
    /// A sequence without its epoch is not a position: the same number means a
    /// different place in a different stream, and a replay discontinuity starts
    /// a new one (ADR-0042).
    pub stream_epoch: Option<String>,
    /// What the backend called itself, so a restart is visible.
    pub service_instance_id: Option<String>,
    /// The qualification the backend stated.
    pub qualification: Option<String>,
    /// Commands still waiting for an answer.
    pub pending_commands: usize,
    /// Failure from the latest connection attempt, retained until a coherent snapshot.
    pub last_connection_error: Option<String>,
    /// The most recent command that failed, with its reason.
    pub last_command_error: Option<String>,
    /// Bounded validated command answers for explicit multi-frame UI workflows.
    pub command_results: VecDeque<CommandResult>,
    pub(crate) deliveries: VecDeque<delivery::Delivery>,
    /// Timing evidence for the latest successfully applied state message. It
    /// explicitly retains unavailable publication/delivery boundaries.
    pub latest_message_transit: Option<MessageTransitTiming>,
    pub latest_publication_monotonic: Option<eew_domain::MonotonicTimestamp>,
    pub(crate) site_publication_clock: Option<SitePublicationClock>,
    /// Backend-reported NTP clock offset (`ntp_utc - host_utc`, nanoseconds)
    /// when synchronized, extracted from the regional station monitor product.
    /// Reconciles same-host UTC lease checks when `eewd` applies an
    /// application-level SNTP offset that the console's raw `SystemTime` does
    /// not share. Does not qualify host UTC.
    pub(crate) ntp_offset_nanos: Option<i64>,
    /// A same-service, same-epoch lower bound used by the regional station roster.
    pub(crate) station_roster_clock_floor: Option<(u64, Instant)>,
    /// Local monotonic receipt of the last applied snapshot or delta.
    pub publication_received_at: Instant,
}

impl Default for BackendView {
    fn default() -> Self {
        Self {
            mode: None,
            waveform_viewport_supported: false,
            live_waveform_support_advertised: false,
            replay_open_supported: false,
            connection: Connection::Connecting,
            replay_generation: 0,
            snapshot_generation: 0,
            authentication_sha256: None,
            products: Arc::from([]),
            clock: None,
            sequence: 0,
            stream_epoch: None,
            service_instance_id: None,
            qualification: None,
            pending_commands: 0,
            last_connection_error: None,
            last_command_error: None,
            command_results: VecDeque::new(),
            deliveries: VecDeque::new(),
            latest_message_transit: None,
            latest_publication_monotonic: None,
            site_publication_clock: None,
            ntp_offset_nanos: None,
            station_roster_clock_floor: None,
            publication_received_at: Instant::now(),
        }
    }
}

/// The first writer admission follows the exact hello on this same-host IPC
/// connection. Both processes use the host monotonic clock with separate origins.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SitePublicationClock {
    pub hello_started_at: Instant,
    pub first_writer_nanos: u64,
}

impl SitePublicationClock {
    fn upper_monotonic_at(self, now: Instant) -> Option<u64> {
        let elapsed = u64::try_from(
            now.checked_duration_since(self.hello_started_at)?
                .as_nanos(),
        )
        .ok()?;
        self.first_writer_nanos.checked_add(elapsed)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SitePublicationTime {
    pub monotonic_nanos: u64,
    pub utc_nanos: i64,
    pub writer_age: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SitePublicationError {
    ClockUnavailable,
    Elapsed,
    WriterSilent,
}

#[derive(Default)]
pub(crate) struct SitePublicationGuard {
    held: Option<HeldSiteTime>,
}

struct HeldSiteTime {
    service: String,
    cut: eew_domain::ContentHash,
    wall: ProtocolTimestamp,
    time: SitePublicationTime,
}

impl SitePublicationGuard {
    pub(crate) fn preserve(
        &mut self,
        scope: Option<(&str, eew_domain::ContentHash)>,
        wall: Option<ProtocolTimestamp>,
        time: Option<SitePublicationTime>,
    ) -> Option<SitePublicationTime> {
        let (service, cut) = scope?;
        let wall = wall?;
        let mut time = time?;
        if let Some(previous) = self
            .held
            .as_mut()
            .filter(|previous| previous.service == service && previous.cut == cut)
        {
            if wall < previous.wall {
                return None;
            }
            // A local reconnect can establish a new causal anchor. The same
            // original cut still retains expiry already observed on this client.
            time.monotonic_nanos = time.monotonic_nanos.max(previous.time.monotonic_nanos);
            time.utc_nanos = time.utc_nanos.max(previous.time.utc_nanos);
            previous.wall = wall;
            previous.time = time;
        } else {
            self.held = Some(HeldSiteTime {
                service: service.to_owned(),
                cut,
                wall,
                time,
            });
        }
        Some(time)
    }
}

impl BackendView {
    pub(crate) const fn can_open_replay(&self) -> bool {
        self.connection.is_current() && self.replay_open_supported
    }

    pub(crate) fn coherent_replay_generation(&self) -> Option<u64> {
        self.connection
            .is_current()
            .then_some(self.replay_generation)
    }

    /// Site products remain inspectable while the service cannot admit their
    /// registry after an uncertain local write.
    pub(crate) fn site_registry_recovery_required(&self) -> bool {
        self.qualification.as_deref().is_some_and(|qualification| {
            qualification.contains(eew_backend::site::STORAGE_RECOVERY_QUALIFICATION)
        })
    }

    /// Estimate elapsed display time in the backend's publication domain.
    /// Used for local lease expiry, without qualifying the host's UTC clock.
    pub(crate) fn publication_monotonic_at(&self, now: Instant) -> Option<u64> {
        Self::advance_publication_time(
            self.latest_publication_monotonic?.nanos(),
            self.publication_received_at,
            now,
        )
    }

    fn advance_publication_time(nanos: u64, received_at: Instant, now: Instant) -> Option<u64> {
        let elapsed = u64::try_from(now.checked_duration_since(received_at)?.as_nanos()).ok()?;
        nanos.checked_add(elapsed)
    }

    pub(crate) fn station_roster_monotonic_at(&self, now: Instant) -> Option<u64> {
        let latest = self.publication_monotonic_at(now)?;
        let floor = self
            .station_roster_clock_floor
            .and_then(|(nanos, received)| Self::advance_publication_time(nanos, received, now));
        Some(floor.map_or(latest, |floor| latest.max(floor)))
    }

    pub(crate) fn record_publication(
        &mut self,
        published: eew_domain::MonotonicTimestamp,
        received_at: Instant,
    ) {
        self.latest_publication_monotonic = Some(published);
        self.publication_received_at = received_at;
        if self.mode == Some(BackendMode::LiveShadow) {
            // A late peer update can advance the cut without advancing this lower bound.
            self.station_roster_clock_floor = self
                .station_roster_monotonic_at(received_at)
                .map(|nanos| (nanos, received_at));
        } else {
            self.station_roster_clock_floor = None;
        }
    }

    pub(crate) fn site_publication_time_at(
        &self,
        now: Instant,
        wall_utc: Option<ProtocolTimestamp>,
    ) -> Option<SitePublicationTime> {
        use eew_protocol::UtcBoundaryEvidence;
        let monotonic_nanos = self.site_publication_clock?.upper_monotonic_at(now)?;
        let writer_age_nanos =
            monotonic_nanos.checked_sub(self.latest_publication_monotonic?.nanos())?;
        let received_age = now.checked_duration_since(self.publication_received_at)?;
        let transit = self.latest_message_transit.as_ref()?;
        let UtcBoundaryEvidence::Observed {
            at_utc: writer_utc, ..
        } = transit.backend_publication_utc
        else {
            return None;
        };
        let UtcBoundaryEvidence::Observed {
            at_utc: received_utc,
            ..
        } = transit.client_validated_utc
        else {
            return None;
        };
        let wall_utc = wall_utc?;
        if wall_utc < received_utc {
            return None;
        }
        let offset = self.ntp_offset_nanos.unwrap_or(0);
        let adjusted_received = i128::from(received_utc.unix_nanos())
            .checked_add(i128::from(offset))
            .and_then(|nanos| i64::try_from(nanos).ok())?;
        let adjusted_wall = i128::from(wall_utc.unix_nanos())
            .checked_add(i128::from(offset))
            .and_then(|nanos| i64::try_from(nanos).ok())?;
        // When `eewd` runs with an NTP offset, its `NtpClock` advances from a
        // monotonic anchor while the console samples raw `SystemTime`. Allow
        // bounded inter-sample drift / refresh jitter without ever extending
        // the UTC lease below `writer_floor`; larger regressions fail closed.
        const NTP_ANCHOR_DRIFT_SLACK_NANOS: i64 = 500_000_000;
        let writer_nanos = writer_utc.unix_nanos();
        let slack = if self.ntp_offset_nanos.is_some() {
            NTP_ANCHOR_DRIFT_SLACK_NANOS
        } else {
            0
        };
        if adjusted_received.saturating_add(slack) < writer_nanos {
            return None;
        }
        let effective_received = adjusted_received.max(writer_nanos);
        // A positive wall step can spend the original UTC cap immediately.
        // Both monotonic projections prevent slower wall time replenishing it.
        let received_floor =
            effective_received.checked_add(i64::try_from(received_age.as_nanos()).ok()?)?;
        let writer_floor = writer_nanos.checked_add(i64::try_from(writer_age_nanos).ok()?)?;
        Some(SitePublicationTime {
            monotonic_nanos,
            utc_nanos: adjusted_wall.max(received_floor).max(writer_floor),
            writer_age: Duration::from_nanos(writer_age_nanos),
        })
    }

    pub(crate) fn site_publication_remaining(
        &self,
        time: Option<SitePublicationTime>,
        began: eew_domain::MonotonicTimestamp,
        deadline: eew_domain::MonotonicTimestamp,
        utc_deadline: i64,
    ) -> Result<Duration, SitePublicationError> {
        use SitePublicationError::{ClockUnavailable, Elapsed, WriterSilent};

        if self
            .latest_publication_monotonic
            .is_none_or(|writer| writer < began)
        {
            return Err(ClockUnavailable);
        }
        let observed = time.ok_or(ClockUnavailable)?;
        let monotonic_remaining = deadline
            .nanos()
            .checked_sub(observed.monotonic_nanos)
            .filter(|remaining| *remaining > 0)
            .ok_or(Elapsed)?;
        let utc_remaining = utc_deadline
            .checked_sub(observed.utc_nanos)
            .and_then(|remaining| u64::try_from(remaining).ok())
            .filter(|remaining| *remaining > 0)
            .ok_or(Elapsed)?;
        let freshness_remaining = eew_backend::site::policy::current::PUBLICATION_TIMEOUT
            .checked_sub(observed.writer_age)
            .filter(|remaining| !remaining.is_zero())
            .ok_or(WriterSilent)?;
        Ok(Duration::from_nanos(monotonic_remaining.min(utc_remaining)).min(freshness_remaining))
    }

    fn observe_site_publication(
        &mut self,
        writer: &BackendPublication,
        received_at: Instant,
        received_utc: ProtocolTimestamp,
        first_hello: Option<Instant>,
    ) {
        use eew_protocol::UtcBoundaryEvidence::Observed;
        let writer_nanos = writer.at_monotonic.nanos();
        if let Some(hello_started_at) = first_hello {
            self.site_publication_clock = Some(SitePublicationClock {
                hello_started_at,
                first_writer_nanos: writer_nanos,
            });
        } else if self
            .latest_publication_monotonic
            .is_none_or(|last| last > writer.at_monotonic)
            || self.latest_message_transit.as_ref().is_some_and(|last| {
                matches!(last.backend_publication_utc, Observed { at_utc, .. } if at_utc > writer.at_utc)
                    || matches!(last.client_validated_utc, Observed { at_utc, .. } if at_utc > received_utc)
            })
        {
            self.site_publication_clock = None;
        }
        self.site_publication_clock = self.site_publication_clock.filter(|anchor| {
            anchor
                .upper_monotonic_at(received_at)
                .is_some_and(|upper| writer_nanos <= upper)
        });
    }

    /// A retained backend answer for one locally issued command.
    #[must_use]
    pub fn command_result(&self, command_id: &OpaqueId) -> Option<&CommandResult> {
        self.command_results
            .iter()
            .rev()
            .find(|result| result.command_id == *command_id)
    }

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
        self.may_animate_at(Instant::now())
    }

    pub(crate) fn may_animate_at(&self, now: Instant) -> bool {
        let Some(clock) = self.clock else {
            return false;
        };
        if !self.connection.is_current() {
            return false;
        }
        now.checked_duration_since(self.publication_received_at)
            .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok())
            .is_some_and(|elapsed| clock.may_animate_after(elapsed))
    }

    /// A retained replay position whose current clock state cannot be established.
    pub(crate) fn replay_clock_stale_at(&self, now: Instant) -> bool {
        matches!(
            self.mode,
            Some(eew_protocol::BackendMode::OfflineDemo | eew_protocol::BackendMode::ArchiveReplay)
        ) && self.clock.is_some_and(|clock| {
            clock.replay_position_ns.is_some()
                && (!self.connection.is_current()
                    || clock.state == ClockRunState::Stalled
                    || (clock.state == ClockRunState::Running && !self.may_animate_at(now)))
        })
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

/// How the worker asks the UI for a frame.
///
/// The console is reactive: it draws on input, on animation, and when the
/// backend has actually said something. Repainting continuously while merely
/// connected is the idle burn planning document 14 section 11 forbids, and it
/// costs about four percent of a core doing nothing.
#[derive(Clone)]
pub struct Wake(egui::Context);

impl Wake {
    #[must_use]
    pub const fn new(context: egui::Context) -> Self {
        Self(context)
    }

    fn request(&self) {
        self.0.request_repaint();
    }
}

type SharedView = Arc<Mutex<Arc<BackendView>>>;

#[cfg(test)]
mod admission_tests;
#[cfg(test)]
mod handoff_tests;

/// The console's half of the connection.
pub struct BackendClient {
    view: SharedView,
    requests: queue::Sender,
    client_instance_id: String,
    /// Counts requests, so each command carries a distinct identity.
    issued: AtomicU64,
}

impl BackendClient {
    /// Starts connecting to `endpoint` on a background thread.
    ///
    /// Returns immediately. The first frames render a connecting console rather
    /// than a blank one, which is the honest thing to show while there is
    /// nothing to say.
    #[must_use]
    pub fn connect(
        endpoint: String,
        wake: Wake,
        trust: Result<Option<Vec<TrustedBackendKey>>, String>,
    ) -> Self {
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let (requests, incoming) = queue::channel(Arc::clone(&view));
        let issued = AtomicU64::new(0);
        let worker_view = Arc::clone(&view);
        let client_instance_id = new_client_instance_id();
        let worker_client_instance_id = client_instance_id.clone();
        thread::Builder::new()
            .name("eew-console-backend".to_owned())
            .spawn(move || {
                let keys = match trust {
                    Ok(keys) => keys,
                    Err(detail) => {
                        set_failed(&worker_view, detail);
                        wake.request();
                        return;
                    }
                };
                let mut incoming = incoming;
                run_worker(
                    &endpoint,
                    &worker_view,
                    &mut incoming,
                    &worker_client_instance_id,
                    &wake,
                    keys,
                );
            })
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
            client_instance_id,
            issued,
        }
    }

    /// Share the latest immutable state; payloads are never copied for a frame.
    #[must_use]
    pub fn view(&self) -> Arc<BackendView> {
        self.view.lock().map_or_else(
            |poisoned| poisoned.into_inner().clone(),
            |view| view.clone(),
        )
    }

    /// Asks the backend for something.
    ///
    /// Returns an identity only after admission. Full queues retain UI intent;
    /// unsent same-channel viewports are explicitly superseded.
    pub fn request(&self, request: Request) -> Option<OpaqueId> {
        self.request_from(&self.view(), request)
    }

    /// Binds a replay request to the frame it was derived from.
    pub(crate) fn request_from(&self, frame: &BackendView, request: Request) -> Option<OpaqueId> {
        let replay_generation = if request.uses_replay_frame() {
            Some(frame.coherent_replay_generation()?)
        } else {
            None
        };
        let id = self
            .issued
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let command_id = match command_identity(&self.client_instance_id, id) {
            Ok(command_id) => command_id,
            Err(error) => {
                if let Ok(mut view) = self.view.lock() {
                    let view = Arc::make_mut(&mut view);
                    view.last_command_error = Some(error);
                }
                return None;
            }
        };
        match self.requests.enqueue(
            QueuedRequest {
                id,
                request,
                replay_generation,
            },
            &self.view,
        ) {
            Ok(()) => Some(command_id),
            Err(detail) => {
                if let Ok(mut guard) = self.view.lock() {
                    Arc::make_mut(&mut guard).last_command_error = Some(detail.to_owned());
                }
                None
            }
        }
    }
}

fn set_failed(view: &SharedView, detail: String) {
    if let Ok(mut view) = view.lock() {
        let view = Arc::make_mut(&mut view);
        view.connection = Connection::BackendFailed { detail };
    }
}

/// The connection thread.
fn run_worker(
    endpoint: &str,
    view: &SharedView,
    requests: &mut queue::Receiver,
    client_instance_id: &str,
    wake: &Wake,
    keys: Option<Vec<TrustedBackendKey>>,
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
            if requests.is_closed() {
                return;
            }
            match session(
                endpoint,
                view,
                requests,
                client_instance_id,
                wake,
                keys.clone(),
            )
            .await
            {
                Ok(()) => {}
                Err(detail) => {
                    record_session_loss(view, detail);
                    // The connection state changed, so the console has
                    // something new to draw even though no input arrived.
                    wake.request();
                }
            }
            if requests.is_closed() {
                return;
            }
            // Reconnect, rather than leaving the console dark. Bounded so a
            // backend that is not coming back does not become a busy loop.
            tokio::select! {
                () = requests.closed() => return,
                () = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
        }
    });
}

fn record_session_loss(view: &SharedView, detail: String) {
    if let Ok(mut view) = view.lock() {
        let view = Arc::make_mut(&mut view);
        view.replay_generation = view.replay_generation.wrapping_add(1);
        // The last coherent view is kept and frozen. Discarding it would leave
        // an operator with nothing to read at the moment they most need to know
        // what was true. A protocol incompatibility is also preserved: calling
        // it a routine disconnect would hide the action the operator needs.
        if !matches!(
            view.connection,
            Connection::Incompatible { .. } | Connection::BackendFailed { .. }
        ) {
            view.connection = Connection::Disconnected {
                since: Instant::now(),
            };
        }
        view.pending_commands = 0;
        view.site_publication_clock = None;
        for delivered in &mut view.deliveries {
            if matches!(
                delivered.phase,
                delivery::Phase::Sent | delivery::Phase::Acknowledged(CommandStatus::Accepted)
            ) {
                delivered.phase = delivery::Phase::Failed;
            }
        }
        view.last_connection_error = Some(detail);
    }
}

/// One connection, from handshake to loss.
async fn session(
    endpoint: &str,
    view: &SharedView,
    requests: &mut queue::Receiver,
    client_instance_id: &str,
    wake: &Wake,
    keys: Option<Vec<TrustedBackendKey>>,
) -> Result<(), String> {
    let mut stream = connect_stream(endpoint).await?;
    if let Ok(mut view) = view.lock() {
        let view = Arc::make_mut(&mut view);
        view.connection = Connection::Connecting;
        view.pending_commands = 0;
        view.authentication_sha256 = None;
        view.site_publication_clock = None;
    }
    let mut reducer = ClientReducer::new(client_limits());

    let mut hello = client_hello(
        client_instance_id,
        console_build(),
        now_timestamp()?,
        u64::from(DEFAULT_MAX_FRAME_BYTES),
    )
    .map_err(|error| error.to_string())?;
    hello.supported_product_schema_versions.extend([
        eew_products::source_prediction::FIELD_SCHEMA.to_owned(),
        eew_products::source_intensity::FIELD_SCHEMA.to_owned(),
        eew_backend::waveform::LIVE_WAVEFORM_SUPPORT_SCHEMA.to_owned(),
    ]);
    hello
        .supported_product_schema_versions
        .push(DECISION_VIEW_SCHEMA.to_owned());
    hello.supported_product_schema_versions.extend([
        eew_backend::site::policy::current::SCHEMA.to_owned(),
        eew_backend::site::policy::source_inspection::SCHEMA.to_owned(),
    ]);
    let authentication_clock = Arc::new(AuthenticationClock::new());
    let mut receiver = None;
    let mut site_hello = local_ipc_endpoint(endpoint).then(Instant::now);
    let exchange = async {
        if let Some(keys) = keys {
            let request = SignedSessionRequest::new(hello).map_err(|e| e.to_string())?;
            receiver = Some(
                SignedReceiver::new(keys, request.session_nonce, DEFAULT_MAX_FRAME_BYTES)
                    .map_err(|e| e.to_string())?,
            );
            write_frame(&mut stream, &request, DEFAULT_MAX_FRAME_BYTES)
                .await
                .map_err(|e| e.to_string())?;
        } else {
            write_frame(
                &mut stream,
                &LogicalMessage::ClientHello(Box::new(hello)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .map_err(|e| e.to_string())?;
        }
        read_authenticated(&mut stream, &mut receiver, &authentication_clock).await
    };
    let server = tokio::select! {
        () = requests.closed() => return Err("the console closed the connection".to_owned()),
        result = tokio::time::timeout(HANDSHAKE_TIMEOUT, exchange) => {
            result.map_err(|_| "timed out waiting for the backend hello".to_owned())??
        }
    };
    let (service_instance_id, mut stream_epoch, regional_declaration) = match server.message {
        LogicalMessage::ServerHello(hello) => {
            hello.validate().map_err(|error| error.to_string())?;
            if hello.selected_protocol_version != PROTOCOL_VERSION {
                let detail = format!(
                    "the backend selected {}, which this console does not speak",
                    hello.selected_protocol_version
                );
                if let Ok(mut view) = view.lock() {
                    let view = Arc::make_mut(&mut view);
                    view.connection = Connection::Incompatible {
                        detail: detail.clone(),
                    };
                }
                return Err(detail);
            }
            let declaration = regional_decision_declaration(hello.mode, &hello.stream_epoch)
                .map_err(str::to_owned)?;
            if !offers_site_clock(hello.mode, &hello.capabilities.product_schema_versions) {
                site_hello = None;
            }
            if declaration.is_some() && server.authentication.is_none() {
                return Err(
                    "The regional decision relay requires a trusted signing key.".to_owned(),
                );
            }
            (hello.service_instance_id, hello.stream_epoch, declaration)
        }
        LogicalMessage::ProtocolError(error) => {
            error.validate().map_err(|error| error.to_string())?;
            let detail = error.error.message.clone();
            if let Ok(mut view) = view.lock() {
                let view = Arc::make_mut(&mut view);
                view.connection = Connection::Incompatible {
                    detail: detail.clone(),
                };
            }
            return Err(detail);
        }
        _ => return Err("the backend did not begin with a hello".to_owned()),
    };

    let site_clock_supported = site_hello.is_some();
    let (reader, mut writer) = tokio::io::split(stream);
    let (incoming_tx, mut incoming_rx) = tokio::sync::mpsc::channel(INCOMING_CAPACITY);
    let reader_task = tokio::spawn(read_pump(
        reader,
        incoming_tx,
        receiver,
        Arc::clone(&authentication_clock),
    ));
    let mut regional_deadline =
        regional_declaration.map(|_| tokio::time::Instant::now() + REGIONAL_HEARTBEAT_DEADLINE);

    // A request taken from the wait below, to be written on the next pass.
    let mut pending: Option<QueuedRequest> = None;
    let mut in_flight = std::collections::BTreeSet::new();
    let outcome = 'connection: loop {
        // A bounded burst of user requests before waiting on the backend. The
        // burst cap prevents a resize storm from starving replies indefinitely.
        for _ in 0..REQUEST_BURST {
            if in_flight.len() >= delivery::MAX_IN_FLIGHT {
                break;
            }
            let queued = match pending.take() {
                Some(queued) => Some(queued),
                None => match next_request(requests) {
                    Ok(queued) => queued,
                    Err(error) => break 'connection Err(error),
                },
            };
            let Some(queued) = queued else {
                break;
            };
            let may_send = {
                let Ok(mut guard) = view.lock() else {
                    break 'connection Err("the command's local view is unavailable".to_owned());
                };
                let view = Arc::make_mut(&mut guard);
                let refused = if regional_declaration.is_some() {
                    Some("Signed regional decision observation is read-only.")
                } else if queued
                    .replay_generation
                    .is_some_and(|generation| view.coherent_replay_generation() != Some(generation))
                {
                    Some("The backend stream changed before its request could be sent.")
                } else if view.mode == Some(BackendMode::LiveShadow)
                    && matches!(queued.request, Request::Viewport { .. })
                    && !view.waveform_viewport_supported
                {
                    Some("The live backend does not offer waveform reads.")
                } else {
                    None
                };
                if let Some(detail) = refused {
                    delivery::record(view, queued.id, delivery::Phase::Failed);
                    view.last_command_error = Some(detail.to_owned());
                    false
                } else {
                    delivery::record(view, queued.id, delivery::Phase::Sent);
                    true
                }
            };
            if !may_send {
                wake.request();
                continue;
            }
            let command = match build_command(
                queued.request,
                queued.id,
                &service_instance_id,
                &stream_epoch,
                client_instance_id,
            ) {
                Ok(command) => command,
                Err(error) => break 'connection Err(error),
            };
            in_flight.insert(command.command_id.clone());
            if let Err(error) = write_frame(
                &mut writer,
                &LogicalMessage::Command(Box::new(command)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            {
                break 'connection Err(error.to_string());
            }
            if let Ok(mut view) = view.lock() {
                let view = Arc::make_mut(&mut view);
                view.pending_commands = view.pending_commands.saturating_add(1);
            }
        }

        // Waits on both sides rather than polling one of them on a timer. A
        // ten-millisecond poll woke this thread a hundred times a second for as
        // long as the console ran, which is the idle burn planning document 14
        // section 11 forbids -- and it did it whether or not anything was
        // happening.
        let message = tokio::select! {
            () = requests.closed() => break Err("the console closed the request queue".to_owned()),
            () = tokio::time::sleep_until(regional_deadline.unwrap_or_else(tokio::time::Instant::now)), if regional_deadline.is_some() => {
                break Err("timed out waiting for the signed regional decision heartbeat".to_owned());
            }
            message = incoming_rx.recv() => match message {
                Some(Ok(message)) => message,
                Some(Err(error)) => break Err(error),
                None => break Err("the backend reader stopped".to_owned()),
            },
            queued = requests.recv(), if in_flight.len() < delivery::MAX_IN_FLIGHT => {
                let Some(queued) = queued else {
                    break Err("the console closed the connection".to_owned());
                };
                pending = Some(queued);
                continue;
            }
        };

        if let Err(error) = message.validate_admission(&authentication_clock) {
            break Err(error);
        }
        if let Some(declaration) = regional_declaration
            && let Err(error) = validate_regional_publication(
                &message.message,
                &service_instance_id,
                &stream_epoch,
                declaration,
                view,
            )
        {
            break Err(error);
        }
        let authentication = message.authentication;
        let first_hello = site_hello.take().filter(|_| {
            matches!(&message.message, LogicalMessage::Snapshot(snapshot)
                if snapshot.stream_epoch == stream_epoch && snapshot.mode == BackendMode::LiveShadow)
        });
        if let LogicalMessage::CommandResult(result) = &message.message {
            in_flight.remove(&result.command_id);
        }
        let mut site_epoch_changed = false;
        if let LogicalMessage::Snapshot(snapshot) = &message.message {
            // A prepared regional owner can first expose only its saved
            // local settings, or start a run before a site was saved. The
            // first live site snapshot needs its own publication-time hello.
            site_epoch_changed = if site_clock_supported {
                snapshot.stream_epoch != stream_epoch
            } else {
                offers_site_clock(
                    snapshot.mode,
                    &snapshot.capabilities.product_schema_versions,
                )
            };
            stream_epoch = snapshot.stream_epoch.clone();
        }
        if let Err(error) = apply(
            message.message,
            &mut reducer,
            view,
            &service_instance_id,
            wake,
            first_hello,
        ) {
            break Err(error);
        }
        if site_epoch_changed {
            break Err(
                "The current site stream changed and requires a fresh local hello.".to_owned(),
            );
        }
        if let Some(hello_at) = first_hello
            && view
                .lock()
                .ok()
                .and_then(|v| v.publication_received_at.checked_duration_since(hello_at))
                .is_some_and(|lag| lag >= MAX_SITE_CLOCK_HANDSHAKE_LAG)
        {
            break Err(
                "The initial site clock handshake was delayed; reconnecting for a fresh local hello."
                    .to_owned(),
            );
        }
        if regional_deadline.is_some() {
            if !view.lock().is_ok_and(|view| view.connection.is_current()) {
                break Err(
                    "The regional decision stream requires a fresh signed snapshot.".to_owned(),
                );
            }
            regional_deadline = Some(tokio::time::Instant::now() + REGIONAL_HEARTBEAT_DEADLINE);
        }
        if let Ok(mut view) = view.lock() {
            let view = Arc::make_mut(&mut view);
            view.authentication_sha256 = authentication;
        }
    };
    reader_task.abort();
    outcome
}

fn offers_site_clock(mode: BackendMode, schemas: &[String]) -> bool {
    mode == BackendMode::LiveShadow
        && schemas.iter().any(|schema| {
            matches!(
                schema.as_str(),
                eew_backend::site::policy::current::SCHEMA
                    | eew_backend::site::policy::source_inspection::SCHEMA
            )
        })
}

fn validate_regional_publication(
    message: &LogicalMessage,
    service: &OpaqueId,
    epoch: &OpaqueId,
    declaration: Sha256Hex,
    view: &SharedView,
) -> Result<(), String> {
    let valid_owner = |envelope: &ProductEnvelope| {
        envelope.product_id.as_str() == "decision.owner"
            && envelope.product_kind == ProductKind::DiagnosticEvent
            && envelope.payload_schema_version == DECISION_VIEW_SCHEMA
            && envelope.producer.configuration_sha256 == declaration
    };
    match message {
        LogicalMessage::Snapshot(snapshot) => {
            let valid_state = match snapshot.products.as_slice() {
                [] => snapshot.sequence == Sequence::ORIGIN,
                [owner] => snapshot.sequence != Sequence::ORIGIN && valid_owner(owner),
                _ => false,
            };
            if snapshot.mode != BackendMode::LiveShadow
                || snapshot.service_instance_id != *service
                || snapshot.stream_epoch != *epoch
                || !valid_state
            {
                return Err("Signed regional snapshot differs from its declaration.".to_owned());
            }
            let prior = view
                .lock()
                .map(|view| Arc::clone(&view))
                .map_err(|_| "The current console view is unavailable.")?;
            if prior.mode == Some(BackendMode::LiveShadow)
                && prior.stream_epoch.as_deref() == Some(epoch.as_str())
                && (snapshot.sequence.get() < prior.sequence
                    || (snapshot.sequence.get() == prior.sequence
                        && snapshot.products.as_slice() != prior.products.as_ref()))
            {
                return Err(
                    "Signed regional snapshot conflicts with the last observed cut.".to_owned(),
                );
            }
        }
        LogicalMessage::Delta(delta)
            if delta
                .changes
                .iter()
                .all(|change| valid_owner(&change.product)) => {}
        _ => return Err("Unexpected message in the signed regional decision stream.".to_owned()),
    }
    Ok(())
}

#[derive(Debug)]
struct ReceivedMessage {
    message: LogicalMessage,
    authentication: Option<eew_protocol::Sha256Hex>,
    signed_window: Option<(ProtocolTimestamp, ProtocolTimestamp, ReceiveClock)>,
}
impl ReceivedMessage {
    fn validate_admission(&self, clock: &AuthenticationClock) -> Result<(), String> {
        if self.signed_window.is_none() {
            return Ok(());
        }
        self.validate_admission_at(receive_clock(clock)?)
    }
    fn validate_admission_at(&self, now: ReceiveClock) -> Result<(), String> {
        let Some((issued, expires, prior)) = self.signed_window else {
            return Ok(());
        };
        now.validate_window(issued, expires, Some(prior))
            .map_err(|_| {
                "signed message expired or clock changed before reducer admission".to_owned()
            })
    }
}
struct AuthenticationClock {
    origin: Instant,
}
impl AuthenticationClock {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}
fn receive_clock(clock: &AuthenticationClock) -> Result<ReceiveClock, String> {
    let utc = now_timestamp()?;
    let nanos = u64::try_from(clock.origin.elapsed().as_nanos())
        .map_err(|_| "local authentication clock overflow")?;
    Ok(ReceiveClock {
        utc,
        monotonic: eew_domain::MonotonicTimestamp::from_nanos(nanos),
    })
}

async fn read_authenticated<R: AsyncRead + Unpin>(
    reader: &mut R,
    receiver: &mut Option<SignedReceiver>,
    clock: &AuthenticationClock,
) -> Result<ReceivedMessage, String> {
    if let Some(receiver) = receiver {
        for _ in 0..=INCOMING_CAPACITY {
            let signed: SignedMessage = read_frame(
                reader,
                signed_frame_limit(DEFAULT_MAX_FRAME_BYTES).map_err(|e| e.to_string())?,
            )
            .await
            .map_err(|e| e.to_string())?;
            let at = receive_clock(clock)?;
            match receiver.verify(&signed, at).map_err(|e| e.to_string())? {
                VerifiedMessage::Duplicate => continue,
                VerifiedMessage::New(message) => {
                    return Ok(ReceivedMessage {
                        message: *message,
                        authentication: Some(signed.key_sha256),
                        signed_window: Some((signed.issued_utc, signed.expires_utc, at)),
                    });
                }
            }
        }
        return Err("excessive signed-message duplicates".to_owned());
    }
    let message = read_frame(reader, DEFAULT_MAX_FRAME_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    Ok(ReceivedMessage {
        message,
        authentication: None,
        signed_window: None,
    })
}
async fn read_pump<R>(
    mut reader: R,
    incoming: tokio::sync::mpsc::Sender<Result<ReceivedMessage, String>>,
    mut receiver: Option<SignedReceiver>,
    clock: Arc<AuthenticationClock>,
) where
    R: AsyncRead + Unpin,
{
    loop {
        let message = read_authenticated(&mut reader, &mut receiver, &clock).await;
        let finished = message.is_err();
        if incoming.send(message).await.is_err() || finished {
            return;
        }
    }
}

fn next_request(requests: &mut queue::Receiver) -> Result<Option<QueuedRequest>, String> {
    requests.try_recv()
}

/// Applies one backend message to the reducer and publishes the result.
fn apply(
    message: LogicalMessage,
    reducer: &mut ClientReducer,
    view: &SharedView,
    service_instance_id: &OpaqueId,
    wake: &Wake,
    first_site_hello: Option<Instant>,
) -> Result<(), String> {
    // Anything that reaches here changed what the console would draw, so it
    // asks for exactly one frame. This is the whole of the console's repaint
    // policy besides input and animation.
    let outcome = apply_message_with_site_hello(
        message,
        reducer,
        view,
        service_instance_id,
        first_site_hello,
    );
    wake.request();
    outcome
}

#[cfg(test)]
fn apply_message(
    message: LogicalMessage,
    reducer: &mut ClientReducer,
    view: &SharedView,
    service_instance_id: &OpaqueId,
) -> Result<(), String> {
    apply_message_with_site_hello(message, reducer, view, service_instance_id, None)
}

fn apply_message_with_site_hello(
    message: LogicalMessage,
    reducer: &mut ClientReducer,
    view: &SharedView,
    service_instance_id: &OpaqueId,
    first_site_hello: Option<Instant>,
) -> Result<(), String> {
    match message {
        LogicalMessage::Snapshot(snapshot) => {
            validate_snapshot_continuity(&snapshot, service_instance_id, view)?;
            let qualification = snapshot.qualification.clone();
            let mode = snapshot.mode;
            let waveform_viewport_supported = snapshot
                .capabilities
                .commands
                .contains(&CommandType::RequestWaveformViewport);
            let live_waveform_support_advertised = snapshot
                .capabilities
                .product_schema_versions
                .iter()
                .any(|schema| schema == eew_backend::waveform::LIVE_WAVEFORM_SUPPORT_SCHEMA);
            let replay_open_supported = snapshot
                .capabilities
                .commands
                .contains(&CommandType::OpenVerifiedReplay);
            let epoch = snapshot.stream_epoch.as_str().to_owned();
            let message_id = snapshot.message_id.clone();
            let generated_utc = snapshot.generated_utc;
            let backend_publication = snapshot
                .backend_publication
                .clone()
                .ok_or_else(|| "the snapshot has no backend publication boundary".to_owned())?;
            reducer
                .apply_snapshot(&snapshot)
                .map_err(|error| error.to_string())?;
            let received_at = Instant::now();
            let received_utc = now_timestamp()?;
            let transit = current_message_transit(
                message_id,
                generated_utc,
                &backend_publication,
                received_utc,
            )?;
            publish(
                view,
                reducer,
                service_instance_id,
                Some(transit),
                true,
                |view| {
                    if view.stream_epoch.as_deref() != Some(epoch.as_str()) {
                        view.replay_generation = view.replay_generation.wrapping_add(1);
                        view.site_publication_clock = None;
                        view.station_roster_clock_floor = None;
                    }
                    if mode == BackendMode::LiveShadow {
                        view.observe_site_publication(
                            &backend_publication,
                            received_at,
                            received_utc,
                            first_site_hello,
                        );
                    } else {
                        view.site_publication_clock = None;
                    }
                    mark_snapshot_compatible(view);
                    view.snapshot_generation = view.snapshot_generation.wrapping_add(1);
                    view.qualification = qualification;
                    view.mode = Some(mode);
                    view.waveform_viewport_supported = waveform_viewport_supported;
                    view.live_waveform_support_advertised = live_waveform_support_advertised;
                    view.replay_open_supported = replay_open_supported;
                    view.stream_epoch = Some(epoch);
                    view.record_publication(backend_publication.at_monotonic, received_at);
                },
            );
        }
        LogicalMessage::Delta(delta) => {
            let follows_applied_cut = delta.previous_sequence == reducer.applied_sequence();
            let message_id = delta.message_id.clone();
            let generated_utc = delta.generated_utc;
            let backend_publication = delta.backend_publication.clone();
            match reducer.apply_delta(&delta) {
                // The reducer accepts an idempotent resend without applying its
                // clock. A receipt for that resend cannot refresh this cut.
                Ok(()) if !follows_applied_cut => return Ok(()),
                Ok(()) => {
                    let backend_publication = backend_publication.ok_or_else(|| {
                        "the delta has no backend publication boundary".to_owned()
                    })?;
                    let received_at = Instant::now();
                    let received_utc = now_timestamp()?;
                    let transit = current_message_transit(
                        message_id,
                        generated_utc,
                        &backend_publication,
                        received_utc,
                    )?;
                    publish(
                        view,
                        reducer,
                        service_instance_id,
                        Some(transit),
                        !delta.changes.is_empty(),
                        |view| {
                            view.connection = Connection::Compatible;
                            view.observe_site_publication(
                                &backend_publication,
                                received_at,
                                received_utc,
                                None,
                            );
                            view.record_publication(backend_publication.at_monotonic, received_at);
                        },
                    );
                }
                Err(error) => {
                    // The reducer refused and said what to do about it. The console
                    // reports that state rather than guessing at the missing
                    // entries, which is the whole point of carrying a recovery.
                    let recovery = error.recovery();
                    publish(view, reducer, service_instance_id, None, false, |view| {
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
            }
        }
        LogicalMessage::CommandResult(result) => {
            result.validate().map_err(|error| error.to_string())?;
            if result.service_instance_id != *service_instance_id {
                return Err("a command result came from a different service instance".to_owned());
            }
            if reducer
                .stream_epoch()
                .is_some_and(|epoch| *epoch != result.stream_epoch)
            {
                return Err("a command result came from a different stream epoch".to_owned());
            }
            let failed = matches!(
                result.status,
                CommandStatus::Rejected | CommandStatus::Failed
            );
            let detail = result.error.as_ref().map(|error| error.message.clone());
            let recoverability = result.error.as_ref().map(|error| error.recoverability);
            let recorded = result.as_ref().clone();
            publish(view, reducer, service_instance_id, None, false, |view| {
                view.pending_commands = view.pending_commands.saturating_sub(1);
                retain_command_result(view, recorded);
                if failed {
                    view.last_command_error = detail.clone();
                }
                view.connection = match recoverability {
                    Some(eew_protocol::Recoverability::RequestResnapshot) => {
                        Connection::Resnapshotting
                    }
                    Some(eew_protocol::Recoverability::Reconnect) => Connection::Disconnected {
                        since: Instant::now(),
                    },
                    Some(eew_protocol::Recoverability::Fatal) => Connection::Incompatible {
                        detail: view
                            .last_command_error
                            .clone()
                            .unwrap_or_else(|| "the backend reported a fatal error".to_owned()),
                    },
                    Some(eew_protocol::Recoverability::RetrySameConnection) | None => {
                        view.connection.clone()
                    }
                };
            });
            if matches!(
                recoverability,
                Some(eew_protocol::Recoverability::Reconnect | eew_protocol::Recoverability::Fatal)
            ) {
                return Err(detail
                    .unwrap_or_else(|| "the backend required the connection to end".to_owned()));
            }
        }
        LogicalMessage::ProtocolError(error) => {
            let detail = error.error.message.clone();
            if error
                .service_instance_id
                .as_ref()
                .is_some_and(|observed| observed != service_instance_id)
            {
                return Err("a protocol error came from a different service instance".to_owned());
            }
            let recoverability = error.error.recoverability;
            publish(view, reducer, service_instance_id, None, false, |view| {
                view.last_command_error = Some(detail.clone());
                view.connection = match recoverability {
                    eew_protocol::Recoverability::RetrySameConnection => view.connection.clone(),
                    eew_protocol::Recoverability::RequestResnapshot => Connection::Resnapshotting,
                    eew_protocol::Recoverability::Reconnect => Connection::Disconnected {
                        since: Instant::now(),
                    },
                    eew_protocol::Recoverability::Fatal => Connection::Incompatible {
                        detail: detail.clone(),
                    },
                };
            });
            if matches!(
                recoverability,
                eew_protocol::Recoverability::Reconnect | eew_protocol::Recoverability::Fatal
            ) {
                return Err(detail);
            }
        }
        LogicalMessage::ClientHello(_)
        | LogicalMessage::ServerHello(_)
        | LogicalMessage::Command(_) => {
            return Err("the backend sent a message only a client may send".to_owned());
        }
    }
    Ok(())
}

fn validate_snapshot_continuity(
    snapshot: &Snapshot,
    service: &OpaqueId,
    view: &SharedView,
) -> Result<(), String> {
    if snapshot.service_instance_id != *service {
        return Err("a snapshot came from a different service instance".to_owned());
    }
    // The reconnect reducer starts empty, but the console still holds its last
    // validated cut. Publication clocks and message identities may change.
    let prior = view
        .lock()
        .map(|view| Arc::clone(&view))
        .map_err(|_| "the current console view is unavailable".to_owned())?;
    if prior.service_instance_id.as_deref() != Some(service.as_str())
        || prior.stream_epoch.as_deref() != Some(snapshot.stream_epoch.as_str())
    {
        return Ok(());
    }
    let sequence = snapshot.sequence.get();
    let same_products = || {
        // The reducer publishes products in identity order. Snapshot senders
        // may serialize the same set in a different order.
        snapshot.products.len() == prior.products.len()
            && snapshot.products.iter().all(|product| {
                prior
                    .products
                    .binary_search_by(|old| old.product_id.cmp(&product.product_id))
                    .ok()
                    .and_then(|index| prior.products.get(index))
                    == Some(product)
            })
    };
    if sequence < prior.sequence || (sequence == prior.sequence && !same_products()) {
        return Err(
            "a snapshot conflicts with the last observed cut for this service and stream"
                .to_owned(),
        );
    }
    Ok(())
}

/// Marks the first coherent state of a connection.
///
/// Both the previous connection failure and earlier command errors describe
/// the old session. A coherent snapshot starts the new session's diagnostics.
fn mark_snapshot_compatible(view: &mut BackendView) {
    view.connection = Connection::Compatible;
    view.last_connection_error = None;
    view.last_command_error = None;
    view.command_results.clear();
}

fn retain_command_result(view: &mut BackendView, result: CommandResult) {
    if let Some(id) = result
        .command_id
        .as_str()
        .strip_prefix("command.console.")
        .and_then(|id| id.rsplit('.').next())
        .and_then(|id| id.parse().ok())
    {
        delivery::record(view, id, delivery::Phase::Acknowledged(result.status));
    }
    view.command_results.push_back(result);
    while view.command_results.len() > COMMAND_RESULT_CAPACITY {
        view.command_results.pop_front();
    }
}

/// Publish one immutable view. Build changed payload buffers outside the UI lock.
fn publish(
    view: &SharedView,
    reducer: &ClientReducer,
    service_instance_id: &OpaqueId,
    transit: Option<MessageTransitTiming>,
    replace_products: bool,
    adjust: impl FnOnce(&mut BackendView),
) {
    let products = (replace_products && matches!(reducer.state(), ReducerState::Coherent))
        .then(|| Arc::from(reducer.products().into_iter().cloned().collect::<Vec<_>>()));
    let ntp_offset = products.as_deref().map(monitor_ntp_offset);
    let Ok(mut guard) = view.lock() else {
        return;
    };
    let view = Arc::make_mut(&mut guard);
    let retired_products = products.map(|products| std::mem::replace(&mut view.products, products));
    if let Some(offset) = ntp_offset {
        view.ntp_offset_nanos = offset;
    }
    if matches!(reducer.state(), ReducerState::Coherent) {
        view.sequence = reducer.applied_sequence().get();
    }
    view.clock = reducer.clock();
    if view.service_instance_id.as_deref() != Some(service_instance_id.as_str()) {
        view.station_roster_clock_floor = None;
    }
    view.service_instance_id = Some(service_instance_id.as_str().to_owned());
    adjust(view);
    if let Some(transit) = transit {
        view.latest_message_transit = Some(transit);
    }
    drop(guard);
    drop(retired_products);
}

fn monitor_ntp_offset(products: &[ProductEnvelope]) -> Option<i64> {
    let monitor = products.iter().find(|product| {
        product.payload_schema_version == eew_backend::live_station::monitor::SCHEMA
            && product.lifecycle.is_current()
    })?;
    let ntp = monitor.payload.get("ntp_clock")?;
    if ntp.get("synced")?.as_bool()? {
        ntp.get("offset_nanos")?.as_i64()
    } else {
        None
    }
}

fn current_message_transit(
    message_id: OpaqueId,
    generated_utc: ProtocolTimestamp,
    backend_publication: &BackendPublication,
    received_utc: ProtocolTimestamp,
) -> Result<MessageTransitTiming, String> {
    MessageTransitTiming::current_with_publication(
        message_id,
        generated_utc,
        backend_publication,
        received_utc,
    )
    .map_err(|error| error.to_string())
}

fn build_command(
    request: Request,
    counter: u64,
    service_instance_id: &OpaqueId,
    stream_epoch: &OpaqueId,
    client_instance_id: &str,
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
        Request::CatchUp(after) => (
            CommandType::RequestCatchUp,
            CommandArguments {
                after_sequence: Some(eew_protocol::Sequence::new(after)),
                ..CommandArguments::default()
            },
        ),
        Request::OpenSession(path) => (
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some(path),
                ..CommandArguments::default()
            },
        ),
        Request::OpenPinnedSession {
            path,
            expected_descriptor_sha256,
        } => (
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some(path),
                expected_descriptor_sha256: Some(expected_descriptor_sha256),
                ..CommandArguments::default()
            },
        ),
        Request::Viewport {
            canonical_source,
            start_unix_nanos,
            end_exclusive_unix_nanos,
            maximum_points,
            display_filter,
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
                    display_filter,
                }),
                ..CommandArguments::default()
            },
        ),
        Request::CreateMonitoredSite(draft) => (
            CommandType::CreateMonitoredSite,
            CommandArguments {
                create_monitored_site: Some(draft),
                ..CommandArguments::default()
            },
        ),
        Request::ReplaceMonitoredSite(replacement) => (
            CommandType::ReplaceMonitoredSite,
            CommandArguments {
                replace_monitored_site: Some(replacement),
                ..CommandArguments::default()
            },
        ),
        Request::DeleteMonitoredSite(deletion) => (
            CommandType::DeleteMonitoredSite,
            CommandArguments {
                delete_monitored_site: Some(deletion),
                ..CommandArguments::default()
            },
        ),
        Request::SelectSite(site_id) => (
            CommandType::SelectSite,
            CommandArguments {
                site_id: Some(site_id),
                ..CommandArguments::default()
            },
        ),
    };
    Ok(Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: identity(format!("message.console.{counter}"))?,
        command_id: command_identity(client_instance_id, counter)?,
        generated_utc: now_timestamp()?,
        client_instance_id: identity(client_instance_id.to_owned())?,
        expected_service_instance_id: service_instance_id.clone(),
        expected_stream_epoch: stream_epoch.clone(),
        command_type,
        arguments,
    })
}

pub(crate) fn now_timestamp() -> Result<ProtocolTimestamp, String> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("the host UTC clock is before 1970: {error}"))?;
    let nanos = i64::try_from(elapsed.as_nanos())
        .map_err(|_| "the host UTC clock is outside the supported range".to_owned())?;
    timestamp(nanos)
}

fn command_identity(client_instance_id: &str, counter: u64) -> Result<OpaqueId, String> {
    OpaqueId::new(
        "console command identifier",
        format!("command.console.{client_instance_id}.{counter}"),
    )
    .map_err(|error| error.to_string())
}

fn new_client_instance_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("console.{}.{}.{}", process::id(), nanos, nonce)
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
        maximum_monitored_sites: 32,
    }
}

fn console_build() -> BuildIdentity {
    let (commit_sha, dirty) = build_commit_identity();
    BuildIdentity {
        build_id: OpaqueId::new("build_id", format!("build.{}", env!("CARGO_PKG_VERSION")))
            .unwrap_or_else(|_| fallback_identity()),
        commit_sha,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        target: std::env::consts::ARCH.to_owned(),
        dirty,
    }
}

fn build_commit_identity() -> (String, bool) {
    let commit = option_env!("EEW_COMMIT_SHA").filter(|value| {
        value.len() == 40
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    });
    commit.map_or_else(|| ("0".repeat(40), true), |value| (value.to_owned(), false))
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
fn local_ipc_endpoint(endpoint: &str) -> bool {
    const WINDOWS_PREFIX: &str = r"\\.\pipe\";
    !cfg!(windows)
        || endpoint
            .get(..WINDOWS_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(WINDOWS_PREFIX))
}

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
    use super::{
        AuthenticationClock, BackendClient, BackendView, Connection, Request, apply_message,
        as_f64, build_command, client_limits, console_build, mark_snapshot_compatible, read_pump,
        record_session_loss, retain_command_result, validate_regional_publication,
    };
    use eew_backend::decision::REGIONAL_DECISION_EPOCH_PREFIX;
    use eew_domain::MonotonicTimestamp;
    use eew_protocol::{
        BackendMode, BackendPublication, BoundaryClockQuality, BoundaryUnavailableReason,
        COMMAND_RESULT_SCHEMA, Capabilities, ClockRunState, ClockState, CommandArtifact,
        CommandResult, CommandStatus, CommandType, CrossProcessDuration, DELTA_SCHEMA,
        DeleteMonitoredSite, Delta, LocationSource, LogicalMessage, MonitoredSiteDraft, OpaqueId,
        PROTOCOL_VERSION, ProtocolTimestamp, Rate, ReplaceMonitoredSite, Revision, SNAPSHOT_SCHEMA,
        Sequence, SitePersistencePolicy, SitePrivacyPolicy, Snapshot, UtcBoundaryEvidence,
    };
    use std::{
        sync::{Arc, Mutex, atomic::AtomicU64},
        time::Instant,
    };
    use tokio::io::AsyncWriteExt;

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

    fn publication(monotonic_nanos: u64) -> BackendPublication {
        BackendPublication::host_unqualified(
            ProtocolTimestamp::parse("2026-08-24T12:00:00Z").expect("valid"),
            MonotonicTimestamp::from_nanos(monotonic_nanos),
        )
    }

    fn site_draft() -> MonitoredSiteDraft {
        MonitoredSiteDraft {
            label: "Private Home".to_owned(),
            latitude_degrees: 35.25,
            longitude_degrees: -117.75,
            elevation_metres: Some(810.0),
            horizontal_uncertainty_metres: 25.0,
            location_source: LocationSource::Manual,
            location_provider: None,
            acquired_utc: ProtocolTimestamp::parse("2026-08-24T12:00:00Z").expect("valid"),
            persistence: SitePersistencePolicy::SessionOnly,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: None,
        }
    }

    fn command_result(counter: u64) -> CommandResult {
        let id = |value: String| OpaqueId::new("test", value).expect("valid ID");
        let now = ProtocolTimestamp::parse("2026-08-24T12:00:00Z").expect("valid");
        CommandResult {
            schema_version: COMMAND_RESULT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: id(format!("message.result.{counter}")),
            generated_utc: now,
            service_instance_id: id("service.test".to_owned()),
            stream_epoch: id("stream.test".to_owned()),
            command_id: id(format!("command.console.{counter}")),
            status: CommandStatus::Completed,
            resulting_sequence: None,
            error: None,
            artifact: Some(CommandArtifact {
                kind: "monitored_site".to_owned(),
                id: id("site.local.1".to_owned()),
                sha256: None,
            }),
        }
    }

    fn snapshot(service: &OpaqueId, stream: &OpaqueId) -> Snapshot {
        Snapshot {
            schema_version: SNAPSHOT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: OpaqueId::new("test", "message.snapshot.transit").expect("valid ID"),
            generated_utc: ProtocolTimestamp::parse("2026-08-24T12:00:00Z").expect("valid"),
            backend_publication: Some(publication(10)),
            service_instance_id: service.clone(),
            stream_epoch: stream.clone(),
            mode: BackendMode::OfflineDemo,
            sequence: Sequence::ORIGIN,
            earliest_journal_sequence_available: Sequence::ORIGIN,
            clock: clock(ClockRunState::Paused, 0, 0),
            capabilities: Capabilities {
                protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
                product_schema_versions: Vec::new(),
                commands: Vec::new(),
                modes: vec![BackendMode::OfflineDemo],
                limits: client_limits(),
            },
            products: Vec::new(),
            qualification: Some("experimental test fixture".to_owned()),
        }
    }

    #[test]
    fn reconnect_does_not_replace_expired_decision_with_an_old_same_stream_view() {
        use crate::projection::{
            Projected, decision_envelopes_for_tests, expired_decision_envelopes_for_tests,
        };
        use eew_core::DecisionLifecycleState;
        use eew_protocol::ClientReducer;

        let service = OpaqueId::new("test", "service.decision").expect("valid ID");
        let stream = OpaqueId::new("test", "epoch.decision").expect("valid epoch");
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let apply = |snapshot, reducer: &mut ClientReducer| {
            apply_message(
                LogicalMessage::Snapshot(Box::new(snapshot)),
                reducer,
                &view,
                &service,
            )
        };
        let observed = || {
            let view = view.lock().expect("shared client view");
            let projected = Projected::from_envelopes(&view.products);
            (
                projected.decision_views()[0].records[0].clone(),
                view.connection.clone(),
            )
        };
        let mut old = snapshot(&service, &stream);
        old.sequence = Sequence::new(1);
        old.products = decision_envelopes_for_tests(None);
        let mut terminal = snapshot(&service, &stream);
        terminal.sequence = Sequence::new(2);
        terminal.products = expired_decision_envelopes_for_tests(None);
        let mut initial = ClientReducer::new(client_limits());
        apply(old.clone(), &mut initial).expect("initial acknowledged decision");
        let (issued, connection) = observed();
        assert_eq!(issued.state, DecisionLifecycleState::Active);
        assert!(connection.is_current());
        apply(terminal.clone(), &mut initial).expect("terminal cut");
        let (expired, connection) = observed();
        assert_eq!(expired.identity.decision_id, issued.identity.decision_id);
        assert_eq!(expired.state, DecisionLifecycleState::Expired);
        assert!(connection.is_current());
        record_session_loss(&view, "authored disconnect".to_owned());

        let mut reconnect = ClientReducer::new(client_limits());
        assert!(apply(old.clone(), &mut reconnect).is_err());
        let mut conflicting = old.clone();
        conflicting.sequence = terminal.sequence;
        assert!(apply(conflicting, &mut reconnect).is_err());
        let mut mislabeled = old.clone();
        mislabeled.service_instance_id = OpaqueId::new("test", "service.other").expect("other ID");
        assert!(apply(mislabeled, &mut reconnect).is_err());
        let (last, connection) = observed();
        assert_eq!(last, expired);
        assert!(!connection.is_current());

        terminal.backend_publication = Some(publication(20));
        apply(terminal, &mut reconnect).expect("same terminal cut can reconnect");
        let (restored, connection) = observed();
        assert_eq!(restored, expired);
        assert!(connection.is_current());
        let prior_generation = view.lock().expect("view").coherent_replay_generation();

        old.stream_epoch = OpaqueId::new("test", "epoch.reopened").expect("fresh epoch");
        apply(old, &mut reconnect).expect("a new epoch owns its own sequence");
        let (new_scope, connection) = observed();
        assert_eq!(new_scope, issued);
        assert!(connection.is_current());
        assert_ne!(
            view.lock().expect("view").coherent_replay_generation(),
            prior_generation
        );
    }

    #[test]
    fn regional_reconnect_validates_declaration_and_retains_the_last_cut() {
        let products = crate::projection::decision_envelopes_for_tests(Some("upstream_closed"));
        let declaration = products[0].producer.configuration_sha256;
        let epoch = OpaqueId::new(
            "test",
            format!("{REGIONAL_DECISION_EPOCH_PREFIX}{}", declaration.to_hex()),
        )
        .expect("valid epoch");
        let service = OpaqueId::new("test", "relay.restarted").expect("valid ID");
        let prior = Arc::new(Mutex::new(Arc::new(BackendView {
            mode: Some(BackendMode::LiveShadow),
            stream_epoch: Some(epoch.as_str().to_owned()),
            sequence: 2,
            products: Arc::from(products.clone()),
            ..BackendView::default()
        })));
        let mut original = snapshot(&service, &epoch);
        original.mode = BackendMode::LiveShadow;
        original.sequence = Sequence::new(2);
        original.products = products;
        let validates = |view: Snapshot| {
            validate_regional_publication(
                &LogicalMessage::Snapshot(Box::new(view)),
                &service,
                &epoch,
                declaration,
                &prior,
            )
        };
        validates(original.clone()).expect("same cut after restart");

        let mut earlier = original.clone();
        earlier.sequence = Sequence::new(1);
        assert!(
            validates(earlier)
                .expect_err("older cut")
                .contains("last observed cut")
        );

        let mut different = original.clone();
        different.products[0].status_reason = Some("upstream_lost".to_owned());
        assert!(
            validates(different)
                .expect_err("conflicting same cut")
                .contains("last observed cut")
        );

        let mut foreign = original;
        foreign.products[0].producer.configuration_sha256 =
            eew_protocol::Sha256Hex::parse(&"a".repeat(64)).expect("valid digest");
        assert!(
            validates(foreign)
                .expect_err("foreign authority")
                .contains("declaration")
        );
    }

    #[cfg(windows)]
    fn local_test_listener(
        directory: &std::path::Path,
    ) -> (String, tokio::net::windows::named_pipe::NamedPipeServer) {
        let endpoint = format!(
            r"\\.\pipe\eew-console-test-{}-{}",
            std::process::id(),
            directory.file_name().expect("temp name").to_string_lossy()
        );
        let listener = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&endpoint)
            .expect("local listener");
        (endpoint, listener)
    }

    #[cfg(unix)]
    fn local_test_listener(directory: &std::path::Path) -> (String, tokio::net::UnixListener) {
        let socket = directory.join("decision.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("local listener");
        (socket.to_string_lossy().into_owned(), listener)
    }

    #[tokio::test]
    async fn local_site_clock_spends_delayed_ipc_and_never_reanchors_without_a_hello() {
        use super::{SharedView, Wake, now_timestamp, queue, session};
        use eew_backend::{DEFAULT_MAX_FRAME_BYTES, read_frame, write_frame};
        use eew_protocol::{HelloDirection, SERVER_HELLO_SCHEMA, ServerHello};
        use std::time::Duration;

        async fn wait_for_writer(
            view: &SharedView,
            writer: MonotonicTimestamp,
        ) -> Arc<BackendView> {
            loop {
                let frame = view.lock().expect("view").clone();
                if frame.latest_publication_monotonic == Some(writer)
                    && frame.connection.is_current()
                {
                    return frame;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        let directory = tempfile::tempdir().expect("local endpoint directory");
        let (endpoint, listener) = local_test_listener(directory.path());
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let (_commands, mut requests) = queue::channel(Arc::clone(&view));
        let wake = Wake::new(egui::Context::default());
        let engine = session(
            &endpoint,
            &view,
            &mut requests,
            "console.site.test",
            &wake,
            None,
        );
        let peer = async {
            #[cfg(windows)]
            let mut wire = {
                listener.connect().await.expect("connect");
                listener
            };
            #[cfg(unix)]
            let (mut wire, _) = listener.accept().await.expect("connect");
            let client_hello: LogicalMessage = read_frame(&mut wire, DEFAULT_MAX_FRAME_BYTES)
                .await
                .expect("exact hello");
            assert!(matches!(client_hello, LogicalMessage::ClientHello(_)));
            let service = OpaqueId::new("test", "service.current-site").expect("service");
            let stream = OpaqueId::new("test", "stream.current-site").expect("stream");
            let mut state = snapshot(&service, &stream);
            state.mode = BackendMode::LiveShadow;
            state.capabilities.modes = vec![BackendMode::LiveShadow];
            // This ordinary service advertises just source inspection, with no Watch decision owner.
            state.capabilities.product_schema_versions =
                vec![eew_backend::site::policy::source_inspection::SCHEMA.to_owned()];
            let hello = ServerHello {
                schema_version: SERVER_HELLO_SCHEMA.to_owned(),
                protocol_version: PROTOCOL_VERSION.to_owned(),
                direction: HelloDirection::ServerToClient,
                message_id: OpaqueId::new("test", "message.hello").expect("message"),
                generated_utc: state.generated_utc,
                service_instance_id: service,
                stream_epoch: stream,
                mode: state.mode,
                build: console_build(),
                selected_protocol_version: PROTOCOL_VERSION.to_owned(),
                capabilities: state.capabilities.clone(),
                resnapshot_required: true,
            };
            write_frame(
                &mut wire,
                &LogicalMessage::ServerHello(Box::new(hello)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .expect("hello");

            let writer_start = Instant::now();
            let publisher_clock = || {
                BackendPublication::host_unqualified(
                    now_timestamp().expect("publisher UTC"),
                    MonotonicTimestamp::from_nanos(
                        u64::try_from(writer_start.elapsed().as_nanos())
                            .expect("monotonic writer stamp"),
                    ),
                )
            };
            let stamp = publisher_clock();
            state.backend_publication = Some(stamp.clone());
            let delay = Duration::from_millis(30);
            tokio::time::sleep(delay).await;
            write_frame(
                &mut wire,
                &LogicalMessage::Snapshot(Box::new(state.clone())),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .expect("delayed snapshot");
            let first = wait_for_writer(&view, stamp.at_monotonic).await;
            let first_anchor = first
                .site_publication_clock
                .expect("coherent initial anchor");
            assert!(first_anchor.hello_started_at <= writer_start);
            let estimate = first
                .site_publication_time_at(first.publication_received_at, now_timestamp().ok())
                .expect("site estimate");
            assert!(estimate.writer_age >= delay);
            assert_eq!(first.latest_publication_monotonic, Some(stamp.at_monotonic));

            let stamp = publisher_clock();
            state.backend_publication = Some(stamp.clone());
            write_frame(
                &mut wire,
                &LogicalMessage::Snapshot(Box::new(state.clone())),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .expect("unsolicited snapshot");
            let refresh = wait_for_writer(&view, stamp.at_monotonic).await;
            let anchor = refresh.site_publication_clock.expect("retained anchor");
            assert_eq!(anchor.hello_started_at, first_anchor.hello_started_at);
            assert_eq!(anchor.first_writer_nanos, first_anchor.first_writer_nanos);

            state.stream_epoch = OpaqueId::new("test", "stream.site-replacement").expect("stream");
            let stamp = publisher_clock();
            state.backend_publication = Some(stamp.clone());
            write_frame(
                &mut wire,
                &LogicalMessage::Snapshot(Box::new(state)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .expect("replacement snapshot");
            let replacement = wait_for_writer(&view, stamp.at_monotonic).await;
            assert!(replacement.site_publication_clock.is_none());
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(engine, peer) })
                .await
                .expect("bounded pipe test");
        let reason = result.expect_err("scope change requires a new connection");
        assert!(reason.contains("requires a fresh local hello"), "{reason}");
        record_session_loss(&view, reason);
        assert!(view.lock().expect("view").site_publication_clock.is_none());
    }

    #[tokio::test]
    async fn silent_local_peer_cannot_leave_console_hello_pending_forever() {
        use super::{Wake, queue, session};
        use eew_backend::{DEFAULT_MAX_FRAME_BYTES, read_frame};
        use std::time::Duration;
        use tokio::io::AsyncReadExt;

        let directory = tempfile::tempdir().expect("local endpoint directory");
        let (endpoint, listener) = local_test_listener(directory.path());
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let (_commands, mut requests) = queue::channel(Arc::clone(&view));
        let wake = Wake::new(egui::Context::default());
        let waiting = session(
            &endpoint,
            &view,
            &mut requests,
            "console.silent.test",
            &wake,
            None,
        );
        let peer = async {
            #[cfg(windows)]
            let mut wire = {
                listener.connect().await.expect("connect");
                listener
            };
            #[cfg(unix)]
            let (mut wire, _) = listener.accept().await.expect("connect");
            let message: LogicalMessage = read_frame(&mut wire, DEFAULT_MAX_FRAME_BYTES)
                .await
                .expect("client hello sent to the silent peer");
            assert!(matches!(message, LogicalMessage::ClientHello(_)));
            let mut next = [0u8; 1];
            let read = wire.read(&mut next).await;
            assert!(
                matches!(read, Ok(0))
                    || read
                        .as_ref()
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe),
                "expected the client to close the silent connection: {read:?}"
            );
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(waiting, peer)
        })
        .await
        .expect("the initial client attempt must end on its own deadline");
        let error = result.expect_err("silent peer must report a hello timeout");
        assert!(error.contains("waiting for the backend hello"), "{error}");
        record_session_loss(&view, error.clone());
        let view = view.lock().expect("view");
        assert!(matches!(view.connection, Connection::Disconnected { .. }));
        assert_eq!(view.last_connection_error.as_deref(), Some(error.as_str()));
        assert!(view.last_command_error.is_none());
    }

    #[tokio::test]
    async fn reconnect_does_not_dispatch_pending_replay_controls() {
        use super::{Wake, queue, session};
        use eew_backend::{DEFAULT_MAX_FRAME_BYTES, read_frame, write_frame};
        use eew_protocol::{HelloDirection, SERVER_HELLO_SCHEMA, ServerHello};
        use std::time::Duration;

        let service = OpaqueId::new("test", "service.replay").expect("service");
        let stream = OpaqueId::new("test", "stream.replay").expect("stream");
        let state = snapshot(&service, &stream);
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let mut prior = eew_protocol::ClientReducer::new(client_limits());
        apply_message(
            LogicalMessage::Snapshot(Box::new(state.clone())),
            &mut prior,
            &view,
            &service,
        )
        .expect("the original connection had published a replay");
        let (commands, mut requests) = queue::channel(view.clone());
        let client = BackendClient {
            view: view.clone(),
            requests: commands,
            client_instance_id: "console.reconnect.test".to_owned(),
            issued: AtomicU64::new(0),
        };
        let original_frame = client.view();
        let pending = client.request(Request::Play).expect("accepted before loss");
        let pending_viewport = client
            .request(Request::Viewport {
                canonical_source: "XX.TEST.--.HHZ".to_owned(),
                start_unix_nanos: 0,
                end_exclusive_unix_nanos: 1_000_000_000,
                maximum_points: 128,
                display_filter: None,
            })
            .expect("viewport accepted before loss");
        record_session_loss(&view, "original pipe closed".to_owned());
        let held_click = client.request(Request::SeekTo(7_000_000_000));

        let directory = tempfile::tempdir().expect("local endpoint directory");
        let (endpoint, listener) = local_test_listener(directory.path());
        let wake = Wake::new(egui::Context::default());
        let engine = session(
            &endpoint,
            &view,
            &mut requests,
            &client.client_instance_id,
            &wake,
            None,
        );
        let peer = async {
            #[cfg(windows)]
            let mut wire = {
                listener.connect().await.expect("connect");
                listener
            };
            #[cfg(unix)]
            let (mut wire, _) = listener.accept().await.expect("connect");
            let client_hello: LogicalMessage = read_frame(&mut wire, DEFAULT_MAX_FRAME_BYTES)
                .await
                .expect("client hello");
            assert!(matches!(client_hello, LogicalMessage::ClientHello(_)));
            let hello = ServerHello {
                schema_version: SERVER_HELLO_SCHEMA.to_owned(),
                protocol_version: PROTOCOL_VERSION.to_owned(),
                direction: HelloDirection::ServerToClient,
                message_id: OpaqueId::new("test", "message.hello").expect("message"),
                generated_utc: state.generated_utc,
                service_instance_id: service,
                stream_epoch: stream,
                mode: state.mode,
                build: console_build(),
                selected_protocol_version: PROTOCOL_VERSION.to_owned(),
                capabilities: state.capabilities.clone(),
                resnapshot_required: true,
            };
            for message in [
                LogicalMessage::ServerHello(Box::new(hello)),
                LogicalMessage::Snapshot(Box::new(state)),
            ] {
                write_frame(&mut wire, &message, DEFAULT_MAX_FRAME_BYTES)
                    .await
                    .expect("publish restored state");
            }
            while !client.view().connection.is_current() {
                tokio::task::yield_now().await;
            }
            let late_click = client
                .request_from(&original_frame, Request::Reset)
                .expect("accepted while an old frame is still processing input");
            let fresh = client
                .request(Request::Pause)
                .expect("fresh replay control");
            let received: LogicalMessage = read_frame(&mut wire, DEFAULT_MAX_FRAME_BYTES)
                .await
                .expect("current command");
            assert!(
                matches!(received, LogicalMessage::Command(command) if command.command_id == fresh),
                "only a control from the restored replay belongs on this connection"
            );
            assert!(held_click.is_none());
            for refused in [pending, pending_viewport, late_click] {
                assert_eq!(
                    client.view().delivery(&refused),
                    Some(&super::delivery::Phase::Failed)
                );
            }
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            let (result, ()) = tokio::join!(engine, peer);
            assert!(result.is_err());
        })
        .await
        .expect("the authored local peer completes");
    }

    #[tokio::test]
    async fn signed_regional_reader_renews_on_heartbeat_and_disconnects_on_silence() {
        use super::{
            QueuedRequest, REGIONAL_DECISION_HEARTBEAT_INTERVAL, REGIONAL_HEARTBEAT_DEADLINE, Wake,
            now_timestamp, queue, session,
        };
        use eew_backend::{
            DEFAULT_MAX_FRAME_BYTES, decision::DECISION_VIEW_SCHEMA, read_frame, write_frame,
        };
        use eew_protocol::{
            HelloDirection, SERVER_HELLO_SCHEMA, ServerHello,
            signed::{
                DevelopmentSigner, SignedSessionRequest, TrustedBackendKey, signed_frame_limit,
            },
        };
        use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
        use std::time::Duration;
        use tokio::io::AsyncReadExt;

        let directory = tempfile::tempdir().expect("local endpoint directory");
        let (endpoint, listener) = local_test_listener(directory.path());

        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).expect("test key");
        let signer = DevelopmentSigner::from_pkcs8(key.as_ref()).expect("signer");
        let trusted = TrustedBackendKey::from_hex(&signer.public_key_hex()).expect("trusted pin");
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let (commands, mut requests) = queue::channel(view.clone());
        let wake = Wake::new(egui::Context::default());
        let products = tokio::task::spawn_blocking(|| {
            crate::projection::expired_decision_envelopes_for_tests(Some("upstream_closed"))
        })
        .await
        .expect("decision fixture");
        let engine = session(
            &endpoint,
            &view,
            &mut requests,
            "console.regional.test",
            &wake,
            Some(vec![trusted]),
        );
        let peer = async {
            #[cfg(windows)]
            let mut wire = {
                listener.connect().await.expect("connect");
                listener
            };
            #[cfg(unix)]
            let (mut wire, _) = listener.accept().await.expect("connect");

            let request: SignedSessionRequest = read_frame(&mut wire, DEFAULT_MAX_FRAME_BYTES)
                .await
                .expect("client hello");
            for schema in [
                "eew.product.ground-motion-grid/1",
                eew_products::source_prediction::FIELD_SCHEMA,
                eew_products::source_intensity::FIELD_SCHEMA,
                DECISION_VIEW_SCHEMA,
                eew_backend::site::policy::current::SCHEMA,
            ] {
                assert!(
                    request
                        .hello
                        .supported_product_schema_versions
                        .iter()
                        .any(|offered| offered == schema),
                    "native client hello omitted {schema}"
                );
            }
            let mut sender = signer.session(request.session_nonce);
            let at = now_timestamp().expect("host time");
            let service = OpaqueId::new("test", "relay.regional.test").expect("service");
            let pin = products[0].producer.configuration_sha256.to_hex();
            let epoch = OpaqueId::new("test", format!("{REGIONAL_DECISION_EPOCH_PREFIX}{pin}"))
                .expect("epoch");
            let mut snapshot = snapshot(&service, &epoch);
            snapshot.generated_utc = at;
            snapshot.clock.observed_at_utc = at;
            snapshot.clock.replay_position_ns = None;
            snapshot.backend_publication = Some(BackendPublication::host_unqualified(
                at,
                MonotonicTimestamp::from_nanos(1),
            ));
            snapshot.mode = BackendMode::LiveShadow;
            snapshot.sequence = Sequence::new(2);
            snapshot.earliest_journal_sequence_available = snapshot.sequence;
            snapshot.capabilities.modes = vec![snapshot.mode];
            snapshot.capabilities.product_schema_versions = vec![DECISION_VIEW_SCHEMA.to_owned()];
            snapshot.products = products;
            let hello = ServerHello {
                schema_version: SERVER_HELLO_SCHEMA.to_owned(),
                protocol_version: PROTOCOL_VERSION.to_owned(),
                direction: HelloDirection::ServerToClient,
                message_id: OpaqueId::new("test", "relay.hello").expect("message"),
                generated_utc: at,
                service_instance_id: service.clone(),
                stream_epoch: epoch.clone(),
                mode: snapshot.mode,
                build: console_build(),
                selected_protocol_version: PROTOCOL_VERSION.to_owned(),
                capabilities: snapshot.capabilities.clone(),
                resnapshot_required: true,
            };
            let maximum = signed_frame_limit(DEFAULT_MAX_FRAME_BYTES).expect("frame limit");
            for message in [
                LogicalMessage::ServerHello(Box::new(hello)),
                LogicalMessage::Snapshot(Box::new(snapshot)),
            ] {
                let frame = sender
                    .sign(&message, at, DEFAULT_MAX_FRAME_BYTES)
                    .expect("sign frame");
                write_frame(&mut wire, &frame, maximum)
                    .await
                    .expect("send frame");
            }
            loop {
                if view.lock().expect("view").authentication_sha256 == Some(signer.identity()) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            {
                let view = view.lock().expect("view");
                assert_eq!(view.sequence, 2);
                assert_eq!(
                    view.products[0].status_reason.as_deref(),
                    Some("upstream_closed")
                );
            }
            commands
                .enqueue(
                    QueuedRequest {
                        id: 1,
                        request: Request::Play,
                        replay_generation: None,
                    },
                    &view,
                )
                .expect("queue request");
            loop {
                if view.lock().expect("view").last_command_error.as_deref()
                    == Some("Signed regional decision observation is read-only.")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(
                tokio::time::timeout(
                    Duration::from_millis(25),
                    read_frame::<_, LogicalMessage>(&mut wire, maximum)
                )
                .await
                .is_err()
            );

            tokio::time::sleep(REGIONAL_DECISION_HEARTBEAT_INTERVAL).await;
            let at = now_timestamp().expect("heartbeat host time");
            let message_id = OpaqueId::new("test", "relay.heartbeat").expect("message ID");
            let heartbeat = LogicalMessage::Delta(Box::new(Delta {
                schema_version: DELTA_SCHEMA.to_owned(),
                protocol_version: PROTOCOL_VERSION.to_owned(),
                message_id: message_id.clone(),
                generated_utc: at,
                backend_publication: Some(BackendPublication::host_unqualified(
                    at,
                    MonotonicTimestamp::from_nanos(2),
                )),
                service_instance_id: service,
                stream_epoch: epoch,
                previous_sequence: Sequence::new(2),
                sequence: Sequence::new(2),
                clock: ClockState {
                    observed_at_utc: at,
                    replay_position_ns: None,
                    ..clock(ClockRunState::Paused, 0, 0)
                },
                coalesced: false,
                coalesced_from_sequence: None,
                changes: Vec::new(),
            }));
            let signed = sender
                .sign(&heartbeat, at, DEFAULT_MAX_FRAME_BYTES)
                .expect("sign the heartbeat");
            write_frame(&mut wire, &signed, maximum)
                .await
                .expect("heartbeat");
            loop {
                if view
                    .lock()
                    .expect("view")
                    .latest_message_transit
                    .as_ref()
                    .is_some_and(|timing| timing.message_id == message_id)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(
                REGIONAL_HEARTBEAT_DEADLINE - REGIONAL_DECISION_HEARTBEAT_INTERVAL / 2,
            )
            .await;
            assert!(view.lock().expect("view").connection.is_current());
            let mut next = [0u8; 1];
            let read = wire.read(&mut next).await;
            assert!(
                matches!(read, Ok(0))
                    || read
                        .as_ref()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe),
                "silence must end this connection: {read:?}"
            );
            drop(commands);
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(14), async {
            tokio::join!(engine, peer)
        })
        .await
        .expect("bounded signed session");
        let error = result.expect_err("silent signed stream must time out");
        assert!(error.contains("regional decision heartbeat"), "{error}");
        let before_loss = Arc::clone(&view.lock().expect("view").products);
        record_session_loss(&view, error.clone());
        let view = view.lock().expect("view");
        assert!(!view.connection.is_current());
        assert_eq!(view.last_connection_error.as_deref(), Some(error.as_str()));
        assert_eq!(
            view.last_command_error.as_deref(),
            Some("Signed regional decision observation is read-only.")
        );
        assert_eq!(view.sequence, 2);
        assert_eq!(
            view.products[0].status_reason.as_deref(),
            Some("upstream_closed")
        );
        assert!(Arc::ptr_eq(&view.products, &before_loss));
        let inspection = crate::projection::Projected::from_backend(&view, Instant::now());
        assert_eq!(
            inspection.decision_views()[0].records[0].state,
            eew_core::DecisionLifecycleState::Expired
        );
    }

    #[test]
    fn accepted_state_messages_record_validation_but_not_invented_delivery() {
        let service = OpaqueId::new("test", "service.transit").expect("valid ID");
        let stream = OpaqueId::new("test", "stream.transit").expect("valid ID");
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let mut reducer = eew_protocol::ClientReducer::new(client_limits());

        apply_message(
            LogicalMessage::Snapshot(Box::new(snapshot(&service, &stream))),
            &mut reducer,
            &view,
            &service,
        )
        .expect("snapshot applies");

        let delta_id = OpaqueId::new("test", "message.delta.transit").expect("valid ID");
        let delta = Delta {
            schema_version: DELTA_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: delta_id.clone(),
            generated_utc: ProtocolTimestamp::parse("2026-08-24T12:00:01Z").expect("valid"),
            backend_publication: Some(publication(20)),
            service_instance_id: service.clone(),
            stream_epoch: stream,
            previous_sequence: Sequence::ORIGIN,
            sequence: Sequence::ORIGIN,
            clock: clock(ClockRunState::Paused, 0, 0),
            coalesced: false,
            coalesced_from_sequence: None,
            changes: Vec::new(),
        };
        apply_message(
            LogicalMessage::Delta(Box::new(delta)),
            &mut reducer,
            &view,
            &service,
        )
        .expect("clock-only delta applies");

        let view = view.lock().expect("view lock");
        let timing = view
            .latest_message_transit
            .as_ref()
            .expect("accepted message timing");
        assert_eq!(timing.message_id, delta_id);
        assert!(matches!(
            timing.client_validated_utc,
            UtcBoundaryEvidence::Observed {
                clock_quality: BoundaryClockQuality::HostUnqualified,
                uncertainty: None,
                ..
            }
        ));
        assert!(matches!(
            timing.backend_publication_utc,
            UtcBoundaryEvidence::Observed {
                clock_quality: BoundaryClockQuality::HostUnqualified,
                uncertainty: None,
                ..
            }
        ));
        assert!(matches!(
            timing.one_way_delivery,
            CrossProcessDuration::Unavailable {
                reason: BoundaryUnavailableReason::UnmonitoredClockRelation
            }
        ));
        timing.validate().expect("honest local evidence");
    }

    #[test]
    fn a_command_reply_does_not_revive_an_old_running_replay_clock() {
        let service = OpaqueId::new("test", "service.test").expect("valid ID");
        let stream = OpaqueId::new("test", "stream.test").expect("valid ID");
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let mut reducer = eew_protocol::ClientReducer::new(client_limits());
        let mut start = snapshot(&service, &stream);
        start.clock = clock(ClockRunState::Running, 7_000_000_000, 250_000_000);
        apply_message(
            LogicalMessage::Snapshot(Box::new(start)),
            &mut reducer,
            &view,
            &service,
        )
        .expect("initial snapshot");

        let old = Instant::now() - std::time::Duration::from_secs(2);
        {
            let mut guard = view.lock().expect("view");
            let view = Arc::make_mut(&mut guard);
            view.publication_received_at = old;
            assert!(!view.may_animate());
        }
        apply_message(
            LogicalMessage::CommandResult(Box::new(command_result(1))),
            &mut reducer,
            &view,
            &service,
        )
        .expect("otherwise valid command receipt");
        {
            let held = view.lock().expect("view");
            assert_eq!(held.position_s(), Some(7.0));
            assert_eq!(held.publication_received_at, old);
            assert!(held.replay_clock_stale_at(Instant::now()));
            assert!(
                !held.may_animate(),
                "a response without a clock cannot restore freshness"
            );
        }

        let mut paused = snapshot(&service, &stream);
        paused.clock = clock(ClockRunState::Paused, 7_000_000_000, 0);
        apply_message(
            LogicalMessage::Snapshot(Box::new(paused)),
            &mut reducer,
            &view,
            &service,
        )
        .expect("fresh pause");
        let held = view.lock().expect("view");
        assert!(held.publication_received_at > old);
        assert!(!held.replay_clock_stale_at(
            held.publication_received_at + std::time::Duration::from_secs(5)
        ));
    }

    #[test]
    fn a_retransmitted_delta_does_not_refresh_its_old_replay_clock() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../schemas/local-client/v3/conformance-vectors.json"
        ))
        .expect("authored conformance vectors");
        let instance = |id| {
            vectors["fixtures"]
                .as_array()
                .expect("fixtures")
                .iter()
                .find(|fixture| fixture["id"] == id)
                .expect("known fixture")["instance"]
                .clone()
        };
        let snapshot: Snapshot = serde_json::from_value(instance("snapshot")).expect("snapshot");
        let mut delta: Delta = serde_json::from_value(instance("delta-upsert")).expect("delta");
        delta.clock = clock(ClockRunState::Running, 7_000_000_000, 250_000_000);
        let service = snapshot.service_instance_id.clone();
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let mut reducer = eew_protocol::ClientReducer::new(snapshot.capabilities.limits);
        for message in [
            LogicalMessage::Snapshot(Box::new(snapshot)),
            LogicalMessage::Delta(Box::new(delta.clone())),
        ] {
            apply_message(message, &mut reducer, &view, &service).expect("new state");
        }

        let old = Instant::now() - std::time::Duration::from_secs(2);
        Arc::make_mut(&mut view.lock().expect("view")).publication_received_at = old;
        apply_message(
            LogicalMessage::Delta(Box::new(delta)),
            &mut reducer,
            &view,
            &service,
        )
        .expect("idempotent resend");
        let held = view.lock().expect("view");
        assert_eq!(held.publication_received_at, old);
        assert_eq!(held.position_s(), Some(7.0));
        assert!(held.replay_clock_stale_at(Instant::now()));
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
            publication_received_at: Instant::now(),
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

    #[test]
    fn queued_requests_get_distinct_command_identities() {
        let service = OpaqueId::new("test", "service.1").expect("valid");
        let epoch = OpaqueId::new("test", "epoch.1").expect("valid");
        let first =
            build_command(Request::Play, 1, &service, &epoch, "console.test").expect("command");
        let second =
            build_command(Request::Pause, 2, &service, &epoch, "console.test").expect("command");
        assert_ne!(first.command_id, second.command_id);
        assert_ne!(first.message_id, second.message_id);
        assert_eq!(first.command_type, CommandType::Play);
        assert_eq!(second.command_type, CommandType::Pause);
    }

    #[test]
    fn every_site_request_builds_the_exact_version_three_command_shape() {
        let service = OpaqueId::new("test", "service.1").expect("valid");
        let epoch = OpaqueId::new("test", "epoch.1").expect("valid");
        let site_id = OpaqueId::new("test", "site.local.1").expect("valid");
        let requests = [
            Request::CreateMonitoredSite(site_draft()),
            Request::ReplaceMonitoredSite(ReplaceMonitoredSite {
                site_id: site_id.clone(),
                expected_revision: Revision::FIRST,
                replacement: site_draft(),
            }),
            Request::DeleteMonitoredSite(DeleteMonitoredSite {
                site_id: site_id.clone(),
                expected_revision: Revision::FIRST,
            }),
            Request::SelectSite(site_id),
        ];
        let expected = [
            CommandType::CreateMonitoredSite,
            CommandType::ReplaceMonitoredSite,
            CommandType::DeleteMonitoredSite,
            CommandType::SelectSite,
        ];
        for (index, (request, expected)) in requests.into_iter().zip(expected).enumerate() {
            let command = build_command(
                request,
                u64::try_from(index + 1).expect("small index"),
                &service,
                &epoch,
                "console.test",
            )
            .expect("site command");
            assert_eq!(command.command_type, expected);
            assert_eq!(command.protocol_version, PROTOCOL_VERSION);
            command
                .validate(client_limits())
                .expect("canonical command shape");
        }
    }

    #[test]
    fn command_answers_are_bounded_and_snapshots_clear_prior_session_answers() {
        let mut view = BackendView::default();
        for counter in 1..=65 {
            retain_command_result(&mut view, command_result(counter));
        }
        assert_eq!(view.command_results.len(), 64);
        assert!(
            view.command_result(
                &OpaqueId::new("test", "command.console.1").expect("valid command")
            )
            .is_none()
        );
        assert!(
            view.command_result(
                &OpaqueId::new("test", "command.console.65").expect("valid command")
            )
            .is_some()
        );

        mark_snapshot_compatible(&mut view);
        assert!(view.command_results.is_empty());
    }

    #[test]
    fn the_runtime_build_identity_is_valid_on_an_unstamped_local_build() {
        assert!(console_build().validate().is_ok());
    }

    #[test]
    fn a_session_loss_does_not_hide_a_protocol_incompatibility() {
        let view = Arc::new(Mutex::new(Arc::new(BackendView {
            connection: Connection::Incompatible {
                detail: "unsupported protocol".to_owned(),
            },
            pending_commands: 3,
            ..BackendView::default()
        })));
        record_session_loss(&view, "connection closed".to_owned());
        let view = view.lock().expect("view");
        assert!(matches!(view.connection, Connection::Incompatible { .. }));
        assert_eq!(view.pending_commands, 0);
    }

    #[test]
    fn a_coherent_reconnect_clears_the_prior_session_error() {
        let mut view = BackendView {
            connection: Connection::Disconnected {
                since: Instant::now(),
            },
            last_connection_error: Some("the old endpoint was not open".to_owned()),
            last_command_error: Some("an old command failed".to_owned()),
            ..BackendView::default()
        };

        mark_snapshot_compatible(&mut view);

        assert_eq!(view.connection, Connection::Compatible);
        assert_eq!(view.last_connection_error, None);
        assert_eq!(view.last_command_error, None);
    }

    #[test]
    fn system_status_reports_the_latest_connection_failure_over_an_old_command_error() {
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let first = "the endpoint was absent";
        let latest = "backend signing key is not trusted";
        record_session_loss(&view, first.to_owned());
        {
            let mut guard = view.lock().expect("view");
            Arc::make_mut(&mut guard).last_command_error = Some("an old command failed".to_owned());
        }
        record_session_loss(&view, latest.to_owned());
        let view = view.lock().expect("view");
        assert_eq!(view.last_connection_error.as_deref(), Some(latest));
        assert_eq!(
            view.last_command_error.as_deref(),
            Some("an old command failed")
        );
        assert!(matches!(view.connection, Connection::Disconnected { .. }));
        let projected = crate::projection::Projected::default();
        let tree = crate::a11y::tree_of(|ui| crate::panels::status_rail(ui, &view, &projected));
        let text: Vec<_> = tree
            .nodes
            .iter()
            .flat_map(|(_, node)| node.label().into_iter().chain(node.value()))
            .collect();
        assert!(text.iter().any(|label| label.contains(latest)));
        assert!(
            !text
                .iter()
                .any(|label| label.contains(first) || label.contains("an old command failed"))
        );
    }

    #[test]
    fn the_gui_request_queue_is_bounded_and_reports_saturation() {
        let view = Arc::new(Mutex::new(Arc::new(BackendView {
            connection: Connection::Compatible,
            ..BackendView::default()
        })));
        let (requests, incoming) = super::queue::channel(Arc::clone(&view));
        let client = BackendClient {
            view: Arc::clone(&view),
            requests,
            client_instance_id: "console.test".to_owned(),
            issued: AtomicU64::new(0),
        };
        for _ in 0..super::REQUEST_CAPACITY {
            assert!(client.request(Request::Play).is_some());
        }
        assert!(client.request(Request::Pause).is_none());

        let queued = incoming
            .try_recv()
            .expect("queue open")
            .expect("the first request is retained");
        assert_eq!(queued.id, 1);
        assert!(matches!(queued.request, Request::Play));
        let detail = view
            .lock()
            .expect("view")
            .last_command_error
            .clone()
            .expect("saturation is visible");
        assert!(detail.contains("bounded backend request queue is full"));
    }

    #[tokio::test]
    async fn fragmented_frames_survive_delays_longer_than_the_old_poll_timeout() {
        let service = OpaqueId::new("test", "service.1").expect("valid");
        let epoch = OpaqueId::new("test", "epoch.1").expect("valid");
        let message = LogicalMessage::Command(Box::new(
            build_command(Request::Play, 1, &service, &epoch, "console.test").expect("command"),
        ));
        let body = serde_json::to_vec(&message).expect("serializable");
        let mut frame = u32::try_from(body.len())
            .expect("small frame")
            .to_be_bytes()
            .to_vec();
        frame.extend_from_slice(&body);

        let (mut writer, reader) = tokio::io::duplex(1 << 16);
        let (incoming, mut received) = tokio::sync::mpsc::channel(1);
        let pump = tokio::spawn(read_pump(
            reader,
            incoming,
            None,
            Arc::new(AuthenticationClock::new()),
        ));
        writer.write_all(&frame[..2]).await.expect("partial header");
        tokio::time::sleep(std::time::Duration::from_millis(75)).await;
        writer
            .write_all(&frame[2..])
            .await
            .expect("remaining frame");

        let decoded = tokio::time::timeout(std::time::Duration::from_secs(1), received.recv())
            .await
            .expect("reader made progress")
            .expect("reader remained attached")
            .expect("frame decoded");
        assert_eq!(decoded.message, message);
        pump.abort();
    }

    #[tokio::test]
    async fn authenticated_pump_checks_origin_and_queued_expiry_without_unsigned_fallback() {
        use eew_protocol::signed::{DevelopmentSigner, SignedReceiver, TrustedBackendKey};
        let document =
            ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
                .unwrap();
        let key = DevelopmentSigner::from_pkcs8(document.as_ref()).unwrap();
        let nonce = eew_protocol::Sha256Hex::parse(&"a".repeat(64)).unwrap();
        let pin = TrustedBackendKey::from_hex(&key.public_key_hex()).unwrap();
        let clock = Arc::new(AuthenticationClock::new());
        let service = OpaqueId::new("test", "service.authored").unwrap();
        let stream = OpaqueId::new("test", "epoch.authored").unwrap();
        let message = LogicalMessage::Snapshot(Box::new(snapshot(&service, &stream)));
        let mut sender = key.session(nonce);
        let signed = sender
            .sign(
                &message,
                super::now_timestamp().unwrap(),
                super::DEFAULT_MAX_FRAME_BYTES,
            )
            .unwrap();
        let (mut writer, reader) = tokio::io::duplex(4096);
        let (incoming, mut received) = tokio::sync::mpsc::channel(1);
        let receiver =
            SignedReceiver::new(vec![pin.clone()], nonce, super::DEFAULT_MAX_FRAME_BYTES).unwrap();
        let pump = tokio::spawn(read_pump(
            reader,
            incoming,
            Some(receiver),
            Arc::clone(&clock),
        ));
        eew_backend::write_frame(
            &mut writer,
            &signed,
            eew_protocol::signed::signed_frame_limit(super::DEFAULT_MAX_FRAME_BYTES).unwrap(),
        )
        .await
        .unwrap();
        let original = received.recv().await.unwrap().unwrap();
        assert_eq!(original.message, message);
        assert_eq!(original.authentication, Some(key.identity()));
        original.validate_admission(&clock).unwrap();
        let (_, expires, prior) = original.signed_window.unwrap();
        assert!(
            original
                .validate_admission_at(super::ReceiveClock {
                    utc: expires,
                    monotonic: MonotonicTimestamp::from_nanos(
                        prior.monotonic.nanos() + 30_000_000_000
                    )
                })
                .is_err()
        );
        assert!(
            original
                .validate_admission_at(super::ReceiveClock {
                    utc: super::now_timestamp().unwrap(),
                    monotonic: MonotonicTimestamp::from_nanos(0)
                })
                .is_err()
        );
        // A plain frame in a pinned session is fatal; the retained unsigned /3
        // reader is selected only when no signing mode was explicitly requested.
        eew_backend::write_frame(&mut writer, &message, super::DEFAULT_MAX_FRAME_BYTES)
            .await
            .unwrap();
        assert!(received.recv().await.unwrap().is_err());
        pump.await.unwrap();
    }

    #[test]
    fn site_publication_clock_reconciles_positive_and_negative_ntp_offsets_while_failing_closed_on_steps()
     {
        use super::{SitePublicationClock, SitePublicationError};
        use eew_domain::{MonotonicTimestamp, UtcTimestamp};
        use eew_protocol::MessageTransitTiming;
        use std::time::Duration;

        let start = Instant::now();
        let host_base: i64 = 1_787_572_800_000_000_000;
        let ts =
            |nanos: i64| ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(nanos).unwrap());

        for offset_nanos in [679_000_000_i64, 5_000_000_000_i64, -5_000_000_000_i64] {
            let writer_utc = ts(host_base + offset_nanos);
            let received_utc = ts(host_base + 10_000_000);
            let wall_utc = ts(host_base + 50_000_000);
            let writer = BackendPublication::host_unqualified(
                writer_utc,
                MonotonicTimestamp::from_nanos(1_100_000_000),
            );
            let transit = MessageTransitTiming::current_with_publication(
                OpaqueId::new("fixture", "site.ntp").unwrap(),
                writer_utc,
                &writer,
                received_utc,
            )
            .unwrap();
            let backend = BackendView {
                latest_message_transit: Some(transit),
                latest_publication_monotonic: Some(writer.at_monotonic),
                site_publication_clock: Some(SitePublicationClock {
                    hello_started_at: start,
                    first_writer_nanos: 1_000_000_000,
                }),
                ntp_offset_nanos: Some(offset_nanos),
                publication_received_at: start + Duration::from_millis(120),
                ..Default::default()
            };
            let now = start + Duration::from_millis(160);
            let observed = backend
                .site_publication_time_at(now, Some(wall_utc))
                .expect("NTP-reconciled publication time");
            let remaining = backend.site_publication_remaining(
                Some(observed),
                MonotonicTimestamp::from_nanos(1_050_000_000),
                MonotonicTimestamp::from_nanos(2_100_000_000),
                writer_utc.unix_nanos() + 1_000_000_000,
            );
            assert!(remaining.is_ok(), "offset={offset_nanos}: {remaining:?}");

            // A raw host wall clock stepping backward still fails closed.
            let stepped_back = ts(host_base);
            assert!(
                backend
                    .site_publication_time_at(now, Some(stepped_back))
                    .is_none()
            );

            // A forward host wall step still expires the UTC deadline immediately.
            let stepped_forward = ts(host_base + 2_000_000_000);
            let jumped = backend.site_publication_time_at(now, Some(stepped_forward));
            assert_eq!(
                backend.site_publication_remaining(
                    jumped,
                    MonotonicTimestamp::from_nanos(1_050_000_000),
                    MonotonicTimestamp::from_nanos(5_000_000_000),
                    writer_utc.unix_nanos() + 1_000_000_000,
                ),
                Err(SitePublicationError::Elapsed)
            );
        }

        // Small NTP anchor drift (< 500 ms) does not break timing, whereas a
        // multi-second backward divergence still fails closed.
        let writer_utc = ts(host_base + 679_000_000);
        let writer = BackendPublication::host_unqualified(
            writer_utc,
            MonotonicTimestamp::from_nanos(1_100_000_000),
        );
        let small_drift_received = ts(host_base - 100_000_000);
        let large_drift_received = ts(host_base - 1_000_000_000);
        let make_view = |received| BackendView {
            latest_message_transit: Some(
                MessageTransitTiming::current_with_publication(
                    OpaqueId::new("fixture", "site.drift").unwrap(),
                    writer_utc,
                    &writer,
                    received,
                )
                .unwrap(),
            ),
            latest_publication_monotonic: Some(writer.at_monotonic),
            site_publication_clock: Some(SitePublicationClock {
                hello_started_at: start,
                first_writer_nanos: 1_000_000_000,
            }),
            ntp_offset_nanos: Some(679_000_000),
            publication_received_at: start + Duration::from_millis(120),
            ..Default::default()
        };
        assert!(
            make_view(small_drift_received)
                .site_publication_time_at(
                    start + Duration::from_millis(120),
                    Some(small_drift_received),
                )
                .is_some()
        );
        assert!(
            make_view(large_drift_received)
                .site_publication_time_at(
                    start + Duration::from_millis(120),
                    Some(large_drift_received),
                )
                .is_none()
        );
    }

    #[tokio::test]
    async fn delayed_initial_site_handshake_requests_fresh_local_hello() {
        use super::{MAX_SITE_CLOCK_HANDSHAKE_LAG, Wake, now_timestamp, queue, session};
        use eew_backend::{DEFAULT_MAX_FRAME_BYTES, read_frame, write_frame};
        use eew_protocol::{HelloDirection, SERVER_HELLO_SCHEMA, ServerHello};
        use std::time::Duration;

        let directory = tempfile::tempdir().expect("local endpoint directory");
        let (endpoint, listener) = local_test_listener(directory.path());
        let view = Arc::new(Mutex::new(Arc::new(BackendView::default())));
        let (_commands, mut requests) = queue::channel(Arc::clone(&view));
        let wake = Wake::new(egui::Context::default());
        let engine = session(
            &endpoint,
            &view,
            &mut requests,
            "console.slow-hello.test",
            &wake,
            None,
        );
        let peer = async {
            #[cfg(windows)]
            let mut wire = {
                listener.connect().await.expect("connect");
                listener
            };
            #[cfg(unix)]
            let (mut wire, _) = listener.accept().await.expect("connect");
            let client_hello: LogicalMessage = read_frame(&mut wire, DEFAULT_MAX_FRAME_BYTES)
                .await
                .expect("client hello");
            assert!(matches!(client_hello, LogicalMessage::ClientHello(_)));
            // Simulate daemon finishing startup negotiation before replying.
            tokio::time::sleep(MAX_SITE_CLOCK_HANDSHAKE_LAG + Duration::from_millis(50)).await;
            let service = OpaqueId::new("test", "service.slow-hello").expect("service");
            let stream = OpaqueId::new("test", "stream.slow-hello").expect("stream");
            let mut state = snapshot(&service, &stream);
            state.mode = BackendMode::LiveShadow;
            state.capabilities.modes = vec![BackendMode::LiveShadow];
            state.capabilities.product_schema_versions =
                vec![eew_backend::site::policy::current::SCHEMA.to_owned()];
            let hello = ServerHello {
                schema_version: SERVER_HELLO_SCHEMA.to_owned(),
                protocol_version: PROTOCOL_VERSION.to_owned(),
                direction: HelloDirection::ServerToClient,
                message_id: OpaqueId::new("test", "server.hello").expect("id"),
                generated_utc: state.generated_utc,
                service_instance_id: service,
                stream_epoch: stream,
                mode: state.mode,
                build: super::console_build(),
                selected_protocol_version: PROTOCOL_VERSION.to_owned(),
                capabilities: state.capabilities.clone(),
                resnapshot_required: true,
            };
            hello.validate().expect("server hello");
            write_frame(
                &mut wire,
                &LogicalMessage::ServerHello(Box::new(hello)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .expect("send server hello");
            state.backend_publication = Some(BackendPublication::host_unqualified(
                now_timestamp().expect("utc"),
                MonotonicTimestamp::from_nanos(1_000_000_000),
            ));
            write_frame(
                &mut wire,
                &LogicalMessage::Snapshot(Box::new(state)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .expect("send snapshot");
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(engine, peer) })
                .await
                .expect("bounded slow-hello test");
        let reason = result.expect_err("delayed initial handshake must request reconnect");
        assert!(reason.contains("fresh local hello"), "{reason}");
    }
}
