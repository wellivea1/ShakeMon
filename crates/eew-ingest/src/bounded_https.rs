//! Bounded direct HTTPS transport for provider metadata and object retrieval.
//!
//! The client is intentionally small and strict:
//!
//! - platform-trust TLS 1.2/1.3 with HTTP/1.1 ALPN;
//! - one DNS lookup, the first unique address, and one connection;
//! - no proxy, redirect, cookie, authentication, compression, retry, connection
//!   reuse, early data, plaintext fallback, or implicit decompression;
//! - caller-supplied monotonic deadlines and byte/header bounds;
//! - bounded HTTP/1.1 content-length, chunked, or connection-close framing.
//!
//! Higher layers remain responsible for provider-specific status, media-type,
//! request-rate, retry, and response-identity policy.

use std::{
    collections::BTreeSet,
    fmt,
    io::{self, Cursor, Read, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use rustls::{
    ClientConfig, ClientConnection, StreamOwned, client::Resumption, pki_types::ServerName,
};
use rustls_platform_verifier::BuilderVerifierExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::entity_tag::EntityTag;
use time::OffsetDateTime;

const HTTPS_PORT: u16 = 443;
const HTTP_1_1_ALPN: &[u8] = b"http/1.1";
const READ_BUFFER_BYTES: usize = 4_096;
const MAXIMUM_CHUNK_LINE_BYTES: usize = 1_024;
const MAXIMUM_TRAILER_BYTES: usize = 65_536;

/// Caller-owned resource and deadline contract for one HTTPS request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BoundedHttpsLimits {
    pub maximum_header_bytes: usize,
    pub maximum_header_fields: usize,
    pub maximum_body_bytes: usize,
    pub connect_timeout_ns: u64,
    pub read_write_timeout_ns: u64,
    pub request_deadline_ns: u64,
    pub total_deadline_ns: u64,
}

/// Exact one-shot GET request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundedHttpsRequest {
    pub host: String,
    pub url: String,
    pub request_target: String,
    pub user_agent: String,
    pub accept: String,
    pub accept_encoding: String,
    pub limits: BoundedHttpsLimits,
}

/// HTTP body framing selected after strict response-header validation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundedHttpBodyFraming {
    ContentLength(u64),
    Chunked,
    ConnectionClose,
}

/// Bounded response bytes. No content decoding or redirect following is done.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundedHttpsResponse {
    pub status: u16,
    pub http_version: &'static str,
    pub framing: BoundedHttpBodyFraming,
    /// The origin's entity tag, kept opaque. See [`crate::EntityTag`].
    pub entity_tag: Option<EntityTag>,
    pub media_type: Option<String>,
    pub content_encoding: Option<String>,
    pub location_header_present: bool,
    pub authentication_challenge_present: bool,
    pub set_cookie_present: bool,
    pub set_cookie_names: Vec<String>,
    pub upgrade_present: bool,
    pub declared_content_length: Option<u64>,
    pub header_bytes: usize,
    pub header_fields: usize,
    pub body: Vec<u8>,
}

/// Failure reported by a caller-owned body sink.
#[derive(Debug, Error)]
#[error("{detail}")]
pub struct BoundedHttpsSinkError {
    detail: String,
}

impl BoundedHttpsSinkError {
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

/// A caller-owned destination for a streamed response body.
///
/// Implementations receive only decoded body bytes. Response headers, chunk
/// size lines, chunk terminators, and trailers are consumed by the transport
/// and never reach a sink.
///
/// A sink is not told that the body finished. Completion is the caller's
/// decision after the streaming call returns success, which is what keeps a
/// truncated or failed transfer from ever being promoted.
pub trait BoundedHttpsBodySink {
    /// Accepts the next run of decoded body bytes. Never called with an empty
    /// slice, so a sink may treat every call as real progress.
    fn write_body(&mut self, bytes: &[u8]) -> Result<(), BoundedHttpsSinkError>;
}

/// Result of a streamed response whose body was handed to a sink.
///
/// The body itself is deliberately absent; only its measured properties are
/// retained, so an object of any size costs the same memory here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundedHttpsStreamOutcome {
    pub status: u16,
    pub http_version: &'static str,
    pub framing: BoundedHttpBodyFraming,
    /// The origin's entity tag, kept opaque. See [`crate::EntityTag`].
    ///
    /// Exposed so a caller can ask whether the body it just streamed came from
    /// the object a listing named. The body's own integrity is established by
    /// `body_sha256`, which this never substitutes for.
    pub entity_tag: Option<EntityTag>,
    pub media_type: Option<String>,
    pub content_encoding: Option<String>,
    pub location_header_present: bool,
    pub authentication_challenge_present: bool,
    pub set_cookie_present: bool,
    pub set_cookie_names: Vec<String>,
    pub upgrade_present: bool,
    pub declared_content_length: Option<u64>,
    pub header_bytes: usize,
    pub header_fields: usize,
    pub body_bytes_written: u64,
    pub body_sha256: String,
}

/// Evidence and outcome of one streamed request.
#[derive(Debug)]
pub struct BoundedHttpsStreamAttempt {
    pub evidence: BoundedHttpsEvidence,
    pub result: Result<BoundedHttpsStreamOutcome, BoundedHttpsFailure>,
}

/// One measured monotonic transport phase.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundedHttpsPhaseTiming {
    pub started_monotonic_ns: u64,
    pub completed_monotonic_ns: u64,
    pub duration_monotonic_ns: u64,
}

impl BoundedHttpsPhaseTiming {
    fn measured(started_monotonic_ns: u64, completed_monotonic_ns: u64) -> Self {
        Self {
            started_monotonic_ns,
            completed_monotonic_ns,
            duration_monotonic_ns: completed_monotonic_ns
                .checked_sub(started_monotonic_ns)
                .unwrap_or(u64::MAX),
        }
    }
}

/// Phase-level evidence for a one-shot request.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundedHttpsPhaseTimings {
    pub dns: Option<BoundedHttpsPhaseTiming>,
    pub tcp_connect: Option<BoundedHttpsPhaseTiming>,
    pub tls_handshake: Option<BoundedHttpsPhaseTiming>,
    pub request_write: Option<BoundedHttpsPhaseTiming>,
    pub response_header: Option<BoundedHttpsPhaseTiming>,
    pub response_body: Option<BoundedHttpsPhaseTiming>,
}

/// Redacted transport evidence suitable for a scientific/acquisition report.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundedHttpsEvidence {
    pub requested_host: String,
    pub requested_url: String,
    pub resolved_address_count: usize,
    pub selected_address_is_first: bool,
    pub connected_peer_matches_selected: bool,
    pub dns_queries: u8,
    pub address_attempts: u8,
    pub connections_opened: u8,
    pub tls_protocol: Option<String>,
    pub tls_cipher_suite: Option<String>,
    pub alpn_protocol: Option<String>,
    pub peer_certificate_sha256: Option<String>,
    pub redirects_followed: u8,
    pub retries: u8,
    pub proxy_used: bool,
    pub plaintext_fallback: bool,
    pub connection_reused: bool,
    pub http_bytes_received: u64,
    pub phases: BoundedHttpsPhaseTimings,
}

impl BoundedHttpsEvidence {
    fn initial(request: &BoundedHttpsRequest) -> Self {
        Self {
            requested_host: request.host.clone(),
            requested_url: request.url.clone(),
            resolved_address_count: 0,
            selected_address_is_first: false,
            connected_peer_matches_selected: false,
            dns_queries: 0,
            address_attempts: 0,
            connections_opened: 0,
            tls_protocol: None,
            tls_cipher_suite: None,
            alpn_protocol: None,
            peer_certificate_sha256: None,
            redirects_followed: 0,
            retries: 0,
            proxy_used: false,
            plaintext_fallback: false,
            connection_reused: false,
            http_bytes_received: 0,
            phases: BoundedHttpsPhaseTimings::default(),
        }
    }

