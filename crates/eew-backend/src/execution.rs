//! Daemon execution ownership and bounded per-connection output.
//!
//! No socket, checkpoint or durable site write is awaited by this owner.
//! Historical preparation/paused forward replay share one bounded worker;
//! site persistence has its separate draining worker.

use std::{io, sync::Arc};

use eew_protocol::{
    ClientHello, Command, CommandType, HelloDirection, LogicalMessage, OpaqueId, PROTOCOL_VERSION,
    SERVER_HELLO_SCHEMA, ServerHello,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};

use crate::{BackendService, SessionError, identity, session};

mod preparing;
mod site_writes;
use preparing::{Preparations, Reply};
use site_writes::SiteWrites;

const REQUEST_CAPACITY: usize = 8;
pub(crate) const OUTPUT_CAPACITY: usize = 16;
// Admit a maximum-size snapshot together with its private checkpoint; their
// existing ceilings are 16 MiB and 17 MiB respectively.
pub(crate) const OUTPUT_BYTES: usize = 64 * 1024 * 1024;
// Writer-time publication metadata has bounded fields. Reserve bytes rather
// than charging only the unstamped draft. This is encoded-payload accounting,
// not a measurement of allocator overhead or process memory.
const PUBLICATION_RESERVE: usize = 1024;

#[derive(Clone)]
pub struct ExecutionHandle {
    requests: mpsc::Sender<Request>,
}

enum Request {
    Connect {
        hello: Box<ClientHello>,
        reply: oneshot::Sender<Result<Connection, SessionError>>,
    },
    Command {
        generation: u64,
        command: Box<Command>,
    },
    Malformed {
        generation: u64,
    },
    /// A change made by the service's owner process, outside any client.
    Change {
        change: Box<OwnerChange>,
        reply: oneshot::Sender<Result<(), crate::BackendError>>,
    },
}

type OwnerChange = dyn FnOnce(&mut BackendService) -> Result<(), crate::BackendError> + Send;

pub(crate) struct Connection {
    pub(crate) generation: u64,
    pub(crate) maximum: u32,
    pub(crate) limits: eew_protocol::Limits,
    pub(crate) gate: Arc<crate::publication::PublicationGate>,
    pub(crate) output: mpsc::Receiver<Emission>,
    pub(crate) failure: watch::Receiver<Option<Failure>>,
}

#[derive(Clone)]
pub(crate) enum Failure {
    Lagged,
    Backend(String),
}

pub(crate) struct Emission {
    pub(crate) messages: Vec<LogicalMessage>,
    pub(crate) checkpoint: Option<Checkpoint>,
    pub(crate) finish: bool,
    // Includes the currently writing emission, not just queued emissions.
    _bytes: OwnedSemaphorePermit,
    // Keep the failure watch open until the final response is written.
    _finish: Option<watch::Sender<Option<Failure>>>,
}

pub(crate) struct Checkpoint {
    pub(crate) file: Arc<crate::reconstruction::ReconstructionFile>,
    pub(crate) record: crate::reconstruction::ReconstructionCheckpoint,
}

struct Outbox {
    generation: u64,
    client: OpaqueId,
    output: mpsc::Sender<Emission>,
    failure: watch::Sender<Option<Failure>>,
    bytes: Arc<Semaphore>,
}

impl Outbox {
    fn fail(&self, failure: Failure) {
        self.failure.send_replace(Some(failure));
    }

