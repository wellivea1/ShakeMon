//! The logical messages that cross the local backend/console boundary.
//!
//! Language-neutral and versioned even though both ends are Rust today. The
//! reason is written into `AGENTS.md`: if the compatibility contract is the
//! Rust object layout then any refactor is a protocol change, and a diagnostic
//! tool written in anything else can never read the stream.

use serde::{Deserialize, Serialize};

use crate::{
    envelope::{Operation, ProductEnvelope, ProductKind},
    hash::Sha256Hex,
    identity::{OpaqueId, Sequence},
    site::{DeleteMonitoredSite, MonitoredSiteDraft, ReplaceMonitoredSite},
    time::{ClockState, ProtocolTimestamp, Rate},
    transit::{BackendPublication, BackendPublicationError},
};

/// Frozen prior protocol identity retained for strict version-1 readers.
pub const PROTOCOL_VERSION_V1: &str = "eew.local-client.protocol/1";
/// Frozen prior protocol identity retained for strict version-2 readers.
pub const PROTOCOL_VERSION_V2: &str = "eew.local-client.protocol/2";
/// The protocol version current backend and console sessions speak.
pub const PROTOCOL_VERSION: &str = "eew.local-client.protocol/3";

pub const CLIENT_HELLO_SCHEMA_V1: &str = "eew.local-client.client-hello/1";
pub const SERVER_HELLO_SCHEMA_V1: &str = "eew.local-client.server-hello/1";
pub const SNAPSHOT_SCHEMA_V1: &str = "eew.local-client.snapshot/1";
pub const DELTA_SCHEMA_V1: &str = "eew.local-client.delta/1";
pub const COMMAND_SCHEMA_V1: &str = "eew.local-client.command/1";
pub const COMMAND_RESULT_SCHEMA_V1: &str = "eew.local-client.command-result/1";
pub const PROTOCOL_ERROR_SCHEMA_V1: &str = "eew.local-client.protocol-error/1";

pub const CLIENT_HELLO_SCHEMA_V2: &str = "eew.local-client.client-hello/2";
pub const SERVER_HELLO_SCHEMA_V2: &str = "eew.local-client.server-hello/2";
pub const SNAPSHOT_SCHEMA_V2: &str = "eew.local-client.snapshot/2";
pub const DELTA_SCHEMA_V2: &str = "eew.local-client.delta/2";
pub const COMMAND_SCHEMA_V2: &str = "eew.local-client.command/2";
pub const COMMAND_RESULT_SCHEMA_V2: &str = "eew.local-client.command-result/2";
pub const PROTOCOL_ERROR_SCHEMA_V2: &str = "eew.local-client.protocol-error/2";

pub const CLIENT_HELLO_SCHEMA: &str = "eew.local-client.client-hello/3";
pub const SERVER_HELLO_SCHEMA: &str = "eew.local-client.server-hello/3";
pub const SNAPSHOT_SCHEMA: &str = "eew.local-client.snapshot/3";
pub const DELTA_SCHEMA: &str = "eew.local-client.delta/3";
pub const COMMAND_SCHEMA: &str = "eew.local-client.command/3";
pub const COMMAND_RESULT_SCHEMA: &str = "eew.local-client.command-result/3";
pub const PROTOCOL_ERROR_SCHEMA: &str = "eew.local-client.protocol-error/3";

/// What the backend is doing with time.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendMode {
    OfflineDemo,
    ArchiveReplay,
    LiveShadow,
}

/// Bounds the backend states it will not exceed, so a client can size itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub maximum_message_bytes: u64,
    pub maximum_snapshot_products: u32,
    pub maximum_delta_changes: u32,
    pub maximum_waveform_viewport_samples: u32,
    pub journal_capacity: u32,
    /// Private sites retained by the authoritative backend. Absent in frozen
    /// version-1 messages and decoded as zero by the compatibility reader.
    #[serde(default)]
    pub maximum_monitored_sites: u32,
}

impl Limits {
    fn validate_for_protocol(&self, protocol_version: &str) -> Result<(), MessageError> {
        for (field, observed) in [
            ("maximum_message_bytes", self.maximum_message_bytes),
            (
                "maximum_snapshot_products",
                u64::from(self.maximum_snapshot_products),
            ),
            (
                "maximum_delta_changes",
                u64::from(self.maximum_delta_changes),
            ),
            (
                "maximum_waveform_viewport_samples",
                u64::from(self.maximum_waveform_viewport_samples),
            ),
            ("journal_capacity", u64::from(self.journal_capacity)),
        ] {
            if observed == 0 {
                return Err(MessageError::InvalidLimit { field, observed });
            }
        }
        if matches!(protocol_version, PROTOCOL_VERSION | PROTOCOL_VERSION_V2)
            && !(1..=crate::site::MAX_PROTOCOL_MONITORED_SITES)
                .contains(&self.maximum_monitored_sites)
        {
            return Err(MessageError::InvalidLimit {
                field: "maximum_monitored_sites",
                observed: u64::from(self.maximum_monitored_sites),
            });
        }
        Ok(())
    }
}

