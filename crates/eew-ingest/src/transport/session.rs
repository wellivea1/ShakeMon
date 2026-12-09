use std::{net::SocketAddr, pin::Pin, sync::Arc, time::Duration};

use rustls::{ClientConfig, client::Resumption, pki_types::ServerName};
use rustls_platform_verifier::BuilderVerifierExt;
use seedlink_rs_protocol::{Command, ProtocolVersion, Response, SequenceNumber};
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, lookup_host},
    time::{Instant, timeout_at},
};
use tokio_rustls::TlsConnector;

use crate::{ExactSeedLinkFrame, SeedLinkProtocol, frame::FrameReadState};

use super::{
    ResumeState, SeedLinkSessionConfig, SeedLinkTransportError, SeedLinkTransportSecurity,
};

const MAX_RESPONSE_LINE_BYTES: usize = 4_096;
const MAX_RESOLVED_ADDRESSES: usize = 8;

/// Object-safe async byte stream used after the immutable security profile is established.
pub trait SeedLinkIo: AsyncRead + AsyncWrite + Send {}

impl<T> SeedLinkIo for T where T: AsyncRead + AsyncWrite + Send {}

/// Type-erased TCP or TLS stream returned by the production connector.
pub type BoxedSeedLinkIo = Pin<Box<dyn SeedLinkIo>>;

/// Observed connection security state retained with session evidence.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportSecurityState {
    /// Rustls authenticated the configured server name through platform trust.
    AuthenticatedTls,
    /// Explicit credential-free plaintext; confidentiality and peer authentication are absent.
    PlaintextUnauthenticated,
}

/// Bounded two-line server greeting retained after validation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SeedLinkServerGreeting {
    software: String,
    version: String,
    extra: String,
    organization: String,
}

impl SeedLinkServerGreeting {
    /// Server software token.
    #[must_use]
    pub fn software(&self) -> &str {
        &self.software
    }

    /// Advertised server version token.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Exact bounded extra/capability text parsed from the first greeting line.
    #[must_use]
    pub fn extra(&self) -> &str {
        &self.extra
    }

    /// Exact bounded second greeting line.
    #[must_use]
    pub fn organization(&self) -> &str {
        &self.organization
    }

    /// Whether the greeting advertises an exact whitespace-delimited capability token.
    #[must_use]
    pub fn advertises(&self, capability: &str) -> bool {
        self.extra
            .split_ascii_whitespace()
            .any(|token| token == capability)
    }
}

/// A fully negotiated, streaming SeedLink session.
pub struct SeedLinkSession<S> {
    stream: S,
    protocol: SeedLinkProtocol,
    security_state: TransportSecurityState,
    greeting: SeedLinkServerGreeting,
    frame_limits: crate::FrameLimits,
    frame_read: FrameReadState,
    peer_address: Option<SocketAddr>,
}

impl<S> SeedLinkSession<S> {
    /// Exact selected wire protocol.
    #[must_use]
    pub const fn protocol(&self) -> SeedLinkProtocol {
        self.protocol
    }

    /// Observed explicit security state.
    #[must_use]
    pub const fn security_state(&self) -> TransportSecurityState {
        self.security_state
    }

    /// Validated server greeting.
    #[must_use]
    pub const fn greeting(&self) -> &SeedLinkServerGreeting {
        &self.greeting
    }

    /// Selected resolved address for production connections.
    #[must_use]
    pub const fn peer_address(&self) -> Option<SocketAddr> {
        self.peer_address
    }

    /// Consumes the session and returns its established byte stream.
    #[must_use]
    pub fn into_inner(self) -> S {
        self.stream
    }
}

impl<S> SeedLinkSession<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Reads and validates one exact complete frame under its single frame deadline.
    /// Dropping this wait preserves any partial header or payload and its original
    /// deadline. A transport error ends the streaming session.
    pub async fn next_frame(&mut self) -> Result<ExactSeedLinkFrame, SeedLinkTransportError> {
        Ok(self
            .frame_read
            .next(&mut self.stream, self.protocol, self.frame_limits)
            .await?)
    }
}

/// Resolves once, deduplicates up to 8 returned addresses, establishes the
/// configured TCP/TLS profile, and performs exact negotiation.
///
/// If a resolved backend fails during TCP connect, TLS timeout, or SeedLink
/// negotiation I/O/timeout (for example a degraded load-balancer node closing
/// EOF on `HELLO`), the next resolved address is tried with the same configured
/// security profile. TLS authentication/configuration errors return directly
/// without trying other addresses, and this function contains no plaintext
/// fallback path.
pub async fn connect_seedlink(
    config: &SeedLinkSessionConfig,
    resume: &ResumeState,
) -> Result<SeedLinkSession<BoxedSeedLinkIo>, SeedLinkTransportError> {
    if !resume.matches(config) {
        return Err(SeedLinkTransportError::ResumeConfigurationMismatch);
    }
    let connection_timeout = config.connection_timeout();
    let deadline = Instant::now() + connection_timeout;
    let resolution = timeout_at(
        deadline,
        lookup_host((config.endpoint().host(), config.endpoint().port())),
    )
    .await
    .map_err(|_| SeedLinkTransportError::DnsTimeout {
        timeout: connection_timeout,
    })?
    .map_err(|source| SeedLinkTransportError::Dns { source })?;
    let mut addresses = Vec::new();
    for address in resolution {
        if !addresses.contains(&address) {
            addresses.push(address);
            if addresses.len() == MAX_RESOLVED_ADDRESSES {
                break;
            }
        }
    }
    if addresses.is_empty() {
        return Err(SeedLinkTransportError::NoResolvedAddress);
    }

    let tls_config = match config.endpoint().security() {
        SeedLinkTransportSecurity::Tls => Some(platform_tls_config()?),
        SeedLinkTransportSecurity::Plaintext => None,
    };
    connect_resolved_addresses(config, resume, &addresses, deadline, tls_config).await
}