    fn enqueue(
        &self,
        service: &mut BackendService,
        messages: Vec<LogicalMessage>,
        finish: bool,
    ) -> Result<bool, SessionError> {
        let has_state = messages.iter().any(|message| {
            matches!(
                message,
                LogicalMessage::Snapshot(_) | LogicalMessage::Delta(_)
            )
        });
        let checkpoint = if has_state {
            match (
                service.reconstruction_file(),
                service.reconstruction_checkpoint()?,
            ) {
                (Some(file), Some(record)) => Some(Checkpoint { file, record }),
                _ => None,
            }
        } else {
            None
        };
        let mut size = EncodedSize(0);
        for message in &messages {
            serde_json::to_writer(&mut size, message).map_err(json_error)?;
            if matches!(
                message,
                LogicalMessage::Snapshot(_) | LogicalMessage::Delta(_)
            ) {
                size.charge(PUBLICATION_RESERVE)
                    .map_err(|_| SessionError::OutputLagged)?;
            }
        }
        if let Some(checkpoint) = &checkpoint {
            serde_json::to_writer(&mut size, &checkpoint.record).map_err(json_error)?;
        }
        let Ok(bytes) = self
            .bytes
            .clone()
            .try_acquire_many_owned(u32::try_from(size.0).unwrap_or(u32::MAX))
        else {
            self.fail(Failure::Lagged);
            return Ok(false);
        };
        let emission = Emission {
            messages,
            checkpoint,
            finish,
            _bytes: bytes,
            _finish: finish.then(|| self.failure.clone()),
        };
        if self.output.try_send(emission).is_err() {
            self.fail(Failure::Lagged);
            return Ok(false);
        }
        Ok(!finish)
    }
}

struct EncodedSize(usize);
impl EncodedSize {
    fn charge(&mut self, bytes: usize) -> io::Result<()> {
        self.0 = self
            .0
            .checked_add(bytes)
            .filter(|n| *n <= OUTPUT_BYTES)
            .ok_or_else(|| io::Error::other("client output batch exceeds encoded byte budget"))?;
        Ok(())
    }
}
impl io::Write for EncodedSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.charge(bytes.len())?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn json_error(error: serde_json::Error) -> SessionError {
    if error.is_io() {
        return SessionError::OutputLagged;
    }
    crate::FrameError::NotJson {
        reason: error.to_string(),
    }
    .into()
}

impl ExecutionHandle {
    /// Move the configured service into its daemon execution task. Dropping all
    /// handles drains an admitted durable site write before returning the
    /// service for orderly teardown. An uninterruptible filesystem operation
    /// can delay that drain; its acknowledgement deadline still latches failure.
    pub fn spawn(service: BackendService) -> (Self, tokio::task::JoinHandle<BackendService>) {
        Self::spawn_preparer(
            service,
            Arc::new(crate::service::PreparedReplay::prepare_cancellable),
        )
    }

    fn spawn_preparer(
        service: BackendService,
        prepare: Arc<preparing::Prepare>,
    ) -> (Self, tokio::task::JoinHandle<BackendService>) {
        Self::spawn_workers(
            service,
            prepare,
            Arc::new(crate::service::PendingSiteChange::persist),
        )
    }

    fn spawn_workers(
        service: BackendService,
        prepare: Arc<preparing::Prepare>,
        write: Arc<site_writes::Write>,
    ) -> (Self, tokio::task::JoinHandle<BackendService>) {
        Self::spawn_workers_with_advance(
            service,
            prepare,
            write,
            Arc::new(crate::service::ReplayWork::advance),
        )
    }

    fn spawn_workers_with_advance(
        service: BackendService,
        prepare: Arc<preparing::Prepare>,
        write: Arc<site_writes::Write>,
        advance: Arc<preparing::Advance>,
    ) -> (Self, tokio::task::JoinHandle<BackendService>) {
        let (requests, receiver) = mpsc::channel(REQUEST_CAPACITY);
        let task = tokio::spawn(run(service, receiver, prepare, write, advance));
        (Self { requests }, task)
    }

