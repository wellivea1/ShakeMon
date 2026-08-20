//! The backend service: one authority over products, time, and commands.
//!
//! Deliberately free of any IO. Everything here is a state machine driven by
//! calls, which is what makes the interesting behaviour — ordering, clock
//! ownership, command deduplication, what a seek does to the journal —
//! testable without a socket, a process, or a timer.
//!
//! The service owns replay time. A client may ask it to play, pause, step, or
//! seek; it may not tell the service what time it is. That asymmetry is the
//! reason a console cannot drift from the backend it is drawing.

use std::{collections::BTreeMap, path::Path};

use eew_protocol::{
    BackendMode, Capabilities, Change, ClockRunState, ClockState, Command, CommandResult,
    CommandStatus, CommandType, DELTA_SCHEMA, Delta, ErrorCategory, Limits, Operation,
    PROTOCOL_VERSION, ProducerIdentity, ProductStore, ProtocolTimestamp, Rate, Recoverability,
    RevisionJournal, SNAPSHOT_SCHEMA, Sequence, Snapshot, TypedError,
};

use crate::{
    BackendError, archive::ArchiveRead, historical::VerifiedSession, identity,
    scenario::BundledScenario,
};

/// The qualification every snapshot carries.
///
/// Repeated on the wire rather than left to the client to remember. A console
/// that had to know this on its own could stop saying it after a refactor and
/// nothing would catch that.
pub const QUALIFICATION: &str = "EXPERIMENTAL REPLAY / RESEARCH SOFTWARE \u{b7} \
     NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE \u{b7} DO NOT USE FOR PROTECTIVE ACTION";

/// How far the client may animate past the last clock it was told.
///
/// A quarter second: long enough that ordinary scheduling jitter does not
/// freeze the view, short enough that a backend which has actually stopped is
/// visible within a frame or two rather than after a second of smooth motion
/// that was invented locally.
pub const CLOCK_UNCERTAINTY_NS: u64 = 250_000_000;

/// A verified session and everything read from it.
///
/// Held together because they are only meaningful together: the descriptor
/// says what the material should be and the read says what it turned out to
/// contain, and a console needs both to explain a channel that produced less
/// than its session promised.
#[derive(Debug)]
pub struct OpenSession {
    pub verified: VerifiedSession,
    pub archive: ArchiveRead,
}

/// What one command did.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandOutcome {
    pub result: CommandResult,
    /// The delta the command produced, when it changed anything.
    pub delta: Option<Delta>,
}

/// The authoritative backend.
pub struct BackendService {
    service_instance_id: eew_protocol::OpaqueId,
    stream_epoch: eew_protocol::OpaqueId,
    mode: BackendMode,
    producer: ProducerIdentity,
    limits: Limits,
    store: ProductStore,
    scenario: BundledScenario,
    origin: ProtocolTimestamp,
    /// Replay position, in nanoseconds from the start of the scenario.
    position_ns: u64,
    run_state: ClockRunState,
    rate: Rate,
    /// The open historical session, when one has been verified.
    session: Option<OpenSession>,
    /// Command results by command id, so a retry is answered rather than rerun.
    completed: BTreeMap<eew_protocol::OpaqueId, CommandResult>,
    /// Commands superseded before they ran, kept so the client can be told.
    message_counter: u64,
}