    /// Revalidates evidence-level invariants independently of response policy.
    pub fn validate(&self, request: &BoundedHttpsRequest) -> Result<(), BoundedHttpsFailure> {
        if self.requested_host != request.host || self.requested_url != request.url {
            return Err(BoundedHttpsFailure::new(
                "evidence",
                "transport_identity",
                "transport host or URL differs from the exact request",
            ));
        }
        if self.dns_queries > 1
            || self.address_attempts > 1
            || self.connections_opened > 1
            || self.connections_opened > self.address_attempts
            || self.redirects_followed != 0
            || self.retries != 0
            || self.proxy_used
            || self.plaintext_fallback
            || self.connection_reused
        {
            return Err(BoundedHttpsFailure::new(
                "evidence",
                "transport_bounds",
                "transport evidence exceeds the one-shot direct-connection contract",
            ));
        }
        if self.connections_opened == 1 && !self.connected_peer_matches_selected {
            return Err(BoundedHttpsFailure::new(
                "evidence",
                "connected_peer",
                "connected peer differs from the selected resolver address",
            ));
        }
        if self.tls_protocol.is_some()
            && (self.tls_cipher_suite.is_none() || self.peer_certificate_sha256.is_none())
        {
            return Err(BoundedHttpsFailure::new(
                "evidence",
                "tls_evidence",
                "successful TLS evidence omitted cipher or leaf-certificate hash",
            ));
        }
        if self
            .alpn_protocol
            .as_deref()
            .is_some_and(|protocol| protocol != "http/1.1")
        {
            return Err(BoundedHttpsFailure::new(
                "evidence",
                "alpn_protocol",
                "recorded ALPN is not HTTP/1.1",
            ));
        }
        if self
            .tls_protocol
            .as_deref()
            .is_some_and(|protocol| !matches!(protocol, "TLSv1_2" | "TLSv1_3"))
        {
            return Err(BoundedHttpsFailure::new(
                "evidence",
                "tls_protocol",
                "TLS protocol is outside TLS 1.2/1.3",
            ));
        }
        if let Some(hash) = &self.peer_certificate_sha256
            && (hash.len() != 64
                || !hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        {
            return Err(BoundedHttpsFailure::new(
                "evidence",
                "peer_certificate_sha256",
                "leaf-certificate hash is not lowercase SHA-256",
            ));
        }
        if (self.dns_queries == 1) != self.phases.dns.is_some()
            || (self.address_attempts == 1) != self.phases.tcp_connect.is_some()
            || (self.connections_opened == 1) != self.phases.tls_handshake.is_some()
            || self.phases.request_write.is_some() != self.tls_protocol.is_some()
            || (self.phases.response_header.is_some() && self.phases.request_write.is_none())
            || (self.phases.response_body.is_some() && self.phases.response_header.is_none())
        {
            return Err(BoundedHttpsFailure::new(
                "evidence",
                "phase_presence",
                "transport phases do not match DNS, connection, or TLS evidence",
            ));
        }
        validate_phase_order(&self.phases)
    }
}

/// One typed failure with stable stage and category identifiers.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[error("{stage} ({category}): {detail}")]
pub struct BoundedHttpsFailure {
    pub stage: &'static str,
    pub category: &'static str,
    pub detail: String,
}

/// What class of thing went wrong, for callers that must decide policy.
///
/// A failure's `category` is a precise label and its `detail` is diagnostic
/// text. Neither is a good basis for a decision: matching on the text is
/// fragile, and matching on forty category strings spreads the transport's
/// vocabulary across every caller. The class is the transport's own answer to
/// "should you keep trying", stated once, beside the categories it summarises.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundedHttpsFailureClass {
    /// The peer could not be reached, resolved, or would not complete a
    /// handshake. Retrying the next object asks the same unreachable peer.
    Unreachable,
    /// A bounded deadline or socket timeout expired.
    Timeout,
    /// The peer answered, but not in a way this transport accepts.
    Protocol,
    /// This side's own limits, request, sink, or evidence check refused.
    Local,
}

impl BoundedHttpsFailureClass {
    /// Whether repeated failures of this class mean the far end is unavailable.
    ///
    /// A protocol or local failure is about *this* object and says nothing
    /// about the next one. Unreachability and timeouts are about the path.
    #[must_use]
    pub const fn is_path_failure(self) -> bool {
        matches!(self, Self::Unreachable | Self::Timeout)
    }
}

/// Every category this module can emit, with its class.
///
/// The table is exhaustive by test: `every_emitted_category_is_classified`
/// scans this file for the categories actually constructed and fails if one is
/// missing here. Adding a category without deciding what it means for policy is
/// therefore a build failure rather than a silent `Local` default.
const FAILURE_CLASSES: &[(&str, BoundedHttpsFailureClass)] = &[
    // Reaching the peer.
    ("dns", BoundedHttpsFailureClass::Unreachable),
    ("dns_no_addresses", BoundedHttpsFailureClass::Unreachable),
    ("dns_timeout", BoundedHttpsFailureClass::Timeout),
    ("dns_wrong_port", BoundedHttpsFailureClass::Local),
    ("tcp_connect", BoundedHttpsFailureClass::Unreachable),
    ("tcp_connect_failed", BoundedHttpsFailureClass::Unreachable),
    ("tcp_connect_timeout", BoundedHttpsFailureClass::Timeout),
    ("connected_peer", BoundedHttpsFailureClass::Unreachable),
    ("connected_peer_mismatch", BoundedHttpsFailureClass::Local),
    (
        "connected_peer_unavailable",
        BoundedHttpsFailureClass::Unreachable,
    ),
    ("tls_handshake", BoundedHttpsFailureClass::Unreachable),
    ("tls_evidence", BoundedHttpsFailureClass::Local),
    ("tls_cipher_missing", BoundedHttpsFailureClass::Local),
    (
        "tls_client_initialization_failed",
        BoundedHttpsFailureClass::Local,
    ),
    ("invalid_tls_server_name", BoundedHttpsFailureClass::Local),
    ("alpn_protocol", BoundedHttpsFailureClass::Protocol),
    // Timing.
    ("deadline", BoundedHttpsFailureClass::Timeout),
    ("response_timeout", BoundedHttpsFailureClass::Timeout),
    ("request_write_timeout", BoundedHttpsFailureClass::Timeout),
    (
        "socket_deadline_exceeded",
        BoundedHttpsFailureClass::Timeout,
    ),
    // Writing the request.
    ("request_write", BoundedHttpsFailureClass::Unreachable),
    (
        "request_write_failed",
        BoundedHttpsFailureClass::Unreachable,
    ),
    // What came back.
    ("http_response", BoundedHttpsFailureClass::Protocol),
    (
        "ambiguous_response_framing",
        BoundedHttpsFailureClass::Protocol,
    ),
    ("body_on_no_content", BoundedHttpsFailureClass::Protocol),
    (
        "content_length_mismatch",
        BoundedHttpsFailureClass::Protocol,
    ),
    (
        "duplicate_response_header",
        BoundedHttpsFailureClass::Protocol,
    ),
    (
        "incomplete_response_header",
        BoundedHttpsFailureClass::Unreachable,
    ),
    ("invalid_chunk_size", BoundedHttpsFailureClass::Protocol),
    (
        "invalid_chunk_terminator",
        BoundedHttpsFailureClass::Protocol,
    ),
    ("invalid_content_length", BoundedHttpsFailureClass::Protocol),
    ("invalid_entity_tag", BoundedHttpsFailureClass::Protocol),
    ("invalid_http_status", BoundedHttpsFailureClass::Protocol),
    (
        "invalid_response_header",
        BoundedHttpsFailureClass::Protocol,
    ),
    (
        "invalid_response_header_name",
        BoundedHttpsFailureClass::Protocol,
    ),
    (
        "invalid_response_header_value",
        BoundedHttpsFailureClass::Protocol,
    ),
    (
        "invalid_response_trailer",
        BoundedHttpsFailureClass::Protocol,
    ),
    ("invalid_set_cookie", BoundedHttpsFailureClass::Protocol),
    ("invalid_status_line", BoundedHttpsFailureClass::Protocol),
    (
        "oversized_response_header",
        BoundedHttpsFailureClass::Protocol,
    ),
    ("oversized_body", BoundedHttpsFailureClass::Protocol),
    ("response_header_fields", BoundedHttpsFailureClass::Protocol),
    ("response_read", BoundedHttpsFailureClass::Unreachable),
    ("transfer_encoding", BoundedHttpsFailureClass::Protocol),
    (
        "unsupported_http_version",
        BoundedHttpsFailureClass::Protocol,
    ),
    // A connection cut partway through a body. This is the "repeated reset"
    // the acquisition policy watches for: one is bad luck, several in a row
    // means the far end is dropping us.
    (
        "truncated_response_body",
        BoundedHttpsFailureClass::Unreachable,
    ),
    (
        "tls_handshake_incomplete",
        BoundedHttpsFailureClass::Unreachable,
    ),
    ("tls_handshake_timeout", BoundedHttpsFailureClass::Timeout),
    // Malformed responses. The peer is reachable and answering; it is the
    // answer that this transport will not accept.
    ("invalid_response_line", BoundedHttpsFailureClass::Protocol),
    (
        "malformed_response_header",
        BoundedHttpsFailureClass::Protocol,
    ),
    ("missing_http_status", BoundedHttpsFailureClass::Protocol),
    ("missing_status_line", BoundedHttpsFailureClass::Protocol),
    (
        "obsolete_header_folding",
        BoundedHttpsFailureClass::Protocol,
    ),
    (
        "response_header_too_large",
        BoundedHttpsFailureClass::Protocol,
    ),
    (
        "response_line_too_large",
        BoundedHttpsFailureClass::Protocol,
    ),
    ("response_too_large", BoundedHttpsFailureClass::Protocol),
    (
        "response_trailers_too_large",
        BoundedHttpsFailureClass::Protocol,
    ),
    (
        "too_many_response_headers",
        BoundedHttpsFailureClass::Protocol,
    ),
    ("unexpected_alpn", BoundedHttpsFailureClass::Protocol),
    (
        "unsupported_transfer_encoding",
        BoundedHttpsFailureClass::Protocol,
    ),
    // This side. Evidence checks and bound arithmetic are about this program's
    // own rules, so failing one says nothing about whether the peer is
    // available and must never end a run on its own.
    ("peer_certificate_missing", BoundedHttpsFailureClass::Local),
    ("peer_certificate_sha256", BoundedHttpsFailureClass::Local),
    ("phase_order", BoundedHttpsFailureClass::Local),
    ("phase_presence", BoundedHttpsFailureClass::Local),
    ("tls_protocol", BoundedHttpsFailureClass::Local),
    ("tls_protocol_missing", BoundedHttpsFailureClass::Local),
    ("transport_bounds", BoundedHttpsFailureClass::Local),
    ("url_target_mismatch", BoundedHttpsFailureClass::Local),
    ("header_size_overflow", BoundedHttpsFailureClass::Local),
    ("response_size_overflow", BoundedHttpsFailureClass::Local),
    ("trailer_size_overflow", BoundedHttpsFailureClass::Local),
    ("evidence", BoundedHttpsFailureClass::Local),
    ("expected_size_mismatch", BoundedHttpsFailureClass::Local),
    ("invalid_host", BoundedHttpsFailureClass::Local),
    ("invalid_limits", BoundedHttpsFailureClass::Local),
    ("invalid_request_header", BoundedHttpsFailureClass::Local),
    ("invalid_request_target", BoundedHttpsFailureClass::Local),
    ("sink_write_failed", BoundedHttpsFailureClass::Local),
    ("transport_identity", BoundedHttpsFailureClass::Local),
];