/// What each side can do, exchanged before anything else.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub protocol_versions: Vec<String>,
    pub product_schema_versions: Vec<String>,
    pub commands: Vec<CommandType>,
    pub modes: Vec<BackendMode>,
    pub limits: Limits,
}

/// What the client can do, offered before anything else.
///
/// Deliberately not the same shape as the server's reply. The client offers a
/// set it supports; the server answers with one selection and the bounds it
/// will hold to. Collapsing both into one message would mean either side could
/// send fields that are meaningless coming from it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientHello {
    pub schema_version: String,
    pub protocol_version: String,
    pub direction: HelloDirection,
    pub message_id: OpaqueId,
    pub client_instance_id: OpaqueId,
    pub generated_utc: ProtocolTimestamp,
    pub build: crate::envelope::BuildIdentity,
    pub supported_protocol_versions: Vec<String>,
    pub supported_product_schema_versions: Vec<String>,
    /// The largest message this client will accept.
    pub maximum_message_bytes: u64,
}

/// Which way a hello is travelling.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelloDirection {
    ClientToServer,
    ServerToClient,
}

/// The backend's selection, identity, and bounds.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerHello {
    pub schema_version: String,
    pub protocol_version: String,
    pub direction: HelloDirection,
    pub message_id: OpaqueId,
    pub generated_utc: ProtocolTimestamp,
    pub service_instance_id: OpaqueId,
    pub stream_epoch: OpaqueId,
    pub mode: BackendMode,
    pub build: crate::envelope::BuildIdentity,
    pub selected_protocol_version: String,
    pub capabilities: Capabilities,
    /// Whether the client must take a snapshot before it may show anything.
    ///
    /// Always true on a fresh connection. It is stated rather than assumed so
    /// that a future resumable session can say otherwise without a client
    /// having hard-coded the assumption.
    pub resnapshot_required: bool,
}

impl ClientHello {
    /// Checks that the offer names this protocol.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] when the schema or direction is wrong.
    pub fn validate(&self) -> Result<(), MessageError> {
        validate_schema_pair(
            "client hello",
            &self.protocol_version,
            &self.schema_version,
            CLIENT_HELLO_SCHEMA,
            CLIENT_HELLO_SCHEMA_V2,
            CLIENT_HELLO_SCHEMA_V1,
        )?;
        if self.direction != HelloDirection::ClientToServer {
            return Err(MessageError::WrongHelloDirection {
                observed: self.direction,
            });
        }
        if self.maximum_message_bytes < 1_024 {
            return Err(MessageError::InvalidLimit {
                field: "maximum_message_bytes",
                observed: self.maximum_message_bytes,
            });
        }
        self.build.validate()?;
        Ok(())
    }

    /// Whether this client and `server` share a protocol version.
    #[must_use]
    pub fn selects(&self, server: &ServerHello) -> bool {
        self.supported_protocol_versions
            .contains(&server.selected_protocol_version)
    }
}

impl ServerHello {
    /// Checks that the reply names this protocol and selects a version it offers.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] when the schema, direction, or selection is wrong.
    pub fn validate(&self) -> Result<(), MessageError> {
        validate_schema_pair(
            "server hello",
            &self.protocol_version,
            &self.schema_version,
            SERVER_HELLO_SCHEMA,
            SERVER_HELLO_SCHEMA_V2,
            SERVER_HELLO_SCHEMA_V1,
        )?;
        self.capabilities
            .limits
            .validate_for_protocol(&self.protocol_version)?;
        if self.direction != HelloDirection::ServerToClient {
            return Err(MessageError::WrongHelloDirection {
                observed: self.direction,
            });
        }
        self.build.validate()?;
        // A server that selects a version it did not advertise has told the
        // client two different things about itself.
        if !self
            .capabilities
            .protocol_versions
            .contains(&self.selected_protocol_version)
        {
            return Err(MessageError::UnsupportedProtocol {
                observed: self.selected_protocol_version.clone(),
            });
        }
        Ok(())
    }
}

/// A coherent projection of every current product at one journal sequence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub schema_version: String,
    pub protocol_version: String,
    pub message_id: OpaqueId,
    pub generated_utc: ProtocolTimestamp,
    /// Per-publication writer boundary. Required only on a version-3 wire
    /// message; backend drafts carry `None` until the session admits them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_publication: Option<BackendPublication>,
    pub service_instance_id: OpaqueId,
    pub stream_epoch: OpaqueId,
    pub mode: BackendMode,
    /// The sequence this snapshot is coherent at; deltas continue from here.
    pub sequence: Sequence,
    /// The oldest sequence still in the journal, so a client can tell whether
    /// catching up is possible or a resnapshot is required.
    pub earliest_journal_sequence_available: Sequence,
    pub clock: ClockState,
    pub capabilities: Capabilities,
    pub products: Vec<ProductEnvelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualification: Option<String>,
}

