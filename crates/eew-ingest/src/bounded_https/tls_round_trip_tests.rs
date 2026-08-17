//! Authenticated TLS round-trip coverage for the bounded HTTPS client.
//!
//! The framing tests alongside these exercise HTTP parsing over an in-memory
//! cursor, which leaves the part that actually carries security weight — the
//! `rustls` handshake, certificate verification, and hostname binding —
//! unobserved. These tests drive the real client against a controlled loopback
//! TLS server so that path is exercised, including the cases that must fail
//! closed.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};

use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose, date_time_ymd,
};
use rustls::{
    ClientConfig, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
    client::Resumption,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, UnixTime},
    time_provider::TimeProvider,
};

use super::{
    BoundedHttpBodyFraming, BoundedHttpsBodySink, BoundedHttpsClient, BoundedHttpsLimits,
    BoundedHttpsRequest, BoundedHttpsSinkError, HTTP_1_1_ALPN, encode_request, sha256_lower_hex,
};

const TEST_HOST: &str = "listing.test";
const TEST_TARGET: &str = "/?list-type=2&max-keys=1000&prefix=continuous_waveforms%2F2017%2F";
const TEST_UNIX_TIME_SECONDS: u64 = 1_800_000_000;
const RESPONSE_BODY: &[u8] = b"<ListBucketResult/>";

fn test_request() -> BoundedHttpsRequest {
    BoundedHttpsRequest {
        host: TEST_HOST.to_owned(),
        url: format!("https://{TEST_HOST}{TEST_TARGET}"),
        request_target: TEST_TARGET.to_owned(),
        user_agent: "seismic-code-tls-round-trip/1".to_owned(),
        accept: "application/xml".to_owned(),
        accept_encoding: "identity".to_owned(),
        limits: BoundedHttpsLimits {
            maximum_header_bytes: 16_384,
            maximum_header_fields: 64,
            maximum_body_bytes: 65_536,
            connect_timeout_ns: 10_000_000_000,
            read_write_timeout_ns: 10_000_000_000,
            request_deadline_ns: 30_000_000_000,
            total_deadline_ns: 60_000_000_000,
        },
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

/// A fixed verification clock, so certificate validity is decided by the
/// fixture rather than by when the suite happens to run.
#[derive(Debug)]
struct FixedTlsTime;

impl TimeProvider for FixedTlsTime {
    fn current_time(&self) -> Option<UnixTime> {
        Some(UnixTime::since_unix_epoch(Duration::from_secs(
            TEST_UNIX_TIME_SECONDS,
        )))
    }
}

/// Mirrors the production TLS posture from `BoundedHttpsClient::new`, but
/// anchored on a generated root instead of the platform trust store.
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
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|source| source.to_string())?;
        socket
            .set_write_timeout(Some(Duration::from_secs(10)))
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
            .set_read_timeout(Some(Duration::from_secs(10)))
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

fn content_length_response() -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        RESPONSE_BODY.len()
    )
    .into_bytes();
    response.extend_from_slice(RESPONSE_BODY);
    response
}