    pub(crate) async fn connect(&self, hello: ClientHello) -> Result<Connection, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.requests
            .send(Request::Connect {
                hello: Box::new(hello),
                reply,
            })
            .await
            .map_err(|_| SessionError::ExecutionUnavailable)?;
        receive
            .await
            .map_err(|_| SessionError::ExecutionUnavailable)?
    }

    pub(crate) async fn command(
        &self,
        generation: u64,
        command: Command,
    ) -> Result<(), SessionError> {
        self.requests
            .send(Request::Command {
                generation,
                command: Box::new(command),
            })
            .await
            .map_err(|_| SessionError::ExecutionUnavailable)
    }

    /// Runs one change on the owned service, such as attaching a rolling
    /// successor's views. Publication follows on the next execution tick.
    pub async fn change(
        &self,
        change: impl FnOnce(&mut BackendService) -> Result<(), crate::BackendError> + Send + 'static,
    ) -> Result<(), crate::BackendError> {
        let (reply, receive) = oneshot::channel();
        let unavailable = || crate::BackendError::DevelopmentStation {
            reason: "the backend owner is not accepting changes".to_owned(),
        };
        self.requests
            .send(Request::Change {
                change: Box::new(change),
                reply,
            })
            .await
            .map_err(|_| unavailable())?;
        receive.await.map_err(|_| unavailable())?
    }

    pub(crate) async fn malformed(&self, generation: u64) -> Result<(), SessionError> {
        self.requests
            .send(Request::Malformed { generation })
            .await
            .map_err(|_| SessionError::ExecutionUnavailable)
    }
}

async fn run(
    mut service: BackendService,
    mut requests: mpsc::Receiver<Request>,
    prepare: Arc<preparing::Prepare>,
    write: Arc<site_writes::Write>,
    advance: Arc<preparing::Advance>,
) -> BackendService {
    let mut active: Option<Outbox> = None;
    let mut generation = 0_u64;
    let mut preparations = Preparations::with_advance(prepare, advance);
    let mut site_writes = SiteWrites::new(write);
    let mut accepting = true;
    let mut tick = tokio::time::interval(session::LIFECYCLE_TICK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if !accepting && !site_writes.has_worker() {
            break;
        }
        let site_deadline = site_writes.deadline();
        tokio::select! {
            request = requests.recv(), if accepting => {
                let Some(request) = request else {
                    accepting = false;
                    drop(preparations.cancel(&mut service));
                    // Unlike read-only preparation, an admitted durable write
                    // must drain before returning the service for teardown.
                    continue;
                };
                match request {
                    Request::Connect { hello, reply } => {
                        if let Some(previous) = active.take() { previous.fail(Failure::Lagged); }
                        generation = match generation.checked_add(1) {
                            Some(next) => next,
                            None => { drop(reply.send(Err(SessionError::ExecutionUnavailable))); continue; }
                        };
                        let result = connect(&mut service, &mut preparations, *hello, generation);
                        match result {
                            Ok((connection, outbox)) => {
                                if reply.send(Ok(connection)).is_ok() { active = outbox; }
                            }
                            Err(error) => { drop(reply.send(Err(error))); }
                        }
                    }
                    Request::Command { generation, command } => {
                        let admitted_client = active.as_ref().is_some_and(|outbox|
                            outbox.generation == generation && outbox.client == command.client_instance_id)
                            && command.validate(service.capabilities().limits).is_ok();
                        if admitted_client {
                            if let Some(replies) = site_writes.pending_reply(&mut service, generation, &command)
                                .or_else(|| preparations.pending_reply(&mut service, generation, &command)) {
                                deliver_replies(&mut active, &mut service, replies);
                                continue;
                            }
                            if service.durable_site_command(&command) {
                                let replies = site_writes.admit(&mut service, generation, command);
                                deliver_replies(&mut active, &mut service, replies);
                                continue;
                            }
                        }
                        if admitted_client && (command.command_type == CommandType::OpenVerifiedReplay
                            || service.forward_replay_command(&command)) {
                            let replies = preparations.admit(&mut service, generation, command);
                            deliver_replies(&mut active, &mut service, replies);
                            continue;
                        }
                        let resets = matches!(command.command_type, CommandType::Reset | CommandType::LoadBundledScenario)
                            || (command.command_type == CommandType::Seek
                                && command.arguments.seek_position_ns.is_some_and(|at| at < service.position_ns()));
                        if admitted_client && resets && service.preflight_command(&command).is_none() {
                            let replies = preparations.cancel(&mut service);
                            deliver_replies(&mut active, &mut service, replies);
                        }
                        deliver(&mut active, &mut service, generation, |service, outbox| {
                            let (messages, finish) = answer(service, &outbox.client, &command)?;
                            outbox.enqueue(service, messages, finish)
                        });
                    }
                    Request::Change { change, reply } => {
                        drop(reply.send(change(&mut service)));
                    }
                    Request::Malformed { generation } => {
                        deliver(&mut active, &mut service, generation, |service, outbox| {
                            let error = session::protocol_error(service, eew_protocol::ErrorCategory::MalformedMessage,
                                "only valid commands may be sent to the backend", eew_protocol::Recoverability::RetrySameConnection)?;
                            outbox.enqueue(service, vec![LogicalMessage::ProtocolError(Box::new(error))], false)
                        });
                    }
                }
            }
            prepared = preparations.wait(), if preparations.has_worker() => {
                let replies = preparations.finish(&mut service, prepared);
                deliver_replies(&mut active, &mut service, replies);
            }
            written = site_writes.wait(), if site_writes.has_worker() => {
                let replies = site_writes.finish(&mut service, written);
                deliver_replies(&mut active, &mut service, replies);
            }
            () = tokio::time::sleep_until(site_deadline.unwrap_or_else(tokio::time::Instant::now)), if site_deadline.is_some() => {
                let replies = site_writes.timeout(&mut service);
                deliver_replies(&mut active, &mut service, replies);
            }
            _ = tick.tick(), if service.execution_tick_needed() => {
                match service.drive_execution() {
                    Ok(deltas) => {
                        let messages: Vec<_> = if let Some(snapshot) = service.take_execution_snapshot() {
                            vec![LogicalMessage::Snapshot(Box::new(snapshot))]
                        } else {
                            deltas.into_iter().map(|delta| LogicalMessage::Delta(Box::new(delta))).collect()
                        };
                        if !messages.is_empty() && let Some(outbox) = &active {
                                match outbox.enqueue(&mut service, messages, false) {
                                    Ok(true) => {},
                                    Ok(false) => active = None,
                                    Err(error) => { outbox.fail(failure(error)); active = None; }
                                }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "backend execution could not advance");
                        if let Some(outbox) = active.take() { outbox.fail(Failure::Backend(error.to_string())); }
                    }
                }
            }
        }
    }
    service.set_replay_work_pending(false);
    service
}