const fn should_try_next_resolved_address(error: &SeedLinkTransportError) -> bool {
    matches!(
        error,
        SeedLinkTransportError::Connect { .. }
            | SeedLinkTransportError::ConnectTimeout { .. }
            | SeedLinkTransportError::TlsTimeout { .. }
            | SeedLinkTransportError::NegotiationTimeout { .. }
            | SeedLinkTransportError::NegotiationIo { .. }
    )
}

async fn connect_resolved_addresses(
    config: &SeedLinkSessionConfig,
    resume: &ResumeState,
    addresses: &[SocketAddr],
    first_deadline: Instant,
    tls_config: Option<Arc<ClientConfig>>,
) -> Result<SeedLinkSession<BoxedSeedLinkIo>, SeedLinkTransportError> {
    let mut last_error = None;
    for (index, &selected) in addresses.iter().enumerate() {
        let deadline = if index == 0 {
            first_deadline
        } else {
            Instant::now() + config.connection_timeout()
        };
        match connect_selected(config, resume, selected, deadline, tls_config.clone()).await {
            Ok(session) => return Ok(session),
            Err(error) => {
                let has_more = index + 1 < addresses.len();
                if has_more && should_try_next_resolved_address(&error) {
                    last_error = Some(error);
                    continue;
                }
                return Err(error);
            }
        }
    }
    Err(last_error.unwrap_or(SeedLinkTransportError::NoResolvedAddress))
}

/// Negotiates an already established custom stream.
///
/// The caller is responsible for establishing the exact security profile in
/// config before calling this connector seam. The production path uses
/// connect_seedlink and performs that establishment itself.
pub async fn negotiate_seedlink_stream<S>(
    stream: S,
    config: &SeedLinkSessionConfig,
    resume: &ResumeState,
) -> Result<SeedLinkSession<S>, SeedLinkTransportError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if !resume.matches(config) {
        return Err(SeedLinkTransportError::ResumeConfigurationMismatch);
    }
    negotiate_inner(
        stream,
        config,
        resume,
        security_state(config.endpoint().security()),
        None,
    )
    .await
}

async fn connect_selected(
    config: &SeedLinkSessionConfig,
    resume: &ResumeState,
    selected: SocketAddr,
    deadline: Instant,
    tls_config: Option<Arc<ClientConfig>>,
) -> Result<SeedLinkSession<BoxedSeedLinkIo>, SeedLinkTransportError> {
    let connection_timeout = config.connection_timeout();
    let tcp = timeout_at(deadline, TcpStream::connect(selected))
        .await
        .map_err(|_| SeedLinkTransportError::ConnectTimeout {
            timeout: connection_timeout,
        })?
        .map_err(|source| SeedLinkTransportError::Connect { source })?;
    let actual = tcp
        .peer_addr()
        .map_err(|source| SeedLinkTransportError::Connect { source })?;
    if actual != selected {
        return Err(SeedLinkTransportError::PeerMismatch { selected, actual });
    }
    tcp.set_nodelay(true)
        .map_err(|source| SeedLinkTransportError::Connect { source })?;

    let stream: BoxedSeedLinkIo = match config.endpoint().security() {
        SeedLinkTransportSecurity::Plaintext => {
            if tls_config.is_some() {
                return Err(SeedLinkTransportError::TlsConfiguration {
                    message: "plaintext profile received an internal TLS configuration".to_owned(),
                });
            }
            Box::pin(tcp)
        }
        SeedLinkTransportSecurity::Tls => {
            let tls_config =
                tls_config.ok_or_else(|| SeedLinkTransportError::TlsConfiguration {
                    message: "TLS profile has no verifier configuration".to_owned(),
                })?;
            let server_name =
                ServerName::try_from(config.endpoint().host().to_owned()).map_err(|source| {
                    SeedLinkTransportError::TlsServerName {
                        message: source.to_string(),
                    }
                })?;
            let connector = TlsConnector::from(tls_config);
            let tls = timeout_at(deadline, connector.connect(server_name, tcp))
                .await
                .map_err(|_| SeedLinkTransportError::TlsTimeout {
                    timeout: connection_timeout,
                })?
                .map_err(|source| SeedLinkTransportError::TlsHandshake { source })?;
            Box::pin(tls)
        }
    };

    negotiate_inner(
        stream,
        config,
        resume,
        security_state(config.endpoint().security()),
        Some(selected),
    )
    .await
}

fn platform_tls_config() -> Result<Arc<ClientConfig>, SeedLinkTransportError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|source| SeedLinkTransportError::TlsConfiguration {
            message: format!("select TLS 1.2/1.3: {source}"),
        })?;
    let mut config = builder
        .with_platform_verifier()
        .map_err(|source| SeedLinkTransportError::TlsConfiguration {
            message: format!("initialize platform verifier: {source}"),
        })?
        .with_no_client_auth();
    config.alpn_protocols.clear();
    config.resumption = Resumption::disabled();
    config.enable_early_data = false;
    config.cert_compressors.clear();
    config.cert_decompressors.clear();
    Ok(Arc::new(config))
}