#[test]
fn an_authenticated_round_trip_sends_the_exact_request_and_records_tls_evidence() {
    let identity = test_identity(TEST_HOST, LeafValidity::Valid);
    let config = client_config(Some(identity.root.clone()));
    let server = spawn_tls_server(server_config(identity), content_length_response());

    let request = test_request();
    let mut client = BoundedHttpsClient::for_test(config, server.endpoint);
    let attempt = client.execute(&request);

    let response = attempt
        .result
        .expect("a valid local TLS round trip must succeed");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, RESPONSE_BODY);

    // The handshake actually happened, and left the evidence a caller relies on.
    assert_eq!(attempt.evidence.tls_protocol.as_deref(), Some("TLSv1_3"));
    assert_eq!(attempt.evidence.alpn_protocol.as_deref(), Some("http/1.1"));
    assert!(attempt.evidence.tls_cipher_suite.is_some());
    assert_eq!(
        attempt
            .evidence
            .peer_certificate_sha256
            .as_deref()
            .map(str::len),
        Some(64)
    );
    assert_eq!(attempt.evidence.dns_queries, 1);
    assert_eq!(attempt.evidence.address_attempts, 1);
    assert_eq!(attempt.evidence.connections_opened, 1);
    assert!(attempt.evidence.connected_peer_matches_selected);
    assert!(!attempt.evidence.plaintext_fallback);
    assert!(!attempt.evidence.connection_reused);
    attempt
        .evidence
        .validate(&request)
        .expect("evidence from a real handshake must validate");

    // Exactly the intended bytes reached the wire: no Authorization, Cookie, or
    // Referer header, and the origin-form target the evidence names.
    let request_bytes = server
        .thread
        .join()
        .expect("TLS server thread must not panic")
        .expect("TLS server must read the request");
    let request_text = String::from_utf8(request_bytes).expect("request must be ASCII");
    assert_eq!(request_text, encode_request(&request));
    let lowered = request_text.to_ascii_lowercase();
    assert!(!lowered.contains("authorization:"));
    assert!(!lowered.contains("cookie:"));
    assert!(!lowered.contains("referer:"));
    assert!(request_text.starts_with(&format!("GET {TEST_TARGET} HTTP/1.1\r\n")));
    assert!(lowered.contains(&format!("host: {TEST_HOST}\r\n")));
}

#[test]
fn certificate_hostname_validity_and_trust_fail_closed() {
    for (certificate_hostname, validity, trust_root) in [
        ("wrong.listing.test", LeafValidity::Valid, true),
        (TEST_HOST, LeafValidity::Expired, true),
        (TEST_HOST, LeafValidity::NotYetValid, true),
        (TEST_HOST, LeafValidity::Valid, false),
    ] {
        let identity = test_identity(certificate_hostname, validity);
        let config = client_config(trust_root.then(|| identity.root.clone()));
        let server = spawn_tls_server(server_config(identity), content_length_response());

        let request = test_request();
        let mut client = BoundedHttpsClient::for_test(config, server.endpoint);
        let attempt = client.execute(&request);

        let failure = attempt
            .result
            .expect_err("invalid certificate evidence must fail closed");
        assert_eq!(
            failure.stage, "tls_handshake",
            "unexpected stage for ({certificate_hostname}, {validity:?}, trust={trust_root})"
        );
        assert_eq!(failure.category, "tls_handshake_failed");
        // A rejected handshake must not leave partial success evidence behind.
        assert!(attempt.evidence.tls_protocol.is_none());
        assert!(attempt.evidence.peer_certificate_sha256.is_none());
        assert_eq!(attempt.evidence.http_bytes_received, 0);
        let _server_outcome = server
            .thread
            .join()
            .expect("TLS rejection server thread must not panic");
    }
}

#[test]
fn a_plaintext_endpoint_cannot_trigger_a_fallback() {
    let config = client_config(Some(
        test_identity(TEST_HOST, LeafValidity::Valid).root.clone(),
    ));
    let server = spawn_plaintext_server(content_length_response());

    let request = test_request();
    let mut client = BoundedHttpsClient::for_test(config, server.endpoint);
    let attempt = client.execute(&request);

    let failure = attempt
        .result
        .expect_err("a plaintext endpoint must fail the TLS handshake");
    assert_eq!(failure.stage, "tls_handshake");
    assert!(!attempt.evidence.plaintext_fallback);
    assert!(attempt.evidence.tls_protocol.is_none());
    server
        .thread
        .join()
        .expect("plaintext server thread must not panic")
        .expect("plaintext server must complete its one response");
}

#[test]
fn a_url_that_disagrees_with_the_host_and_target_is_refused_before_connecting() {
    // No server is spawned: the contract must be refused before any socket is
    // opened, so reaching one would itself be the failure.
    let unreachable = "127.0.0.1:1"
        .parse::<SocketAddr>()
        .expect("loopback discard endpoint must parse");
    let mut request = test_request();
    request.url = format!("https://other.listing.test{TEST_TARGET}");
    let mut client = BoundedHttpsClient::for_test(client_config(None), unreachable);
    let attempt = client.execute(&request);

    let failure = attempt
        .result
        .expect_err("a URL naming another origin must be refused");
    assert_eq!(failure.stage, "request");
    assert_eq!(failure.category, "url_target_mismatch");
    // Nothing may reach the network once the identity contract is broken.
    assert_eq!(attempt.evidence.dns_queries, 0);
    assert_eq!(attempt.evidence.connections_opened, 0);
}

