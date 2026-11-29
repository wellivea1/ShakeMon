//! Coordinate the console's session, recovery and replaceable viewport intents.

use crate::client::{BackendClient, BackendView, Connection, Request, delivery::Phase};
use eew_protocol::{CommandStatus, OpaqueId};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub(crate) const LIVE_REFRESH_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(crate) struct UiRequests {
    session: Option<SessionOpen>,
    session_command: Option<OpaqueId>,
    session_failure: Option<String>,
    recovery: Option<(RecoveryKey, Option<OpaqueId>)>,
    viewport_key: Option<ViewportKey>,
    viewport_generation: u64,
    viewports: BTreeMap<String, ViewportIntent>,
    pub(crate) failure: Option<&'static str>,
}

struct SessionOpen {
    path: String,
    require_offer: bool,
}

#[derive(Eq, PartialEq)]
struct RecoveryKey {
    service: Option<String>,
    epoch: Option<String>,
    snapshot: bool,
}
#[derive(Default)]
struct ViewportIntent {
    points: u32,
    command: Option<OpaqueId>,
    used: bool,
    retained_revision: Option<u64>,
    last_request: Option<Instant>,
}
#[derive(Eq, PartialEq)]
struct ViewportKey {
    service: Option<String>,
    epoch: Option<String>,
    window: (i64, i64),
}

impl UiRequests {
    pub(crate) fn new(session: Option<String>) -> Self {
        Self {
            session: session.map(|path| SessionOpen {
                path,
                require_offer: false,
            }),
            ..Default::default()
        }
    }

    pub(crate) fn begin_frame(&mut self) {
        self.viewports
            .retain(|_, intent| std::mem::take(&mut intent.used));
    }
    pub(crate) fn opening_session(&self) -> bool {
        self.session.is_some()
    }

    pub(crate) fn begin_archive_open(&mut self, backend: &BackendView, path: String) -> bool {
        if !backend.can_open_replay() || self.opening_session() {
            return false;
        }
        self.session = Some(SessionOpen {
            path,
            require_offer: true,
        });
        self.session_failure = None;
        true
    }

    pub(crate) fn session_failure(&self) -> Option<&str> {
        self.session_failure.as_deref()
    }

    /// True means at least one intent needs another admission attempt.
    pub(crate) fn service(&mut self, client: &BackendClient, backend: &BackendView) -> bool {
        let mut retry = false;
        if let Some(id) = &self.session_command {
            match backend.delivery(id) {
                Some(Phase::Acknowledged(CommandStatus::Completed)) => {
                    self.session = None;
                    self.session_command = None;
                }
                Some(
                    Phase::Failed
                    | Phase::Superseded
                    | Phase::Acknowledged(
                        CommandStatus::Failed | CommandStatus::Rejected | CommandStatus::Superseded,
                    ),
                )
                | None => {
                    self.session_failure = Some(backend.command_result(id)
                        .and_then(|result| result.error.as_ref())
                        .map_or_else(
                            || "Session request failed or its tracking expired; verify backend state before opening again.".to_owned(),
                            |error| error.message.clone(),
                        ));
                    self.session = None;
                    self.session_command = None;
                }
                _ => {}
            }
        }
        if backend.connection.is_current()
            && self.session_command.is_none()
            && let Some(session) = &self.session
        {
            if session.require_offer && !backend.can_open_replay() {
                self.session = None;
                self.session_failure = Some(
                    "The current backend does not offer opening archived sessions.".to_owned(),
                );
            } else {
                self.session_command = client.request(Request::OpenSession(session.path.clone()));
                retry |= self.session_command.is_none();
            }
        }

        let recovering = matches!(
            backend.connection,
            Connection::CatchingUp | Connection::Resnapshotting
        );
        if !recovering {
            self.recovery = None;
        } else {
            let key = RecoveryKey {
                service: backend.service_instance_id.clone(),
                epoch: backend.stream_epoch.clone(),
                snapshot: backend.connection == Connection::Resnapshotting,
            };
            if self
                .recovery
                .as_ref()
                .is_none_or(|(prior, _)| *prior != key)
            {
                self.recovery = Some((key, None));
            }
            if let Some((key, command)) = &mut self.recovery {
                if command.as_ref().is_some_and(|id| {
                    matches!(
                        backend.delivery(id),
                        None | Some(
                            Phase::Failed
                                | Phase::Superseded
                                | Phase::Acknowledged(
                                    CommandStatus::Failed
                                        | CommandStatus::Rejected
                                        | CommandStatus::Superseded
                                )
                        )
                    )
                }) {
                    *command = None;
                }
                if command.is_none() {
                    *command = client.request(if key.snapshot {
                        Request::Resnapshot
                    } else {
                        Request::CatchUp(backend.sequence)
                    });
                    retry |= command.is_none();
                }
            }
        }
        retry
    }