impl BackendService {
    /// Opens a service over the bundled scenario.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] when the scenario or the journal cannot be
    /// built.
    pub fn new(
        service_instance_id: &str,
        stream_epoch: &str,
        producer: ProducerIdentity,
        origin: ProtocolTimestamp,
        limits: Limits,
    ) -> Result<Self, BackendError> {
        let service_instance_id = identity(service_instance_id)?;
        let stream_epoch = identity(stream_epoch)?;
        let journal = RevisionJournal::new(
            service_instance_id.clone(),
            stream_epoch.clone(),
            limits.journal_capacity as usize,
        )?;
        let scenario = BundledScenario::build(&producer, origin)?;
        let mut service = Self {
            service_instance_id,
            stream_epoch,
            mode: BackendMode::OfflineDemo,
            producer,
            limits,
            store: ProductStore::new(journal),
            scenario,
            origin,
            position_ns: 0,
            run_state: ClockRunState::Paused,
            rate: Rate::ORIGINAL,
            session: None,
            completed: BTreeMap::new(),
            message_counter: 0,
        };
        // The state at position zero exists as soon as the scenario is loaded.
        // Advancing publishes what falls due *after* the current position, so
        // without this the demo's opening products -- the service saying it is
        // serving, and the stations -- would appear only if something sought,
        // and a straight play-through would never show them.
        let _initial = service.seek_to(0)?;
        Ok(service)
    }

    #[must_use]
    pub const fn mode(&self) -> BackendMode {
        self.mode
    }

    #[must_use]
    pub const fn position_ns(&self) -> u64 {
        self.position_ns
    }

    #[must_use]
    pub const fn run_state(&self) -> ClockRunState {
        self.run_state
    }

    #[must_use]
    pub const fn sequence(&self) -> Sequence {
        self.store.sequence()
    }

    #[must_use]
    pub const fn store(&self) -> &ProductStore {
        &self.store
    }

    /// What this backend offers.
    #[must_use]
    pub fn capabilities(&self) -> Capabilities {
        Capabilities {
            protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
            product_schema_versions: vec![
                "eew.product.service-health/1".to_owned(),
                "eew.product.station-observation/1".to_owned(),
                "eew.product.arrival-field/1".to_owned(),
                "eew.product.ground-motion-grid/1".to_owned(),
            ],
            commands: vec![
                CommandType::LoadBundledScenario,
                CommandType::Play,
                CommandType::Pause,
                CommandType::Step,
                CommandType::Seek,
                CommandType::Reset,
                CommandType::SetRate,
                CommandType::RequestResnapshot,
                CommandType::Disconnect,
            ],
            modes: vec![BackendMode::OfflineDemo],
            limits: self.limits,
        }
    }

    /// The clock as the client should see it.
    #[must_use]
    pub fn clock(&self) -> ClockState {
        ClockState {
            state: self.run_state,
            observed_at_utc: self.origin,
            data_time_utc: None,
            replay_position_ns: Some(self.position_ns),
            clock_uncertainty_ns: CLOCK_UNCERTAINTY_NS,
            rate: self.rate,
        }
    }

    /// A coherent snapshot at the current sequence.
    #[must_use]
    pub fn snapshot(&mut self) -> Snapshot {
        let message_id = self.next_message_id("snapshot");
        Snapshot {
            schema_version: SNAPSHOT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id,
            generated_utc: self.origin,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            mode: self.mode,
            sequence: self.store.sequence(),
            earliest_journal_sequence_available: self.store.journal().earliest_retained_sequence(),
            clock: self.clock(),
            capabilities: self.capabilities(),
            products: self.store.products().into_iter().cloned().collect(),
            qualification: Some(QUALIFICATION.to_owned()),
        }
    }

    /// Advances replay time and publishes whatever became due.
    ///
    /// Returns `None` when nothing was due, so an idle tick costs no journal
    /// entry and no message. A backend that emitted an empty delta per frame
    /// would keep a client busy proving that nothing happened.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] when a scheduled product is refused by the
    /// store, which would mean the scenario contradicts itself.
    pub fn advance_to(&mut self, position_ns: u64) -> Result<Option<Delta>, BackendError> {
        let target = position_ns.min(crate::scenario::DURATION_NS);
        if target <= self.position_ns {
            return Ok(None);
        }
        let due: Vec<_> = self
            .scenario
            .due_between(self.position_ns, target)
            .into_iter()
            .map(|scheduled| (scheduled.operation, scheduled.envelope.clone()))
            .collect();
        self.position_ns = target;
        if self.position_ns >= crate::scenario::DURATION_NS {
            // The scenario is over. Saying so is the backend's job; a console
            // that inferred it from the position would be computing time.
            self.run_state = ClockRunState::Paused;
        }
        self.publish(due)
    }

