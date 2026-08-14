//! Explicit, deadline-bounded SeedLink connection and session state.
//!
//! The transport never changes security profiles after a failure. Configured
//! TLS therefore cannot fall back to plaintext, while a configured plaintext
//! session remains visibly unauthenticated.

mod config;
mod reconnect;
mod session;

use std::{io, time::Duration};

use thiserror::Error;

pub use config::{
    SeedLinkEndpoint, SeedLinkSessionConfig, SeedLinkStationKey, SeedLinkStationSubscription,
    SeedLinkTransportSecurity,
};
pub use reconnect::{ReconnectDecision, ReconnectPolicy, ReconnectSchedule, ResumeState};
pub use session::{
    BoxedSeedLinkIo, SeedLinkIo, SeedLinkServerGreeting, SeedLinkSession, TransportSecurityState,
    connect_seedlink, negotiate_seedlink_stream,
};

/// A typed SeedLink configuration, connection, negotiation, or frame failure.
#[derive(Debug, Error)]
pub enum SeedLinkTransportError {
    /// A caller-supplied setting violates an explicit bound or protocol rule.
    #[error("invalid SeedLink configuration field '{field}': {message}")]
    InvalidConfiguration {
        /// Stable field path.
        field: &'static str,
        /// Non-secret failure description.
        message: String,
    },
    /// Resume state belongs to another endpoint or subscription set.
    #[error("SeedLink resume state does not match the active session configuration")]
    ResumeConfigurationMismatch,
    /// Name resolution exhausted the whole connection deadline.
    #[error("SeedLink DNS resolution exceeded the {timeout:?} connection deadline")]
    DnsTimeout {
        /// Registered whole-connection timeout.
        timeout: Duration,
    },
    /// Name resolution failed.
    #[error("SeedLink DNS resolution failed: {source}")]
    Dns {
        /// Underlying resolver error.
        #[source]
        source: io::Error,
    },
    /// Name resolution returned no usable endpoint.
    #[error("SeedLink DNS resolution returned no address")]
    NoResolvedAddress,
    /// TCP establishment exhausted the remaining whole-connection deadline.
    #[error("SeedLink TCP connection exceeded the {timeout:?} connection deadline")]
    ConnectTimeout {
        /// Registered whole-connection timeout.
        timeout: Duration,
    },
    /// TCP establishment failed.
    #[error("SeedLink TCP connection failed: {source}")]
    Connect {
        /// Underlying socket error.
        #[source]
        source: io::Error,
    },
    /// The connected peer differed from the selected resolved address.
    #[error("SeedLink connected peer '{actual}' differs from selected address '{selected}'")]
    PeerMismatch {
        /// First resolved address selected under the bounded policy.
        selected: std::net::SocketAddr,
        /// Peer reported by the connected socket.
        actual: std::net::SocketAddr,
    },
    /// Platform TLS verification could not be configured.
    #[error("SeedLink TLS configuration failed: {message}")]
    TlsConfiguration {
        /// Non-secret configuration failure.
        message: String,
    },
    /// The registered host cannot be represented as a TLS server name.
    #[error("SeedLink TLS server name is invalid: {message}")]
    TlsServerName {
        /// Non-secret validation failure.
        message: String,
    },
    /// TLS establishment exhausted the remaining connection deadline.
    #[error("SeedLink TLS handshake exceeded the {timeout:?} connection deadline")]
    TlsTimeout {
        /// Registered whole-connection timeout.
        timeout: Duration,
    },
    /// Authenticated TLS establishment failed. This error is never retried as plaintext.
    #[error("SeedLink TLS handshake failed without plaintext fallback: {source}")]
    TlsHandshake {
        /// Underlying async TLS I/O error.
        #[source]
        source: io::Error,
    },
    /// The one deadline spanning all text negotiation expired.
    #[error("SeedLink negotiation phase '{phase}' exceeded the {timeout:?} session deadline")]
    NegotiationTimeout {
        /// Stable phase label.
        phase: &'static str,
        /// Registered whole-negotiation timeout.
        timeout: Duration,
    },
    /// Negotiation I/O failed.
    #[error("SeedLink negotiation phase '{phase}' failed: {source}")]
    NegotiationIo {
        /// Stable phase label.
        phase: &'static str,
        /// Underlying stream error.
        #[source]
        source: io::Error,
    },
    /// A bounded response line exceeded its registered size.
    #[error("SeedLink response line for '{phase}' exceeded {maximum} bytes")]
    ResponseLineTooLong {
        /// Stable phase label.
        phase: &'static str,
        /// Maximum bytes before CRLF.
        maximum: usize,
    },
    /// A response did not use the required CRLF framing or printable ASCII.
    #[error("SeedLink response line for '{phase}' is malformed: {reason}")]
    MalformedResponseLine {
        /// Stable phase label.
        phase: &'static str,
        /// Stable validation reason.
        reason: &'static str,
    },
    /// A command could not be represented by the selected protocol.
    #[error("SeedLink command '{command}' could not be encoded: {message}")]
    CommandEncoding {
        /// Stable command label.
        command: &'static str,
        /// Dependency failure without secret inputs.
        message: String,
    },
    /// The server greeting or command response violates the selected protocol.
    #[error("SeedLink protocol failure during '{phase}': {message}")]
    Protocol {
        /// Stable protocol phase.
        phase: &'static str,
        /// Bounded response description.
        message: String,
    },
    /// The server explicitly rejected a command.
    #[error("SeedLink server rejected '{command}': {description}")]
    ServerRejected {
        /// Stable command label.
        command: &'static str,
        /// Bounded server description.
        description: String,
    },
    /// Exact frame reading or validation failed.
    #[error(transparent)]
    Frame(#[from] crate::FrameReadError),
}

impl SeedLinkTransportError {
    pub(super) fn invalid(field: &'static str, message: impl Into<String>) -> Self {
        Self::InvalidConfiguration {
            field,
            message: message.into(),
        }
    }
}
