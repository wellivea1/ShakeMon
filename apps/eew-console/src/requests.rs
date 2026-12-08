//! Coordinate the console's session, recovery and replaceable viewport intents.

use crate::client::{BackendClient, BackendView, Connection, Request, delivery::Phase};
use eew_protocol::{BackendMode, CommandResult, CommandStatus, OpaqueId, ProductKind, Sha256Hex};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub(crate) const LIVE_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const REGION_OPEN_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct UiRequests {
    session: Option<SessionOpen>,
    session_command: Option<OpaqueId>,
    session_failure: Option<String>,
    confirmed_region: Option<String>,
    region_refresh: Option<(u64, Option<OpaqueId>)>,
    recovery: Option<(RecoveryKey, Option<OpaqueId>)>,
    viewport_key: Option<ViewportKey>,
    viewport_generation: u64,
    viewports: BTreeMap<String, ViewportIntent>,
    /// The display-only trace filter every waveform view asks for.
    pub(crate) display_filter: Option<eew_protocol::WaveformDisplayFilter>,
    pub(crate) failure: Option<&'static str>,
}

struct SessionOpen {
    path: String,
    require_offer: bool,
    region: Option<RegionOpen>,
}

struct RegionOpen {
    id: String,
    session_id: String,
    descriptor_sha256: Sha256Hex,
    service: String,
    prior_epoch: String,
    deadline: Instant,
}

pub(crate) fn matches_region_session(
    backend: &BackendView,
    session_id: &str,
    descriptor_sha256: &Sha256Hex,
) -> bool {
    if backend.mode != Some(BackendMode::ArchiveReplay) {
        return false;
    }
    let mut sessions = backend.products.iter().filter(|product| {
        product.product_kind == ProductKind::HistoricalSession && product.lifecycle.is_current()
    });
    sessions.next().is_some_and(|session| {
        session.payload["session_id"] == session_id
            && session.payload["descriptor_sha256"] == descriptor_sha256.to_hex()
    }) && sessions.next().is_none()
}

impl RegionOpen {
    fn confirmed(&self, backend: &BackendView, response: &CommandResult) -> bool {
        response.status == CommandStatus::Completed
            && backend.connection.is_current()
            && response.service_instance_id.as_str() == self.service
            && backend.service_instance_id.as_deref() == Some(self.service.as_str())
            && response.stream_epoch.as_str() != self.prior_epoch
            && backend.stream_epoch.as_deref() == Some(response.stream_epoch.as_str())
            && response
                .resulting_sequence
                .is_none_or(|sequence| sequence.get() <= backend.sequence)
            && matches_region_session(backend, &self.session_id, &self.descriptor_sha256)
    }
}

#[cfg(test)]
mod region_confirmation_tests {
    use super::*;
    use eew_protocol::{COMMAND_RESULT_SCHEMA, PROTOCOL_VERSION, ProtocolTimestamp, Sequence};

    #[test]
    fn region_confirmation_binds_completion_and_the_exact_coherent_session()
    -> Result<(), Box<dyn std::error::Error>> {
        let digest = Sha256Hex::parse(&"a".repeat(64))?;
        let region = RegionOpen {
            id: "southern-california".into(),
            session_id: "shakemon.authored.southern-california".into(),
            descriptor_sha256: digest,
            service: "test.service".into(),
            prior_epoch: "test.before".into(),
            deadline: Instant::now() + REGION_OPEN_TIMEOUT,
        };
        let mut session = crate::projection::development_station_health_for_tests();
        session.product_kind = ProductKind::HistoricalSession;
        session.payload =
            serde_json::json!({"session_id":region.session_id,"descriptor_sha256":digest.to_hex()});
        let result = CommandResult {
            schema_version: COMMAND_RESULT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: OpaqueId::new("message", "test.result")?,
            generated_utc: ProtocolTimestamp::parse("2026-01-01T00:00:00Z")?,
            service_instance_id: OpaqueId::new("service", &region.service)?,
            stream_epoch: OpaqueId::new("epoch", "test.after")?,
            command_id: OpaqueId::new("command", "test.open")?,
            status: CommandStatus::Completed,
            resulting_sequence: Some(Sequence::new(5)),
            error: None,
            artifact: None,
        };
        let mut backend = BackendView {
            mode: Some(BackendMode::ArchiveReplay),
            connection: Connection::Compatible,
            service_instance_id: Some(region.service.clone()),
            stream_epoch: Some(region.prior_epoch.clone()),
            sequence: 5,
            products: vec![session.clone()].into(),
            ..BackendView::default()
        };
        assert!(!region.confirmed(&backend, &result));
        backend.stream_epoch = Some(result.stream_epoch.as_str().to_owned());
        backend.sequence = 4;
        assert!(!region.confirmed(&backend, &result));
        backend.sequence = 5;
        assert!(region.confirmed(&backend, &result));
        backend.connection = Connection::Disconnected {
            since: Instant::now(),
        };
        assert!(!region.confirmed(&backend, &result));
        assert!(matches_region_session(
            &backend,
            &region.session_id,
            &digest
        ));
        backend.connection = Connection::Compatible;
        session.payload["descriptor_sha256"] = serde_json::json!("b".repeat(64));
        backend.products = vec![session].into();
        assert!(!region.confirmed(&backend, &result));
        Ok(())
    }