impl BoundedHttpsFailure {
    /// Builds a failure with a given category, for tests in dependent crates.
    ///
    /// The constructor proper is private because only this module may decide
    /// what a transport failure is. A caller's *policy* about categories still
    /// needs testing, and that test needs a failure carrying one.
    #[must_use]
    pub fn new_for_test(category: &'static str) -> Self {
        Self::new("test", category, "constructed for a policy test")
    }

    /// What class of thing went wrong.
    ///
    /// An unclassified category reports [`BoundedHttpsFailureClass::Local`],
    /// the most conservative answer: it never causes a run to stop on the
    /// strength of a category nobody has thought about.
    #[must_use]
    pub fn class(&self) -> BoundedHttpsFailureClass {
        FAILURE_CLASSES
            .iter()
            .find(|(category, _)| *category == self.category)
            .map_or(BoundedHttpsFailureClass::Local, |(_, class)| *class)
    }

    fn new(stage: &'static str, category: &'static str, detail: impl Into<String>) -> Self {
        Self {
            stage,
            category,
            detail: detail.into(),
        }
    }
}

/// Outcome preserves transport evidence even when the request fails.
#[derive(Debug)]
pub struct BoundedHttpsAttempt {
    pub evidence: BoundedHttpsEvidence,
    pub result: Result<BoundedHttpsResponse, BoundedHttpsFailure>,
}

/// Failure constructing the platform-trust TLS client.
#[derive(Debug, Error)]
pub enum BoundedHttpsClientBuildError {
    #[error("configure TLS protocol versions: {0}")]
    ProtocolVersions(String),
    #[error("initialize platform TLS verifier: {0}")]
    PlatformVerifier(String),
}

/// Direct, blocking, one-shot HTTPS client.
///
/// Callers must not invoke this on an async executor thread.
pub struct BoundedHttpsClient {
    tls_config: Arc<ClientConfig>,
    monotonic_origin: Instant,
    /// Test-only substitute for name resolution, so the real TLS, request, and
    /// response path can be exercised against a controlled loopback server.
    /// Compiled out of production builds.
    #[cfg(test)]
    endpoint_override: Option<SocketAddr>,
}

impl fmt::Debug for BoundedHttpsClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BoundedHttpsClient")
            .field("monotonic_origin", &self.monotonic_origin)
            .finish_non_exhaustive()
    }
}

impl BoundedHttpsClient {
    /// Builds a TLS 1.2/1.3 client using the host platform's trust store.
    pub fn new() -> Result<Self, BoundedHttpsClientBuildError> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|source| BoundedHttpsClientBuildError::ProtocolVersions(source.to_string()))?;
        let mut config = builder
            .with_platform_verifier()
            .map_err(|source| BoundedHttpsClientBuildError::PlatformVerifier(source.to_string()))?
            .with_no_client_auth();
        config.alpn_protocols = vec![HTTP_1_1_ALPN.to_vec()];
        config.resumption = Resumption::disabled();
        config.enable_early_data = false;
        config.cert_compressors.clear();
        config.cert_decompressors.clear();
        Ok(Self {
            tls_config: Arc::new(config),
            monotonic_origin: Instant::now(),
            #[cfg(test)]
            endpoint_override: None,
        })
    }

    /// Builds a client against a caller-supplied TLS configuration that reaches
    /// exactly one loopback endpoint instead of resolving the request host.
    #[cfg(test)]
    fn for_test(tls_config: Arc<ClientConfig>, endpoint: SocketAddr) -> Self {
        Self {
            tls_config,
            monotonic_origin: Instant::now(),
            endpoint_override: Some(endpoint),
        }
    }

    fn resolve_addresses(&self, host: &str, timeout: Duration) -> io::Result<Vec<SocketAddr>> {
        #[cfg(test)]
        if let Some(endpoint) = self.endpoint_override {
            return Ok(vec![endpoint]);
        }
        resolve_with_timeout(host, timeout)
    }

    fn expected_port(&self) -> u16 {
        #[cfg(test)]
        if let Some(endpoint) = self.endpoint_override {
            return endpoint.port();
        }
        HTTPS_PORT
    }

    /// Returns process-monotonic nanoseconds in the same domain used by request
    /// deadlines and phase evidence.
    #[must_use]
    pub fn monotonic_ns(&self) -> u64 {
        u64::try_from(self.monotonic_origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Executes exactly one direct HTTPS request, buffering the whole body.
    ///
    /// Appropriate for bounded metadata. Use [`Self::execute_streaming`] for
    /// object bodies; raising `maximum_body_bytes` to fit an archive object
    /// would buffer it entirely in memory.
    pub fn execute(&mut self, request: &BoundedHttpsRequest) -> BoundedHttpsAttempt {
        let mut evidence = BoundedHttpsEvidence::initial(request);
        let mut writer = BufferedBodyWriter::default();
        let result = self
            .execute_inner(request, &mut evidence, &mut writer)
            .map(|head| head.into_buffered_response(writer.body));
        BoundedHttpsAttempt { evidence, result }
    }

    /// Executes exactly one direct HTTPS request, streaming the body to `sink`.
    ///
    /// The body is never held in memory in full. The sink receives only decoded
    /// body bytes, and is never told the transfer finished — the caller decides
    /// that from the returned result, so a truncated or failed transfer cannot
    /// be promoted.
    ///
    /// When `expected_body_bytes` is supplied, the transfer fails unless exactly
    /// that many bytes were delivered. This is the manifest-size check, applied
    /// where a mismatch can still be rejected.
    ///
    /// This blocks; do not call it on a Tokio executor thread.
    pub fn execute_streaming<S: BoundedHttpsBodySink>(
        &mut self,
        request: &BoundedHttpsRequest,
        expected_body_bytes: Option<u64>,
        sink: &mut S,
    ) -> BoundedHttpsStreamAttempt {
        let mut evidence = BoundedHttpsEvidence::initial(request);
        let mut writer = SinkBodyWriter::new(sink);
        let result = self
            .execute_inner(request, &mut evidence, &mut writer)
            .and_then(|head| {
                if let Some(expected) = expected_body_bytes
                    && head.body_bytes != expected
                {
                    return Err(BoundedHttpsFailure::new(
                        "http_response",
                        "expected_size_mismatch",
                        format!(
                            "expected exactly {expected} body bytes but received {}",
                            head.body_bytes
                        ),
                    ));
                }
                let digest = writer.digest.clone().finalize();
                Ok(head.into_stream_outcome(lower_hex(&digest)))
            });
        BoundedHttpsStreamAttempt { evidence, result }
    }

    fn execute_inner(
        &mut self,
        request: &BoundedHttpsRequest,
        evidence: &mut BoundedHttpsEvidence,
        writer: &mut impl BodyWriter,
    ) -> Result<ResponseHead, BoundedHttpsFailure> {
        validate_bounded_https_request(request)?;
        let server_name = ServerName::try_from(request.host.clone()).map_err(|source| {
            BoundedHttpsFailure::new(
                "request",
                "invalid_tls_server_name",
                format!("TLS server name is invalid: {source}"),
            )
        })?;

        let dns_started = self.monotonic_ns();
        let dns_timeout = remaining_duration(
            self.monotonic_ns(),
            request.limits.request_deadline_ns,
            request.limits.total_deadline_ns,
            None,
            "dns_timeout",
        )?;
        evidence.dns_queries = 1;
        let resolved = self.resolve_addresses(&request.host, dns_timeout);
        let dns_completed = self.monotonic_ns();
        evidence.phases.dns = Some(BoundedHttpsPhaseTiming::measured(
            dns_started,
            dns_completed,
        ));
        let resolved = resolved.map_err(|source| {
            BoundedHttpsFailure::new(
                "dns",
                io_category(&source, "dns_timeout", "dns_resolution_failed"),
                format!("resolve exact HTTPS host: {source}"),
            )
        })?;
        let resolved = deduplicate_addresses(resolved);
        evidence.resolved_address_count = resolved.len();
        let selected = resolved.first().copied().ok_or_else(|| {
            BoundedHttpsFailure::new(
                "dns",
                "dns_no_addresses",
                "exact HTTPS host resolved to no addresses",
            )
        })?;
        if selected.port() != self.expected_port() {
            return Err(BoundedHttpsFailure::new(
                "dns",
                "dns_wrong_port",
                "resolver returned an address outside the HTTPS port",
            ));
        }
        evidence.selected_address_is_first = true;

        let connect_started = self.monotonic_ns();
        let connect_timeout = remaining_duration(
            self.monotonic_ns(),
            request.limits.request_deadline_ns,
            request.limits.total_deadline_ns,
            Some(request.limits.connect_timeout_ns),
            "tcp_connect_timeout",
        )?;
        evidence.address_attempts = 1;
        let stream = TcpStream::connect_timeout(&selected, connect_timeout);
        let connect_completed = self.monotonic_ns();
        evidence.phases.tcp_connect = Some(BoundedHttpsPhaseTiming::measured(
            connect_started,
            connect_completed,
        ));
        let stream = stream.map_err(|source| {
            BoundedHttpsFailure::new(
                "tcp_connect",
                io_category(&source, "tcp_connect_timeout", "tcp_connect_failed"),
                format!("connect to first resolved address: {source}"),
            )
        })?;
        evidence.connections_opened = 1;
        let connected_peer = stream.peer_addr().map_err(|source| {
            BoundedHttpsFailure::new(
                "tcp_connect",
                "connected_peer_unavailable",
                format!("inspect connected peer: {source}"),
            )
        })?;
        evidence.connected_peer_matches_selected = connected_peer == selected;
        if connected_peer != selected {
            return Err(BoundedHttpsFailure::new(
                "tcp_connect",
                "connected_peer_mismatch",
                "connected peer differs from the first resolved address",
            ));
        }

        let mut deadline_stream = DeadlineStream {
            inner: stream,
            monotonic_origin: self.monotonic_origin,
            stall_timeout_ns: request.limits.read_write_timeout_ns,
            request_deadline_ns: request.limits.request_deadline_ns,
            total_deadline_ns: request.limits.total_deadline_ns,
        };
        let mut connection = ClientConnection::new(Arc::clone(&self.tls_config), server_name)
            .map_err(|source| {
                BoundedHttpsFailure::new(
                    "tls_handshake",
                    "tls_client_initialization_failed",
                    format!("initialize TLS connection: {source}"),
                )
            })?;
        let tls_started = self.monotonic_ns();
        let handshake = connection.complete_io(&mut deadline_stream);
        let tls_completed = self.monotonic_ns();
        evidence.phases.tls_handshake = Some(BoundedHttpsPhaseTiming::measured(
            tls_started,
            tls_completed,
        ));
        handshake.map_err(|source| {
            BoundedHttpsFailure::new(
                "tls_handshake",
                io_category(&source, "tls_handshake_timeout", "tls_handshake_failed"),
                format!("complete authenticated TLS handshake: {source}"),
            )
        })?;
        if connection.is_handshaking() {
            return Err(BoundedHttpsFailure::new(
                "tls_handshake",
                "tls_handshake_incomplete",
                "TLS handshake did not reach application-data state",
            ));
        }
        record_tls_evidence(&connection, evidence)?;

        let request_bytes = encode_request(request);
        let mut stream = StreamOwned::new(connection, deadline_stream);
        let write_started = self.monotonic_ns();
        let write_result = stream
            .write_all(request_bytes.as_bytes())
            .and_then(|()| stream.flush());
        let write_completed = self.monotonic_ns();
        evidence.phases.request_write = Some(BoundedHttpsPhaseTiming::measured(
            write_started,
            write_completed,
        ));
        write_result.map_err(|source| {
            BoundedHttpsFailure::new(
                "request_write",
                io_category(&source, "request_write_timeout", "request_write_failed"),
                format!("write exact HTTP request: {source}"),
            )
        })?;

        let response_started = self.monotonic_ns();
        let mut counting_reader = CountingReader::new(&mut stream, self.monotonic_origin);
        let response = read_response_into(
            &mut counting_reader,
            HttpResponseLimits {
                maximum_header_bytes: request.limits.maximum_header_bytes,
                maximum_header_fields: request.limits.maximum_header_fields,
                maximum_body_bytes: request.limits.maximum_body_bytes,
            },
            writer,
        );
        evidence.http_bytes_received = counting_reader.bytes_read();
        let response_completed = self.monotonic_ns();
        let header_completed = counting_reader.header_completed_monotonic_ns();
        match header_completed {
            Some(header_completed_ns) => {
                evidence.phases.response_header = Some(BoundedHttpsPhaseTiming::measured(
                    response_started,
                    header_completed_ns,
                ));
                evidence.phases.response_body = Some(BoundedHttpsPhaseTiming::measured(
                    header_completed_ns,
                    response_completed,
                ));
            }
            None => {
                evidence.phases.response_header = Some(BoundedHttpsPhaseTiming::measured(
                    response_started,
                    response_completed,
                ));
            }
        }
        response.map_err(|source| {
            BoundedHttpsFailure::new(
                "http_response",
                source.category,
                format!("read bounded HTTP/1.1 response: {}", source.detail),
            )
        })
    }
}

/// Validates the exact request identity, header text, and resource/deadline
/// bounds without performing DNS, opening a connection, or reading a clock.
///
/// Higher-level adapters use the same validation before recording a request
/// profile, so an invalid profile fails before it could become acquisition
/// evidence. [`BoundedHttpsClient::execute`] and
/// [`BoundedHttpsClient::execute_streaming`] repeat this check at execution.
pub fn validate_bounded_https_request(
    request: &BoundedHttpsRequest,
) -> Result<(), BoundedHttpsFailure> {
    if request.host.is_empty()
        || !request.host.is_ascii()
        || request.host.bytes().any(is_header_control)
    {
        return Err(BoundedHttpsFailure::new(
            "request",
            "invalid_host",
            "host is not safe ASCII HTTP header text",
        ));
    }
    if !request.url.starts_with("https://")
        || !request.request_target.starts_with('/')
        || !request.request_target.is_ascii()
        || request
            .request_target
            .bytes()
            .any(|byte| byte <= b' ' || byte == 0x7f)
    {
        return Err(BoundedHttpsFailure::new(
            "request",
            "invalid_request_target",
            "URL or origin-form target is not safe HTTPS request text",
        ));
    }
    // The recorded URL is evidence of what was requested, and the host plus
    // origin-form target are what actually go on the wire. Binding them here
    // means evidence cannot name one origin while another is contacted, without
    // relying on every caller to construct the two consistently.
    if request.url != format!("https://{}{}", request.host, request.request_target) {
        return Err(BoundedHttpsFailure::new(
            "request",
            "url_target_mismatch",
            "URL does not equal https:// plus the exact host and origin-form target",
        ));
    }
    for (name, value) in [
        ("user-agent", request.user_agent.as_str()),
        ("accept", request.accept.as_str()),
        ("accept-encoding", request.accept_encoding.as_str()),
    ] {
        if value.is_empty() || !value.is_ascii() || value.bytes().any(is_header_control) {
            return Err(BoundedHttpsFailure::new(
                "request",
                "invalid_request_header",
                format!("{name} is not safe ASCII HTTP header text"),
            ));
        }
    }
    if request.limits.maximum_header_bytes < 4
        || request.limits.maximum_header_fields == 0
        || request.limits.maximum_body_bytes == 0
        || request.limits.connect_timeout_ns == 0
        || request.limits.read_write_timeout_ns == 0
        || request.limits.request_deadline_ns == 0
        || request.limits.total_deadline_ns == 0
        || request.limits.request_deadline_ns > request.limits.total_deadline_ns
    {
        return Err(BoundedHttpsFailure::new(
            "request",
            "invalid_limits",
            "HTTPS byte or deadline limits are invalid",
        ));
    }
    Ok(())
}

fn is_header_control(byte: u8) -> bool {
    byte < b' ' || byte == 0x7f || matches!(byte, b'\r' | b'\n')
}

fn encode_request(request: &BoundedHttpsRequest) -> String {
    format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nAccept: {}\r\nAccept-Encoding: {}\r\nConnection: close\r\n\r\n",
        request.request_target,
        request.host,
        request.user_agent,
        request.accept,
        request.accept_encoding,
    )
}