    /// Publishes a batch through the store and returns the delta it produced.
    fn publish(
        &mut self,
        batch: Vec<(Operation, eew_protocol::ProductEnvelope)>,
    ) -> Result<Option<Delta>, BackendError> {
        if batch.is_empty() {
            return Ok(None);
        }
        let previous_sequence = self.store.sequence();
        let mut changes = Vec::with_capacity(batch.len());
        for (operation, envelope) in batch {
            match self.store.apply(operation, envelope.clone())? {
                eew_protocol::store::Applied::Recorded(_) => changes.push(Change {
                    operation,
                    product: envelope,
                }),
                // Already held, so nothing changed and nothing is sent. The
                // store is the authority on whether a mutation happened.
                eew_protocol::store::Applied::AlreadyPresent => {}
            }
        }
        if changes.is_empty() {
            return Ok(None);
        }
        let message_id = self.next_message_id("delta");
        Ok(Some(Delta {
            schema_version: DELTA_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id,
            generated_utc: self.origin,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            previous_sequence,
            sequence: self.store.sequence(),
            clock: self.clock(),
            coalesced: false,
            coalesced_from_sequence: None,
            changes,
        }))
    }

    /// Handles one client command.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] only when the service itself fails. A command
    /// the client got wrong comes back as a rejected result, because that is
    /// information the client needs rather than a fault in the backend.
    pub fn handle(&mut self, command: &Command) -> Result<CommandOutcome, BackendError> {
        // A retry of a command already answered gets the same answer. Running
        // it twice would make a doubled seek move twice as far.
        if let Some(previous) = self.completed.get(&command.command_id) {
            return Ok(CommandOutcome {
                result: previous.clone(),
                delta: None,
            });
        }

        if command.expected_service_instance_id != self.service_instance_id {
            return Ok(self.reject(
                command,
                ErrorCategory::ServiceInstanceMismatch,
                "this is a different backend process",
                Recoverability::Reconnect,
            ));
        }
        if command.expected_stream_epoch != self.stream_epoch {
            return Ok(self.reject(
                command,
                ErrorCategory::StreamEpochMismatch,
                "the stream epoch has changed",
                Recoverability::RequestResnapshot,
            ));
        }

        let delta = match command.command_type {
            CommandType::Play => {
                self.run_state = ClockRunState::Running;
                None
            }
            CommandType::Pause => {
                self.run_state = ClockRunState::Paused;
                None
            }
            CommandType::Step => {
                let step = command.arguments.step_duration_ns.unwrap_or(1_000_000_000);
                self.run_state = ClockRunState::Paused;
                self.advance_to(self.position_ns.saturating_add(step))?
            }
            CommandType::Seek => {
                let Some(position) = command.arguments.seek_position_ns else {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "seek requires a position",
                        Recoverability::RetrySameConnection,
                    ));
                };
                self.seek_to(position)?
            }
            CommandType::Reset => self.seek_to(0)?,
            CommandType::SetRate => {
                let Some(rate) = command.arguments.rate else {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "set_rate requires a rate",
                        Recoverability::RetrySameConnection,
                    ));
                };
                if rate.numerator == 0 || rate.denominator == 0 {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "a replay rate must be positive",
                        Recoverability::RetrySameConnection,
                    ));
                }
                self.rate = rate;
                None
            }
            CommandType::LoadBundledScenario => self.seek_to(0)?,
            // Answered by the connection rather than the state machine: a
            // resnapshot is a message, not a mutation, and disconnecting is
            // not something the store has an opinion about.
            CommandType::RequestResnapshot | CommandType::Disconnect => None,
            CommandType::OpenVerifiedReplay => {
                let Some(path) = command.arguments.session_id.as_ref() else {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "opening a replay requires a session descriptor path",
                        Recoverability::RetrySameConnection,
                    ));
                };
                match self.open_session(Path::new(path.as_str())) {
                    Ok(delta) => delta,
                    // A refused session is information the user needs -- which
                    // file, and what was wrong with it -- not a backend fault.
                    Err(reason) => {
                        return Ok(self.reject(
                            command,
                            ErrorCategory::NotFound,
                            &reason,
                            Recoverability::RetrySameConnection,
                        ));
                    }
                }
            }
            CommandType::ExportDiagnostics => {
                // Published as a product so it reaches the console the same way
                // everything else does, and so exporting one is recorded in the
                // journal rather than being an invisible side channel.
                match self.publish_diagnostics() {
                    Ok(delta) => delta,
                    Err(reason) => {
                        return Ok(self.reject(
                            command,
                            ErrorCategory::StorageFailure,
                            &reason,
                            Recoverability::RetrySameConnection,
                        ));
                    }
                }
            }
            CommandType::SelectSite => {
                return Ok(self.reject(
                    command,
                    ErrorCategory::CommandRejected,
                    "this backend does not implement that command yet",
                    Recoverability::Fatal,
                ));
            }
            CommandType::RequestWaveformViewport => {
                let Some(request) = command.arguments.viewport.as_ref() else {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "a viewport request is required",
                        Recoverability::RetrySameConnection,
                    ));
                };
                match self.publish_viewport(request) {
                    Ok(delta) => delta,
                    // Refused with the reason. A client told "completed" for a
                    // viewport it never receives would wait for one for ever.
                    Err(reason) => {
                        return Ok(self.reject(
                            command,
                            ErrorCategory::NotFound,
                            &reason,
                            Recoverability::RetrySameConnection,
                        ));
                    }
                }
            }
        };

        let result = self.completed_result(command, delta.as_ref().map(|delta| delta.sequence));
        self.completed
            .insert(command.command_id.clone(), result.clone());
        Ok(CommandOutcome { result, delta })
    }

    /// Moves the replay position, republishing from the start when going back.
    ///
    /// Seeking backwards cannot un-publish: the journal is append-only and a
    /// product that existed is not unmade by moving a cursor. What it does is
    /// re-establish the state at that instant, which for this scenario means
    /// everything scheduled at or before it. The store's idempotency makes
    /// that cost nothing when the products are already held.
    fn seek_to(&mut self, position_ns: u64) -> Result<Option<Delta>, BackendError> {
        let target = position_ns.min(crate::scenario::DURATION_NS);
        let due: Vec<_> = self
            .scenario
            .due_through(target)
            .into_iter()
            .map(|scheduled| (scheduled.operation, scheduled.envelope.clone()))
            .collect();
        self.position_ns = target;
        self.publish(due)
    }

    /// The open session, when one has been verified.
    #[must_use]
    pub const fn session(&self) -> Option<&OpenSession> {
        self.session.as_ref()
    }

    /// Verifies a session descriptor and reads what it references.
    ///
    /// Returns the delta that announced it. Failure is a string rather than an
    /// error type because it goes straight to a user: what they need is which
    /// file and what was wrong with it, not a variant to match on.
    fn open_session(&mut self, path: &Path) -> Result<Option<Delta>, String> {
        let verified =
            crate::historical::verify_file_path(path).map_err(|error| error.to_string())?;
        let archive = crate::archive::read_session(&verified).map_err(|error| error.to_string())?;

        let descriptor = verified.descriptor().clone();
        // The session is published as a product so a console can show what is
        // open, what it was verified against, and what it actually held --
        // including the records that would not admit.
        let envelope = crate::scenario::session_envelope(
            &self.producer,
            self.origin,
            &descriptor,
            archive.records_read(),
            archive.refused_count(),
        )
        .map_err(|error| error.to_string())?;

        // The reviewed reference, when the session supplies one, goes out in
        // the same batch as the session itself. Publishing it later would let a
        // console draw a map of the session before it knew what the session was
        // centred on.
        let mut batch = vec![(Operation::Upsert, envelope)];
        if let Some(reference) = &descriptor.external_reference {
            batch.push((
                Operation::Upsert,
                crate::scenario::external_reference_envelope(
                    &self.producer,
                    self.origin,
                    reference,
                    &descriptor.evidence_class,
                )
                .map_err(|error| error.to_string())?,
            ));
        }

        self.mode = BackendMode::ArchiveReplay;
        self.session = Some(OpenSession { verified, archive });
        self.publish(batch).map_err(|error| error.to_string())
    }

    /// Builds one bounded viewport from the open session.
    ///
    /// # Errors
    ///
    /// Returns the reason the viewport could not be built, for the client.
    pub fn viewport(
        &self,
        request: &crate::waveform::ViewportRequest,
    ) -> Result<crate::waveform::WaveformViewport, String> {
        let Some(session) = &self.session else {
            return Err("no historical session is open".to_owned());
        };
        let runs = session.archive.runs_for(&request.canonical_source);
        if runs.is_empty() {
            // Named channels that hold nothing are refused by session
            // verification, so reaching here means the channel is not one this
            // session offers at all.
            return Err(format!(
                "the open session carries no samples for {}",
                request.canonical_source
            ));
        }
        crate::waveform::build_viewport(request, runs, None).map_err(|error| error.to_string())
    }

    /// Publishes one viewport as a product of its channel.
    ///
    /// One product per channel, revised as a client pans, rather than one per
    /// request. A viewport *is* a product -- the protocol has a kind for it --
    /// and keying it by channel is what keeps the journal bounded while a user
    /// drags a scrubber: the tenth request for a channel is its tenth revision,
    /// not its tenth product.
    fn publish_viewport(
        &mut self,
        request: &eew_protocol::WaveformViewportRequest,
    ) -> Result<Option<Delta>, String> {
        let internal = crate::waveform::ViewportRequest {
            canonical_source: request.canonical_source.clone(),
            representation: match request.representation {
                eew_protocol::WaveformRepresentation::RawCounts => {
                    crate::waveform::Representation::RawCounts
                }
                eew_protocol::WaveformRepresentation::PhysicalScaled => {
                    crate::waveform::Representation::PhysicalScaled
                }
                eew_protocol::WaveformRepresentation::ResponseCorrected => {
                    crate::waveform::Representation::ResponseCorrected
                }
            },
            start_utc: request.start_utc.utc(),
            end_exclusive_utc: request.end_utc.utc(),
            maximum_points: request.maximum_points,
        };
        let viewport = self.viewport(&internal)?;
        let product_id = format!("viewport.{}", request.canonical_source);
        let revision = self
            .store
            .get(&identity(&product_id).map_err(|error| error.to_string())?)
            .map_or(1, |held| held.revision.get().saturating_add(1));
        let envelope = crate::scenario::viewport_envelope(
            &self.producer,
            self.origin,
            &product_id,
            eew_protocol::Revision::new(revision).map_err(|error| error.to_string())?,
            &viewport,
        )
        .map_err(|error| error.to_string())?;
        self.publish(vec![(Operation::Upsert, envelope)])
            .map_err(|error| error.to_string())
    }

    /// Publishes a redacted diagnostic bundle.
    ///
    /// Redaction happens in `diagnostics`, by construction rather than by
    /// filtering here: a bundle assembled with private data and then cleaned
    /// is a bundle that was briefly wrong.
    fn publish_diagnostics(&mut self) -> Result<Option<Delta>, String> {
        let bundle = crate::diagnostics::bundle(self);
        let product_id = "diagnostic.bundle";
        let revision = self
            .store
            .get(&identity(product_id).map_err(|error| error.to_string())?)
            .map_or(1, |held| held.revision.get().saturating_add(1));
        let envelope = crate::scenario::diagnostic_envelope(
            &self.producer,
            self.origin,
            product_id,
            eew_protocol::Revision::new(revision).map_err(|error| error.to_string())?,
            &bundle,
        )
        .map_err(|error| error.to_string())?;
        self.publish(vec![(Operation::Upsert, envelope)])
            .map_err(|error| error.to_string())
    }

    fn reject(
        &mut self,
        command: &Command,
        category: ErrorCategory,
        message: &str,
        recoverability: Recoverability,
    ) -> CommandOutcome {
        let message_id = self.next_message_id("result");
        let result = CommandResult {
            schema_version: eew_protocol::COMMAND_RESULT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id,
            generated_utc: self.origin,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            command_id: command.command_id.clone(),
            status: CommandStatus::Rejected,
            resulting_sequence: None,
            error: Some(TypedError {
                category,
                message: message.to_owned(),
                recoverability,
                details: None,
            }),
            artifact: None,
        };
        // Recorded like any other answer: a client that retries a rejected
        // command deserves the same rejection, not a second evaluation.
        self.completed
            .insert(command.command_id.clone(), result.clone());
        CommandOutcome {
            result,
            delta: None,
        }
    }

    fn completed_result(&mut self, command: &Command, sequence: Option<Sequence>) -> CommandResult {
        let message_id = self.next_message_id("result");
        CommandResult {
            schema_version: eew_protocol::COMMAND_RESULT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id,
            generated_utc: self.origin,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            command_id: command.command_id.clone(),
            status: CommandStatus::Completed,
            resulting_sequence: sequence,
            error: None,
            artifact: None,
        }
    }

    fn next_message_id(&mut self, kind: &str) -> eew_protocol::OpaqueId {
        self.message_counter = self.message_counter.saturating_add(1);
        let counter = self.message_counter;
        // Deterministic and bounded. Falls back to the kind alone only if the
        // counted form is somehow refused, which keeps message identity
        // present rather than absent.
        identity(&format!("message.{kind}.{counter}"))
            .or_else(|_| identity(kind))
            .unwrap_or_else(|_| self.service_instance_id.clone())
    }

    /// This backend instance's identity.
    #[must_use]
    pub const fn service_instance_id(&self) -> &eew_protocol::OpaqueId {
        &self.service_instance_id
    }

    /// The producer identity every product carries.
    #[must_use]
    pub const fn producer(&self) -> &ProducerIdentity {
        &self.producer
    }
}