// ---------------------------------------------------------------------------
// Streaming body acquisition
// ---------------------------------------------------------------------------

/// Records every run of bytes the transport delivers.
#[derive(Debug, Default)]
struct RecordingSink {
    bytes: Vec<u8>,
    writes: usize,
}

impl BoundedHttpsBodySink for RecordingSink {
    fn write_body(&mut self, bytes: &[u8]) -> Result<(), BoundedHttpsSinkError> {
        assert!(
            !bytes.is_empty(),
            "a sink must never receive an empty write"
        );
        self.bytes.extend_from_slice(bytes);
        self.writes = self.writes.saturating_add(1);
        Ok(())
    }
}

/// Fails once it has accepted more than `fail_after` bytes.
#[derive(Debug)]
struct FailingSink {
    accepted: usize,
    fail_after: usize,
}

impl BoundedHttpsBodySink for FailingSink {
    fn write_body(&mut self, bytes: &[u8]) -> Result<(), BoundedHttpsSinkError> {
        if self.accepted >= self.fail_after {
            return Err(BoundedHttpsSinkError::new("injected sink failure"));
        }
        self.accepted = self.accepted.saturating_add(bytes.len());
        Ok(())
    }
}

/// A body large enough to require several transport reads.
fn large_body() -> Vec<u8> {
    (0..20_000_u32)
        .map(|index| u8::try_from(index % 251).unwrap_or(0))
        .collect()
}

fn content_length_response_with(body: &[u8]) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(body);
    response
}

fn stream_against(
    response: Vec<u8>,
    expected_body_bytes: Option<u64>,
    sink: &mut impl BoundedHttpsBodySink,
) -> super::BoundedHttpsStreamAttempt {
    let identity = test_identity(TEST_HOST, LeafValidity::Valid);
    let config = client_config(Some(identity.root.clone()));
    let server = spawn_tls_server(server_config(identity), response);
    let request = test_request();
    let mut client = BoundedHttpsClient::for_test(config, server.endpoint);
    let attempt = client.execute_streaming(&request, expected_body_bytes, sink);
    let _server_outcome = server.thread.join().expect("server thread must not panic");
    attempt
}

#[test]
fn a_streamed_content_length_body_reaches_the_sink_across_multiple_reads() {
    let body = large_body();
    let mut sink = RecordingSink::default();
    let attempt = stream_against(
        content_length_response_with(&body),
        Some(u64::try_from(body.len()).expect("test body length fits u64")),
        &mut sink,
    );

    let outcome = attempt
        .result
        .expect("a bounded streamed body must succeed");
    assert_eq!(outcome.status, 200);
    assert_eq!(outcome.body_bytes_written, 20_000);
    assert_eq!(outcome.declared_content_length, Some(20_000));
    assert_eq!(
        outcome.framing,
        BoundedHttpBodyFraming::ContentLength(20_000)
    );
    // The payload was delivered incrementally, not buffered and handed over once.
    assert!(
        sink.writes > 1,
        "a 20 kB body should require several reads, saw {}",
        sink.writes
    );
    assert_eq!(sink.bytes, body);
    assert_eq!(outcome.body_sha256, sha256_lower_hex(&body));
}

#[test]
fn a_streamed_chunked_body_reaches_the_sink_without_framing_bytes() {
    let mut response =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
    response.extend_from_slice(b"5\r\nhello\r\n1\r\n \r\n5\r\nworld\r\n0\r\n\r\n");
    let mut sink = RecordingSink::default();
    let attempt = stream_against(response, Some(11), &mut sink);

    let outcome = attempt
        .result
        .expect("a chunked streamed body must succeed");
    assert_eq!(outcome.framing, BoundedHttpBodyFraming::Chunked);
    assert_eq!(outcome.body_bytes_written, 11);
    // Only decoded bytes: no chunk sizes, CRLFs, or terminator.
    assert_eq!(sink.bytes, b"hello world");
    assert_eq!(outcome.body_sha256, sha256_lower_hex(b"hello world"));
}