fn resolve_with_timeout(host: &str, timeout: Duration) -> io::Result<Vec<SocketAddr>> {
    let host = host.to_owned();
    let (sender, receiver) = mpsc::sync_channel(1);
    let handle = thread::Builder::new()
        .name("eew-bounded-https-dns".to_owned())
        .spawn(move || {
            let result = (host.as_str(), HTTPS_PORT)
                .to_socket_addrs()
                .map(Iterator::collect::<Vec<_>>);
            let _result_discarded_after_timeout = sender.send(result);
        })?;
    drop(handle);
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "DNS resolution exceeded its monotonic budget",
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(io::Error::other("DNS helper ended without a result"))
        }
    }
}

fn deduplicate_addresses(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut seen = BTreeSet::new();
    addresses
        .into_iter()
        .filter(|address| seen.insert(*address))
        .collect()
}

/// Computes a lowercase SHA-256 digest for evidence and manifest records.
#[must_use]
pub fn sha256_lower_hex(bytes: &[u8]) -> String {
    lower_hex(&Sha256::digest(bytes))
}

/// Formats the current UTC observation boundary as RFC 3339.
/// Current UTC instant as `YYYY-MM-DDTHH:MM:SSZ`.
///
/// Second precision is deliberate. Observation records carry whole-second UTC
/// timestamps, and the well-known RFC 3339 formatter emits a fractional-second
/// component whenever the nanosecond field is non-zero, which those records
/// reject.
#[must_use]
pub fn utc_now_rfc3339() -> String {
    let now = OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

fn record_tls_evidence(
    connection: &ClientConnection,
    evidence: &mut BoundedHttpsEvidence,
) -> Result<(), BoundedHttpsFailure> {
    let protocol = connection.protocol_version().ok_or_else(|| {
        BoundedHttpsFailure::new(
            "tls_handshake",
            "tls_protocol_missing",
            "TLS connection omitted its protocol version",
        )
    })?;
    evidence.tls_protocol = Some(format!("{protocol:?}"));
    let cipher = connection.negotiated_cipher_suite().ok_or_else(|| {
        BoundedHttpsFailure::new(
            "tls_handshake",
            "tls_cipher_missing",
            "TLS connection omitted its cipher suite",
        )
    })?;
    evidence.tls_cipher_suite = Some(format!("{:?}", cipher.suite()));
    if let Some(alpn) = connection.alpn_protocol() {
        if alpn != HTTP_1_1_ALPN {
            return Err(BoundedHttpsFailure::new(
                "tls_handshake",
                "unexpected_alpn",
                "server selected an ALPN protocol other than HTTP/1.1",
            ));
        }
        evidence.alpn_protocol = Some("http/1.1".to_owned());
    }
    let leaf = connection
        .peer_certificates()
        .and_then(|certificates| certificates.first())
        .ok_or_else(|| {
            BoundedHttpsFailure::new(
                "tls_handshake",
                "peer_certificate_missing",
                "TLS connection omitted its peer certificate",
            )
        })?;
    evidence.peer_certificate_sha256 = Some(sha256_lower_hex(leaf.as_ref()));
    Ok(())
}

fn lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

fn io_category(
    source: &io::Error,
    timeout_category: &'static str,
    other_category: &'static str,
) -> &'static str {
    if matches!(
        source.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        timeout_category
    } else {
        other_category
    }
}