#[cfg(test)]
mod tests {
    use super::{BackendService, CLOCK_UNCERTAINTY_NS, QUALIFICATION};
    use crate::{
        identity,
        scenario::DURATION_NS,
        test_support::{limits, origin, producer},
    };
    use eew_protocol::{
        COMMAND_SCHEMA, ClientReducer, ClockRunState, Command, CommandArguments, CommandStatus,
        CommandType, ErrorCategory, PROTOCOL_VERSION, Rate,
    };

    fn service() -> BackendService {
        BackendService::new(
            "service.demo.1",
            "epoch.demo.1",
            producer(),
            origin(),
            limits(),
        )
        .expect("the bundled service opens")
    }

    fn command(id: &str, command_type: CommandType, arguments: CommandArguments) -> Command {
        Command {
            schema_version: COMMAND_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: identity(&format!("message.{id}")).expect("valid"),
            command_id: identity(id).expect("valid"),
            generated_utc: origin(),
            client_instance_id: identity("console.1").expect("valid"),
            expected_service_instance_id: identity("service.demo.1").expect("valid"),
            expected_stream_epoch: identity("epoch.demo.1").expect("valid"),
            command_type,
            arguments,
        }
    }

    #[test]
    fn a_fresh_service_holds_the_state_at_position_zero_and_is_paused() {
        let mut service = service();
        assert_eq!(service.run_state(), ClockRunState::Paused);
        assert_eq!(service.position_ns(), 0);
        let snapshot = service.snapshot();
        // The opening state is present without anything having been played.
        // Publishing it only on the first advance was a real defect: a
        // straight play-through skips position zero, so the service never said
        // it was serving and no station ever appeared.
        assert!(
            snapshot
                .products
                .iter()
                .any(|product| product.product_kind == eew_protocol::ProductKind::ServiceHealth),
            "the service says it is serving as soon as it is"
        );
        assert!(
            snapshot
                .products
                .iter()
                .filter(|product| product.product_kind
                    == eew_protocol::ProductKind::StationGroundMotion)
                .count()
                >= 8,
            "and the stations are part of the opening state"
        );
        assert_eq!(snapshot.qualification.as_deref(), Some(QUALIFICATION));
        assert_eq!(snapshot.clock.clock_uncertainty_ns, CLOCK_UNCERTAINTY_NS);
    }