    #[test]
    fn slow_queued_open_remains_tracked_until_its_terminal_outcome()
    -> Result<(), Box<dyn std::error::Error>> {
        let now = Instant::now();
        let backend = BackendView {
            connection: Connection::Compatible,
            service_instance_id: Some("test.service".into()),
            stream_epoch: Some("test.before".into()),
            ..BackendView::default()
        };
        let mut requests = UiRequests {
            session: Some(SessionOpen {
                path: "session.json".into(),
                require_offer: true,
                region: Some(RegionOpen {
                    id: "southern-california".into(),
                    session_id: "shakemon.authored.southern-california".into(),
                    descriptor_sha256: Sha256Hex::parse(&"a".repeat(64))?,
                    service: "test.service".into(),
                    prior_epoch: "test.before".into(),
                    deadline: now,
                }),
            }),
            session_command: Some(OpaqueId::new("command", "test.open")?),
            ..UiRequests::default()
        };
        requests.check_region_open(&backend, now);
        assert!(requests.opening_session());
        assert!(requests.withholding_region_watch());
        assert!(requests.region_open_taking_longer());
        assert!(requests.region_refresh.is_none());

        requests.session_command = None;
        requests.check_region_open(&backend, now);
        assert!(!requests.opening_session());
        assert_eq!(
            requests.session_failure(),
            Some("The region switch could not be queued.")
        );
        Ok(())
    }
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
    display_filter: Option<eew_protocol::WaveformDisplayFilter>,
}