const fn security_state(security: SeedLinkTransportSecurity) -> TransportSecurityState {
    match security {
        SeedLinkTransportSecurity::Tls => TransportSecurityState::AuthenticatedTls,
        SeedLinkTransportSecurity::Plaintext => TransportSecurityState::PlaintextUnauthenticated,
    }
}

async fn negotiate_inner<S>(
    mut stream: S,
    config: &SeedLinkSessionConfig,
    resume: &ResumeState,
    security_state: TransportSecurityState,
    peer_address: Option<SocketAddr>,
) -> Result<SeedLinkSession<S>, SeedLinkTransportError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let deadline = Instant::now() + config.negotiation_timeout();
    write_command(
        &mut stream,
        &Command::Hello,
        ProtocolVersion::V3,
        "HELLO",
        deadline,
        config.negotiation_timeout(),
    )
    .await?;
    let first = read_response_line(
        &mut stream,
        "HELLO line 1",
        deadline,
        config.negotiation_timeout(),
    )
    .await?;
    let second = read_response_line(
        &mut stream,
        "HELLO line 2",
        deadline,
        config.negotiation_timeout(),
    )
    .await?;
    let greeting = parse_greeting(&first, &second)?;

    let protocol_version = match config.protocol() {
        SeedLinkProtocol::V3 => ProtocolVersion::V3,
        SeedLinkProtocol::V4 => {
            if !greeting.advertises("SLPROTO:4.0") {
                return Err(SeedLinkTransportError::Protocol {
                    phase: "HELLO",
                    message: "configured SeedLink 4 was not advertised; fallback is forbidden"
                        .to_owned(),
                });
            }
            send_expect_ok(
                &mut stream,
                &Command::SlProto {
                    version: "4.0".to_owned(),
                },
                ProtocolVersion::V4,
                "SLPROTO",
                deadline,
                config.negotiation_timeout(),
            )
            .await?;
            let user_agent = config.user_agent().ok_or_else(|| {
                SeedLinkTransportError::invalid(
                    "user_agent",
                    "validated v4 configuration lost its user agent",
                )
            })?;
            send_expect_ok(
                &mut stream,
                &Command::UserAgent {
                    description: user_agent.to_owned(),
                },
                ProtocolVersion::V4,
                "USERAGENT",
                deadline,
                config.negotiation_timeout(),
            )
            .await?;
            ProtocolVersion::V4
        }
    };

    for subscription in config.subscriptions() {
        send_expect_ok(
            &mut stream,
            &Command::Station {
                station: subscription.key().station().to_owned(),
                network: subscription.key().network().to_owned(),
            },
            protocol_version,
            "STATION",
            deadline,
            config.negotiation_timeout(),
        )
        .await?;
        for selector in subscription.selectors() {
            send_expect_ok(
                &mut stream,
                &Command::Select {
                    pattern: selector.clone(),
                },
                protocol_version,
                "SELECT",
                deadline,
                config.negotiation_timeout(),
            )
            .await?;
        }
        let sequence = resume.cursor(subscription.key()).map(SequenceNumber::new);
        send_expect_ok(
            &mut stream,
            &Command::Data {
                sequence,
                start: None,
                end: None,
            },
            protocol_version,
            "DATA",
            deadline,
            config.negotiation_timeout(),
        )
        .await?;
    }

    write_command(
        &mut stream,
        &Command::End,
        protocol_version,
        "END",
        deadline,
        config.negotiation_timeout(),
    )
    .await?;

    Ok(SeedLinkSession {
        stream,
        protocol: config.protocol(),
        security_state,
        greeting,
        frame_limits: config.frame_limits(),
        frame_read: FrameReadState::default(),
        peer_address,
    })
}

fn parse_greeting(
    first: &str,
    second: &str,
) -> Result<SeedLinkServerGreeting, SeedLinkTransportError> {
    let response = Response::parse_hello(first, second).map_err(|source| {
        SeedLinkTransportError::Protocol {
            phase: "HELLO",
            message: source.to_string(),
        }
    })?;
    let Response::Hello {
        software,
        version,
        extra,
        organization,
    } = response
    else {
        return Err(SeedLinkTransportError::Protocol {
            phase: "HELLO",
            message: "expected a two-line greeting".to_owned(),
        });
    };
    if software != "SeedLink" {
        return Err(SeedLinkTransportError::Protocol {
            phase: "HELLO",
            message: format!("unexpected software token '{software}'"),
        });
    }
    if !(version.starts_with("v3.") || version.starts_with("v4.")) {
        return Err(SeedLinkTransportError::Protocol {
            phase: "HELLO",
            message: format!("unsupported version token '{version}'"),
        });
    }
    if organization.is_empty() {
        return Err(SeedLinkTransportError::Protocol {
            phase: "HELLO",
            message: "organization line is empty".to_owned(),
        });
    }
    Ok(SeedLinkServerGreeting {
        software,
        version,
        extra,
        organization,
    })
}

async fn send_expect_ok<S>(
    stream: &mut S,
    command: &Command,
    protocol: ProtocolVersion,
    command_name: &'static str,
    deadline: Instant,
    timeout: Duration,
) -> Result<(), SeedLinkTransportError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    write_command(stream, command, protocol, command_name, deadline, timeout).await?;
    let line = read_response_line(stream, command_name, deadline, timeout).await?;
    match Response::parse_line(&line) {
        Ok(Response::Ok) => Ok(()),
        Ok(Response::Error { code, description }) => {
            let description = match (code, description.is_empty()) {
                (Some(code), true) => code.as_str().to_owned(),
                (Some(code), false) => format!("{} {description}", code.as_str()),
                (None, _) => description,
            };
            Err(SeedLinkTransportError::ServerRejected {
                command: command_name,
                description,
            })
        }
        Ok(other) => Err(SeedLinkTransportError::Protocol {
            phase: command_name,
            message: format!("expected OK or ERROR, received {other:?}"),
        }),
        Err(source) => Err(SeedLinkTransportError::Protocol {
            phase: command_name,
            message: source.to_string(),
        }),
    }
}

