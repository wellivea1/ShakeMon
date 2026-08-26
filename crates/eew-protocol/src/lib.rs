//! The local backend/console contract: messages, product store, revision
//! journal, and the client reducer that consumes them.
//!
//! Three pieces, one contract:
//!
//! * [`message`] is the language-neutral logical protocol. Its canonical
//!   current description lives at `schemas/local-client/v2/protocol.schema.json`.
//!   Frozen version-1 and current version-2 vectors are both run as tests rather
//!   than described only in prose.
//! * [`store`] and [`journal`] are the backend's authority. One current
//!   revision per product identity, every accepted mutation ordered and
//!   replayable, nothing removed without a reason.
//! * [`reducer`] is the client's projection. It is deliberately free of any GUI
//!   dependency, so the rules about ordering and recovery can be tested without
//!   a window, and so a diagnostic tool can hold the same state the console
//!   does.
//!
//! What this crate does not do is interpret a scientific payload. Products
//! belong to `eew-products` and travel through here opaquely. A store that
//! understood intensity grids would need changing every time the science did.
//!
//! # Claim boundary
//!
//! Nothing here is a warning, and nothing here makes one. The protocol carries
//! experimental research products, and every message that describes them says
//! so.

pub mod envelope;
pub mod hash;
pub mod identity;
pub mod journal;
pub mod message;
pub mod reducer;
pub mod site;
pub mod store;
pub mod time;
pub mod transit;

pub use envelope::{
    BuildIdentity, CANONICALIZATION, CanonicalContent, EnvelopeError, Lifecycle, LineageKind,
    LineageReference, MAX_STATUS_REASON_BYTES, Operation, PRODUCT_ENVELOPE_SCHEMA,
    PRODUCT_ENVELOPE_SCHEMA_V1, ProducerIdentity, ProductEnvelope, ProductKind,
};
pub use hash::Sha256Hex;
pub use identity::{IdentityError, MAX_IDENTIFIER_BYTES, OpaqueId, Revision, Sequence};
pub use journal::{JournalEntry, JournalError, RevisionJournal};
pub use message::{
    BackendMode, CLIENT_HELLO_SCHEMA, CLIENT_HELLO_SCHEMA_V1, COMMAND_RESULT_SCHEMA,
    COMMAND_RESULT_SCHEMA_V1, COMMAND_SCHEMA, COMMAND_SCHEMA_V1, Capabilities, Change, ClientHello,
    Command, CommandArguments, CommandArtifact, CommandResult, CommandStatus, CommandType,
    DELTA_SCHEMA, DELTA_SCHEMA_V1, Delta, ErrorCategory, HelloDirection, Limits, LogicalMessage,
    MessageError, PROTOCOL_ERROR_SCHEMA, PROTOCOL_ERROR_SCHEMA_V1, PROTOCOL_VERSION,
    PROTOCOL_VERSION_V1, ProtocolErrorMessage, Recoverability, SERVER_HELLO_SCHEMA,
    SERVER_HELLO_SCHEMA_V1, SNAPSHOT_SCHEMA, SNAPSHOT_SCHEMA_V1, ServerHello, Snapshot, TypedError,
    WaveformRepresentation, WaveformViewportRequest,
};
pub use reducer::{ClientReducer, Recovery, ReducerError, ReducerState};
pub use site::{
    DeleteMonitoredSite, LocationSource, MAX_ELEVATION_METRES, MAX_HORIZONTAL_UNCERTAINTY_METRES,
    MAX_LOCATION_PROVIDER_BYTES, MAX_LOCATION_PROVIDER_CHARACTERS, MAX_PROTOCOL_MONITORED_SITES,
    MAX_SITE_LABEL_BYTES, MAX_SITE_LABEL_CHARACTERS, MIN_ELEVATION_METRES,
    MONITORED_SITE_STATE_SCHEMA, MonitoredSite, MonitoredSiteDraft, ReplaceMonitoredSite,
    SiteContractError, SitePersistencePolicy, SitePrivacyPolicy,
};
pub use store::{ProductStore, StoreError};
pub use time::{ClockRunState, ClockState, ProtocolTimestamp, Rate, TimeError};
pub use transit::{
    BoundaryClockQuality, BoundaryUnavailableReason, CrossProcessDuration,
    MESSAGE_TRANSIT_TIMING_SCHEMA, MessageTransitTiming, TransitTimingError, UtcBoundaryEvidence,
};