    /// Retain per-channel admission, so one full queue cannot suppress the
    /// unadmitted portion or cause already-admitted channels to be duplicated.
    /// A new connection may retry requests whose outcome was interrupted.
    pub(crate) fn viewports(
        &mut self,
        client: &BackendClient,
        backend: &BackendView,
        channels: &[String],
        window: (i64, i64),
        points: u32,
        evidence: impl Fn(&str, u32) -> (bool, Option<u64>),
    ) -> bool {
        let Some(generation) = backend.coherent_replay_generation() else {
            return false;
        };
        let key = ViewportKey {
            service: backend.service_instance_id.clone(),
            epoch: backend.stream_epoch.clone(),
            window,
        };
        if self.viewport_key.as_ref() != Some(&key) {
            self.viewport_key = Some(key);
            self.viewports.clear();
        } else if self.viewport_generation != generation {
            self.viewports.retain(|source, intent| {
                match intent.command.as_ref().and_then(|id| backend.delivery(id)) {
                    Some(Phase::Acknowledged(CommandStatus::Completed)) => {
                        evidence(source, intent.points).0
                    }
                    Some(Phase::Acknowledged(
                        CommandStatus::Failed | CommandStatus::Rejected | CommandStatus::Superseded,
                    )) => true,
                    _ => false,
                }
            });
        }
        self.viewport_generation = generation;
        let now = Instant::now();
        let mut retry = false;
        for source in channels {
            let (_, retained_revision) = evidence(source, points);
            if backend.live_waveform_support_advertised && retained_revision.is_none() {
                continue;
            }
            let intent = self.viewports.entry(source.clone()).or_default();
            intent.used = true;
            if points > intent.points {
                intent.points = points;
                intent.command = None;
            }
            if intent.retained_revision != retained_revision {
                if intent.command.is_some()
                    && (matches!(
                        intent.command.as_ref().and_then(|id| backend.delivery(id)),
                        Some(Phase::Queued | Phase::Sent)
                    ) || intent.last_request.is_some_and(|sent| {
                        now.saturating_duration_since(sent) < LIVE_REFRESH_INTERVAL
                    }))
                {
                    retry = true;
                    continue;
                }
                intent.retained_revision = retained_revision;
                intent.command = None;
            }
            let command = &mut intent.command;
            if command.is_none() {
                *command = client.request_from(
                    backend,
                    Request::Viewport {
                        canonical_source: source.clone(),
                        start_unix_nanos: window.0,
                        end_exclusive_unix_nanos: window.1,
                        maximum_points: intent.points,
                    },
                );
                if command.is_some() {
                    intent.last_request = Some(now);
                }
                retry |= command.is_none();
            } else if command.as_ref().is_some_and(|id| {
                matches!(
                    backend.delivery(id),
                    Some(
                        Phase::Failed
                            | Phase::Superseded
                            | Phase::Acknowledged(
                                CommandStatus::Failed
                                    | CommandStatus::Rejected
                                    | CommandStatus::Superseded
                            )
                    )
                )
            }) {
                self.failure = Some(
                    "A waveform request failed or was superseded; inspect the waveform window before relying on its completeness.",
                );
            }
        }
        retry
    }
}