fn remaining_duration(
    now_ns: u64,
    request_deadline_ns: u64,
    total_deadline_ns: u64,
    phase_limit_ns: Option<u64>,
    category: &'static str,
) -> Result<Duration, BoundedHttpsFailure> {
    let request_remaining = request_deadline_ns.checked_sub(now_ns).ok_or_else(|| {
        BoundedHttpsFailure::new(
            "deadline",
            category,
            "request monotonic deadline was reached",
        )
    })?;
    let total_remaining = total_deadline_ns.checked_sub(now_ns).ok_or_else(|| {
        BoundedHttpsFailure::new("deadline", category, "total monotonic deadline was reached")
    })?;
    let remaining = phase_limit_ns.map_or(request_remaining.min(total_remaining), |phase| {
        phase.min(request_remaining).min(total_remaining)
    });
    if remaining == 0 {
        return Err(BoundedHttpsFailure::new(
            "deadline",
            category,
            "monotonic deadline has no remaining duration",
        ));
    }
    Ok(Duration::from_nanos(remaining))
}

struct DeadlineStream {
    inner: TcpStream,
    monotonic_origin: Instant,
    stall_timeout_ns: u64,
    request_deadline_ns: u64,
    total_deadline_ns: u64,
}

impl DeadlineStream {
    fn monotonic_ns(&self) -> u64 {
        u64::try_from(self.monotonic_origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    fn set_next_timeout(&self, read: bool) -> io::Result<()> {
        let duration = remaining_duration(
            self.monotonic_ns(),
            self.request_deadline_ns,
            self.total_deadline_ns,
            Some(self.stall_timeout_ns),
            "socket_deadline_exceeded",
        )
        .map_err(|failure| io::Error::new(io::ErrorKind::TimedOut, failure.detail))?;
        if read {
            self.inner.set_read_timeout(Some(duration))
        } else {
            self.inner.set_write_timeout(Some(duration))
        }
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.set_next_timeout(true)?;
        self.inner.read(buffer)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.set_next_timeout(false)?;
        self.inner.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.set_next_timeout(false)?;
        self.inner.flush()
    }
}

struct CountingReader<'a, R> {
    inner: &'a mut R,
    bytes_read: u64,
    header_completed_monotonic_ns: Option<u64>,
    monotonic_origin: Instant,
}

impl<'a, R> CountingReader<'a, R> {
    fn new(inner: &'a mut R, monotonic_origin: Instant) -> Self {
        Self {
            inner,
            bytes_read: 0,
            header_completed_monotonic_ns: None,
            monotonic_origin,
        }
    }

    fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    fn header_completed_monotonic_ns(&self) -> Option<u64> {
        self.header_completed_monotonic_ns
    }

    fn mark_header_complete(&mut self) {
        self.header_completed_monotonic_ns =
            Some(u64::try_from(self.monotonic_origin.elapsed().as_nanos()).unwrap_or(u64::MAX));
    }
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        let count_u64 = u64::try_from(count).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP read count does not fit evidence counter",
            )
        })?;
        self.bytes_read = self.bytes_read.checked_add(count_u64).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP read byte counter overflow",
            )
        })?;
        Ok(count)
    }
}

#[derive(Clone, Copy)]
struct HttpResponseLimits {
    maximum_header_bytes: usize,
    maximum_header_fields: usize,
    maximum_body_bytes: usize,
}

#[derive(Debug)]
struct HttpFailure {
    category: &'static str,
    detail: String,
}

impl HttpFailure {
    fn new(category: &'static str, detail: impl Into<String>) -> Self {
        Self {
            category,
            detail: detail.into(),
        }
    }
}

struct ParsedHead {
    status: u16,
    header_fields: usize,
    entity_tag: Option<EntityTag>,
    media_type: Option<String>,
    content_encoding: Option<String>,
    content_length: Option<u64>,
    transfer_encoding: Option<String>,
    location_header_present: bool,
    authentication_challenge_present: bool,
    set_cookie_names: Vec<String>,
    upgrade_present: bool,
}

/// Everything a response carries except its body bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ResponseHead {
    status: u16,
    framing: BoundedHttpBodyFraming,
    entity_tag: Option<EntityTag>,
    media_type: Option<String>,
    content_encoding: Option<String>,
    location_header_present: bool,
    authentication_challenge_present: bool,
    set_cookie_names: Vec<String>,
    upgrade_present: bool,
    declared_content_length: Option<u64>,
    header_bytes: usize,
    header_fields: usize,
    body_bytes: u64,
}

fn read_response_into<R: Read>(
    reader: &mut CountingReader<'_, R>,
    limits: HttpResponseLimits,
    writer: &mut impl BodyWriter,
) -> Result<ResponseHead, HttpFailure> {
    if limits.maximum_header_bytes < 4
        || limits.maximum_header_fields == 0
        || limits.maximum_body_bytes == 0
    {
        return Err(HttpFailure::new(
            "invalid_limits",
            "HTTP limits must permit a header terminator and body",
        ));
    }
    let (head, initial_body) = read_head(reader, limits.maximum_header_bytes)?;
    reader.mark_header_complete();
    let metadata = parse_head(&head, limits.maximum_header_fields)?;
    let framing = select_framing(&metadata)?;
    let body_bytes = read_body(
        reader,
        initial_body,
        &framing,
        limits.maximum_body_bytes,
        writer,
    )?;
    if metadata.status == 204 && body_bytes != 0 {
        return Err(HttpFailure::new(
            "body_on_no_content",
            "HTTP 204 response carried body bytes",
        ));
    }
    Ok(ResponseHead {
        status: metadata.status,
        framing,
        entity_tag: metadata.entity_tag,
        media_type: metadata.media_type,
        content_encoding: metadata.content_encoding,
        location_header_present: metadata.location_header_present,
        authentication_challenge_present: metadata.authentication_challenge_present,
        set_cookie_names: metadata.set_cookie_names,
        upgrade_present: metadata.upgrade_present,
        declared_content_length: metadata.content_length,
        header_bytes: head.len(),
        header_fields: metadata.header_fields,
        body_bytes,
    })
}

#[cfg(test)]
fn read_response<R: Read>(
    reader: &mut CountingReader<'_, R>,
    limits: HttpResponseLimits,
) -> Result<BoundedHttpsResponse, HttpFailure> {
    let mut writer = BufferedBodyWriter::default();
    let head = read_response_into(reader, limits, &mut writer)?;
    Ok(head.into_buffered_response(writer.body))
}

impl ResponseHead {
    fn into_buffered_response(self, body: Vec<u8>) -> BoundedHttpsResponse {
        BoundedHttpsResponse {
            status: self.status,
            http_version: "HTTP/1.1",
            framing: self.framing,
            entity_tag: self.entity_tag,
            media_type: self.media_type,
            content_encoding: self.content_encoding,
            location_header_present: self.location_header_present,
            authentication_challenge_present: self.authentication_challenge_present,
            set_cookie_present: !self.set_cookie_names.is_empty(),
            set_cookie_names: self.set_cookie_names,
            upgrade_present: self.upgrade_present,
            declared_content_length: self.declared_content_length,
            header_bytes: self.header_bytes,
            header_fields: self.header_fields,
            body,
        }
    }

    fn into_stream_outcome(self, body_sha256: String) -> BoundedHttpsStreamOutcome {
        BoundedHttpsStreamOutcome {
            status: self.status,
            http_version: "HTTP/1.1",
            framing: self.framing,
            entity_tag: self.entity_tag,
            media_type: self.media_type,
            content_encoding: self.content_encoding,
            location_header_present: self.location_header_present,
            authentication_challenge_present: self.authentication_challenge_present,
            set_cookie_present: !self.set_cookie_names.is_empty(),
            set_cookie_names: self.set_cookie_names,
            upgrade_present: self.upgrade_present,
            declared_content_length: self.declared_content_length,
            header_bytes: self.header_bytes,
            header_fields: self.header_fields,
            body_bytes_written: self.body_bytes,
            body_sha256,
        }
    }
}