/// One product mutation inside a delta.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub operation: Operation,
    pub product: ProductEnvelope,
}

/// An ordered batch of mutations, applied atomically.
///
/// A batch with no changes is a clock-only update. It keeps `sequence` equal
/// to `previous_sequence`; clock motion is authoritative state, but it is not a
/// product mutation and must not consume journal retention at display rate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delta {
    pub schema_version: String,
    pub protocol_version: String,
    pub message_id: OpaqueId,
    pub generated_utc: ProtocolTimestamp,
    /// Per-publication writer boundary. Required only on a version-3 wire
    /// message; backend drafts carry `None` until the session admits them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_publication: Option<BackendPublication>,
    pub service_instance_id: OpaqueId,
    pub stream_epoch: OpaqueId,
    /// The sequence a client must already have applied.
    pub previous_sequence: Sequence,
    pub sequence: Sequence,
    pub clock: ClockState,
    /// Whether intermediate revisions were collapsed into this batch.
    pub coalesced: bool,
    /// The sequence coalescing started from; required when `coalesced`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coalesced_from_sequence: Option<Sequence>,
    pub changes: Vec<Change>,
}

/// What a client may ask the backend to do.
///
/// Every one of these controls replay, private backend configuration,
/// presentation, or diagnostics. None authors a scientific product, and that
/// is the boundary: a console that could mint a source revision would be a
/// second producer with no lineage.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandType {
    LoadBundledScenario,
    OpenVerifiedReplay,
    Play,
    Pause,
    Step,
    Seek,
    Reset,
    SetRate,
    RequestWaveformViewport,
    CreateMonitoredSite,
    ReplaceMonitoredSite,
    DeleteMonitoredSite,
    SelectSite,
    ExportDiagnostics,
    RequestCatchUp,
    RequestResnapshot,
    Disconnect,
}

/// One client request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub schema_version: String,
    pub protocol_version: String,
    pub message_id: OpaqueId,
    /// Stable across retries, so the backend can deduplicate.
    pub command_id: OpaqueId,
    pub generated_utc: ProtocolTimestamp,
    pub client_instance_id: OpaqueId,
    /// The backend the client believes it is talking to.
    pub expected_service_instance_id: OpaqueId,
    pub expected_stream_epoch: OpaqueId,
    pub command_type: CommandType,
    pub arguments: CommandArguments,
}

/// The arguments a command carries, by command.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandArguments {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario_id: Option<OpaqueId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descriptor_path: Option<String>,
    /// Require the verified descriptor bytes to match this digest before opening a replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_descriptor_sha256: Option<Sha256Hex>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seek_position_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_duration_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<Rate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<WaveformViewportRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_monitored_site: Option<MonitoredSiteDraft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_monitored_site: Option<ReplaceMonitoredSite>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_monitored_site: Option<DeleteMonitoredSite>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_id: Option<OpaqueId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_sequence: Option<Sequence>,
}

/// Which waveform a client wants, and how much of it it can draw.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaveformViewportRequest {
    pub request_id: OpaqueId,
    pub canonical_source: String,
    pub representation: WaveformRepresentation,
    pub start_utc: ProtocolTimestamp,
    pub end_utc: ProtocolTimestamp,
    /// The client's drawing width, which bounds what it is sent.
    pub maximum_points: u32,
    /// A display-only filter applied before reduction. Absent for the values
    /// as represented; earlier requests carry no such field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_filter: Option<WaveformDisplayFilter>,
}

/// A registered display-only waveform filter. It changes what a client draws,
/// never a detector, motion, decision or journal input.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WaveformDisplayFilter {
    /// Causal 2–5 Hz Butterworth band-pass, restarted at every gap.
    #[serde(rename = "band_pass_2_to_5_hz")]
    BandPass2To5Hz,
    /// The same band-pass, drawn as the ratio of a 0.5 s to a 200 s average
    /// of its magnitude.
    #[serde(rename = "short_long_ratio_2_to_5_hz")]
    ShortLongRatio2To5Hz,
}

/// Which stage of processing a waveform viewport is drawn from.
///
/// The client picks from what the backend says exists. It never asks for a
/// representation and receives a different one: substituting raw counts for
/// corrected motion would be a silent unit change.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaveformRepresentation {
    /// Digitiser counts exactly as admitted.
    RawCounts,
    /// Counts scaled by the reported sensitivity.
    PhysicalScaled,
    /// Response-corrected motion, where the scientific gate allows it.
    ResponseCorrected,
}