    #[test]
    fn the_console_cannot_advance_time_only_ask_the_backend_to() {
        let mut service = service();
        service
            .handle(&command(
                "c.play",
                CommandType::Play,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(service.run_state(), ClockRunState::Running);
        // Running is a state, not motion. The position moves when the backend
        // advances it, and nothing a client sends moves it directly.
        assert_eq!(service.position_ns(), 0);

        let delta = service.advance_to(6_000_000_000).expect("advanced");
        assert!(
            delta.is_some(),
            "products fall due in the first six seconds"
        );
        assert_eq!(service.position_ns(), 6_000_000_000);
    }

    #[test]
    fn a_retried_command_is_answered_once_and_not_run_twice() {
        let mut service = service();
        let step = command(
            "c.step",
            CommandType::Step,
            CommandArguments {
                step_duration_ns: Some(2_000_000_000),
                ..CommandArguments::default()
            },
        );
        service.handle(&step).expect("handled");
        let after_first = service.position_ns();
        assert_eq!(after_first, 2_000_000_000);

        // The same command id again, as a client would resend after a timeout.
        let repeat = service.handle(&step).expect("handled");
        assert_eq!(repeat.result.status, CommandStatus::Completed);
        assert!(repeat.delta.is_none());
        assert_eq!(
            service.position_ns(),
            after_first,
            "a resent step must not step again"
        );
    }

    #[test]
    fn a_command_for_a_different_backend_is_rejected_with_its_recovery() {
        let mut service = service();
        let mut stale = command("c.play", CommandType::Play, CommandArguments::default());
        stale.expected_service_instance_id = identity("service.other").expect("valid");
        let outcome = service.handle(&stale).expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);
        let error = outcome
            .result
            .error
            .expect("a rejection carries its reason");
        assert_eq!(error.category, ErrorCategory::ServiceInstanceMismatch);

        let mut wrong_epoch = command("c.pause", CommandType::Pause, CommandArguments::default());
        wrong_epoch.expected_stream_epoch = identity("epoch.other").expect("valid");
        let outcome = service.handle(&wrong_epoch).expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);
        assert_eq!(
            outcome.result.error.expect("reason").category,
            ErrorCategory::StreamEpochMismatch
        );
    }

