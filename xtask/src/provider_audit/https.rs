use std::{
    cell::Cell,
    collections::BTreeSet,
    io::{self, Read, Write},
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
use time::OffsetDateTime;

use super::http1::{self, ParsedResponse, ResponseLimits};
use crate::TaskError;

const HTTPS_PORT: u16 = 443;
const HTTP_1_1_ALPN: &[u8] = b"http/1.1";

pub(crate) trait LiveClock: Send + Sync {
    fn monotonic_ns(&self) -> u64;
    fn utc_now(&self) -> OffsetDateTime;
}

#[derive(Debug)]
pub(crate) struct SystemLiveClock {
    origin: Instant,
}

impl SystemLiveClock {
    pub(crate) fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl LiveClock for SystemLiveClock {
    fn monotonic_ns(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    fn utc_now(&self) -> OffsetDateTime {
        OffsetDateTime::now_utc()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PhaseTiming {
    pub(crate) started_monotonic_ns: u64,
    pub(crate) completed_monotonic_ns: u64,
    pub(crate) duration_monotonic_ns: u64,
}

impl PhaseTiming {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct PhaseTimings {
    pub(crate) dns: Option<PhaseTiming>,
    pub(crate) tcp_connect: Option<PhaseTiming>,
    pub(crate) tls_handshake: Option<PhaseTiming>,
    pub(crate) request_write: Option<PhaseTiming>,
    pub(crate) response_header: Option<PhaseTiming>,
    pub(crate) response_body: Option<PhaseTiming>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RedactedTransportEvidence {
    pub(crate) requested_host: String,
    pub(crate) requested_url: String,
    pub(crate) resolved_address_count: usize,
    pub(crate) selected_address_is_first: bool,
    pub(crate) connected_peer_matches_selected: bool,
    pub(crate) dns_queries: u8,
    pub(crate) address_attempts: u8,
    pub(crate) connections_opened: u8,
    pub(crate) tls_protocol: Option<String>,
    pub(crate) tls_cipher_suite: Option<String>,
    pub(crate) alpn_protocol: Option<String>,
    pub(crate) peer_certificate_sha256: Option<String>,
    pub(crate) redirects_followed: u8,
    pub(crate) retries: u8,
    pub(crate) proxy_used: bool,
    pub(crate) plaintext_fallback: bool,
    pub(crate) connection_reused: bool,
    pub(crate) http_bytes_received: u64,
    pub(crate) phases: PhaseTimings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TransportEvidence {
    requested_host: String,
    requested_url: String,
    resolved_addresses: Vec<String>,
    selected_address: Option<String>,
    connected_peer: Option<String>,
    dns_queries: u8,
    address_attempts: u8,
    connections_opened: u8,
    tls_protocol: Option<String>,
    tls_cipher_suite: Option<String>,
    alpn_protocol: Option<String>,
    peer_certificate_sha256: Option<String>,
    redirects_followed: u8,
    retries: u8,
    proxy_used: bool,
    plaintext_fallback: bool,
    connection_reused: bool,
    http_bytes_received: u64,
    phases: PhaseTimings,
}

impl TransportEvidence {
    fn initial(request: &HttpsRequest<'_>) -> Self {
        Self {
            requested_host: request.host.to_owned(),
            requested_url: request.url.to_owned(),
            resolved_addresses: Vec::new(),
            selected_address: None,
            connected_peer: None,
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
            phases: PhaseTimings::default(),
        }
    }

    pub(super) fn redirects_followed(&self) -> u8 {
        self.redirects_followed
    }

    pub(super) fn retries(&self) -> u8 {
        self.retries
    }

    pub(super) fn network_attempted(&self) -> bool {
        self.dns_queries > 0 || self.address_attempts > 0 || self.connections_opened > 0
    }

    pub(super) fn authenticated_https(&self) -> bool {
        self.connections_opened == 1
            && self.tls_protocol.is_some()
            && self.tls_cipher_suite.is_some()
            && self.peer_certificate_sha256.is_some()
    }

    pub(super) fn provider_bytes_received(&self) -> bool {
        self.http_bytes_received > 0
    }

    pub(super) fn http_bytes_received(&self) -> u64 {
        self.http_bytes_received
    }

    pub(crate) fn redacted(&self) -> RedactedTransportEvidence {
        RedactedTransportEvidence {
            requested_host: self.requested_host.clone(),
            requested_url: self.requested_url.clone(),
            resolved_address_count: self.resolved_addresses.len(),
            selected_address_is_first: self
                .selected_address
                .as_ref()
                .zip(self.resolved_addresses.first())
                .is_some_and(|(selected, first)| selected == first),
            connected_peer_matches_selected: self
                .connected_peer
                .as_ref()
                .zip(self.selected_address.as_ref())
                .is_some_and(|(peer, selected)| peer == selected),
            dns_queries: self.dns_queries,
            address_attempts: self.address_attempts,
            connections_opened: self.connections_opened,
            tls_protocol: self.tls_protocol.clone(),
            tls_cipher_suite: self.tls_cipher_suite.clone(),
            alpn_protocol: self.alpn_protocol.clone(),
            peer_certificate_sha256: self.peer_certificate_sha256.clone(),
            redirects_followed: self.redirects_followed,
            retries: self.retries,
            proxy_used: self.proxy_used,
            plaintext_fallback: self.plaintext_fallback,
            connection_reused: self.connection_reused,
            http_bytes_received: self.http_bytes_received,
            phases: self.phases.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TransportFailure {
    pub(crate) stage: &'static str,
    pub(crate) category: &'static str,
    pub(crate) detail: String,
}

impl TransportFailure {
    fn new(stage: &'static str, category: &'static str, detail: impl Into<String>) -> Self {
        Self {
            stage,
            category,
            detail: detail.into(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct TransportAttempt {
    pub(crate) evidence: TransportEvidence,
    pub(crate) result: Result<ParsedResponse, TransportFailure>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct EvidenceContract<'a> {
    pub(crate) expected_host: &'a str,
    pub(crate) expected_url: &'a str,
    pub(crate) maximum_header_bytes: usize,
    pub(crate) maximum_response_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EvidenceValidationError {
    category: &'static str,
    detail: String,
}

impl EvidenceValidationError {
    fn new(category: &'static str, detail: impl Into<String>) -> Self {
        Self {
            category,
            detail: detail.into(),
        }
    }

    pub(crate) fn category(&self) -> &'static str {
        self.category
    }

    pub(crate) fn detail(&self) -> &str {
        &self.detail
    }
}

impl std::fmt::Display for EvidenceValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.category, self.detail)
    }
}

pub(crate) trait AuditStream: Read + Write + Send {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
    fn peer_addr(&self) -> io::Result<SocketAddr>;
}

impl AuditStream for TcpStream {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        TcpStream::set_read_timeout(self, timeout)
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        TcpStream::set_write_timeout(self, timeout)
    }

    fn peer_addr(&self) -> io::Result<SocketAddr> {
        TcpStream::peer_addr(self)
    }
}

pub(crate) trait Resolver {
    fn resolve(&mut self, host: &str, port: u16, timeout: Duration) -> io::Result<Vec<SocketAddr>>;
}

#[derive(Debug, Default)]
pub(crate) struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve(&mut self, host: &str, port: u16, timeout: Duration) -> io::Result<Vec<SocketAddr>> {
        let host = host.to_owned();
        let (sender, receiver) = mpsc::sync_channel(1);
        let handle = thread::Builder::new()
            .name("eew-provider-audit-dns".to_owned())
            .spawn(move || {
                let result = (host.as_str(), port)
                    .to_socket_addrs()
                    .map(Iterator::collect::<Vec<_>>);
                if sender.send(result).is_err() {
                    // The bounded caller timed out and deliberately discarded the late result.
                }
            })?;
        drop(handle);
        match receiver.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "DNS resolution exceeded its monotonic budget",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other(
                "DNS resolver helper ended without a result",
            )),
        }
    }
}

pub(crate) trait Connector {
    type Stream: AuditStream;

    fn connect(&mut self, address: SocketAddr, timeout: Duration) -> io::Result<Self::Stream>;
}

#[derive(Debug, Default)]
pub(crate) struct SystemConnector;

impl Connector for SystemConnector {
    type Stream = TcpStream;

    fn connect(&mut self, address: SocketAddr, timeout: Duration) -> io::Result<Self::Stream> {
        TcpStream::connect_timeout(&address, timeout)
    }
}

pub(crate) struct HttpsTransport<R, C> {
    resolver: R,
    connector: C,
    tls_config: Arc<ClientConfig>,
    clock: Arc<dyn LiveClock>,
}

impl HttpsTransport<SystemResolver, SystemConnector> {
    pub(crate) fn production(clock: Arc<dyn LiveClock>) -> Result<Self, TaskError> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|source| {
                TaskError::Audit(format!("configure TLS protocol versions: {source}"))
            })?;
        let mut config = builder
            .with_platform_verifier()
            .map_err(|source| {
                TaskError::Audit(format!("initialize platform TLS verifier: {source}"))
            })?
            .with_no_client_auth();
        config.alpn_protocols = vec![HTTP_1_1_ALPN.to_vec()];
        config.resumption = Resumption::disabled();
        config.enable_early_data = false;
        config.cert_compressors.clear();
        config.cert_decompressors.clear();
        Ok(Self {
            resolver: SystemResolver,
            connector: SystemConnector,
            tls_config: Arc::new(config),
            clock,
        })
    }
}

impl<R, C> HttpsTransport<R, C>
where
    R: Resolver,
    C: Connector,
{
    #[cfg(test)]
    pub(crate) fn with_parts(
        resolver: R,
        connector: C,
        tls_config: Arc<ClientConfig>,
        clock: Arc<dyn LiveClock>,
    ) -> Self {
        Self {
            resolver,
            connector,
            tls_config,
            clock,
        }
    }

    pub(crate) fn execute(&mut self, request: &HttpsRequest<'_>) -> TransportAttempt {
        let mut evidence = TransportEvidence::initial(request);
        let result = self.execute_inner(request, &mut evidence);
        TransportAttempt { evidence, result }
    }

    fn execute_inner(
        &mut self,
        request: &HttpsRequest<'_>,
        evidence: &mut TransportEvidence,
    ) -> Result<ParsedResponse, TransportFailure> {
        validate_request(request)?;
        let server_name = ServerName::try_from(request.host.to_owned()).map_err(|source| {
            TransportFailure::new(
                "request",
                "invalid_tls_server_name",
                format!("registered TLS server name is invalid: {source}"),
            )
        })?;

        let dns_started = self.clock.monotonic_ns();
        let dns_timeout = remaining_duration(
            self.clock.as_ref(),
            request.candidate_deadline_ns,
            request.total_deadline_ns,
            None,
            "dns_timeout",
        )?;
        evidence.dns_queries = 1;
        let resolved = self.resolver.resolve(request.host, HTTPS_PORT, dns_timeout);
        let dns_completed = self.clock.monotonic_ns();
        evidence.phases.dns = Some(PhaseTiming::measured(dns_started, dns_completed));
        let resolved = resolved.map_err(|source| {
            TransportFailure::new(
                "dns",
                io_category(&source, "dns_timeout", "dns_resolution_failed"),
                format!("resolve registered host: {source}"),
            )
        })?;
        let resolved = deduplicate_addresses(resolved);
        evidence.resolved_addresses = resolved.iter().map(ToString::to_string).collect();
        let selected = resolved.first().copied().ok_or_else(|| {
            TransportFailure::new(
                "dns",
                "dns_no_addresses",
                "registered host resolved to no socket addresses",
            )
        })?;
        if selected.port() != HTTPS_PORT {
            return Err(TransportFailure::new(
                "dns",
                "dns_wrong_port",
                "resolver returned an address outside the registered HTTPS port",
            ));
        }
        evidence.selected_address = Some(selected.to_string());

        let connect_started = self.clock.monotonic_ns();
        let connect_timeout = remaining_duration(
            self.clock.as_ref(),
            request.candidate_deadline_ns,
            request.total_deadline_ns,
            Some(request.connect_timeout_ns),
            "tcp_connect_timeout",
        )?;
        evidence.address_attempts = 1;
        let stream = self.connector.connect(selected, connect_timeout);
        let connect_completed = self.clock.monotonic_ns();
        evidence.phases.tcp_connect =
            Some(PhaseTiming::measured(connect_started, connect_completed));
        let stream = stream.map_err(|source| {
            TransportFailure::new(
                "tcp_connect",
                io_category(&source, "tcp_connect_timeout", "tcp_connect_failed"),
                format!("connect to selected address: {source}"),
            )
        })?;
        evidence.connections_opened = 1;
        let connected_peer = stream.peer_addr().map_err(|source| {
            TransportFailure::new(
                "tcp_connect",
                "connected_peer_unavailable",
                format!("inspect connected peer: {source}"),
            )
        })?;
        evidence.connected_peer = Some(connected_peer.to_string());
        if connected_peer != selected {
            return Err(TransportFailure::new(
                "tcp_connect",
                "connected_peer_mismatch",
                "connected peer differs from the selected resolver address",
            ));
        }

        let deadline_stream = DeadlineStream {
            inner: stream,
            clock: Arc::clone(&self.clock),
            stall_timeout_ns: request.read_write_timeout_ns,
            candidate_deadline_ns: request.candidate_deadline_ns,
            total_deadline_ns: request.total_deadline_ns,
        };
        let mut connection = ClientConnection::new(Arc::clone(&self.tls_config), server_name)
            .map_err(|source| {
                TransportFailure::new(
                    "tls_handshake",
                    "tls_client_initialization_failed",
                    format!("initialize TLS connection: {source}"),
                )
            })?;
        let mut deadline_stream = deadline_stream;
        let tls_started = self.clock.monotonic_ns();
        let handshake = connection.complete_io(&mut deadline_stream);
        let tls_completed = self.clock.monotonic_ns();
        evidence.phases.tls_handshake = Some(PhaseTiming::measured(tls_started, tls_completed));
        handshake.map_err(|source| {
            TransportFailure::new(
                "tls_handshake",
                io_category(&source, "tls_handshake_timeout", "tls_handshake_failed"),
                format!("complete authenticated TLS handshake: {source}"),
            )
        })?;
        if connection.is_handshaking() {
            return Err(TransportFailure::new(
                "tls_handshake",
                "tls_handshake_incomplete",
                "TLS handshake did not reach an authenticated application-data state",
            ));
        }
        record_tls_evidence(&connection, evidence)?;

        let request_bytes = encode_request(request);
        let mut stream = StreamOwned::new(connection, deadline_stream);
        let write_started = self.clock.monotonic_ns();
        let write_result = stream
            .write_all(request_bytes.as_bytes())
            .and_then(|()| stream.flush());
        let write_completed = self.clock.monotonic_ns();
        evidence.phases.request_write = Some(PhaseTiming::measured(write_started, write_completed));
        write_result.map_err(|source| {
            TransportFailure::new(
                "request_write",
                io_category(&source, "request_write_timeout", "request_write_failed"),
                format!("write exact registered HTTP request: {source}"),
            )
        })?;

        let response_started = self.clock.monotonic_ns();
        let header_completed = Cell::new(None);
        let observer_clock = Arc::clone(&self.clock);
        let mut counting_reader = CountingReader::new(&mut stream);
        let response = http1::read_response_with_header_observer(
            &mut counting_reader,
            ResponseLimits {
                maximum_header_bytes: request.maximum_header_bytes,
                maximum_header_fields: request.maximum_header_fields,
                maximum_body_bytes: request.maximum_response_bytes,
            },
            || header_completed.set(Some(observer_clock.monotonic_ns())),
        );
        evidence.http_bytes_received = counting_reader.bytes_read();
        let response_completed = self.clock.monotonic_ns();
        match header_completed.get() {
            Some(header_completed_ns) => {
                evidence.phases.response_header =
                    Some(PhaseTiming::measured(response_started, header_completed_ns));
                evidence.phases.response_body = Some(PhaseTiming::measured(
                    header_completed_ns,
                    response_completed,
                ));
            }
            None => {
                evidence.phases.response_header =
                    Some(PhaseTiming::measured(response_started, response_completed));
            }
        }
        response.map_err(|source| {
            TransportFailure::new(
                "http_response",
                source.category(),
                format!("read bounded HTTP/1.1 response: {source}"),
            )
        })
    }
}

struct CountingReader<'a, R> {
    inner: &'a mut R,
    bytes_read: u64,
}

impl<'a, R> CountingReader<'a, R> {
    fn new(inner: &'a mut R) -> Self {
        Self {
            inner,
            bytes_read: 0,
        }
    }

    fn bytes_read(&self) -> u64 {
        self.bytes_read
    }
}

impl<R> Read for CountingReader<'_, R>
where
    R: Read,
{
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        let count_u64 = u64::try_from(count).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP read count does not fit the evidence counter",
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

#[derive(Debug, Clone, Copy)]
pub(crate) struct HttpsRequest<'a> {
    pub(crate) host: &'a str,
    pub(crate) url: &'a str,
    pub(crate) request_target: &'a str,
    pub(crate) user_agent: &'a str,
    pub(crate) accept: &'a str,
    pub(crate) accept_encoding: &'a str,
    pub(crate) maximum_header_bytes: usize,
    pub(crate) maximum_header_fields: usize,
    pub(crate) maximum_response_bytes: usize,
    pub(crate) connect_timeout_ns: u64,
    pub(crate) read_write_timeout_ns: u64,
    pub(crate) candidate_deadline_ns: u64,
    pub(crate) total_deadline_ns: u64,
}

fn validate_request(request: &HttpsRequest<'_>) -> Result<(), TransportFailure> {
    if !request.request_target.starts_with('/')
        || !request.request_target.is_ascii()
        || request
            .request_target
            .bytes()
            .any(|byte| byte <= b' ' || byte == 0x7f)
    {
        return Err(TransportFailure::new(
            "request",
            "invalid_request_target",
            "registered request target is not a safe HTTP origin-form target",
        ));
    }
    for (name, value) in [
        ("host", request.host),
        ("user-agent", request.user_agent),
        ("accept", request.accept),
        ("accept-encoding", request.accept_encoding),
    ] {
        if value.is_empty()
            || !value.is_ascii()
            || value
                .bytes()
                .any(|byte| byte < b' ' || byte == 0x7f || matches!(byte, b'\r' | b'\n'))
        {
            return Err(TransportFailure::new(
                "request",
                "invalid_request_header",
                format!("registered `{name}` value is not safe HTTP header text"),
            ));
        }
    }
    Ok(())
}

pub(crate) fn render_request(request: &HttpsRequest<'_>) -> Result<String, TransportFailure> {
    validate_request(request)?;
    Ok(encode_request(request))
}

fn encode_request(request: &HttpsRequest<'_>) -> String {
    format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nAccept: {}\r\nAccept-Encoding: {}\r\nConnection: close\r\n\r\n",
        request.request_target,
        request.host,
        request.user_agent,
        request.accept,
        request.accept_encoding,
    )
}

fn record_tls_evidence(
    connection: &ClientConnection,
    evidence: &mut TransportEvidence,
) -> Result<(), TransportFailure> {
    let protocol = connection.protocol_version().ok_or_else(|| {
        TransportFailure::new(
            "tls_handshake",
            "tls_protocol_missing",
            "authenticated TLS connection omitted its protocol version",
        )
    })?;
    evidence.tls_protocol = Some(format!("{protocol:?}"));
    let cipher = connection.negotiated_cipher_suite().ok_or_else(|| {
        TransportFailure::new(
            "tls_handshake",
            "tls_cipher_missing",
            "authenticated TLS connection omitted its cipher suite",
        )
    })?;
    evidence.tls_cipher_suite = Some(format!("{:?}", cipher.suite()));
    if let Some(alpn) = connection.alpn_protocol() {
        if alpn != HTTP_1_1_ALPN {
            return Err(TransportFailure::new(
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
            TransportFailure::new(
                "tls_handshake",
                "peer_certificate_missing",
                "authenticated TLS connection omitted its peer certificate",
            )
        })?;
    let digest = Sha256::digest(leaf.as_ref());
    evidence.peer_certificate_sha256 = Some(hex::encode(digest));
    Ok(())
}

fn deduplicate_addresses(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut seen = BTreeSet::new();
    addresses
        .into_iter()
        .filter(|address| seen.insert(*address))
        .collect()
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
    clock: &dyn LiveClock,
    candidate_deadline_ns: u64,
    total_deadline_ns: u64,
    phase_limit_ns: Option<u64>,
    category: &'static str,
) -> Result<Duration, TransportFailure> {
    let now = clock.monotonic_ns();
    let candidate_remaining = candidate_deadline_ns.checked_sub(now).ok_or_else(|| {
        TransportFailure::new(
            "deadline",
            category,
            "candidate monotonic deadline was reached",
        )
    })?;
    let total_remaining = total_deadline_ns.checked_sub(now).ok_or_else(|| {
        TransportFailure::new("deadline", category, "total monotonic deadline was reached")
    })?;
    let remaining = phase_limit_ns
        .map_or(candidate_remaining.min(total_remaining), |phase_limit| {
            phase_limit.min(candidate_remaining).min(total_remaining)
        });
    if remaining == 0 {
        return Err(TransportFailure::new(
            "deadline",
            category,
            "monotonic deadline has no remaining duration",
        ));
    }
    Ok(Duration::from_nanos(remaining))
}

struct DeadlineStream<S> {
    inner: S,
    clock: Arc<dyn LiveClock>,
    stall_timeout_ns: u64,
    candidate_deadline_ns: u64,
    total_deadline_ns: u64,
}

impl<S> DeadlineStream<S>
where
    S: AuditStream,
{
    fn set_next_timeout(&self, read: bool) -> io::Result<()> {
        let duration = remaining_duration(
            self.clock.as_ref(),
            self.candidate_deadline_ns,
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

impl<S> Read for DeadlineStream<S>
where
    S: AuditStream,
{
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.set_next_timeout(true)?;
        self.inner.read(buffer)
    }
}

impl<S> Write for DeadlineStream<S>
where
    S: AuditStream,
{
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.set_next_timeout(false)?;
        self.inner.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.set_next_timeout(false)?;
        self.inner.flush()
    }
}

pub(crate) fn validate_evidence(
    evidence: &TransportEvidence,
    contract: EvidenceContract<'_>,
) -> Result<(), EvidenceValidationError> {
    if evidence.requested_host != contract.expected_host
        || evidence.requested_url != contract.expected_url
    {
        return Err(EvidenceValidationError::new(
            "transport_identity",
            "transport host or URL differs from the registered request",
        ));
    }
    if evidence.dns_queries > 1
        || evidence.address_attempts > 1
        || evidence.connections_opened > 1
        || evidence.connections_opened > evidence.address_attempts
        || evidence.redirects_followed != 0
        || evidence.retries != 0
        || evidence.proxy_used
        || evidence.plaintext_fallback
        || evidence.connection_reused
    {
        return Err(EvidenceValidationError::new(
            "transport_bounds",
            "transport evidence exceeds the one-shot direct-connection contract",
        ));
    }
    let maximum_http_bytes = u64::try_from(contract.maximum_response_bytes)
        .ok()
        .and_then(|body| {
            u64::try_from(contract.maximum_header_bytes)
                .ok()
                .and_then(|header| header.checked_mul(2))
                .and_then(|headers| body.checked_add(headers))
        })
        .ok_or_else(|| {
            EvidenceValidationError::new(
                "http_byte_bound",
                "compiled HTTP evidence byte bound does not fit u64",
            )
        })?;
    if evidence.http_bytes_received > maximum_http_bytes {
        return Err(EvidenceValidationError::new(
            "http_byte_bound",
            "recorded HTTP bytes exceed the bounded parser's maximum wire input",
        ));
    }
    let addresses = evidence
        .resolved_addresses
        .iter()
        .map(|value| {
            value.parse::<SocketAddr>().map_err(|source| {
                EvidenceValidationError::new(
                    "resolved_address",
                    format!("parse recorded resolved address: {source}"),
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if addresses.iter().any(|address| address.port() != HTTPS_PORT) {
        return Err(EvidenceValidationError::new(
            "resolved_address",
            "recorded resolver address does not use the registered HTTPS port",
        ));
    }
    let mut unique = BTreeSet::new();
    if addresses.iter().any(|address| !unique.insert(*address)) {
        return Err(EvidenceValidationError::new(
            "resolved_address",
            "recorded resolver addresses contain duplicates",
        ));
    }
    match (&evidence.selected_address, addresses.first()) {
        (Some(selected), Some(first)) if selected == &first.to_string() => {}
        (None, None) => {}
        _ => {
            return Err(EvidenceValidationError::new(
                "selected_address",
                "selected address is not the first recorded resolver result",
            ));
        }
    }
    if evidence.connections_opened == 1 {
        if evidence.connected_peer != evidence.selected_address {
            return Err(EvidenceValidationError::new(
                "connected_peer",
                "connected peer differs from the selected resolver address",
            ));
        }
    } else if evidence.connected_peer.is_some() {
        return Err(EvidenceValidationError::new(
            "connected_peer",
            "connected peer exists without an opened connection",
        ));
    }
    validate_tls_evidence(evidence)?;
    validate_phase_presence(evidence)?;
    validate_phases(&evidence.phases)?;
    Ok(())
}

fn validate_tls_evidence(evidence: &TransportEvidence) -> Result<(), EvidenceValidationError> {
    if let Some(protocol) = &evidence.tls_protocol {
        if !matches!(protocol.as_str(), "TLSv1_2" | "TLSv1_3") {
            return Err(EvidenceValidationError::new(
                "tls_protocol",
                "recorded TLS protocol is outside TLS 1.2/1.3",
            ));
        }
        if evidence.tls_cipher_suite.is_none() || evidence.peer_certificate_sha256.is_none() {
            return Err(EvidenceValidationError::new(
                "tls_evidence",
                "successful TLS evidence omitted cipher or leaf certificate hash",
            ));
        }
    } else if evidence.tls_cipher_suite.is_some()
        || evidence.alpn_protocol.is_some()
        || evidence.peer_certificate_sha256.is_some()
    {
        return Err(EvidenceValidationError::new(
            "tls_evidence",
            "partial TLS success evidence exists without a negotiated protocol",
        ));
    }
    if evidence
        .alpn_protocol
        .as_deref()
        .is_some_and(|protocol| protocol != "http/1.1")
    {
        return Err(EvidenceValidationError::new(
            "alpn_protocol",
            "recorded ALPN is not HTTP/1.1",
        ));
    }
    if let Some(hash) = &evidence.peer_certificate_sha256 {
        validate_sha256(hash, "peer certificate sha256")?;
    }
    Ok(())
}

fn validate_sha256(value: &str, field: &str) -> Result<(), EvidenceValidationError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(EvidenceValidationError::new(
            "sha256",
            format!("{field} is not a lowercase SHA-256 value"),
        ));
    }
    Ok(())
}

fn validate_phases(phases: &PhaseTimings) -> Result<(), EvidenceValidationError> {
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
            return Err(EvidenceValidationError::new(
                "phase_order",
                "transport phase evidence resumes after an omitted phase",
            ));
        }
        let duration = phase
            .completed_monotonic_ns
            .checked_sub(phase.started_monotonic_ns)
            .ok_or_else(|| {
                EvidenceValidationError::new("phase_order", "transport phase clock regressed")
            })?;
        if duration != phase.duration_monotonic_ns
            || prior_completed.is_some_and(|prior| phase.started_monotonic_ns < prior)
        {
            return Err(EvidenceValidationError::new(
                "phase_order",
                "transport phase duration or serial ordering is inconsistent",
            ));
        }
        prior_completed = Some(phase.completed_monotonic_ns);
    }
    Ok(())
}

fn validate_phase_presence(evidence: &TransportEvidence) -> Result<(), EvidenceValidationError> {
    if (evidence.dns_queries == 1) != evidence.phases.dns.is_some()
        || (evidence.address_attempts == 1) != evidence.phases.tcp_connect.is_some()
        || (evidence.connections_opened == 1) != evidence.phases.tls_handshake.is_some()
        || evidence.phases.request_write.is_some() != evidence.authenticated_https()
        || (evidence.phases.response_header.is_some() && evidence.phases.request_write.is_none())
        || (evidence.phases.response_body.is_some() && evidence.phases.response_header.is_none())
    {
        return Err(EvidenceValidationError::new(
            "phase_presence",
            "transport phases do not match resolver, connection, or TLS evidence",
        ));
    }
    Ok(())
}

pub(crate) fn validate_phase_bounds(
    evidence: &TransportEvidence,
    candidate_started_ns: u64,
    candidate_completed_ns: u64,
) -> Result<(), EvidenceValidationError> {
    for phase in [
        evidence.phases.dns.as_ref(),
        evidence.phases.tcp_connect.as_ref(),
        evidence.phases.tls_handshake.as_ref(),
        evidence.phases.request_write.as_ref(),
        evidence.phases.response_header.as_ref(),
        evidence.phases.response_body.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        if phase.started_monotonic_ns < candidate_started_ns
            || phase.completed_monotonic_ns > candidate_completed_ns
        {
            return Err(EvidenceValidationError::new(
                "phase_bounds",
                "transport phase falls outside its candidate span",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn scripted_authenticated_attempt(
    expected_host: &str,
    expected_url: &str,
    response_bytes: &[u8],
    phase_base_ns: u64,
) -> TransportAttempt {
    let phase = |start_offset, completed_offset| {
        PhaseTiming::measured(
            phase_base_ns + start_offset,
            phase_base_ns + completed_offset,
        )
    };
    let evidence = TransportEvidence {
        requested_host: expected_host.to_owned(),
        requested_url: expected_url.to_owned(),
        resolved_addresses: vec!["127.0.0.1:443".to_owned()],
        selected_address: Some("127.0.0.1:443".to_owned()),
        connected_peer: Some("127.0.0.1:443".to_owned()),
        dns_queries: 1,
        address_attempts: 1,
        connections_opened: 1,
        tls_protocol: Some("TLSv1_3".to_owned()),
        tls_cipher_suite: Some("TLS13_AES_256_GCM_SHA384".to_owned()),
        alpn_protocol: Some("http/1.1".to_owned()),
        peer_certificate_sha256: Some(hex::encode(Sha256::digest(b"scripted-test-leaf"))),
        redirects_followed: 0,
        retries: 0,
        proxy_used: false,
        plaintext_fallback: false,
        connection_reused: false,
        http_bytes_received: u64::try_from(response_bytes.len()).unwrap_or(u64::MAX),
        phases: PhaseTimings {
            dns: Some(phase(10, 20)),
            tcp_connect: Some(phase(20, 30)),
            tls_handshake: Some(phase(30, 40)),
            request_write: Some(phase(40, 50)),
            response_header: Some(phase(50, 60)),
            response_body: Some(phase(60, 70)),
        },
    };
    let result = http1::parse_response_bytes(
        response_bytes,
        ResponseLimits {
            maximum_header_bytes: 65_536,
            maximum_header_fields: 64,
            maximum_body_bytes: 8_388_608,
        },
    )
    .map_err(|source| {
        TransportFailure::new("http_response", source.category(), source.to_string())
    });
    TransportAttempt { evidence, result }
}

#[cfg(test)]
pub(crate) fn scripted_dns_failure(
    expected_host: &str,
    expected_url: &str,
    phase_base_ns: u64,
) -> TransportAttempt {
    TransportAttempt {
        evidence: TransportEvidence {
            requested_host: expected_host.to_owned(),
            requested_url: expected_url.to_owned(),
            resolved_addresses: Vec::new(),
            selected_address: None,
            connected_peer: None,
            dns_queries: 1,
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
            phases: PhaseTimings {
                dns: Some(PhaseTiming::measured(
                    phase_base_ns + 10,
                    phase_base_ns + 20,
                )),
                ..PhaseTimings::default()
            },
        },
        result: Err(TransportFailure::new(
            "dns",
            "dns_resolution_failed",
            "injected deterministic DNS failure",
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Read, Write},
        net::{SocketAddr, TcpListener, TcpStream},
        sync::{
            Arc,
            atomic::{AtomicU64, AtomicUsize, Ordering},
        },
        thread::{self, JoinHandle},
        time::Duration,
    };

    use rcgen::{
        BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa,
        KeyPair, KeyUsagePurpose, date_time_ymd,
    };
    use rustls::{
        ClientConfig, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
        client::Resumption,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, UnixTime},
        time_provider::TimeProvider,
    };
    use time::OffsetDateTime;

    use super::LiveClock;
    use super::{
        AuditStream, Connector, EvidenceContract, HTTP_1_1_ALPN, HttpsTransport, Resolver,
        TransportAttempt,
    };

    const REPORTED_ADDRESS: &str = "127.0.0.1:443";
    const TEST_HOST: &str = "service-nrt.geonet.org.nz";
    const TEST_URL: &str = "https://service-nrt.geonet.org.nz/fdsnws/station/1/query";
    const TEST_UNIX_TIME_SECONDS: u64 = 1_800_000_000;
    const RESPONSE_BODY: &[u8] = b"hello";

    #[derive(Debug)]
    struct StepClock {
        monotonic_ns: AtomicU64,
    }

    impl StepClock {
        fn new() -> Self {
            Self {
                monotonic_ns: AtomicU64::new(1_000_000),
            }
        }
    }

    impl LiveClock for StepClock {
        fn monotonic_ns(&self) -> u64 {
            self.monotonic_ns.fetch_add(1_000, Ordering::SeqCst)
        }

        fn utc_now(&self) -> OffsetDateTime {
            OffsetDateTime::UNIX_EPOCH
        }
    }

    #[derive(Debug)]
    struct FixedTlsTime;

    impl TimeProvider for FixedTlsTime {
        fn current_time(&self) -> Option<UnixTime> {
            Some(UnixTime::since_unix_epoch(Duration::from_secs(
                TEST_UNIX_TIME_SECONDS,
            )))
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum LeafValidity {
        Valid,
        Expired,
        NotYetValid,
    }

    struct TestIdentity {
        root: CertificateDer<'static>,
        chain: Vec<CertificateDer<'static>>,
        private_key: PrivateKeyDer<'static>,
    }

    fn test_identity(hostname: &str, validity: LeafValidity) -> TestIdentity {
        let mut ca_params =
            CertificateParams::new(Vec::<String>::new()).expect("empty CA subject names are valid");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
        ];
        ca_params.not_before = date_time_ymd(2020, 1, 1);
        ca_params.not_after = date_time_ymd(2040, 1, 1);
        let ca = CertifiedIssuer::self_signed(
            ca_params,
            KeyPair::generate().expect("test CA key generation must succeed"),
        )
        .expect("test CA generation must succeed");

        let mut leaf_params = CertificateParams::new(vec![hostname.to_owned()])
            .expect("test hostname must form a certificate SAN");
        leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        (leaf_params.not_before, leaf_params.not_after) = match validity {
            LeafValidity::Valid => (date_time_ymd(2025, 1, 1), date_time_ymd(2030, 1, 1)),
            LeafValidity::Expired => (date_time_ymd(2000, 1, 1), date_time_ymd(2001, 1, 1)),
            LeafValidity::NotYetValid => (date_time_ymd(2035, 1, 1), date_time_ymd(2040, 1, 1)),
        };
        let leaf_key = KeyPair::generate().expect("test leaf key generation must succeed");
        let leaf = leaf_params
            .signed_by(&leaf_key, &ca)
            .expect("test leaf certificate generation must succeed");
        TestIdentity {
            root: ca.der().clone(),
            chain: vec![leaf.der().clone(), ca.der().clone()],
            private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
        }
    }

    fn client_config(root: Option<CertificateDer<'static>>) -> Arc<ClientConfig> {
        let mut roots = RootCertStore::empty();
        if let Some(root) = root {
            roots
                .add(root)
                .expect("generated CA must be a valid trust anchor");
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ClientConfig::builder_with_details(provider, Arc::new(FixedTlsTime))
            .with_safe_default_protocol_versions()
            .expect("ring must support TLS 1.2 and 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![HTTP_1_1_ALPN.to_vec()];
        config.resumption = Resumption::disabled();
        config.enable_early_data = false;
        config.cert_compressors.clear();
        config.cert_decompressors.clear();
        Arc::new(config)
    }

    fn server_config(identity: TestIdentity) -> Arc<ServerConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring must support TLS 1.2 and 1.3")
            .with_no_client_auth()
            .with_single_cert(identity.chain, identity.private_key)
            .expect("generated test server identity must be valid");
        config.alpn_protocols = vec![HTTP_1_1_ALPN.to_vec()];
        Arc::new(config)
    }

    struct ServerHandle {
        endpoint: SocketAddr,
        thread: JoinHandle<Result<Vec<u8>, String>>,
    }

    fn spawn_tls_server(config: Arc<ServerConfig>, response: Vec<u8>) -> ServerHandle {
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener must bind");
        let endpoint = listener
            .local_addr()
            .expect("loopback listener address must resolve");
        let thread = thread::spawn(move || {
            let (socket, _) = listener.accept().map_err(|source| source.to_string())?;
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .map_err(|source| source.to_string())?;
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .map_err(|source| source.to_string())?;
            let connection = ServerConnection::new(config).map_err(|source| source.to_string())?;
            let mut stream = StreamOwned::new(connection, socket);
            let request = read_request_head(&mut stream)?;
            stream
                .write_all(&response)
                .and_then(|()| stream.flush())
                .map_err(|source| source.to_string())?;
            stream.conn.send_close_notify();
            stream.flush().map_err(|source| source.to_string())?;
            Ok(request)
        });
        ServerHandle { endpoint, thread }
    }

    fn spawn_plaintext_server(response: Vec<u8>) -> ServerHandle {
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener must bind");
        let endpoint = listener
            .local_addr()
            .expect("loopback listener address must resolve");
        let thread = thread::spawn(move || {
            let (mut socket, _) = listener.accept().map_err(|source| source.to_string())?;
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .map_err(|source| source.to_string())?;
            let mut client_hello = [0_u8; 512];
            let _bytes_read = socket
                .read(&mut client_hello)
                .map_err(|source| source.to_string())?;
            socket
                .write_all(&response)
                .and_then(|()| socket.flush())
                .map_err(|source| source.to_string())?;
            Ok(Vec::new())
        });
        ServerHandle { endpoint, thread }
    }

    fn read_request_head(stream: &mut impl Read) -> Result<Vec<u8>, String> {
        let mut request = Vec::new();
        let mut buffer = [0_u8; 512];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            if request.len() >= 16_384 {
                return Err("test request header exceeded its bound".to_owned());
            }
            let bytes_read = stream
                .read(&mut buffer)
                .map_err(|source| source.to_string())?;
            if bytes_read == 0 {
                return Err("test client closed before completing its request".to_owned());
            }
            request.extend_from_slice(&buffer[..bytes_read]);
        }
        Ok(request)
    }

    #[derive(Debug)]
    struct StaticResolver {
        result: io::Result<Vec<SocketAddr>>,
        calls: Arc<AtomicUsize>,
    }

    impl StaticResolver {
        fn success(calls: Arc<AtomicUsize>) -> Self {
            Self {
                result: Ok(vec![
                    REPORTED_ADDRESS
                        .parse()
                        .expect("reported test address must parse"),
                    REPORTED_ADDRESS
                        .parse()
                        .expect("duplicate test address must parse"),
                ]),
                calls,
            }
        }
    }

    impl Resolver for StaticResolver {
        fn resolve(
            &mut self,
            _host: &str,
            _port: u16,
            _timeout: Duration,
        ) -> io::Result<Vec<SocketAddr>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match &self.result {
                Ok(addresses) => Ok(addresses.clone()),
                Err(source) => Err(io::Error::new(source.kind(), source.to_string())),
            }
        }
    }

    #[derive(Debug)]
    struct MappedStream {
        inner: TcpStream,
        reported_peer: SocketAddr,
    }

    impl Read for MappedStream {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buffer)
        }
    }

    impl Write for MappedStream {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.inner.write(buffer)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }

    impl AuditStream for MappedStream {
        fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.inner.set_read_timeout(timeout)
        }

        fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.inner.set_write_timeout(timeout)
        }

        fn peer_addr(&self) -> io::Result<SocketAddr> {
            Ok(self.reported_peer)
        }
    }

    #[derive(Debug)]
    struct LoopbackConnector {
        endpoint: SocketAddr,
        calls: Arc<AtomicUsize>,
    }

    impl Connector for LoopbackConnector {
        type Stream = MappedStream;

        fn connect(&mut self, selected: SocketAddr, timeout: Duration) -> io::Result<Self::Stream> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(MappedStream {
                inner: TcpStream::connect_timeout(&self.endpoint, timeout)?,
                reported_peer: selected,
            })
        }
    }

    #[derive(Debug)]
    struct FailingConnector {
        kind: io::ErrorKind,
        calls: Arc<AtomicUsize>,
    }

    impl Connector for FailingConnector {
        type Stream = MappedStream;

        fn connect(
            &mut self,
            _selected: SocketAddr,
            _timeout: Duration,
        ) -> io::Result<Self::Stream> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::new(self.kind, "injected connector failure"))
        }
    }

    fn request() -> super::HttpsRequest<'static> {
        super::HttpsRequest {
            host: TEST_HOST,
            url: TEST_URL,
            request_target: "/fdsnws/station/1/query",
            user_agent: "eew-iteration0-inventory-compare/0.2",
            accept: "text/plain",
            accept_encoding: "identity",
            maximum_header_bytes: 65_536,
            maximum_header_fields: 64,
            maximum_response_bytes: 8_388_608,
            connect_timeout_ns: 10_000_000_000,
            read_write_timeout_ns: 15_000_000_000,
            candidate_deadline_ns: 45_000_000_000,
            total_deadline_ns: 90_000_000_000,
        }
    }

    fn execute_against(
        server: &ServerHandle,
        config: Arc<ClientConfig>,
    ) -> (TransportAttempt, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let resolver_calls = Arc::new(AtomicUsize::new(0));
        let connector_calls = Arc::new(AtomicUsize::new(0));
        let mut transport = HttpsTransport::with_parts(
            StaticResolver::success(Arc::clone(&resolver_calls)),
            LoopbackConnector {
                endpoint: server.endpoint,
                calls: Arc::clone(&connector_calls),
            },
            config,
            Arc::new(StepClock::new()),
        );
        (
            transport.execute(&request()),
            resolver_calls,
            connector_calls,
        )
    }

    #[test]
    fn local_tls_round_trip_uses_exact_request_and_one_connection() {
        let hostname = TEST_HOST;
        let identity = test_identity(hostname, LeafValidity::Valid);
        let config = client_config(Some(identity.root.clone()));
        let response = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_vec();
        let server = spawn_tls_server(server_config(identity), response);
        let (attempt, resolver_calls, connector_calls) = execute_against(&server, config);
        let parsed = attempt.result.expect("valid local TLS response must pass");
        assert_eq!(parsed.body, RESPONSE_BODY);
        assert_eq!(resolver_calls.load(Ordering::SeqCst), 1);
        assert_eq!(connector_calls.load(Ordering::SeqCst), 1);
        assert_eq!(attempt.evidence.resolved_addresses.len(), 1);
        assert_eq!(attempt.evidence.tls_protocol.as_deref(), Some("TLSv1_3"));
        assert_eq!(attempt.evidence.alpn_protocol.as_deref(), Some("http/1.1"));
        assert_eq!(
            attempt
                .evidence
                .peer_certificate_sha256
                .as_deref()
                .map(str::len),
            Some(64)
        );
        let request_bytes = server
            .thread
            .join()
            .expect("TLS server thread must not panic")
            .expect("TLS server must read the request");
        let request_text = String::from_utf8(request_bytes).expect("request must be ASCII");
        assert_eq!(request_text, super::encode_request(&request()));
        assert!(!request_text.to_ascii_lowercase().contains("authorization:"));
        assert!(!request_text.to_ascii_lowercase().contains("cookie:"));
        assert!(!request_text.to_ascii_lowercase().contains("referer:"));
    }

    #[test]
    fn plaintext_response_cannot_trigger_a_fallback() {
        let hostname = TEST_HOST;
        let identity = test_identity(hostname, LeafValidity::Valid);
        let config = client_config(Some(identity.root));
        let server =
            spawn_plaintext_server(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec());
        let (attempt, resolver_calls, connector_calls) = execute_against(&server, config);
        let failure = attempt
            .result
            .expect_err("plaintext must fail the TLS handshake");
        assert_eq!(failure.stage, "tls_handshake");
        assert_eq!(failure.category, "tls_handshake_failed");
        assert!(!attempt.evidence.plaintext_fallback);
        assert_eq!(resolver_calls.load(Ordering::SeqCst), 1);
        assert_eq!(connector_calls.load(Ordering::SeqCst), 1);
        server
            .thread
            .join()
            .expect("plaintext server thread must not panic")
            .expect("plaintext server must complete its one response");
    }

    #[test]
    fn certificate_hostname_validity_and_trust_fail_closed() {
        let hostname = TEST_HOST;
        for (certificate_hostname, validity, trust_root) in [
            ("wrong.inventory.test", LeafValidity::Valid, true),
            (hostname, LeafValidity::Expired, true),
            (hostname, LeafValidity::NotYetValid, true),
            (hostname, LeafValidity::Valid, false),
        ] {
            let identity = test_identity(certificate_hostname, validity);
            let config = client_config(trust_root.then(|| identity.root.clone()));
            let response = b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_vec();
            let server = spawn_tls_server(server_config(identity), response);
            let (attempt, resolver_calls, connector_calls) = execute_against(&server, config);
            let failure = attempt
                .result
                .expect_err("invalid certificate evidence must fail closed");
            assert_eq!(failure.stage, "tls_handshake");
            assert_eq!(failure.category, "tls_handshake_failed");
            assert!(attempt.evidence.tls_protocol.is_none());
            assert_eq!(resolver_calls.load(Ordering::SeqCst), 1);
            assert_eq!(connector_calls.load(Ordering::SeqCst), 1);
            let _server_outcome = server
                .thread
                .join()
                .expect("TLS rejection server thread must not panic");
        }
    }

    #[test]
    fn resolver_timeout_stops_before_any_connection_attempt() {
        let calls = Arc::new(AtomicUsize::new(0));
        let resolver = StaticResolver {
            result: Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "injected DNS timeout",
            )),
            calls: Arc::clone(&calls),
        };
        let connector_calls = Arc::new(AtomicUsize::new(0));
        let connector = LoopbackConnector {
            endpoint: "127.0.0.1:9".parse().expect("test endpoint must parse"),
            calls: Arc::clone(&connector_calls),
        };
        let mut transport = HttpsTransport::with_parts(
            resolver,
            connector,
            client_config(None),
            Arc::new(StepClock::new()),
        );
        let attempt = transport.execute(&request());
        let failure = attempt.result.expect_err("DNS timeout must fail");
        assert_eq!(failure.category, "dns_timeout");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(connector_calls.load(Ordering::SeqCst), 0);
        assert_eq!(attempt.evidence.dns_queries, 1);
        assert_eq!(attempt.evidence.address_attempts, 0);
    }

    #[test]
    fn connector_timeout_never_falls_back_to_a_second_address() {
        let resolver_calls = Arc::new(AtomicUsize::new(0));
        let resolver = StaticResolver {
            result: Ok(vec![
                "127.0.0.1:443".parse().expect("first address must parse"),
                "127.0.0.2:443".parse().expect("second address must parse"),
            ]),
            calls: Arc::clone(&resolver_calls),
        };
        let connector_calls = Arc::new(AtomicUsize::new(0));
        let connector = FailingConnector {
            kind: io::ErrorKind::TimedOut,
            calls: Arc::clone(&connector_calls),
        };
        let mut transport = HttpsTransport::with_parts(
            resolver,
            connector,
            client_config(None),
            Arc::new(StepClock::new()),
        );
        let attempt = transport.execute(&request());
        let failure = attempt
            .result
            .expect_err("connector timeout must terminate the attempt");
        assert_eq!(failure.category, "tcp_connect_timeout");
        assert_eq!(resolver_calls.load(Ordering::SeqCst), 1);
        assert_eq!(connector_calls.load(Ordering::SeqCst), 1);
        assert_eq!(attempt.evidence.resolved_addresses.len(), 2);
        assert_eq!(attempt.evidence.address_attempts, 1);
        assert_eq!(attempt.evidence.connections_opened, 0);
        super::validate_evidence(
            &attempt.evidence,
            EvidenceContract {
                expected_host: TEST_HOST,
                expected_url: TEST_URL,
                maximum_header_bytes: 65_536,
                maximum_response_bytes: 8_388_608,
            },
        )
        .expect("bounded connector failure evidence must validate");
    }

    #[test]
    fn exhausted_monotonic_budget_stops_before_dns() {
        let resolver_calls = Arc::new(AtomicUsize::new(0));
        let connector_calls = Arc::new(AtomicUsize::new(0));
        let mut transport = HttpsTransport::with_parts(
            StaticResolver::success(Arc::clone(&resolver_calls)),
            FailingConnector {
                kind: io::ErrorKind::Other,
                calls: Arc::clone(&connector_calls),
            },
            client_config(None),
            Arc::new(StepClock::new()),
        );
        let mut expired_request = request();
        expired_request.candidate_deadline_ns = 1;
        let attempt = transport.execute(&expired_request);
        let failure = attempt
            .result
            .expect_err("expired deadline must stop transport construction");
        assert_eq!(failure.stage, "deadline");
        assert_eq!(failure.category, "dns_timeout");
        assert_eq!(resolver_calls.load(Ordering::SeqCst), 0);
        assert_eq!(connector_calls.load(Ordering::SeqCst), 0);
        assert!(!attempt.evidence.network_attempted());
        let redacted = attempt.evidence.redacted();
        assert!(!redacted.selected_address_is_first);
        assert!(!redacted.connected_peer_matches_selected);
    }
}