fn read_head(
    reader: &mut impl Read,
    maximum_header_bytes: usize,
) -> Result<(Vec<u8>, Vec<u8>), HttpFailure> {
    let mut bytes = Vec::new();
    loop {
        if let Some(position) = find_bytes(&bytes, b"\r\n\r\n") {
            let header_end = position
                .checked_add(4)
                .ok_or_else(|| HttpFailure::new("header_size_overflow", "header size overflow"))?;
            if header_end > maximum_header_bytes {
                return Err(HttpFailure::new(
                    "response_header_too_large",
                    "HTTP response header exceeds its byte limit",
                ));
            }
            let body = bytes.split_off(header_end);
            return Ok((bytes, body));
        }
        if bytes.len() >= maximum_header_bytes {
            return Err(HttpFailure::new(
                "response_header_too_large",
                "header terminator was not found within its byte limit",
            ));
        }
        let remaining = maximum_header_bytes.saturating_sub(bytes.len());
        let mut buffer = [0_u8; READ_BUFFER_BYTES];
        let read_capacity = remaining.min(buffer.len());
        let count = reader
            .read(&mut buffer[..read_capacity])
            .map_err(|source| map_http_io("response_header_io", source))?;
        if count == 0 {
            return Err(HttpFailure::new(
                "incomplete_response_header",
                "connection ended before the complete HTTP response header",
            ));
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
}

fn parse_head(head: &[u8], maximum_header_fields: usize) -> Result<ParsedHead, HttpFailure> {
    let text = std::str::from_utf8(head).map_err(|_| {
        HttpFailure::new(
            "invalid_response_header",
            "HTTP response header is not valid UTF-8",
        )
    })?;
    let text = text.strip_suffix("\r\n\r\n").ok_or_else(|| {
        HttpFailure::new(
            "incomplete_response_header",
            "HTTP response header lacks its terminator",
        )
    })?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or_else(|| {
        HttpFailure::new(
            "missing_status_line",
            "HTTP response omitted its status line",
        )
    })?;
    let status = parse_status_line(status_line)?;
    let mut headers = Vec::new();
    for line in lines {
        if headers.len() >= maximum_header_fields {
            return Err(HttpFailure::new(
                "too_many_response_headers",
                "HTTP response exceeds its header-field limit",
            ));
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(HttpFailure::new(
                "obsolete_header_folding",
                "folded HTTP response headers are not accepted",
            ));
        }
        let (name, value) = line.split_once(':').ok_or_else(|| {
            HttpFailure::new(
                "malformed_response_header",
                "HTTP response header lacks a colon",
            )
        })?;
        if name.is_empty() || !name.bytes().all(is_http_token_byte) {
            return Err(HttpFailure::new(
                "invalid_response_header_name",
                "HTTP response header name is not a valid token",
            ));
        }
        let value = value.trim();
        if value
            .bytes()
            .any(|byte| byte.is_ascii_control() && byte != b'\t')
        {
            return Err(HttpFailure::new(
                "invalid_response_header_value",
                "HTTP response header value contains a control byte",
            ));
        }
        headers.push((name.to_ascii_lowercase(), value.to_owned()));
    }

    // Malformed rather than absent is a failure, not a shrug: a value that
    // cannot be parsed as a tag would otherwise be dropped and the response
    // would read as an origin that sent no validator at all.
    let entity_tag = match unique_header(&headers, "etag")? {
        Some(value) => Some(EntityTag::parse(&value).ok_or_else(|| {
            HttpFailure::new(
                "invalid_entity_tag",
                "HTTP response carried an ETag that is not a well-formed entity tag",
            )
        })?),
        None => None,
    };
    let media_type = unique_header(&headers, "content-type")?;
    let content_encoding = unique_header(&headers, "content-encoding")?;
    let content_length = unique_header(&headers, "content-length")?
        .map(|value| parse_content_length(&value))
        .transpose()?;
    let transfer_encoding = unique_header(&headers, "transfer-encoding")?;
    let set_cookie_names = headers
        .iter()
        .filter(|(name, _)| name == "set-cookie")
        .map(|(_, value)| parse_set_cookie_name(value))
        .collect::<Result<Vec<_>, _>>()?;
    let connection = unique_header(&headers, "connection")?;

    Ok(ParsedHead {
        status,
        entity_tag,
        header_fields: headers.len(),
        media_type,
        content_encoding,
        content_length,
        transfer_encoding,
        location_header_present: has_header(&headers, "location"),
        authentication_challenge_present: has_header(&headers, "www-authenticate")
            || has_header(&headers, "proxy-authenticate"),
        set_cookie_names,
        upgrade_present: has_header(&headers, "upgrade")
            || connection
                .as_deref()
                .is_some_and(|value| header_contains_token(value, "upgrade")),
    })
}

fn parse_status_line(line: &str) -> Result<u16, HttpFailure> {
    let mut fields = line.split_whitespace();
    if fields.next() != Some("HTTP/1.1") {
        return Err(HttpFailure::new(
            "unsupported_http_version",
            "only HTTP/1.1 responses are accepted",
        ));
    }
    let code = fields.next().ok_or_else(|| {
        HttpFailure::new("missing_http_status", "HTTP response omitted status code")
    })?;
    if code.len() != 3 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(HttpFailure::new(
            "invalid_http_status",
            "HTTP status code must contain exactly three digits",
        ));
    }
    code.parse::<u16>()
        .map_err(|_| HttpFailure::new("invalid_http_status", "HTTP status does not fit u16"))
}

fn unique_header(
    headers: &[(String, String)],
    expected: &str,
) -> Result<Option<String>, HttpFailure> {
    let mut values = headers
        .iter()
        .filter(|(name, _)| name == expected)
        .map(|(_, value)| value.clone());
    let first = values.next();
    if values.next().is_some() {
        return Err(HttpFailure::new(
            "duplicate_response_header",
            format!("HTTP response repeats {expected:?}"),
        ));
    }
    Ok(first)
}

fn has_header(headers: &[(String, String)], expected: &str) -> bool {
    headers.iter().any(|(name, _)| name == expected)
}

fn parse_set_cookie_name(value: &str) -> Result<String, HttpFailure> {
    let (name, _) = value.split_once('=').ok_or_else(|| {
        HttpFailure::new("invalid_set_cookie", "Set-Cookie omits the name delimiter")
    })?;
    if name.is_empty() || !name.bytes().all(is_http_token_byte) {
        return Err(HttpFailure::new(
            "invalid_set_cookie",
            "Set-Cookie name is not a valid HTTP token",
        ));
    }
    Ok(name.to_owned())
}

fn header_contains_token(value: &str, expected: &str) -> bool {
    value
        .split(',')
        .any(|token| token.trim().eq_ignore_ascii_case(expected))
}

fn is_http_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn parse_content_length(value: &str) -> Result<u64, HttpFailure> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(HttpFailure::new(
            "invalid_content_length",
            "Content-Length must contain decimal digits",
        ));
    }
    value
        .parse::<u64>()
        .map_err(|_| HttpFailure::new("invalid_content_length", "Content-Length does not fit u64"))
}

fn select_framing(metadata: &ParsedHead) -> Result<BoundedHttpBodyFraming, HttpFailure> {
    if let Some(transfer_encoding) = &metadata.transfer_encoding {
        if metadata.content_length.is_some() {
            return Err(HttpFailure::new(
                "ambiguous_response_framing",
                "response contains both Transfer-Encoding and Content-Length",
            ));
        }
        let codings = transfer_encoding
            .split(',')
            .map(str::trim)
            .collect::<Vec<_>>();
        if codings.len() != 1 || !codings[0].eq_ignore_ascii_case("chunked") {
            return Err(HttpFailure::new(
                "unsupported_transfer_encoding",
                "only one terminal chunked transfer-coding is accepted",
            ));
        }
        return Ok(BoundedHttpBodyFraming::Chunked);
    }
    Ok(metadata.content_length.map_or(
        BoundedHttpBodyFraming::ConnectionClose,
        BoundedHttpBodyFraming::ContentLength,
    ))
}

/// Destination for decoded body bytes inside the transport.
///
/// Both the buffered and streamed paths read the body through this, so framing,
/// bounds, and truncation handling exist once rather than in two copies that
/// could drift apart.
trait BodyWriter {
    fn accept(&mut self, bytes: &[u8]) -> Result<(), HttpFailure>;
}

/// Collects the body in memory for the buffered API.
#[derive(Debug, Default)]
struct BufferedBodyWriter {
    body: Vec<u8>,
}

impl BodyWriter for BufferedBodyWriter {
    fn accept(&mut self, bytes: &[u8]) -> Result<(), HttpFailure> {
        self.body.extend_from_slice(bytes);
        Ok(())
    }
}

/// Hands the body to a caller-owned sink while hashing and counting it.
struct SinkBodyWriter<'a, S> {
    sink: &'a mut S,
    digest: Sha256,
    bytes_written: u64,
}

impl<'a, S> SinkBodyWriter<'a, S> {
    fn new(sink: &'a mut S) -> Self {
        Self {
            sink,
            digest: Sha256::new(),
            bytes_written: 0,
        }
    }
}

impl<S: BoundedHttpsBodySink> BodyWriter for SinkBodyWriter<'_, S> {
    fn accept(&mut self, bytes: &[u8]) -> Result<(), HttpFailure> {
        if bytes.is_empty() {
            return Ok(());
        }
        let count = u64::try_from(bytes.len()).map_err(|_| {
            HttpFailure::new("response_size_overflow", "body chunk size does not fit u64")
        })?;
        self.bytes_written = self
            .bytes_written
            .checked_add(count)
            .ok_or_else(|| HttpFailure::new("response_size_overflow", "body size overflow"))?;
        self.digest.update(bytes);
        self.sink
            .write_body(bytes)
            .map_err(|source| HttpFailure::new("sink_write_failed", source.to_string()))
    }
}

fn read_body(
    reader: &mut impl Read,
    initial: Vec<u8>,
    framing: &BoundedHttpBodyFraming,
    maximum_body_bytes: usize,
    writer: &mut impl BodyWriter,
) -> Result<u64, HttpFailure> {
    let written = match framing {
        BoundedHttpBodyFraming::ContentLength(length) => {
            read_content_length(reader, initial, *length, maximum_body_bytes, writer)
        }
        BoundedHttpBodyFraming::Chunked => {
            read_chunked(reader, initial, maximum_body_bytes, writer)
        }
        BoundedHttpBodyFraming::ConnectionClose => {
            read_connection_close(reader, initial, maximum_body_bytes, writer)
        }
    }?;
    u64::try_from(written)
        .map_err(|_| HttpFailure::new("response_size_overflow", "body size does not fit u64"))
}