impl UiRequests {
    pub(crate) fn new(session: Option<String>) -> Self {
        Self {
            session: session.map(|path| SessionOpen {
                path,
                require_offer: false,
                region: None,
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

    pub(crate) fn withholding_region_watch(&self) -> bool {
        self.region_refresh.is_some()
            || self
                .session
                .as_ref()
                .is_some_and(|open| open.region.is_some())
    }

    pub(crate) fn begin_archive_open(&mut self, backend: &BackendView, path: String) -> bool {
        if !backend.can_open_replay() || self.opening_session() || self.region_refresh.is_some() {
            return false;
        }
        self.session = Some(SessionOpen {
            path,
            require_offer: true,
            region: None,
        });
        self.session_failure = None;
        true
    }

    pub(crate) fn session_failure(&self) -> Option<&str> {
        self.session_failure.as_deref()
    }

    pub(crate) fn take_confirmed_region(&mut self) -> Option<String> {
        self.confirmed_region.take()
    }

    pub(crate) fn begin_region_open(
        &mut self,
        backend: &BackendView,
        region: &crate::regions::Region,
    ) -> bool {
        let (Some(service), Some(prior_epoch), Some(path)) = (
            &backend.service_instance_id,
            &backend.stream_epoch,
            region.descriptor_path.to_str(),
        ) else {
            return false;
        };
        if !backend.can_open_replay() || self.opening_session() || self.region_refresh.is_some() {
            return false;
        }
        self.session = Some(SessionOpen {
            path: path.to_owned(),
            require_offer: true,
            region: Some(RegionOpen {
                id: region.id.clone(),
                session_id: region.session_id.clone(),
                descriptor_sha256: region.descriptor_sha256,
                service: service.clone(),
                prior_epoch: prior_epoch.clone(),
                deadline: Instant::now() + REGION_OPEN_TIMEOUT,
            }),
        });
        self.session_failure = None;
        true
    }

    fn finish_region_open(&mut self, backend: &BackendView, failure: &str, refresh: bool) {
        self.session_failure = Some(failure.to_owned());
        self.session = None;
        self.session_command = None;
        if refresh {
            self.region_refresh = Some((backend.snapshot_generation, None));
        }
    }

    pub(crate) fn region_open_taking_longer(&self) -> bool {
        self.session_command.is_some()
            && self
                .session
                .as_ref()
                .and_then(|open| open.region.as_ref())
                .is_some_and(|region| Instant::now() >= region.deadline)
    }

    fn check_region_open(&mut self, backend: &BackendView, now: Instant) {
        let Some(region) = self.session.as_ref().and_then(|open| open.region.as_ref()) else {
            return;
        };
        if backend
            .service_instance_id
            .as_ref()
            .is_some_and(|service| *service != region.service)
            || (self.session_command.is_none()
                && backend.connection.is_current()
                && backend.stream_epoch.as_deref() != Some(region.prior_epoch.as_str()))
        {
            self.finish_region_open(
                backend,
                "The service or session changed during the switch.",
                true,
            );
        } else if self.session_command.is_none() && now >= region.deadline {
            self.finish_region_open(backend, "The region switch could not be queued.", false);
        }
    }

    /// True means at least one intent needs another admission attempt.
    pub(crate) fn service(&mut self, client: &BackendClient, backend: &BackendView) -> bool {
        let mut retry = false;
        self.check_region_open(backend, Instant::now());
        if let Some(id) = &self.session_command {
            match backend.delivery(id) {
                Some(Phase::Acknowledged(CommandStatus::Completed)) => {
                    if let Some(region) =
                        self.session.as_ref().and_then(|open| open.region.as_ref())
                    {
                        if backend.connection.is_current() {
                            if backend
                                .command_result(id)
                                .is_some_and(|result| region.confirmed(backend, result))
                            {
                                self.confirmed_region = Some(region.id.clone());
                                self.session = None;
                                self.session_command = None;
                            } else {
                                self.finish_region_open(backend, "The confirmed session differs from the requested region. Refreshing the current session.", true);
                            }
                        }
                    } else {
                        self.session = None;
                        self.session_command = None;
                    }
                }
                Some(
                    Phase::Failed
                    | Phase::Superseded
                    | Phase::Acknowledged(
                        CommandStatus::Failed | CommandStatus::Rejected | CommandStatus::Superseded,
                    ),
                )
                | None => {
                    if self
                        .session
                        .as_ref()
                        .is_some_and(|open| open.region.is_some())
                    {
                        self.region_refresh = Some((backend.snapshot_generation, None));
                    }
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
                self.session_command = if let Some(region) = &session.region {
                    client.request_from(
                        backend,
                        Request::OpenPinnedSession {
                            path: session.path.clone(),
                            expected_descriptor_sha256: region.descriptor_sha256,
                        },
                    )
                } else {
                    client.request(Request::OpenSession(session.path.clone()))
                };
                retry |= self.session_command.is_none();
            }
        }

        if let Some((generation, command)) = &mut self.region_refresh {
            if backend.connection.is_current() && backend.snapshot_generation != *generation {
                self.region_refresh = None;
            } else if backend.connection.is_current()
                && command
                    .as_ref()
                    .and_then(|id| backend.delivery(id))
                    .is_none_or(|phase| {
                        matches!(
                            phase,
                            Phase::Failed
                                | Phase::Superseded
                                | Phase::Acknowledged(
                                    CommandStatus::Failed
                                        | CommandStatus::Rejected
                                        | CommandStatus::Superseded
                                )
                        )
                    })
            {
                *command = client.request_from(backend, Request::Resnapshot);
                retry |= command.is_none();
            }
        }
        retry |= self
            .session
            .as_ref()
            .is_some_and(|open| open.region.is_some());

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
            display_filter: self.display_filter,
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
                        display_filter: self.display_filter,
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