async fn write_command<S>(
    stream: &mut S,
    command: &Command,
    protocol: ProtocolVersion,
    command_name: &'static str,
    deadline: Instant,
    timeout: Duration,
) -> Result<(), SeedLinkTransportError>
where
    S: AsyncWrite + Unpin,
{
    let bytes =
        command
            .to_bytes(protocol)
            .map_err(|source| SeedLinkTransportError::CommandEncoding {
                command: command_name,
                message: source.to_string(),
            })?;
    timeout_at(deadline, stream.write_all(&bytes))
        .await
        .map_err(|_| SeedLinkTransportError::NegotiationTimeout {
            phase: command_name,
            timeout,
        })?
        .map_err(|source| SeedLinkTransportError::NegotiationIo {
            phase: command_name,
            source,
        })?;
    timeout_at(deadline, stream.flush())
        .await
        .map_err(|_| SeedLinkTransportError::NegotiationTimeout {
            phase: command_name,
            timeout,
        })?
        .map_err(|source| SeedLinkTransportError::NegotiationIo {
            phase: command_name,
            source,
        })
}

async fn read_response_line<S>(
    stream: &mut S,
    phase: &'static str,
    deadline: Instant,
    timeout: Duration,
) -> Result<String, SeedLinkTransportError>
where
    S: AsyncRead + Unpin,
{
    let mut bytes = Vec::with_capacity(128);
    let mut saw_carriage_return = false;
    loop {
        let mut byte = [0_u8; 1];
        let count = timeout_at(deadline, stream.read(&mut byte))
            .await
            .map_err(|_| SeedLinkTransportError::NegotiationTimeout { phase, timeout })?
            .map_err(|source| SeedLinkTransportError::NegotiationIo { phase, source })?;
        if count == 0 {
            return Err(SeedLinkTransportError::NegotiationIo {
                phase,
                source: std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "stream closed before CRLF",
                ),
            });
        }
        if saw_carriage_return {
            if byte[0] == b'\n' {
                break;
            }
            return Err(SeedLinkTransportError::MalformedResponseLine {
                phase,
                reason: "carriage return was not followed by line feed",
            });
        }
        match byte[0] {
            b'\r' => saw_carriage_return = true,
            b'\n' => {
                return Err(SeedLinkTransportError::MalformedResponseLine {
                    phase,
                    reason: "line feed was not preceded by carriage return",
                });
            }
            value if value == b' ' || value.is_ascii_graphic() => {
                if bytes.len() >= MAX_RESPONSE_LINE_BYTES {
                    return Err(SeedLinkTransportError::ResponseLineTooLong {
                        phase,
                        maximum: MAX_RESPONSE_LINE_BYTES,
                    });
                }
                bytes.push(value);
            }
            _ => {
                return Err(SeedLinkTransportError::MalformedResponseLine {
                    phase,
                    reason: "line contains non-printable or non-ASCII bytes",
                });
            }
        }
    }
    String::from_utf8(bytes).map_err(|_| SeedLinkTransportError::MalformedResponseLine {
        phase,
        reason: "line is not UTF-8",
    })
}

#[cfg(test)]
async fn connect_selected_for_test(
    config: &SeedLinkSessionConfig,
    resume: &ResumeState,
    selected: SocketAddr,
    tls_config: Option<Arc<ClientConfig>>,
) -> Result<SeedLinkSession<BoxedSeedLinkIo>, SeedLinkTransportError> {
    let deadline = Instant::now() + config.connection_timeout();
    connect_selected(config, resume, selected, deadline, tls_config).await
}