fn deliver_replies(active: &mut Option<Outbox>, service: &mut BackendService, replies: Vec<Reply>) {
    for reply in replies {
        let Some(outbox) = active.as_ref() else {
            continue;
        };
        let mut messages = Vec::with_capacity(3);
        if let Some(delta) = reply.outcome.delta {
            messages.push(LogicalMessage::Delta(Box::new(delta)));
        }
        if let Some(snapshot) = reply.outcome.snapshot {
            messages.push(LogicalMessage::Snapshot(Box::new(snapshot)));
        }
        if outbox.generation == reply.generation {
            messages.push(LogicalMessage::CommandResult(Box::new(
                reply.outcome.result,
            )));
        }
        if messages.is_empty() {
            continue;
        }
        match outbox.enqueue(service, messages, false) {
            Ok(true) => {}
            Ok(false) => *active = None,
            Err(error) => {
                outbox.fail(failure(error));
                *active = None;
            }
        }
    }
}

fn deliver(
    active: &mut Option<Outbox>,
    service: &mut BackendService,
    generation: u64,
    operation: impl FnOnce(&mut BackendService, &Outbox) -> Result<bool, SessionError>,
) {
    let Some(outbox) = active
        .as_ref()
        .filter(|outbox| outbox.generation == generation)
    else {
        return;
    };
    match operation(service, outbox) {
        Ok(true) => {}
        Ok(false) => *active = None,
        Err(error) => {
            outbox.fail(failure(error));
            *active = None;
        }
    }
}

fn failure(error: SessionError) -> Failure {
    match error {
        SessionError::OutputLagged => Failure::Lagged,
        _ => Failure::Backend(error.to_string()),
    }
}