/// How a command ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandStatus {
    Accepted,
    Rejected,
    Completed,
    Failed,
    /// A later command of the same kind replaced this one before it ran.
    ///
    /// Seek and resize produce storms of commands, and a client that cannot be
    /// told its request was overtaken has to guess between "still working" and
    /// "silently dropped".
    Superseded,
}

/// The backend's answer to one command.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandResult {
    pub schema_version: String,
    pub protocol_version: String,
    pub message_id: OpaqueId,
    pub generated_utc: ProtocolTimestamp,
    pub service_instance_id: OpaqueId,
    pub stream_epoch: OpaqueId,
    pub command_id: OpaqueId,
    pub status: CommandStatus,
    /// The journal sequence the command's effect appears at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resulting_sequence: Option<Sequence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<TypedError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<CommandArtifact>,
}

/// A bounded reference to something a command produced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandArtifact {
    pub kind: String,
    pub id: OpaqueId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<Sha256Hex>,
}

/// What went wrong, in a category a client can act on.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    MalformedMessage,
    MessageTooLarge,
    UnsupportedProtocol,
    UnsupportedSchema,
    SequenceGap,
    StreamEpochMismatch,
    ServiceInstanceMismatch,
    CommandRejected,
    InvalidState,
    NotFound,
    ResourceExhausted,
    StorageFailure,
    InternalFailure,
}

/// What the receiver should do about it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recoverability {
    RetrySameConnection,
    RequestResnapshot,
    Reconnect,
    Fatal,
}

/// One typed failure, with its recovery instruction attached.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypedError {
    pub category: ErrorCategory,
    pub message: String,
    pub recoverability: Recoverability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// A failure that is about the stream itself rather than one command.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolErrorMessage {
    pub schema_version: String,
    pub protocol_version: String,
    pub message_id: OpaqueId,
    pub generated_utc: ProtocolTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_instance_id: Option<OpaqueId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_epoch: Option<OpaqueId>,
    /// The sequence the sender needs, when the failure is a gap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sequence: Option<Sequence>,
    pub error: TypedError,
}

/// Any message on the wire.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "message_type", rename_all = "snake_case")]
pub enum LogicalMessage {
    ClientHello(Box<ClientHello>),
    ServerHello(Box<ServerHello>),
    Snapshot(Box<Snapshot>),
    Delta(Box<Delta>),
    Command(Box<Command>),
    CommandResult(Box<CommandResult>),
    ProtocolError(Box<ProtocolErrorMessage>),
}