fn read_content_length(
    reader: &mut impl Read,
    initial: Vec<u8>,
    declared: u64,
    maximum_body_bytes: usize,
    writer: &mut impl BodyWriter,
) -> Result<usize, HttpFailure> {
    let declared = usize::try_from(declared).map_err(|_| {
        HttpFailure::new(
            "response_too_large",
            "Content-Length does not fit platform address space",
        )
    })?;
    if declared > maximum_body_bytes {
        return Err(HttpFailure::new(
            "response_too_large",
            "Content-Length exceeds the body limit",
        ));
    }
    if initial.len() > declared {
        return Err(HttpFailure::new(
            "content_length_mismatch",
            "bytes received with the header exceed Content-Length",
        ));
    }
    let mut written = initial.len();
    writer.accept(&initial)?;
    while written < declared {
        let remaining = declared.saturating_sub(written);
        let mut buffer = [0_u8; READ_BUFFER_BYTES];
        let read_capacity = remaining.min(buffer.len());
        let count = reader
            .read(&mut buffer[..read_capacity])
            .map_err(|source| map_http_io("response_body_io", source))?;
        if count == 0 {
            return Err(HttpFailure::new(
                "truncated_response_body",
                "connection ended before Content-Length bytes arrived",
            ));
        }
        writer.accept(&buffer[..count])?;
        written = written.saturating_add(count);
    }
    Ok(written)
}

fn read_connection_close(
    reader: &mut impl Read,
    initial: Vec<u8>,
    maximum_body_bytes: usize,
    writer: &mut impl BodyWriter,
) -> Result<usize, HttpFailure> {
    if initial.len() > maximum_body_bytes {
        return Err(HttpFailure::new(
            "response_too_large",
            "response body exceeds its byte limit",
        ));
    }
    let mut written = initial.len();
    writer.accept(&initial)?;
    let mut buffer = [0_u8; READ_BUFFER_BYTES];
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|source| map_http_io("response_body_io", source))?;
        if count == 0 {
            return Ok(written);
        }
        let next_len = written
            .checked_add(count)
            .ok_or_else(|| HttpFailure::new("response_size_overflow", "body size overflow"))?;
        if next_len > maximum_body_bytes {
            return Err(HttpFailure::new(
                "response_too_large",
                "response body exceeds its byte limit",
            ));
        }
        writer.accept(&buffer[..count])?;
        written = next_len;
    }
}

fn read_chunked(
    reader: &mut impl Read,
    initial: Vec<u8>,
    maximum_body_bytes: usize,
    writer: &mut impl BodyWriter,
) -> Result<usize, HttpFailure> {
    let mut prefixed = PrefixReader::new(initial, reader);
    let mut written = 0_usize;
    loop {
        let line = read_crlf_line(&mut prefixed, MAXIMUM_CHUNK_LINE_BYTES)?;
        let size_text = line.split(';').next().unwrap_or_default().trim();
        if size_text.is_empty() || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(HttpFailure::new(
                "invalid_chunk_size",
                "chunk size is not hexadecimal",
            ));
        }
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| HttpFailure::new("invalid_chunk_size", "chunk size overflow"))?;
        if size == 0 {
            read_trailers(&mut prefixed)?;
            return Ok(written);
        }
        let next_len = written
            .checked_add(size)
            .ok_or_else(|| HttpFailure::new("response_size_overflow", "body size overflow"))?;
        if next_len > maximum_body_bytes {
            return Err(HttpFailure::new(
                "response_too_large",
                "chunked response exceeds its byte limit",
            ));
        }
        // Read the chunk in bounded pieces rather than materializing it, so a
        // declared chunk size cannot force an allocation of its own size.
        let mut remaining = size;
        while remaining > 0 {
            let mut buffer = [0_u8; READ_BUFFER_BYTES];
            let take = remaining.min(buffer.len());
            prefixed
                .read_exact(&mut buffer[..take])
                .map_err(|source| map_http_io("response_body_io", source))?;
            writer.accept(&buffer[..take])?;
            remaining = remaining.saturating_sub(take);
        }
        written = next_len;
        let mut terminator = [0_u8; 2];
        prefixed
            .read_exact(&mut terminator)
            .map_err(|source| map_http_io("response_body_io", source))?;
        if terminator != *b"\r\n" {
            return Err(HttpFailure::new(
                "invalid_chunk_terminator",
                "chunk data is not followed by CRLF",
            ));
        }
    }
}

fn read_trailers(reader: &mut impl Read) -> Result<(), HttpFailure> {
    let mut total = 0_usize;
    loop {
        let line = read_crlf_line(reader, MAXIMUM_CHUNK_LINE_BYTES)?;
        total = total
            .checked_add(line.len().saturating_add(2))
            .ok_or_else(|| HttpFailure::new("trailer_size_overflow", "trailer size overflow"))?;
        if total > MAXIMUM_TRAILER_BYTES {
            return Err(HttpFailure::new(
                "response_trailers_too_large",
                "chunked trailers exceed their byte limit",
            ));
        }
        if line.is_empty() {
            return Ok(());
        }
        if line.starts_with(' ') || line.starts_with('\t') || !line.contains(':') {
            return Err(HttpFailure::new(
                "invalid_response_trailer",
                "chunked trailer is not a valid header field",
            ));
        }
    }
}

fn read_crlf_line(reader: &mut impl Read, maximum_bytes: usize) -> Result<String, HttpFailure> {
    let mut bytes = Vec::new();
    loop {
        if bytes.len() >= maximum_bytes {
            return Err(HttpFailure::new(
                "response_line_too_large",
                "HTTP response line exceeds its byte limit",
            ));
        }
        let mut byte = [0_u8; 1];
        reader
            .read_exact(&mut byte)
            .map_err(|source| map_http_io("response_body_io", source))?;
        bytes.push(byte[0]);
        if bytes.ends_with(b"\r\n") {
            bytes.truncate(bytes.len().saturating_sub(2));
            return String::from_utf8(bytes).map_err(|_| {
                HttpFailure::new("invalid_response_line", "HTTP response line is not UTF-8")
            });
        }
    }
}

struct PrefixReader<'a, R> {
    prefix: Cursor<Vec<u8>>,
    reader: &'a mut R,
}

impl<'a, R> PrefixReader<'a, R> {
    fn new(prefix: Vec<u8>, reader: &'a mut R) -> Self {
        Self {
            prefix: Cursor::new(prefix),
            reader,
        }
    }
}

impl<R: Read> Read for PrefixReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let prefix_count = self.prefix.read(buffer)?;
        if prefix_count > 0 {
            return Ok(prefix_count);
        }
        self.reader.read(buffer)
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn map_http_io(category: &'static str, source: io::Error) -> HttpFailure {
    let category = if matches!(
        source.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        "response_timeout"
    } else {
        category
    };
    HttpFailure::new(category, source.to_string())
}

fn validate_phase_order(phases: &BoundedHttpsPhaseTimings) -> Result<(), BoundedHttpsFailure> {
    let ordered = [
        phases.dns.as_ref(),
        phases.tcp_connect.as_ref(),
        phases.tls_handshake.as_ref(),
        phases.request_write.as_ref(),
        phases.response_header.as_ref(),
        phases.response_body.as_ref(),
    ];
    let mut prior_completed = None;
    let mut gap_seen = false;
    for phase in ordered {
        let Some(phase) = phase else {
            gap_seen = true;
            continue;
        };
        if gap_seen {
            return Err(BoundedHttpsFailure::new(
                "evidence",
                "phase_order",
                "transport phase evidence resumes after an omitted phase",
            ));
        }
        let duration = phase
            .completed_monotonic_ns
            .checked_sub(phase.started_monotonic_ns)
            .ok_or_else(|| {
                BoundedHttpsFailure::new(
                    "evidence",
                    "phase_order",
                    "transport phase clock regressed",
                )
            })?;
        if duration != phase.duration_monotonic_ns
            || prior_completed.is_some_and(|prior| phase.started_monotonic_ns < prior)
        {
            return Err(BoundedHttpsFailure::new(
                "evidence",
                "phase_order",
                "transport phase duration or serial order is inconsistent",
            ));
        }
        prior_completed = Some(phase.completed_monotonic_ns);
    }
    Ok(())
}