#[test]
fn a_streamed_connection_close_body_is_delivered_within_its_bound() {
    let response =
        b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\npayload"
            .to_vec();
    let mut sink = RecordingSink::default();
    let attempt = stream_against(response, Some(7), &mut sink);

    let outcome = attempt
        .result
        .expect("a connection-close streamed body must succeed");
    assert_eq!(outcome.framing, BoundedHttpBodyFraming::ConnectionClose);
    assert_eq!(sink.bytes, b"payload");
    assert_eq!(outcome.body_bytes_written, 7);
}

#[test]
fn a_sink_failure_after_a_partial_write_fails_the_transfer() {
    let body = large_body();
    let mut sink = FailingSink {
        accepted: 0,
        fail_after: 8_192,
    };
    let attempt = stream_against(content_length_response_with(&body), None, &mut sink);

    let failure = attempt
        .result
        .expect_err("a sink failure must fail the transfer");
    assert_eq!(failure.stage, "http_response");
    assert_eq!(failure.category, "sink_write_failed");
    assert!(
        failure.detail.contains("injected sink failure"),
        "{}",
        failure.detail
    );
}

#[test]
fn a_truncated_body_fails_rather_than_reporting_a_short_object() {
    // Declares 20,000 bytes and then closes after 100.
    let mut response =
        b"HTTP/1.1 200 OK\r\nContent-Length: 20000\r\nConnection: close\r\n\r\n".to_vec();
    response.extend_from_slice(&large_body()[..100]);
    let mut sink = RecordingSink::default();
    let attempt = stream_against(response, Some(20_000), &mut sink);

    let failure = attempt
        .result
        .expect_err("a truncated body must not succeed");
    assert_eq!(failure.category, "truncated_response_body");
}

#[test]
fn a_body_longer_than_its_declared_length_is_rejected() {
    let mut response =
        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n".to_vec();
    response.extend_from_slice(b"hello world");
    let mut sink = RecordingSink::default();
    let attempt = stream_against(response, None, &mut sink);

    let failure = attempt
        .result
        .expect_err("a body exceeding Content-Length must be rejected");
    assert_eq!(failure.category, "content_length_mismatch");
}

/// The manifest size check, applied where a mismatch can still be refused.
#[test]
fn an_expected_size_mismatch_is_rejected_even_when_framing_is_valid() {
    let body = large_body();
    let mut sink = RecordingSink::default();
    let attempt = stream_against(content_length_response_with(&body), Some(19_999), &mut sink);

    let failure = attempt
        .result
        .expect_err("a size differing from the manifest must be refused");
    assert_eq!(failure.stage, "http_response");
    assert_eq!(failure.category, "expected_size_mismatch");
    assert!(failure.detail.contains("19999"), "{}", failure.detail);
}

/// The buffered API must keep behaving exactly as before the refactor, since
/// both paths now share one body reader.
#[test]
fn the_buffered_api_returns_the_same_bytes_as_the_streaming_api() {
    let body = large_body();

    let identity = test_identity(TEST_HOST, LeafValidity::Valid);
    let config = client_config(Some(identity.root.clone()));
    let server = spawn_tls_server(server_config(identity), content_length_response_with(&body));
    let request = test_request();
    let mut buffered_client = BoundedHttpsClient::for_test(config, server.endpoint);
    let buffered = buffered_client
        .execute(&request)
        .result
        .expect("buffered read must succeed");
    let _buffered_server = server.thread.join().expect("server thread must not panic");

    let mut sink = RecordingSink::default();
    let streamed = stream_against(content_length_response_with(&body), None, &mut sink)
        .result
        .expect("streamed read must succeed");

    assert_eq!(buffered.body, sink.bytes);
    assert_eq!(buffered.status, streamed.status);
    assert_eq!(buffered.framing, streamed.framing);
    assert_eq!(
        buffered.declared_content_length,
        streamed.declared_content_length
    );
    assert_eq!(buffered.header_fields, streamed.header_fields);
    assert_eq!(sha256_lower_hex(&buffered.body), streamed.body_sha256);
}
