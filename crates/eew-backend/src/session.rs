//! Serving one client over one byte stream.
//!
//! Generic over the stream, so the interesting behaviour — version
//! negotiation, what a client is sent first, what happens to a command that
//! names the wrong backend — is tested over an in-memory pipe rather than
//! against a platform IPC endpoint. The endpoint is chosen in the application;
//! nothing here knows whether it is a named pipe or a socket.
//!
//! The initial hello and every write are time-bounded, so a client that opens a
//! connection without speaking or stops reading cannot monopolize this
//! single-client daemon indefinitely. An established paused console may stay
//! idle; only framing work is bounded.

use eew_core::{Clock, SystemClock};
use eew_protocol::signed::{
    DevelopmentSigner, SignedSender, SignedSessionRequest, signed_frame_limit,
};
use eew_protocol::{
    CLIENT_HELLO_SCHEMA, ClientHello, Command, Delta, ErrorCategory, HelloDirection,
    LogicalMessage, PROTOCOL_ERROR_SCHEMA, PROTOCOL_VERSION, ProtocolErrorMessage, Recoverability,
    SERVER_HELLO_SCHEMA, ServerHello, Snapshot, TypedError,
};
use tokio::io::{AsyncRead, AsyncWrite};

mod owned;
pub use owned::serve_owned;

/// Deadline for the initial local hello.
pub const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
pub const LIFECYCLE_TICK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

use crate::{
    BackendError, frame::FrameError, identity, read_frame, service::BackendService, write_frame,
};