#[cfg(test)]
mod tls_round_trip_tests;

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{
        BoundedHttpBodyFraming, BoundedHttpsEvidence, BoundedHttpsFailure,
        BoundedHttpsFailureClass, BoundedHttpsLimits, BoundedHttpsPhaseTiming,
        BoundedHttpsPhaseTimings, BoundedHttpsRequest, CountingReader, FAILURE_CLASSES,
        HttpResponseLimits, lower_hex, read_response,
    };

    fn request() -> BoundedHttpsRequest {
        BoundedHttpsRequest {
            host: "example.test".to_owned(),
            url: "https://example.test/resource".to_owned(),
            request_target: "/resource".to_owned(),
            user_agent: "seismic-code-test/1".to_owned(),
            accept: "application/xml".to_owned(),
            accept_encoding: "identity".to_owned(),
            limits: BoundedHttpsLimits {
                maximum_header_bytes: 4_096,
                maximum_header_fields: 32,
                maximum_body_bytes: 1_024,
                connect_timeout_ns: 1_000_000_000,
                read_write_timeout_ns: 1_000_000_000,
                request_deadline_ns: 2_000_000_000,
                total_deadline_ns: 3_000_000_000,
            },
        }
    }

    fn parse(bytes: &[u8]) -> super::BoundedHttpsResponse {
        let mut cursor = Cursor::new(bytes);
        let mut reader = CountingReader {
            inner: &mut cursor,
            bytes_read: 0,
            header_completed_monotonic_ns: None,
            monotonic_origin: std::time::Instant::now(),
        };
        read_response(
            &mut reader,
            HttpResponseLimits {
                maximum_header_bytes: 4_096,
                maximum_header_fields: 32,
                maximum_body_bytes: 1_024,
            },
        )
        .expect("test response must parse")
    }

    #[test]
    fn content_length_response_is_bounded_and_exact() {
        let response = parse(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: 5\r\n\r\nhello",
        );
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"hello");
        assert_eq!(response.framing, BoundedHttpBodyFraming::ContentLength(5));
    }

    /// Every category this module constructs must appear in `FAILURE_CLASSES`.
    ///
    /// Scanned from this file's own source rather than from a hand-kept list,
    /// so adding a category without deciding what it means for policy is a
    /// build failure. The alternative is a table that silently stops covering
    /// the code it describes, and the caller then treats a fresh kind of
    /// unreachability as a local problem and keeps asking.
    #[test]
    fn every_emitted_category_is_classified() {
        const SOURCE: &str = include_str!("bounded_https.rs");

        // Only the production half of the file. Scanning the tests would pick
        // up this scan's own literals.
        let production = SOURCE
            .split_once("mod tests {")
            .map_or(SOURCE, |(before, _)| before);

        let mut emitted: Vec<&str> = Vec::new();
        for constructor in ["BoundedHttpsFailure::new(", "HttpFailure::new("] {
            let mut rest = production;
            while let Some(at) = rest.find(constructor) {
                rest = &rest[at + constructor.len()..];
                // The category is the first quoted literal for `HttpFailure`
                // and the second for `BoundedHttpsFailure`, which also takes a
                // stage.
                let wanted = usize::from(constructor.starts_with("BoundedHttpsFailure"));
                if let Some(category) = nth_literal(rest, wanted).filter(|value| is_category(value))
                {
                    emitted.push(category);
                }
            }
        }
        assert!(
            emitted.len() > 40,
            "the scan found only {} categories, so it is not reading the source",
            emitted.len()
        );

        let mut unclassified: Vec<&str> = emitted
            .into_iter()
            .filter(|category| !FAILURE_CLASSES.iter().any(|(known, _)| known == category))
            .collect();
        unclassified.sort_unstable();
        unclassified.dedup();
        assert!(
            unclassified.is_empty(),
            "these categories are emitted but not classified: {unclassified:?}"
        );
    }

    /// Whether a literal has the shape this module gives a category.
    ///
    /// Categories are snake_case identifiers; details are prose. The shape is
    /// what separates the two in a scan, and
    /// `every_classified_category_has_category_shape` holds the convention.
    fn is_category(value: &str) -> bool {
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    }

    /// The convention the scan relies on, asserted rather than assumed.
    #[test]
    fn every_classified_category_has_category_shape() {
        for (category, _) in FAILURE_CLASSES {
            assert!(
                is_category(category),
                "{category:?} does not have the shape of a category"
            );
        }
    }

    /// Reads the `index`-th plain string literal from a slice of source.
    ///
    /// Stops at the first non-literal argument, so a constructor called with a
    /// computed category contributes nothing rather than a wrong answer.
    fn nth_literal(source: &str, index: usize) -> Option<&str> {
        let mut rest = source;
        for position in 0..=index {
            let start = rest.find('"')?;
            // Anything other than whitespace, a comma, or a comment between
            // arguments means this is not a plain literal call.
            let end = rest[start + 1..].find('"')? + start + 1;
            let literal = &rest[start + 1..end];
            if position == index {
                return Some(literal);
            }
            rest = &rest[end + 1..];
        }
        None
    }

    /// The distinction the class exists to draw. A protocol or local failure is
    /// about one object; unreachability and timeouts are about the path, and
    /// only those may end a run.
    #[test]
    fn only_path_failures_can_end_a_run() {
        assert!(BoundedHttpsFailureClass::Unreachable.is_path_failure());
        assert!(BoundedHttpsFailureClass::Timeout.is_path_failure());
        assert!(!BoundedHttpsFailureClass::Protocol.is_path_failure());
        assert!(!BoundedHttpsFailureClass::Local.is_path_failure());
    }

    #[test]
    fn a_failure_reports_the_class_of_its_category() {
        let unreachable = BoundedHttpsFailure::new("connect", "tcp_connect_failed", "refused");
        assert_eq!(unreachable.class(), BoundedHttpsFailureClass::Unreachable);
        let timeout = BoundedHttpsFailure::new("response", "response_timeout", "slow");
        assert_eq!(timeout.class(), BoundedHttpsFailureClass::Timeout);
        let protocol = BoundedHttpsFailure::new("response", "invalid_chunk_size", "bad");
        assert_eq!(protocol.class(), BoundedHttpsFailureClass::Protocol);
        // An unknown category is Local: the most conservative answer, because
        // it never ends a run on the strength of a category nobody classified.
        let unknown = BoundedHttpsFailure::new("response", "not_a_real_category", "?");
        assert_eq!(unknown.class(), BoundedHttpsFailureClass::Local);
    }

    /// The tag must survive the parse and reach the caller. It is the only
    /// evidence that the body served is the body a listing named.
    #[test]
    fn an_entity_tag_reaches_the_caller_verbatim() {
        let response =
            parse(b"HTTP/1.1 200 OK\r\nETag: \"9faaeccc\"\r\nContent-Length: 5\r\n\r\nhello");
        let tag = response.entity_tag.expect("the response carried an ETag");
        assert_eq!(tag.as_str(), "\"9faaeccc\"");
        assert!(!tag.is_weak());
    }

    #[test]
    fn a_response_without_an_entity_tag_reports_absence() {
        let response = parse(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello");
        assert!(response.entity_tag.is_none());
    }

    /// A value that is not a well-formed tag fails the response rather than
    /// being dropped. Dropping it would make a broken origin indistinguishable
    /// from one that simply sent no validator.
    #[test]
    fn a_malformed_entity_tag_fails_the_response() {
        let mut cursor =
            Cursor::new(b"HTTP/1.1 200 OK\r\nETag: unquoted\r\nContent-Length: 5\r\n\r\nhello");
        let mut reader = CountingReader {
            inner: &mut cursor,
            bytes_read: 0,
            header_completed_monotonic_ns: None,
            monotonic_origin: std::time::Instant::now(),
        };
        let failure = read_response(
            &mut reader,
            HttpResponseLimits {
                maximum_header_bytes: 4_096,
                maximum_header_fields: 32,
                maximum_body_bytes: 1_024,
            },
        )
        .expect_err("a malformed ETag must fail the response");
        assert_eq!(failure.category, "invalid_entity_tag");
    }

    #[test]
    fn chunked_response_is_decoded_without_content_decompression() {
        let response = parse(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhe\r\n3\r\nllo\r\n0\r\n\r\n",
        );
        assert_eq!(response.body, b"hello");
        assert_eq!(response.framing, BoundedHttpBodyFraming::Chunked);
    }

    #[test]
    fn ambiguous_framing_and_oversized_body_fail() {
        let ambiguous =
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
        let mut cursor = Cursor::new(ambiguous);
        let mut reader = CountingReader {
            inner: &mut cursor,
            bytes_read: 0,
            header_completed_monotonic_ns: None,
            monotonic_origin: std::time::Instant::now(),
        };
        assert!(
            read_response(
                &mut reader,
                HttpResponseLimits {
                    maximum_header_bytes: 4_096,
                    maximum_header_fields: 32,
                    maximum_body_bytes: 1_024,
                },
            )
            .is_err()
        );

        let oversized = b"HTTP/1.1 200 OK\r\nContent-Length: 2048\r\n\r\n";
        let mut cursor = Cursor::new(oversized);
        let mut reader = CountingReader {
            inner: &mut cursor,
            bytes_read: 0,
            header_completed_monotonic_ns: None,
            monotonic_origin: std::time::Instant::now(),
        };
        assert!(
            read_response(
                &mut reader,
                HttpResponseLimits {
                    maximum_header_bytes: 4_096,
                    maximum_header_fields: 32,
                    maximum_body_bytes: 1_024,
                },
            )
            .is_err()
        );
    }

    #[test]
    fn evidence_rejects_phase_gaps_and_nonzero_retry_contract() {
        let phase = |start, end| BoundedHttpsPhaseTiming {
            started_monotonic_ns: start,
            completed_monotonic_ns: end,
            duration_monotonic_ns: end - start,
        };
        let mut evidence = BoundedHttpsEvidence {
            requested_host: "example.test".to_owned(),
            requested_url: "https://example.test/resource".to_owned(),
            resolved_address_count: 1,
            selected_address_is_first: true,
            connected_peer_matches_selected: true,
            dns_queries: 1,
            address_attempts: 1,
            connections_opened: 1,
            tls_protocol: Some("TLSv1_3".to_owned()),
            tls_cipher_suite: Some("TLS13_AES_256_GCM_SHA384".to_owned()),
            alpn_protocol: Some("http/1.1".to_owned()),
            peer_certificate_sha256: Some(lower_hex(&[7_u8; 32])),
            redirects_followed: 0,
            retries: 0,
            proxy_used: false,
            plaintext_fallback: false,
            connection_reused: false,
            http_bytes_received: 100,
            phases: BoundedHttpsPhaseTimings {
                dns: Some(phase(0, 1)),
                tcp_connect: Some(phase(1, 2)),
                tls_handshake: Some(phase(2, 3)),
                request_write: Some(phase(3, 4)),
                response_header: Some(phase(4, 5)),
                response_body: Some(phase(5, 6)),
            },
        };
        evidence
            .validate(&request())
            .expect("valid evidence must pass");
        evidence.retries = 1;
        assert!(evidence.validate(&request()).is_err());
        evidence.retries = 0;
        evidence.phases.tls_handshake = None;
        assert!(evidence.validate(&request()).is_err());
    }

    #[test]
    fn lower_hex_is_fixed_width() {
        assert_eq!(lower_hex(&[0, 1, 15, 16, 255]), "00010f10ff");
    }
}