fn connect(
    service: &mut BackendService,
    preparations: &mut preparing::Preparations,
    hello: ClientHello,
    generation: u64,
) -> Result<(Connection, Option<Outbox>), SessionError> {
    service.drive_execution()?;
    let (output, receive) = mpsc::channel(OUTPUT_CAPACITY);
    let (failure, failed) = watch::channel(None);
    let maximum = u32::try_from(hello.maximum_message_bytes)
        .unwrap_or(crate::DEFAULT_MAX_FRAME_BYTES)
        .min(crate::DEFAULT_MAX_FRAME_BYTES);
    let outbox = Outbox {
        generation,
        client: hello.client_instance_id,
        output,
        failure,
        bytes: Arc::new(Semaphore::new(OUTPUT_BYTES)),
    };
    let (messages, finish) = if hello
        .supported_protocol_versions
        .iter()
        .any(|v| v == PROTOCOL_VERSION)
    {
        preparations.cancel_pinned_open(service);
        let greeting = ServerHello {
            schema_version: SERVER_HELLO_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            direction: HelloDirection::ServerToClient,
            message_id: identity("message.server-hello")?,
            generated_utc: service.clock().observed_at_utc,
            service_instance_id: service.service_instance_id().clone(),
            stream_epoch: service.stream_epoch().clone(),
            mode: service.mode(),
            build: service.producer().build.clone(),
            selected_protocol_version: PROTOCOL_VERSION.to_owned(),
            capabilities: service.capabilities(),
            resnapshot_required: true,
        };
        (
            vec![
                LogicalMessage::ServerHello(Box::new(greeting)),
                LogicalMessage::Snapshot(Box::new(
                    service
                        .take_execution_snapshot()
                        .unwrap_or_else(|| service.snapshot()),
                )),
            ],
            false,
        )
    } else {
        let error = session::protocol_error(
            service,
            eew_protocol::ErrorCategory::UnsupportedProtocol,
            "this backend speaks no version the client offered",
            eew_protocol::Recoverability::Fatal,
        )?;
        (vec![LogicalMessage::ProtocolError(Box::new(error))], true)
    };
    outbox.enqueue(service, messages, finish)?;
    Ok((
        Connection {
            generation,
            maximum,
            limits: service.capabilities().limits,
            gate: service.publication_gate.clone(),
            output: receive,
            failure: failed,
        },
        (!finish).then_some(outbox),
    ))
}

fn answer(
    service: &mut BackendService,
    client: &OpaqueId,
    command: &Command,
) -> Result<(Vec<LogicalMessage>, bool), SessionError> {
    if let Err(reason) = command.validate(service.capabilities().limits) {
        let error = session::protocol_error(
            service,
            eew_protocol::ErrorCategory::MalformedMessage,
            &reason.to_string(),
            eew_protocol::Recoverability::RetrySameConnection,
        )?;
        return Ok((vec![LogicalMessage::ProtocolError(Box::new(error))], false));
    }
    if command.client_instance_id != *client {
        let error = session::protocol_error(
            service,
            eew_protocol::ErrorCategory::MalformedMessage,
            "the command client identity differs from the handshake",
            eew_protocol::Recoverability::Fatal,
        )?;
        return Ok((vec![LogicalMessage::ProtocolError(Box::new(error))], true));
    }
    let deltas = service.drive_execution()?;
    let mut messages: Vec<_> = if let Some(snapshot) = service.take_execution_snapshot() {
        vec![LogicalMessage::Snapshot(Box::new(snapshot))]
    } else {
        deltas
            .into_iter()
            .map(|d| LogicalMessage::Delta(Box::new(d)))
            .collect()
    };
    let outcome = service.handle(command)?;
    if let Some(delta) = outcome.delta {
        messages.push(LogicalMessage::Delta(Box::new(delta)));
    }
    if let Some(snapshot) = outcome.snapshot {
        messages.push(LogicalMessage::Snapshot(Box::new(snapshot)));
    }
    messages.push(LogicalMessage::CommandResult(Box::new(outcome.result)));
    if command.command_type == CommandType::RequestResnapshot {
        messages.push(LogicalMessage::Snapshot(Box::new(service.snapshot())));
    }
    Ok((messages, command.command_type == CommandType::Disconnect))
}

#[cfg(test)]
mod tests;