/// Why a message was refused before it reached the store or the reducer.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum MessageError {
    #[error("protocol version {observed} is not supported")]
    UnsupportedProtocol { observed: String },
    #[error("{message} schema {observed} is not supported")]
    UnsupportedSchema {
        message: &'static str,
        observed: String,
    },
    #[error("a version-3 {message} is missing its backend publication boundary")]
    MissingBackendPublication { message: &'static str },
    #[error("a {message} for protocol {protocol_version} must not carry backend publication")]
    UnexpectedBackendPublication {
        message: &'static str,
        protocol_version: String,
    },
    #[error("a version-3 {message} publication draft was already stamped")]
    PublicationDraftAlreadyStamped { message: &'static str },
    #[error("only a version-3 {message} may enter publication-draft validation")]
    PublicationDraftWrongProtocol { message: &'static str },
    #[error("a coalesced delta must name the sequence it coalesced from")]
    CoalescedWithoutSource,
    #[error("a delta must not name a coalescing source when it did not coalesce")]
    UncoalescedWithSource,
    #[error("delta sequence {sequence} does not advance from {previous}")]
    SequenceNotAdvancing {
        previous: Sequence,
        sequence: Sequence,
    },
    #[error("a clock-only delta changed sequence from {previous} to {sequence}")]
    ClockOnlySequenceChanged {
        previous: Sequence,
        sequence: Sequence,
    },
    #[error("a {operation:?} change must leave the product {expected:?}, not {observed:?}")]
    OperationLifecycleMismatch {
        operation: Operation,
        expected: crate::envelope::Lifecycle,
        observed: crate::envelope::Lifecycle,
    },
    #[error("a {status:?} command result must carry a typed error")]
    ResultWithoutError { status: CommandStatus },
    #[error("a {status:?} command result must not carry an error")]
    ResultWithError { status: CommandStatus },
    #[error("a hello travelling {observed:?} is not the message it claims to be")]
    WrongHelloDirection { observed: HelloDirection },
    #[error("delta carries {observed} changes, over the {maximum} limit")]
    TooManyChanges { observed: usize, maximum: u32 },
    #[error("snapshot carries {observed} products, over the {maximum} limit")]
    TooManyProducts { observed: usize, maximum: u32 },
    #[error("snapshot repeats product identity {product_id}")]
    DuplicateProduct { product_id: OpaqueId },
    #[error("snapshot retention floor {earliest} is ahead of sequence {sequence}")]
    RetentionFloorAhead {
        earliest: Sequence,
        sequence: Sequence,
    },
    #[error("delta sequence span is {span}, but it carries {changes} changes")]
    DeltaSequenceSpan { span: u64, changes: usize },
    #[error("{command:?} carries arguments that do not belong to that command")]
    UnexpectedCommandArguments { command: CommandType },
    #[error("{command:?} is not available in protocol version {protocol_version}")]
    CommandUnavailableInProtocol {
        command: CommandType,
        protocol_version: String,
    },
    #[error("{command:?} is missing its required {argument} argument")]
    MissingCommandArgument {
        command: CommandType,
        argument: &'static str,
    },
    #[error("viewport range ends at or before it starts")]
    EmptyViewportRange,
    #[error("viewport requests {observed} points, outside 1..={maximum}")]
    InvalidViewportPoints { observed: u32, maximum: u32 },
    #[error("{field} limit {observed} is not usable")]
    InvalidLimit { field: &'static str, observed: u64 },
    #[error(
        "envelope schema {envelope_schema} is not compatible with protocol version {protocol_version}"
    )]
    EnvelopeProtocolMismatch {
        protocol_version: String,
        envelope_schema: String,
    },
    #[error("monitored site: {0}")]
    MonitoredSite(#[from] crate::site::SiteContractError),
    #[error("backend publication: {0}")]
    BackendPublication(#[from] BackendPublicationError),
    #[error("envelope: {0}")]
    Envelope(#[from] crate::envelope::EnvelopeError),
}

fn validate_schema_pair(
    message: &'static str,
    protocol_version: &str,
    schema_version: &str,
    current_schema: &str,
    version_2_schema: &str,
    version_1_schema: &str,
) -> Result<(), MessageError> {
    match protocol_version {
        PROTOCOL_VERSION if schema_version == current_schema => Ok(()),
        PROTOCOL_VERSION_V2 if schema_version == version_2_schema => Ok(()),
        PROTOCOL_VERSION_V1 if schema_version == version_1_schema => Ok(()),
        PROTOCOL_VERSION | PROTOCOL_VERSION_V2 | PROTOCOL_VERSION_V1 => {
            Err(MessageError::UnsupportedSchema {
                message,
                observed: schema_version.to_owned(),
            })
        }
        observed => Err(MessageError::UnsupportedProtocol {
            observed: observed.to_owned(),
        }),
    }
}

fn validate_envelope_protocol_pair(
    protocol_version: &str,
    envelope: &ProductEnvelope,
) -> Result<(), MessageError> {
    let expected = match protocol_version {
        PROTOCOL_VERSION | PROTOCOL_VERSION_V2 => crate::PRODUCT_ENVELOPE_SCHEMA,
        PROTOCOL_VERSION_V1 => crate::PRODUCT_ENVELOPE_SCHEMA_V1,
        observed => {
            return Err(MessageError::UnsupportedProtocol {
                observed: observed.to_owned(),
            });
        }
    };
    if envelope.schema_version != expected {
        return Err(MessageError::EnvelopeProtocolMismatch {
            protocol_version: protocol_version.to_owned(),
            envelope_schema: envelope.schema_version.clone(),
        });
    }
    Ok(())
}

fn validate_backend_publication(
    message: &'static str,
    protocol_version: &str,
    publication: Option<&BackendPublication>,
    draft: bool,
) -> Result<(), MessageError> {
    match (protocol_version, publication, draft) {
        (PROTOCOL_VERSION, Some(_), true) => {
            Err(MessageError::PublicationDraftAlreadyStamped { message })
        }
        (PROTOCOL_VERSION, None, true) => Ok(()),
        (PROTOCOL_VERSION, Some(publication), false) => publication.validate().map_err(Into::into),
        (PROTOCOL_VERSION, None, false) => Err(MessageError::MissingBackendPublication { message }),
        (PROTOCOL_VERSION_V1 | PROTOCOL_VERSION_V2, _, true) => {
            Err(MessageError::PublicationDraftWrongProtocol { message })
        }
        (PROTOCOL_VERSION_V1 | PROTOCOL_VERSION_V2, None, false) => Ok(()),
        (PROTOCOL_VERSION_V1 | PROTOCOL_VERSION_V2, Some(_), false) => {
            Err(MessageError::UnexpectedBackendPublication {
                message,
                protocol_version: protocol_version.to_owned(),
            })
        }
        // Schema validation reports unsupported protocols before this helper.
        _ => Ok(()),
    }
}

impl Delta {
    /// Checks everything a delta can be judged on without other messages.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] naming the invariant that failed.
    pub fn validate(&self, limits: Limits) -> Result<(), MessageError> {
        self.validate_with_publication_mode(limits, false)
    }

    /// Preflights a current backend draft before the session writer stamps it.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] when the draft is not a structurally valid
    /// version-3 delta or was already stamped.
    pub fn validate_publication_draft(&self, limits: Limits) -> Result<(), MessageError> {
        self.validate_with_publication_mode(limits, true)
    }

    fn validate_with_publication_mode(
        &self,
        limits: Limits,
        draft: bool,
    ) -> Result<(), MessageError> {
        validate_schema_pair(
            "delta",
            &self.protocol_version,
            &self.schema_version,
            DELTA_SCHEMA,
            DELTA_SCHEMA_V2,
            DELTA_SCHEMA_V1,
        )?;
        limits.validate_for_protocol(&self.protocol_version)?;
        if self.changes.is_empty() && self.sequence != self.previous_sequence {
            return Err(MessageError::ClockOnlySequenceChanged {
                previous: self.previous_sequence,
                sequence: self.sequence,
            });
        }
        if !self.changes.is_empty() && self.sequence <= self.previous_sequence {
            return Err(MessageError::SequenceNotAdvancing {
                previous: self.previous_sequence,
                sequence: self.sequence,
            });
        }
        let span = self.sequence.get() - self.previous_sequence.get();
        if !self.changes.is_empty() && !self.coalesced && span != self.changes.len() as u64 {
            return Err(MessageError::DeltaSequenceSpan {
                span,
                changes: self.changes.len(),
            });
        }
        // Coalescing is allowed, silent coalescing is not: a client told only
        // the final value cannot know whether it missed revisions or there
        // were none, and those differ when a product was cancelled in between.
        match (self.coalesced, self.coalesced_from_sequence) {
            (true, None) => return Err(MessageError::CoalescedWithoutSource),
            (false, Some(_)) => return Err(MessageError::UncoalescedWithSource),
            _ => {}
        }
        if self.changes.len() > limits.maximum_delta_changes as usize {
            return Err(MessageError::TooManyChanges {
                observed: self.changes.len(),
                maximum: limits.maximum_delta_changes,
            });
        }
        for change in &self.changes {
            validate_envelope_protocol_pair(&self.protocol_version, &change.product)?;
            change.product.validate()?;
            if !change.operation.permits_lifecycle(change.product.lifecycle) {
                let expected = change
                    .operation
                    .required_lifecycle()
                    .unwrap_or(crate::envelope::Lifecycle::Active);
                return Err(MessageError::OperationLifecycleMismatch {
                    operation: change.operation,
                    expected,
                    observed: change.product.lifecycle,
                });
            }
        }
        validate_backend_publication(
            "delta",
            &self.protocol_version,
            self.backend_publication.as_ref(),
            draft,
        )?;
        Ok(())
    }
}

impl Snapshot {
    /// Checks everything a snapshot can be judged on by itself.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] naming the invariant that failed.
    pub fn validate(&self, limits: Limits) -> Result<(), MessageError> {
        self.validate_with_publication_mode(limits, false)
    }

    /// Preflights a current backend draft before the session writer stamps it.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] when the draft is not a structurally valid
    /// version-3 snapshot or was already stamped.
    pub fn validate_publication_draft(&self, limits: Limits) -> Result<(), MessageError> {
        self.validate_with_publication_mode(limits, true)
    }

    fn validate_with_publication_mode(
        &self,
        limits: Limits,
        draft: bool,
    ) -> Result<(), MessageError> {
        validate_schema_pair(
            "snapshot",
            &self.protocol_version,
            &self.schema_version,
            SNAPSHOT_SCHEMA,
            SNAPSHOT_SCHEMA_V2,
            SNAPSHOT_SCHEMA_V1,
        )?;
        limits.validate_for_protocol(&self.protocol_version)?;
        self.capabilities
            .limits
            .validate_for_protocol(&self.protocol_version)?;
        if self.products.len() > limits.maximum_snapshot_products as usize {
            return Err(MessageError::TooManyProducts {
                observed: self.products.len(),
                maximum: limits.maximum_snapshot_products,
            });
        }
        if self.earliest_journal_sequence_available > self.sequence {
            return Err(MessageError::RetentionFloorAhead {
                earliest: self.earliest_journal_sequence_available,
                sequence: self.sequence,
            });
        }
        let mut identities = std::collections::BTreeSet::new();
        for product in &self.products {
            validate_envelope_protocol_pair(&self.protocol_version, product)?;
            product.validate()?;
            if !identities.insert(product.product_id.clone()) {
                return Err(MessageError::DuplicateProduct {
                    product_id: product.product_id.clone(),
                });
            }
        }
        validate_backend_publication(
            "snapshot",
            &self.protocol_version,
            self.backend_publication.as_ref(),
            draft,
        )?;
        Ok(())
    }

    /// The kinds this snapshot carries, for a client sizing its views.
    #[must_use]
    pub fn product_kinds(&self) -> Vec<ProductKind> {
        let mut kinds: Vec<ProductKind> = self
            .products
            .iter()
            .map(|product| product.product_kind)
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        kinds
    }
}

impl Command {
    /// Checks the command schema and the exact argument shape for its kind.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] when a command is incompatible, ambiguous, or
    /// asks for an unbounded viewport.
    pub fn validate(&self, limits: Limits) -> Result<(), MessageError> {
        validate_schema_pair(
            "command",
            &self.protocol_version,
            &self.schema_version,
            COMMAND_SCHEMA,
            COMMAND_SCHEMA_V2,
            COMMAND_SCHEMA_V1,
        )?;
        limits.validate_for_protocol(&self.protocol_version)?;

        if self.protocol_version == PROTOCOL_VERSION_V1
            && matches!(
                self.command_type,
                CommandType::CreateMonitoredSite
                    | CommandType::ReplaceMonitoredSite
                    | CommandType::DeleteMonitoredSite
            )
        {
            return Err(MessageError::CommandUnavailableInProtocol {
                command: self.command_type,
                protocol_version: self.protocol_version.clone(),
            });
        }

        let arguments = &self.arguments;
        if arguments.expected_descriptor_sha256.is_some()
            && (self.command_type != CommandType::OpenVerifiedReplay
                || self.protocol_version != PROTOCOL_VERSION)
        {
            return Err(MessageError::UnexpectedCommandArguments {
                command: self.command_type,
            });
        }
        let present = usize::from(arguments.scenario_id.is_some())
            + usize::from(arguments.descriptor_path.is_some())
            + usize::from(arguments.seek_position_ns.is_some())
            + usize::from(arguments.step_duration_ns.is_some())
            + usize::from(arguments.rate.is_some())
            + usize::from(arguments.viewport.is_some())
            + usize::from(arguments.create_monitored_site.is_some())
            + usize::from(arguments.replace_monitored_site.is_some())
            + usize::from(arguments.delete_monitored_site.is_some())
            + usize::from(arguments.site_id.is_some())
            + usize::from(arguments.after_sequence.is_some());
        let require_only = |is_present: bool, argument: &'static str| -> Result<(), MessageError> {
            if !is_present {
                return Err(MessageError::MissingCommandArgument {
                    command: self.command_type,
                    argument,
                });
            }
            if present != 1 {
                return Err(MessageError::UnexpectedCommandArguments {
                    command: self.command_type,
                });
            }
            Ok(())
        };

        match self.command_type {
            CommandType::Play
            | CommandType::Pause
            | CommandType::Reset
            | CommandType::ExportDiagnostics
            | CommandType::RequestResnapshot
            | CommandType::Disconnect => {
                if present != 0 {
                    return Err(MessageError::UnexpectedCommandArguments {
                        command: self.command_type,
                    });
                }
            }
            CommandType::LoadBundledScenario => {
                if present > 1 || present == 1 && arguments.scenario_id.is_none() {
                    return Err(MessageError::UnexpectedCommandArguments {
                        command: self.command_type,
                    });
                }
            }
            CommandType::OpenVerifiedReplay => {
                require_only(arguments.descriptor_path.is_some(), "descriptor_path")?;
                let path = arguments.descriptor_path.as_deref().unwrap_or_default();
                if path.is_empty()
                    || path.len() > 4_096
                    || path
                        .chars()
                        .any(|character| matches!(character, '\r' | '\n' | '\0'))
                {
                    return Err(MessageError::UnexpectedCommandArguments {
                        command: self.command_type,
                    });
                }
            }
            CommandType::Step => {
                require_only(arguments.step_duration_ns.is_some(), "step_duration_ns")?;
                if arguments.step_duration_ns == Some(0) {
                    return Err(MessageError::UnexpectedCommandArguments {
                        command: self.command_type,
                    });
                }
            }
            CommandType::Seek => {
                require_only(arguments.seek_position_ns.is_some(), "seek_position_ns")?;
            }
            CommandType::SetRate => {
                require_only(arguments.rate.is_some(), "rate")?;
                if arguments
                    .rate
                    .is_some_and(|rate| rate.numerator == 0 || rate.denominator == 0)
                {
                    return Err(MessageError::UnexpectedCommandArguments {
                        command: self.command_type,
                    });
                }
            }
            CommandType::RequestWaveformViewport => {
                require_only(arguments.viewport.is_some(), "viewport")?;
                let Some(viewport) = arguments.viewport.as_ref() else {
                    return Err(MessageError::MissingCommandArgument {
                        command: self.command_type,
                        argument: "viewport",
                    });
                };
                if viewport.end_utc <= viewport.start_utc {
                    return Err(MessageError::EmptyViewportRange);
                }
                if viewport.maximum_points == 0
                    || viewport.maximum_points > limits.maximum_waveform_viewport_samples
                {
                    return Err(MessageError::InvalidViewportPoints {
                        observed: viewport.maximum_points,
                        maximum: limits.maximum_waveform_viewport_samples,
                    });
                }
            }
            CommandType::CreateMonitoredSite => {
                require_only(
                    arguments.create_monitored_site.is_some(),
                    "create_monitored_site",
                )?;
                if limits.maximum_monitored_sites == 0 {
                    return Err(MessageError::InvalidLimit {
                        field: "maximum_monitored_sites",
                        observed: 0,
                    });
                }
                if let Some(site) = arguments.create_monitored_site.as_ref() {
                    site.validate_current_command()?;
                }
            }
            CommandType::ReplaceMonitoredSite => {
                require_only(
                    arguments.replace_monitored_site.is_some(),
                    "replace_monitored_site",
                )?;
                if let Some(replacement) = arguments.replace_monitored_site.as_ref() {
                    replacement.replacement.validate_current_command()?;
                }
            }
            CommandType::DeleteMonitoredSite => {
                require_only(
                    arguments.delete_monitored_site.is_some(),
                    "delete_monitored_site",
                )?;
            }
            CommandType::SelectSite => {
                require_only(arguments.site_id.is_some(), "site_id")?;
            }
            CommandType::RequestCatchUp => {
                require_only(arguments.after_sequence.is_some(), "after_sequence")?;
            }
        }
        Ok(())
    }
}

impl CommandResult {
    /// Checks that the result's status and error agree.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] when a failure carries no reason, or a success
    /// carries one.
    pub fn validate(&self) -> Result<(), MessageError> {
        validate_schema_pair(
            "command result",
            &self.protocol_version,
            &self.schema_version,
            COMMAND_RESULT_SCHEMA,
            COMMAND_RESULT_SCHEMA_V2,
            COMMAND_RESULT_SCHEMA_V1,
        )?;
        match (self.status, self.error.is_some()) {
            // A failure a client cannot explain to its user is a failure it
            // will paper over.
            (CommandStatus::Rejected | CommandStatus::Failed, false) => {
                Err(MessageError::ResultWithoutError {
                    status: self.status,
                })
            }
            (CommandStatus::Accepted | CommandStatus::Completed, true) => {
                Err(MessageError::ResultWithError {
                    status: self.status,
                })
            }
            _ => Ok(()),
        }
    }
}

impl ProtocolErrorMessage {
    /// Checks that a stream-level failure carries a released schema pair.
    ///
    /// # Errors
    ///
    /// Returns [`MessageError`] when protocol and schema identities disagree or
    /// name an unsupported version.
    pub fn validate(&self) -> Result<(), MessageError> {
        validate_schema_pair(
            "protocol error",
            &self.protocol_version,
            &self.schema_version,
            PROTOCOL_ERROR_SCHEMA,
            PROTOCOL_ERROR_SCHEMA_V2,
            PROTOCOL_ERROR_SCHEMA_V1,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandType, LogicalMessage, WaveformRepresentation};

    #[test]
    fn command_types_use_the_schema_spelling() {
        assert_eq!(
            serde_json::to_string(&CommandType::RequestWaveformViewport).expect("serializable"),
            "\"request_waveform_viewport\""
        );
        // A command the backend does not implement is refused at the boundary,
        // not accepted and ignored.
        assert!(serde_json::from_str::<CommandType>("\"issue_alert\"").is_err());
    }

    #[test]
    fn representations_are_named_not_inferred() {
        assert_eq!(
            serde_json::to_string(&WaveformRepresentation::ResponseCorrected)
                .expect("serializable"),
            "\"response_corrected\""
        );
    }

    #[test]
    fn a_message_carries_its_own_type_tag() {
        let json = serde_json::to_string(&LogicalMessage::ProtocolError(Box::new(
            super::ProtocolErrorMessage {
                schema_version: super::PROTOCOL_ERROR_SCHEMA.to_owned(),
                protocol_version: super::PROTOCOL_VERSION.to_owned(),
                message_id: crate::identity::OpaqueId::new("message_id", "m.1").expect("valid"),
                generated_utc: crate::time::ProtocolTimestamp::parse("2026-08-19T06:50:01Z")
                    .expect("valid"),
                service_instance_id: None,
                stream_epoch: None,
                expected_sequence: None,
                error: super::TypedError {
                    category: super::ErrorCategory::SequenceGap,
                    message: "gap".to_owned(),
                    recoverability: super::Recoverability::RequestResnapshot,
                    details: None,
                },
            },
        )))
        .expect("serializable");
        assert!(json.contains("\"message_type\":\"protocol_error\""));
    }
}