/// Why a session could not continue.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("backend execution owner unavailable")]
    ExecutionUnavailable,
    #[error("client output exceeded its bounded backlog; reconnect for a fresh snapshot")]
    OutputLagged,
    #[error("backend execution: {reason}")]
    Execution { reason: String },
    #[error("the client offered no protocol version this backend speaks")]
    NoCommonProtocolVersion,
    #[error("signed local transport: {0}")]
    Signed(#[from] eew_protocol::signed::SignedError),
    #[error("signed transport host clock: {reason}")]
    SigningClock { reason: String },
    #[error("the client sent {observed} where a client hello was required")]
    UnexpectedMessage { observed: &'static str },
    #[error("framing: {0}")]
    Frame(#[from] FrameError),
    #[error("backend: {0}")]
    Backend(#[from] BackendError),
    #[error("message: {0}")]
    Message(#[from] eew_protocol::MessageError),
    #[error("the local client timed out while {operation}")]
    Timeout { operation: &'static str },
    #[error("replay reconstruction: {0}")]
    Reconstruction(#[from] crate::reconstruction::ReconstructionError),
}

/// What the session did with one client message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Served {
    /// A command was handled and answered.
    Command,
    /// The client asked to be resent a coherent snapshot.
    Resnapshot,
    /// The client asked to disconnect, or the stream ended.
    Finished,
}

/// One client connection.
pub struct ClientSession<S> {
    stream: S,
    maximum_frame_bytes: u32,
    client_instance_id: eew_protocol::OpaqueId,
    signing: Option<SignedSender>,
}

impl<S> ClientSession<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Exchanges hellos and sends the first coherent snapshot.
    ///
    /// The client is sent a snapshot before anything else it could act on. A
    /// client that received deltas first would have nothing to apply them to,
    /// and the only honest thing it could do with them is throw them away.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] when the stream fails or the client speaks no
    /// version this backend does. A refused client is told why before the
    /// stream closes.
    pub async fn handshake(stream: S, service: &mut BackendService) -> Result<Self, SessionError> {
        Self::handshake_with_signer(stream, service, None).await
    }

    /// Explicit development signing mode; it never negotiates an unsigned fallback.
    pub async fn handshake_with_signer(
        mut stream: S,
        service: &mut BackendService,
        signer: Option<DevelopmentSigner>,
    ) -> Result<Self, SessionError> {
        // Bounded by the default before negotiation: the size a client is
        // allowed to send cannot itself be set by an unbounded client message.
        let incoming: serde_json::Value = {
            let reading = tokio::time::timeout(
                HANDSHAKE_TIMEOUT,
                read_frame(&mut stream, crate::DEFAULT_MAX_FRAME_BYTES),
            );
            tokio::pin!(reading);
            loop {
                tokio::select! {
                    result = &mut reading => break result.map_err(|_| SessionError::Timeout {
                        operation: "waiting for the client hello",
                    })??,
                    () = tokio::time::sleep(LIFECYCLE_TICK_INTERVAL), if service.execution_tick_needed() => {
                        service.drive_execution()?;
                    }
                }
            }
        };
        let mut signing = None;
        let hello = if let Some(signer) = signer {
            let request: SignedSessionRequest =
                serde_json::from_value(incoming).map_err(|e| FrameError::NotJson {
                    reason: e.to_string(),
                })?;
            request.validate()?;
            if request.recorded_policy_start.is_some() {
                return Err(eew_protocol::signed::SignedError::UnsupportedMessage.into());
            }
            signing = Some(signer.session(request.session_nonce));
            Box::new(request.hello)
        } else {
            let hello: LogicalMessage =
                serde_json::from_value(incoming).map_err(|e| FrameError::NotJson {
                    reason: e.to_string(),
                })?;
            let LogicalMessage::ClientHello(hello) = hello else {
                return Err(SessionError::UnexpectedMessage {
                    observed: message_label(&hello),
                });
            };
            hello
        };
        hello.validate()?;
        if !hello
            .supported_protocol_versions
            .iter()
            .any(|version| version == PROTOCOL_VERSION)
        {
            // Told, then closed. A client that is simply dropped cannot tell an
            // incompatible backend from a crashed one.
            let refusal = protocol_error(
                service,
                ErrorCategory::UnsupportedProtocol,
                "this backend speaks no version the client offered",
                Recoverability::Fatal,
            )?;
            // Best effort. If the refusal cannot be delivered the client is
            // being dropped anyway, and failing here would replace a clear
            // "unsupported protocol" with an obscure write error.
            if let Err(error) = write_bounded(
                &mut stream,
                &LogicalMessage::ProtocolError(Box::new(refusal)),
                crate::DEFAULT_MAX_FRAME_BYTES,
                &mut signing,
            )
            .await
            {
                drop(error);
            }
            return Err(SessionError::NoCommonProtocolVersion);
        }

        // The client's own maximum bounds what it is sent, never raised above
        // this backend's, so neither side can be made to handle more than it
        // agreed to.
        let negotiated = u32::try_from(hello.maximum_message_bytes)
            .unwrap_or(crate::DEFAULT_MAX_FRAME_BYTES)
            .min(crate::DEFAULT_MAX_FRAME_BYTES);

        let server_hello = ServerHello {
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
        write_bounded(
            &mut stream,
            &LogicalMessage::ServerHello(Box::new(server_hello)),
            negotiated,
            &mut signing,
        )
        .await?;

        let mut session = Self {
            stream,
            maximum_frame_bytes: negotiated,
            client_instance_id: hello.client_instance_id,
            signing,
        };
        session.send_snapshot(service).await?;
        Ok(session)
    }

    /// Which client this session belongs to.
    #[must_use]
    pub const fn client_instance_id(&self) -> &eew_protocol::OpaqueId {
        &self.client_instance_id
    }

    /// The frame size both ends agreed to.
    #[must_use]
    pub const fn maximum_frame_bytes(&self) -> u32 {
        self.maximum_frame_bytes
    }

    /// Sends a coherent snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] when the stream fails.
    pub async fn send_snapshot(
        &mut self,
        service: &mut BackendService,
    ) -> Result<(), SessionError> {
        // Adopt any receipt already available before taking the reconnect cut.
        service.drive_execution()?;
        let snapshot = service
            .take_execution_snapshot()
            .unwrap_or_else(|| service.snapshot());
        self.send_snapshot_message(service, &snapshot).await
    }

    async fn send_snapshot_message(
        &mut self,
        service: &mut BackendService,
        snapshot: &Snapshot,
    ) -> Result<(), SessionError> {
        self.persist_or_refuse(service).await?;
        let mut published = snapshot.clone();
        published.validate_publication_draft(service.capabilities().limits)?;
        published.backend_publication = Some(service.begin_state_message_publication()?);
        published.validate(service.capabilities().limits)?;
        write_bounded(
            &mut self.stream,
            &LogicalMessage::Snapshot(Box::new(published)),
            self.maximum_frame_bytes,
            &mut self.signing,
        )
        .await?;
        Ok(())
    }

    /// Pushes one delta to the client.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] when the stream fails.
    pub async fn send_delta(
        &mut self,
        service: &mut BackendService,
        delta: &Delta,
    ) -> Result<(), SessionError> {
        send_delta_to(
            &mut self.stream,
            self.maximum_frame_bytes,
            service,
            delta,
            &mut self.signing,
        )
        .await
    }

    /// Reads one client message and answers it.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] when the stream fails in a way the session
    /// cannot continue through. A malformed but well-framed message is
    /// answered with a typed error and the session carries on, because the
    /// framing is still trustworthy and dropping the connection would lose
    /// state the client would then have to rebuild.
    pub async fn serve_next(
        &mut self,
        service: &mut BackendService,
    ) -> Result<Served, SessionError> {
        // Ready commands must not repeatedly cancel the idle tick and starve
        // owner adoption or expiry processing.
        let deltas = service.drive_execution()?;
        send_execution_to(
            &mut self.stream,
            self.maximum_frame_bytes,
            service,
            deltas,
            &mut self.signing,
        )
        .await?;
        let received = {
            let (mut reader, mut writer) = tokio::io::split(&mut self.stream);
            let reading = read_frame(&mut reader, self.maximum_frame_bytes);
            tokio::pin!(reading);
            loop {
                tokio::select! {
                    result = &mut reading => break result,
                    () = tokio::time::sleep(LIFECYCLE_TICK_INTERVAL), if service.execution_tick_needed() => {
                        let deltas = service.drive_execution()?;
                        send_execution_to(&mut writer, self.maximum_frame_bytes, service, deltas, &mut self.signing).await?;
                    }
                }
            }
        };
        let message: LogicalMessage = match received {
            Ok(message) => message,
            Err(FrameError::Closed) => return Ok(Served::Finished),
            Err(error) if error.stream_is_resumable() => {
                let typed = protocol_error(
                    service,
                    ErrorCategory::MalformedMessage,
                    "the message could not be decoded",
                    Recoverability::RetrySameConnection,
                )?;
                write_bounded(
                    &mut self.stream,
                    &LogicalMessage::ProtocolError(Box::new(typed)),
                    self.maximum_frame_bytes,
                    &mut self.signing,
                )
                .await?;
                return Ok(Served::Command);
            }
            Err(error) => return Err(SessionError::Frame(error)),
        };

        let LogicalMessage::Command(command) = message else {
            // Only commands travel client to server after the handshake. A
            // client sending a snapshot is confused about which end it is.
            let typed = protocol_error(
                service,
                ErrorCategory::MalformedMessage,
                "only commands may be sent to the backend",
                Recoverability::RetrySameConnection,
            )?;
            write_bounded(
                &mut self.stream,
                &LogicalMessage::ProtocolError(Box::new(typed)),
                self.maximum_frame_bytes,
                &mut self.signing,
            )
            .await?;
            return Ok(Served::Command);
        };

        self.answer(service, &command).await
    }

    async fn answer(
        &mut self,
        service: &mut BackendService,
        command: &Command,
    ) -> Result<Served, SessionError> {
        if let Err(reason) = command.validate(service.capabilities().limits) {
            let typed = protocol_error(
                service,
                ErrorCategory::MalformedMessage,
                &reason.to_string(),
                Recoverability::RetrySameConnection,
            )?;
            write_bounded(
                &mut self.stream,
                &LogicalMessage::ProtocolError(Box::new(typed)),
                self.maximum_frame_bytes,
                &mut self.signing,
            )
            .await?;
            return Ok(Served::Command);
        }
        if command.client_instance_id != self.client_instance_id {
            let typed = protocol_error(
                service,
                ErrorCategory::MalformedMessage,
                "the command client identity differs from the handshake",
                Recoverability::Fatal,
            )?;
            write_bounded(
                &mut self.stream,
                &LogicalMessage::ProtocolError(Box::new(typed)),
                self.maximum_frame_bytes,
                &mut self.signing,
            )
            .await?;
            return Ok(Served::Finished);
        }
        let disconnecting = command.command_type == eew_protocol::CommandType::Disconnect;
        let resnapshotting = command.command_type == eew_protocol::CommandType::RequestResnapshot;

        let outcome = service.handle(command)?;
        self.persist_or_refuse(service).await?;
        // The delta goes first. A client that saw "completed" and a sequence it
        // had not reached yet would have to hold the result until the delta
        // arrived, and that is state it should not have to keep.
        if let Some(delta) = &outcome.delta {
            self.send_delta(service, delta).await?;
        }
        if let Some(snapshot) = &outcome.snapshot {
            self.send_snapshot_message(service, snapshot).await?;
        }
        write_bounded(
            &mut self.stream,
            &LogicalMessage::CommandResult(Box::new(outcome.result)),
            self.maximum_frame_bytes,
            &mut self.signing,
        )
        .await?;

        if resnapshotting {
            self.send_snapshot(service).await?;
            return Ok(Served::Resnapshot);
        }
        if disconnecting {
            return Ok(Served::Finished);
        }
        Ok(Served::Command)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> ClientSession<S> {
    async fn persist_or_refuse(
        &mut self,
        service: &mut BackendService,
    ) -> Result<(), SessionError> {
        if let Err(error) = persist_reconstruction(service).await {
            let refusal = protocol_error(
                service,
                ErrorCategory::StorageFailure,
                "private replay checkpoint could not be acknowledged; state publication paused",
                Recoverability::Fatal,
            )?;
            if let Err(refusal_error) = write_bounded(
                &mut self.stream,
                &LogicalMessage::ProtocolError(Box::new(refusal)),
                self.maximum_frame_bytes,
                &mut self.signing,
            )
            .await
            {
                drop(refusal_error);
            }
            return Err(error);
        }
        Ok(())
    }
}

async fn persist_reconstruction(service: &mut BackendService) -> Result<(), SessionError> {
    let Some(file) = service.reconstruction_file() else {
        return Ok(());
    };
    let Some(checkpoint) = service.reconstruction_checkpoint()? else {
        return Ok(());
    };
    let job = file.start(&checkpoint)?;
    match tokio::time::timeout(WRITE_TIMEOUT, job).await {
        Ok(Ok(result)) => result.map_err(Into::into),
        Ok(Err(_)) => {
            file.latch();
            Err(crate::reconstruction::ReconstructionError::WriterUnavailable.into())
        }
        Err(_) => {
            file.latch();
            Err(crate::reconstruction::ReconstructionError::Timeout.into())
        }
    }
}

async fn send_execution_to<S: AsyncWrite + Unpin>(
    writer: &mut S,
    maximum_frame_bytes: u32,
    service: &mut BackendService,
    deltas: Vec<Delta>,
    signing: &mut Option<SignedSender>,
) -> Result<(), SessionError> {
    if let Some(mut snapshot) = service.take_execution_snapshot() {
        persist_reconstruction(service).await?;
        snapshot.validate_publication_draft(service.capabilities().limits)?;
        snapshot.backend_publication = Some(service.begin_state_message_publication()?);
        snapshot.validate(service.capabilities().limits)?;
        write_bounded(
            writer,
            &LogicalMessage::Snapshot(Box::new(snapshot)),
            maximum_frame_bytes,
            signing,
        )
        .await?;
    } else {
        for delta in deltas {
            send_delta_to(writer, maximum_frame_bytes, service, &delta, signing).await?;
        }
    }
    Ok(())
}

async fn send_delta_to<S: AsyncWrite + Unpin>(
    writer: &mut S,
    maximum_frame_bytes: u32,
    service: &mut BackendService,
    delta: &Delta,
    signing: &mut Option<SignedSender>,
) -> Result<(), SessionError> {
    persist_reconstruction(service).await?;
    let mut published = delta.clone();
    published.validate_publication_draft(service.capabilities().limits)?;
    published.backend_publication = Some(service.begin_state_message_publication()?);
    published.validate(service.capabilities().limits)?;
    write_bounded(
        writer,
        &LogicalMessage::Delta(Box::new(published)),
        maximum_frame_bytes,
        signing,
    )
    .await
}

async fn write_bounded<S>(
    stream: &mut S,
    message: &LogicalMessage,
    maximum_frame_bytes: u32,
    signing: &mut Option<SignedSender>,
) -> Result<(), SessionError>
where
    S: AsyncWrite + Unpin,
{
    let writing = async {
        if let Some(signer) = signing {
            // This is host freshness, separate from every replay/data clock.
            let issued = SystemClock::new()
                .now()
                .map_err(|e| SessionError::SigningClock {
                    reason: e.to_string(),
                })?;
            let signed = signer.sign(
                message,
                eew_protocol::ProtocolTimestamp::from_utc(issued.utc.utc()),
                maximum_frame_bytes,
            )?;
            write_frame(stream, &signed, signed_frame_limit(maximum_frame_bytes)?).await?;
        } else {
            write_frame(stream, message, maximum_frame_bytes).await?;
        }
        Ok::<(), SessionError>(())
    };
    tokio::time::timeout(WRITE_TIMEOUT, writing)
        .await
        .map_err(|_| SessionError::Timeout {
            operation: "writing a frame",
        })??;
    Ok(())
}

pub(crate) fn protocol_error(
    service: &mut BackendService,
    category: ErrorCategory,
    message: &str,
    recoverability: Recoverability,
) -> Result<ProtocolErrorMessage, BackendError> {
    Ok(ProtocolErrorMessage {
        schema_version: PROTOCOL_ERROR_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: identity("message.protocol-error")?,
        generated_utc: service.clock().observed_at_utc,
        service_instance_id: Some(service.service_instance_id().clone()),
        stream_epoch: Some(service.stream_epoch().clone()),
        expected_sequence: None,
        error: TypedError {
            category,
            message: message.to_owned(),
            recoverability,
            details: None,
        },
    })
}

const fn message_label(message: &LogicalMessage) -> &'static str {
    match message {
        LogicalMessage::ClientHello(_) => "a client hello",
        LogicalMessage::ServerHello(_) => "a server hello",
        LogicalMessage::Snapshot(_) => "a snapshot",
        LogicalMessage::Delta(_) => "a delta",
        LogicalMessage::Command(_) => "a command",
        LogicalMessage::CommandResult(_) => "a command result",
        LogicalMessage::ProtocolError(_) => "a protocol error",
    }
}

/// A client hello this backend will accept, for clients and for tests.
///
/// # Errors
///
/// Returns [`BackendError`] when an identifier is not usable.
pub fn client_hello(
    client_instance_id: &str,
    build: eew_protocol::BuildIdentity,
    generated_utc: eew_protocol::ProtocolTimestamp,
    maximum_message_bytes: u64,
) -> Result<ClientHello, BackendError> {
    Ok(ClientHello {
        schema_version: CLIENT_HELLO_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        direction: HelloDirection::ClientToServer,
        message_id: identity("message.client-hello")?,
        client_instance_id: identity(client_instance_id)?,
        generated_utc,
        build,
        supported_protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
        supported_product_schema_versions: vec![
            eew_products::jma_bulletin::SCHEMA.to_owned(),
            "eew.product.service-health/1".to_owned(),
            "eew.product.station-observation/1".to_owned(),
            "eew.product.source-revision/1".to_owned(),
            eew_products::source_v2::SourceRevisionV2::SCHEMA.to_owned(),
            "eew.product.event-hypothesis/1".to_owned(),
            "eew.product.arrival-field/1".to_owned(),
            "eew.product.ground-motion-grid/1".to_owned(),
            crate::historical::HISTORICAL_SESSION_SCHEMA.to_owned(),
            crate::waveform::WAVEFORM_VIEWPORT_SCHEMA.to_owned(),
            crate::diagnostics::DIAGNOSTIC_BUNDLE_SCHEMA.to_owned(),
            crate::lifecycle::LIFECYCLE_VIEW_SCHEMA.to_owned(),
            crate::live_station::view::SCHEMA.to_owned(),
            crate::live_station::view::MOTION_SCHEMA.to_owned(),
            crate::live_station::view::NOWCAST_SCHEMA.to_owned(),
            crate::live_station::view::SOURCE_SCHEMA.to_owned(),
            crate::live_station::monitor::SCHEMA.to_owned(),
            crate::live_station::count_window::SCHEMA.to_owned(),
            crate::live_station::count_window::DETAILS_SCHEMA.to_owned(),
            crate::live_station::count_window::INTAKE_SCHEMA.to_owned(),
            eew_products::source_v2::SourceRevisionV2::LIVE_SCHEMA.to_owned(),
            eew_products::site_arrival::SCHEMA.to_owned(),
            eew_products::direct_motion::LIVE_SCHEMA.to_owned(),
            crate::FEED_HEALTH_SCHEMA.to_owned(),
            eew_products::detection::DETECTION_CANDIDATE_SCHEMA.to_owned(),
            eew_products::phase_pick::PHASE_PICK_SCHEMA.to_owned(),
            eew_products::ground_motion_v2::STATION_MOTION_SCHEMA.to_owned(),
        ],
        maximum_message_bytes,
    })
}