    #[test]
    fn a_seek_without_a_position_is_rejected_rather_than_guessed() {
        let mut service = service();
        let outcome = service
            .handle(&command(
                "c.seek",
                CommandType::Seek,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);
        assert_eq!(service.position_ns(), 0);
    }

    #[test]
    fn a_rate_must_be_positive() {
        let mut service = service();
        let outcome = service
            .handle(&command(
                "c.rate",
                CommandType::SetRate,
                CommandArguments {
                    rate: Some(Rate {
                        numerator: 0,
                        denominator: 1,
                    }),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);
        assert!(service.clock().rate.is_original());
    }

    #[test]
    fn a_command_the_backend_does_not_implement_says_so() {
        let mut service = service();
        // `open_verified_replay`, `request_waveform_viewport`, and
        // `export_diagnostics` are implemented and refuse for their own
        // reasons, which their own tests cover. What is left genuinely
        // unimplemented is site selection, and it is refused explicitly rather
        // than accepted and ignored: a console told "completed" for something
        // that never happens would wait for it forever.
        let outcome = service
            .handle(&command(
                "c.select-site",
                CommandType::SelectSite,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);
    }

    #[test]
    fn exporting_diagnostics_publishes_a_redacted_bundle() {
        let mut service = service();
        service.advance_to(DURATION_NS).expect("advanced");
        let outcome = service
            .handle(&command(
                "c.diagnostics",
                CommandType::ExportDiagnostics,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Completed);

        let bundle = service
            .store()
            .products()
            .into_iter()
            .find(|product| product.product_kind == eew_protocol::ProductKind::DiagnosticEvent)
            .expect("the bundle is published as a product");
        assert_eq!(
            bundle.payload["redaction"].as_str(),
            Some(crate::diagnostics::REDACTION_STATEMENT)
        );
        // Exporting twice revises one bundle rather than accumulating them: a
        // user pressing the button repeatedly must not grow the journal without
        // bound.
        service
            .handle(&command(
                "c.diagnostics.2",
                CommandType::ExportDiagnostics,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(
            service
                .store()
                .products()
                .into_iter()
                .filter(|product| product.product_kind
                    == eew_protocol::ProductKind::DiagnosticEvent)
                .count(),
            1
        );
    }

    #[test]
    fn replaying_the_scenario_ends_paused_at_its_duration() {
        let mut service = service();
        service
            .handle(&command(
                "c.play",
                CommandType::Play,
                CommandArguments::default(),
            ))
            .expect("handled");
        service
            .advance_to(DURATION_NS + 10_000_000_000)
            .expect("advanced");
        assert_eq!(service.position_ns(), DURATION_NS);
        // The backend says the scenario is over. A console inferring it from
        // the position would be computing scientific time.
        assert_eq!(service.run_state(), ClockRunState::Paused);
    }

    #[test]
    fn a_snapshot_plus_its_deltas_equals_a_fresh_final_snapshot() {
        let mut streamed = service();
        let mut reducer = ClientReducer::new(limits());
        // Connect first, then follow: the ordering a real client sees.
        reducer
            .apply_snapshot(&streamed.snapshot())
            .expect("coherent");
        let mut at = 0_u64;
        while at < DURATION_NS {
            at += 1_000_000_000;
            if let Some(delta) = streamed.advance_to(at).expect("advanced") {
                reducer.apply_delta(&delta).expect("ordered");
            }
        }

        // A second service run straight to the end, snapshotted once. The two
        // must agree: that equivalence is what makes catching up by delta
        // interchangeable with resnapshotting.
        let mut whole = service();
        whole.advance_to(DURATION_NS).expect("advanced");
        let final_snapshot = whole.snapshot();

        assert_eq!(reducer.applied_sequence(), final_snapshot.sequence);
        let mut followed = reducer.products();
        followed.sort_by(|left, right| left.product_id.cmp(&right.product_id));
        let mut direct: Vec<_> = final_snapshot.products.iter().collect();
        direct.sort_by(|left, right| left.product_id.cmp(&right.product_id));
        assert_eq!(followed.len(), direct.len());
        for (left, right) in followed.iter().zip(direct) {
            assert_eq!(*left, right);
        }
    }

    #[test]
    fn a_backwards_seek_re_establishes_state_without_unmaking_history() {
        let mut service = service();
        service.advance_to(DURATION_NS).expect("advanced");
        let at_end = service.sequence();
        let products_at_end = service.store().products().len();

        service
            .handle(&command(
                "c.rewind",
                CommandType::Seek,
                CommandArguments {
                    seek_position_ns: Some(0),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");

        assert_eq!(service.position_ns(), 0);
        // The journal did not go backwards, and the products already held were
        // not republished: the store's idempotency absorbs the re-establish.
        assert_eq!(service.sequence(), at_end);
        assert_eq!(service.store().products().len(), products_at_end);
    }
}