#[cfg(test)]
async fn connect_resolved_for_test(
    config: &SeedLinkSessionConfig,
    resume: &ResumeState,
    addresses: &[SocketAddr],
    tls_config: Option<Arc<ClientConfig>>,
) -> Result<SeedLinkSession<BoxedSeedLinkIo>, SeedLinkTransportError> {
    let deadline = Instant::now() + config.connection_timeout();
    connect_resolved_addresses(config, resume, addresses, deadline, tls_config).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::{io, sync::Arc, time::Duration};

    use rcgen::{
        BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa,
        KeyPair, KeyUsagePurpose, date_time_ymd,
    };
    use rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        client::Resumption,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    };
    use tokio::{
        io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream},
        net::TcpListener,
    };
    use tokio_rustls::TlsAcceptor;

    use crate::{
        FrameLimits, SeedLinkEndpoint, SeedLinkProtocol, SeedLinkStationKey,
        SeedLinkStationSubscription,
    };

    use super::{
        MAX_RESPONSE_LINE_BYTES, ResumeState, SeedLinkSessionConfig, SeedLinkTransportError,
        SeedLinkTransportSecurity, TransportSecurityState, connect_resolved_for_test,
        connect_selected_for_test, negotiate_seedlink_stream,
    };

    const TEST_HOST: &str = "seedlink.test";
    const GREETING_V3: &[u8] =
        b"SeedLink v3.1 (fixture) :: SLPROTO:3.1 EXTREPLY\r\nFixture network\r\n";
    const GREETING_V4: &[u8] =
        b"SeedLink v4.0 (fixture) :: SLPROTO:4.0 SLPROTO:3.1\r\nFixture network\r\n";

    fn config(
        protocol: SeedLinkProtocol,
        security: SeedLinkTransportSecurity,
        negotiation_timeout: Duration,
    ) -> SeedLinkSessionConfig {
        let endpoint = SeedLinkEndpoint::new(TEST_HOST, 18_500, security).expect("valid endpoint");
        let key = SeedLinkStationKey::new("FR", "RUSF").expect("valid station");
        let subscription = SeedLinkStationSubscription::new(key, vec!["00_HH?.D".to_owned()])
            .expect("valid subscription");
        SeedLinkSessionConfig::new(
            endpoint,
            protocol,
            vec![subscription],
            (protocol == SeedLinkProtocol::V4).then(|| "experimental-eew/0.1".to_owned()),
            Duration::from_secs(3),
            negotiation_timeout,
            FrameLimits::conservative(),
        )
        .expect("valid config")
    }

    async fn read_test_line<S>(stream: &mut S) -> io::Result<String>
    where
        S: AsyncRead + Unpin,
    {
        let mut bytes = Vec::new();
        loop {
            let byte = stream.read_u8().await?;
            bytes.push(byte);
            if bytes.ends_with(b"\r\n") {
                bytes.truncate(bytes.len() - 2);
                return String::from_utf8(bytes)
                    .map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source));
            }
            if bytes.len() > 8_192 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "test command exceeded bound",
                ));
            }
        }
    }

    async fn mock_session<S>(
        mut stream: S,
        greeting: &'static [u8],
        expected_after_hello: Vec<String>,
        reject_command: Option<String>,
        trailing_frame: Option<Vec<u8>>,
    ) -> io::Result<Vec<String>>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut observed = Vec::new();
        let hello = read_test_line(&mut stream).await?;
        observed.push(hello.clone());
        if hello != "HELLO" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected HELLO, received {hello}"),
            ));
        }
        stream.write_all(greeting).await?;
        stream.flush().await?;
        for expected in expected_after_hello {
            let actual = read_test_line(&mut stream).await?;
            observed.push(actual.clone());
            if actual != expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("expected {expected}, received {actual}"),
                ));
            }
            if actual == "END" {
                if let Some(frame) = trailing_frame.as_deref() {
                    stream.write_all(frame).await?;
                    stream.flush().await?;
                }
                continue;
            }
            if reject_command.as_deref() == Some(actual.as_str()) {
                stream
                    .write_all(b"ERROR LIMIT injected rejection\r\n")
                    .await?;
                stream.flush().await?;
                return Ok(observed);
            }
            stream.write_all(b"OK\r\n").await?;
            stream.flush().await?;
        }
        Ok(observed)
    }

    fn v3_frame(sequence: u64) -> Vec<u8> {
        let mut frame = format!("SL{sequence:06X}").into_bytes();
        frame.resize(520, 0);
        frame
    }

    async fn negotiated_fixture(
        protocol: SeedLinkProtocol,
    ) -> (
        super::SeedLinkSession<tokio::io::DuplexStream>,
        tokio::io::DuplexStream,
    ) {
        let config = config(
            protocol,
            SeedLinkTransportSecurity::Plaintext,
            Duration::from_secs(2),
        );
        let resume = ResumeState::new(&config);
        let (greeting, commands): (_, &[&str]) = match protocol {
            SeedLinkProtocol::V3 => (
                GREETING_V3,
                &["STATION RUSF FR", "SELECT 00_HH?.D", "DATA", "END"],
            ),
            SeedLinkProtocol::V4 => (
                GREETING_V4,
                &[
                    "SLPROTO 4.0",
                    "USERAGENT experimental-eew/0.1",
                    "STATION FR_RUSF",
                    "SELECT 00_HH?.D",
                    "DATA",
                    "END",
                ],
            ),
        };
        let (client, mut server) = tokio::io::duplex(4096);
        let (session, peer) = tokio::join!(
            negotiate_seedlink_stream(client, &config, &resume),
            mock_session(
                &mut server,
                greeting,
                commands.iter().map(|s| (*s).to_owned()).collect(),
                None,
                None
            ),
        );
        peer.expect("fixture negotiation");
        (session.expect("negotiated session"), server)
    }

    #[tokio::test]
    async fn interrupted_session_read_preserves_partial_header_payload_and_next_packet() {
        let mut v4 = b"SE3D".to_vec();
        v4.extend_from_slice(&4_u32.to_le_bytes());
        v4.extend_from_slice(&27_u64.to_le_bytes());
        v4.extend_from_slice(b"\x07FR_RUSFdata");
        for (protocol, bytes, splits) in [
            (SeedLinkProtocol::V3, v3_frame(27), &[1, 8, 519][..]),
            (SeedLinkProtocol::V4, v4, &[1, 16, 17, 20, 26][..]),
        ] {
            for &split in splits {
                let (mut session, mut peer) = negotiated_fixture(protocol).await;
                peer.write_all(&bytes[..split]).await.expect("prefix");
                // Poll once through every currently available byte, then service
                // another ready branch before the peer writes the remaining bytes.
                tokio::select! { biased;
                    result = session.next_frame() => panic!("partial read completed: {result:?}"),
                    () = std::future::ready(()) => {}
                }
                peer.write_all(&bytes[split..]).await.expect("suffix");
                peer.write_all(&bytes).await.expect("next packet");
                peer.shutdown().await.expect("EOF");
                for _ in 0..2 {
                    let frame = session.next_frame().await.expect("whole original frame");
                    assert_eq!(frame.raw_bytes(), bytes);
                    assert_eq!(frame.sequence(), 27);
                }
            }
        }
    }

    #[tokio::test]
    async fn interrupted_session_read_keeps_original_deadline_and_received_count() {
        let (mut session, mut peer) = negotiated_fixture(SeedLinkProtocol::V3).await;
        session.frame_limits =
            FrameLimits::new(1024, 2048, Duration::from_millis(40)).expect("fixture frame limits");
        let bytes = v3_frame(27);
        peer.write_all(&bytes[..19]).await.expect("prefix");
        tokio::select! { biased;
            result = session.next_frame() => panic!("partial read completed: {result:?}"),
            () = std::future::ready(()) => {}
        }
        tokio::time::sleep(session.frame_limits.read_timeout() + Duration::from_millis(1)).await;
        peer.write_all(&bytes[19..]).await.expect("late suffix");
        assert!(matches!(
            session.next_frame().await,
            Err(SeedLinkTransportError::Frame(
                crate::FrameReadError::Timeout { received: 19, .. }
            ))
        ));
    }

    #[tokio::test]
    async fn v3_negotiation_uses_exact_hex_resume_and_reads_exact_frame() {
        let config = config(
            SeedLinkProtocol::V3,
            SeedLinkTransportSecurity::Plaintext,
            Duration::from_secs(2),
        );
        let key = config.subscriptions()[0].key().clone();
        let mut resume = ResumeState::new(&config);
        resume
            .set_cursor(&config, &key, 0x1A)
            .expect("valid resume cursor");
        let expected = vec![
            "STATION RUSF FR".to_owned(),
            "SELECT 00_HH?.D".to_owned(),
            "DATA 00001A".to_owned(),
            "END".to_owned(),
        ];
        let (client, server) = tokio::io::duplex(4_096);
        let server_task = tokio::spawn(mock_session(
            server,
            GREETING_V3,
            expected,
            None,
            Some(v3_frame(0x1B)),
        ));
        let mut session = negotiate_seedlink_stream(client, &config, &resume)
            .await
            .expect("v3 negotiation must pass");
        assert_eq!(session.protocol(), SeedLinkProtocol::V3);
        assert_eq!(
            session.security_state(),
            TransportSecurityState::PlaintextUnauthenticated
        );
        assert_eq!(session.greeting().organization(), "Fixture network");
        let frame = session.next_frame().await.expect("exact frame must pass");
        assert_eq!(frame.sequence(), 0x1B);
        assert_eq!(frame.raw_bytes(), v3_frame(0x1B));
        let observed = server_task
            .await
            .expect("mock task must join")
            .expect("mock must pass");
        assert_eq!(observed[0], "HELLO");
    }

    #[tokio::test]
    async fn v4_negotiation_is_exact_and_never_falls_back() {
        let config = config(
            SeedLinkProtocol::V4,
            SeedLinkTransportSecurity::Tls,
            Duration::from_secs(2),
        );
        let key = config.subscriptions()[0].key().clone();
        let mut resume = ResumeState::new(&config);
        resume
            .set_cursor(&config, &key, 26)
            .expect("valid resume cursor");
        let expected = vec![
            "SLPROTO 4.0".to_owned(),
            "USERAGENT experimental-eew/0.1".to_owned(),
            "STATION FR_RUSF".to_owned(),
            "SELECT 00_HH?.D".to_owned(),
            "DATA 26".to_owned(),
            "END".to_owned(),
        ];
        let (client, server) = tokio::io::duplex(4_096);
        let server_task = tokio::spawn(mock_session(server, GREETING_V4, expected, None, None));
        let session = negotiate_seedlink_stream(client, &config, &resume)
            .await
            .expect("v4 negotiation must pass");
        assert_eq!(session.protocol(), SeedLinkProtocol::V4);
        assert_eq!(
            session.security_state(),
            TransportSecurityState::AuthenticatedTls
        );
        assert!(session.greeting().advertises("SLPROTO:4.0"));
        server_task
            .await
            .expect("mock task must join")
            .expect("mock must pass");
    }

    #[tokio::test]
    async fn missing_v4_capability_fails_without_v3_fallback() {
        let config = config(
            SeedLinkProtocol::V4,
            SeedLinkTransportSecurity::Tls,
            Duration::from_secs(2),
        );
        let resume = ResumeState::new(&config);
        let (client, mut server) = tokio::io::duplex(1_024);
        let server_task = tokio::spawn(async move {
            assert_eq!(read_test_line(&mut server).await?, "HELLO");
            server
                .write_all(b"SeedLink v3.1 fixture\r\nFixture network\r\n")
                .await?;
            server.flush().await
        });
        let error = negotiate_seedlink_stream(client, &config, &resume)
            .await
            .err()
            .expect("missing capability must fail");
        assert!(matches!(
            error,
            SeedLinkTransportError::Protocol { phase: "HELLO", .. }
        ));
        server_task
            .await
            .expect("mock task must join")
            .expect("mock must pass");
    }

    #[tokio::test]
    async fn strict_reader_rejects_lf_only_and_overlong_lines() {
        let config = config(
            SeedLinkProtocol::V3,
            SeedLinkTransportSecurity::Plaintext,
            Duration::from_secs(2),
        );
        let resume = ResumeState::new(&config);

        let (client, mut server) = tokio::io::duplex(8_192);
        let lf_task = tokio::spawn(async move {
            let _hello = read_test_line(&mut server).await?;
            server.write_all(b"SeedLink v3.1\n").await
        });
        let lf_error = negotiate_seedlink_stream(client, &config, &resume)
            .await
            .err()
            .expect("LF-only response must fail");
        assert!(matches!(
            lf_error,
            SeedLinkTransportError::MalformedResponseLine { .. }
        ));
        lf_task
            .await
            .expect("LF task must join")
            .expect("LF task must write");

        let (client, mut server) = tokio::io::duplex(8_192);
        let long_task = tokio::spawn(async move {
            let _hello = read_test_line(&mut server).await?;
            server
                .write_all(&vec![b'A'; MAX_RESPONSE_LINE_BYTES + 1])
                .await?;
            server.write_all(b"\r\n").await
        });
        let long_error = negotiate_seedlink_stream(client, &config, &resume)
            .await
            .err()
            .expect("overlong response must fail");
        assert!(matches!(
            long_error,
            SeedLinkTransportError::ResponseLineTooLong { .. }
        ));
        long_task
            .await
            .expect("long task must join")
            .expect("long task must write");
    }

    #[tokio::test]
    async fn one_deadline_spans_the_whole_negotiation() {
        let config = config(
            SeedLinkProtocol::V3,
            SeedLinkTransportSecurity::Plaintext,
            Duration::from_millis(25),
        );
        let resume = ResumeState::new(&config);
        let (client, mut server) = tokio::io::duplex(1_024);
        let server_task = tokio::spawn(async move {
            let _hello = read_test_line(&mut server).await?;
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok::<(), io::Error>(())
        });
        let error = negotiate_seedlink_stream(client, &config, &resume)
            .await
            .err()
            .expect("stalled greeting must time out");
        assert!(matches!(
            error,
            SeedLinkTransportError::NegotiationTimeout {
                phase: "HELLO line 1",
                ..
            }
        ));
        server_task
            .await
            .expect("timeout task must join")
            .expect("timeout task must pass");
    }

    #[tokio::test]
    async fn server_rejection_is_typed_and_stops_before_end() {
        let config = config(
            SeedLinkProtocol::V3,
            SeedLinkTransportSecurity::Plaintext,
            Duration::from_secs(2),
        );
        let resume = ResumeState::new(&config);
        let expected = vec![
            "STATION RUSF FR".to_owned(),
            "SELECT 00_HH?.D".to_owned(),
            "DATA".to_owned(),
            "END".to_owned(),
        ];
        let (client, server) = tokio::io::duplex(4_096);
        let server_task = tokio::spawn(mock_session(
            server,
            GREETING_V3,
            expected,
            Some("DATA".to_owned()),
            None,
        ));
        let error = negotiate_seedlink_stream(client, &config, &resume)
            .await
            .err()
            .expect("rejection must fail");
        assert!(matches!(
            error,
            SeedLinkTransportError::ServerRejected {
                command: "DATA",
                ..
            }
        ));
        let observed = server_task
            .await
            .expect("mock task must join")
            .expect("mock must pass");
        assert_eq!(observed.last().map(String::as_str), Some("DATA"));
    }

    struct TestIdentity {
        root: CertificateDer<'static>,
        chain: Vec<CertificateDer<'static>>,
        private_key: PrivateKeyDer<'static>,
    }

    fn test_identity(hostname: &str) -> TestIdentity {
        let mut ca_params =
            CertificateParams::new(Vec::<String>::new()).expect("valid CA parameters");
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
            KeyPair::generate().expect("CA key generation must pass"),
        )
        .expect("CA generation must pass");

        let mut leaf_params =
            CertificateParams::new(vec![hostname.to_owned()]).expect("valid leaf parameters");
        leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        leaf_params.not_before = date_time_ymd(2025, 1, 1);
        leaf_params.not_after = date_time_ymd(2030, 1, 1);
        let leaf_key = KeyPair::generate().expect("leaf key generation must pass");
        let leaf = leaf_params
            .signed_by(&leaf_key, &ca)
            .expect("leaf signing must pass");
        TestIdentity {
            root: ca.der().clone(),
            chain: vec![leaf.der().clone(), ca.der().clone()],
            private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
        }
    }

    fn test_client_config(root: CertificateDer<'static>) -> Arc<ClientConfig> {
        let mut roots = RootCertStore::empty();
        roots.add(root).expect("generated CA must be accepted");
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports TLS 1.2 and 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols.clear();
        config.resumption = Resumption::disabled();
        config.enable_early_data = false;
        Arc::new(config)
    }

    fn test_server_config(identity: TestIdentity) -> Arc<ServerConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Arc::new(
            ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("ring supports TLS 1.2 and 1.3")
                .with_no_client_auth()
                .with_single_cert(identity.chain, identity.private_key)
                .expect("generated server identity must be accepted"),
        )
    }

    async fn spawn_tls_mock(
        identity: TestIdentity,
    ) -> (
        std::net::SocketAddr,
        tokio::task::JoinHandle<io::Result<Vec<String>>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener must bind");
        let address = listener.local_addr().expect("listener has address");
        let acceptor = TlsAcceptor::from(test_server_config(identity));
        let expected = vec![
            "SLPROTO 4.0".to_owned(),
            "USERAGENT experimental-eew/0.1".to_owned(),
            "STATION FR_RUSF".to_owned(),
            "SELECT 00_HH?.D".to_owned(),
            "DATA".to_owned(),
            "END".to_owned(),
        ];
        let task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await?;
            let tls = acceptor.accept(tcp).await?;
            mock_session(tls, GREETING_V4, expected, None, None).await
        });
        (address, task)
    }

    #[tokio::test]
    async fn generated_ca_tls_round_trip_authenticates_hostname() {
        let identity = test_identity(TEST_HOST);
        let client_config = test_client_config(identity.root.clone());
        let (address, server_task) = spawn_tls_mock(identity).await;
        let config = config(
            SeedLinkProtocol::V4,
            SeedLinkTransportSecurity::Tls,
            Duration::from_secs(2),
        );
        let resume = ResumeState::new(&config);
        let session = connect_selected_for_test(&config, &resume, address, Some(client_config))
            .await
            .expect("authenticated TLS negotiation must pass");
        assert_eq!(
            session.security_state(),
            TransportSecurityState::AuthenticatedTls
        );
        assert_eq!(session.peer_address(), Some(address));
        server_task
            .await
            .expect("TLS mock must join")
            .expect("TLS mock must pass");
    }

    #[tokio::test]
    async fn wrong_tls_hostname_fails_without_plaintext_retry() {
        let identity = test_identity("different.test");
        let client_config = test_client_config(identity.root.clone());
        let (address, server_task) = spawn_tls_mock(identity).await;
        let config = config(
            SeedLinkProtocol::V4,
            SeedLinkTransportSecurity::Tls,
            Duration::from_secs(2),
        );
        let resume = ResumeState::new(&config);
        let error = connect_selected_for_test(&config, &resume, address, Some(client_config))
            .await
            .err()
            .expect("hostname mismatch must fail");
        assert!(matches!(error, SeedLinkTransportError::TlsHandshake { .. }));
        assert!(server_task.await.expect("TLS mock must join").is_err());
    }

    #[tokio::test]
    async fn tls_failure_sends_only_client_hello_never_plaintext_seedlink() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener must bind");
        let address = listener.local_addr().expect("listener has address");
        let server_task = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await?;
            let first = tcp.read_u8().await?;
            Ok::<u8, io::Error>(first)
        });
        let identity = test_identity(TEST_HOST);
        let client_config = test_client_config(identity.root);
        let config = config(
            SeedLinkProtocol::V4,
            SeedLinkTransportSecurity::Tls,
            Duration::from_secs(2),
        );
        let resume = ResumeState::new(&config);
        let error = connect_selected_for_test(&config, &resume, address, Some(client_config))
            .await
            .err()
            .expect("non-TLS peer must fail");
        assert!(matches!(error, SeedLinkTransportError::TlsHandshake { .. }));
        let first = server_task
            .await
            .expect("plaintext peer task must join")
            .expect("plaintext peer must read");
        assert_eq!(first, 0x16);
        assert_ne!(first, b'H');
    }

    #[tokio::test]
    async fn multi_address_connect_falls_over_from_eof_peer_to_healthy_tls_peer() {
        let identity = test_identity(TEST_HOST);
        let client_config = test_client_config(identity.root.clone());

        let broken_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("broken loopback listener must bind");
        let broken_address = broken_listener
            .local_addr()
            .expect("broken listener has address");
        let broken_acceptor = TlsAcceptor::from(Arc::new(
            ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(identity.chain.clone(), identity.private_key.clone_key())
                .expect("broken server TLS config must build"),
        ));
        let broken_task = tokio::spawn(async move {
            let (tcp, _) = broken_listener.accept().await?;
            let mut tls = broken_acceptor.accept(tcp).await?;
            assert_eq!(read_test_line(&mut tls).await?, "HELLO");
            drop(tls);
            Ok::<(), io::Error>(())
        });

        let (healthy_address, healthy_task) = spawn_tls_mock(identity).await;
        let config = config(
            SeedLinkProtocol::V4,
            SeedLinkTransportSecurity::Tls,
            Duration::from_secs(2),
        );
        let resume = ResumeState::new(&config);
        let session = connect_resolved_for_test(
            &config,
            &resume,
            &[broken_address, healthy_address],
            Some(client_config),
        )
        .await
        .expect("healthy secondary address must succeed after EOF on first peer");
        assert_eq!(
            session.security_state(),
            TransportSecurityState::AuthenticatedTls
        );
        assert_eq!(session.peer_address(), Some(healthy_address));
        broken_task
            .await
            .expect("broken mock must join")
            .expect("broken mock must complete");
        healthy_task
            .await
            .expect("healthy mock must join")
            .expect("healthy mock must pass");
    }

    #[tokio::test]
    async fn multi_address_connect_does_not_mask_tls_handshake_failure() {
        let wrong_identity = test_identity("different.test");
        let good_identity = test_identity(TEST_HOST);
        let client_config = test_client_config(good_identity.root.clone());
        let (wrong_address, wrong_task) = spawn_tls_mock(wrong_identity).await;
        let (healthy_address, healthy_task) = spawn_tls_mock(good_identity).await;
        let config = config(
            SeedLinkProtocol::V4,
            SeedLinkTransportSecurity::Tls,
            Duration::from_secs(2),
        );
        let resume = ResumeState::new(&config);
        let error = connect_resolved_for_test(
            &config,
            &resume,
            &[wrong_address, healthy_address],
            Some(client_config),
        )
        .await
        .err()
        .expect("TLS authentication failure must not fall through");
        assert!(matches!(error, SeedLinkTransportError::TlsHandshake { .. }));
        assert!(wrong_task.await.expect("wrong mock must join").is_err());
        healthy_task.abort();
    }

    #[test]
    fn duplex_stream_is_a_valid_custom_transport() {
        fn accepts_seedlink_io<T: super::SeedLinkIo>(_stream: &T) {}
        let (client, _server): (DuplexStream, DuplexStream) = tokio::io::duplex(16);
        accepts_seedlink_io(&client);
    }
}
