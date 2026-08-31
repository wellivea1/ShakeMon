use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    http1::{ParsedResponse, ResponseLimits, parse_response_bytes},
    https::{
        Connector, HttpsRequest, HttpsTransport, LiveClock, PhaseTimings,
        RedactedTransportEvidence, Resolver, SystemLiveClock, TransportFailure, render_request,
    },
};
use crate::{
    TaskError,
    parser_caller_limits::{
        SELECTED_HTTP_MAXIMUM_HEADER_BYTES as MAXIMUM_HEADER_BYTES,
        SELECTED_HTTP_MAXIMUM_HEADER_FIELDS as MAXIMUM_HEADER_FIELDS,
        SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES as MAXIMUM_BODY_BYTES,
    },
};

const TEMPORARY_SCHEMA_VERSION: &str = "eew.france-seedlink-documentation-temporary-observation/2";
const PROTOCOL_VERSION: &str = "eew.france-seedlink-documentation-protocol/2";
const LIVE_REGISTRATION_SCHEMA_VERSION: &str = "eew.france-seedlink-documentation-registration/2";
const LIVE_REGISTRATION_ID: &str =
    "iteration-0-france-seedlink-documentation-clarification-2026-08-13-v2";
const LIVE_REGISTRATION_PATH: &str =
    "internal/audits/2026-08-13-france-seedlink-documentation-clarification-registration-v2.json";
const LIVE_REGISTRATION_SHA256: &str =
    "25f588be6ac63a2c07b69bc1ad153dc2545ac5d4faca1dd652b882b7b9a78553";
const IMPLEMENTATION_CHECKPOINT_COMMIT: &str = "f4aaf857e2234b8b6c624aaff6f4f085f99986b5";
const EVIDENCE_CHECKPOINT_COMMIT: &str = "15c4e449917a2346f6c13e98d12ccd97435df3c2";
const IMPLEMENTATION_MACHINE_EVIDENCE_PATH: &str =
    "internal/evidence/reports/2026-08-13-france-seedlink-documentation-v2-implementation.json";
const IMPLEMENTATION_MACHINE_EVIDENCE_SHA256: &str =
    "cc9dac1a3cb8485148b07afaf81ca3a9aa635530225714d133a40c5995cc6760";
const IMPLEMENTATION_HUMAN_EVIDENCE_PATH: &str =
    "internal/evidence/reports/2026-08-13-france-seedlink-documentation-v2-implementation.md";
const IMPLEMENTATION_HUMAN_EVIDENCE_SHA256: &str =
    "7b54edd71d835b8696847d8a4f661e1a0db055e4dc53627a449e6207c1fd114a";
const DECISION_COMMIT: &str = "c013e4089aca36b28997c8e682993c76aca6692e";
const PREDECESSOR_RESULT_COMMIT: &str = "fa6cbe1249d9aaba9be9bbac0c09ad0c47c4c305";
const PREDECESSOR_RESULT_SHA256: &str =
    "daf99254eeac10f9adfcbd83cc6567afd67595a0e5c8da016a572e7f24eac5e1";
const SOURCE_ID: &str = "fr_realtime_seedlink_documentation";
const HOST: &str = "seismology.epos-france.fr";
const URL: &str = "https://seismology.epos-france.fr/real-time-seedlink/";
const REQUEST_TARGET: &str = "/real-time-seedlink/";
const USER_AGENT: &str = "eew-iteration0-france-seedlink-doc/2.0";
const ACCEPT: &str = "text/html, text/plain;q=0.8";
const ACCEPT_ENCODING: &str = "identity";
const MAXIMUM_TEMPORARY_JSON_BYTES: u64 = 262_144;
const CONNECT_TIMEOUT_NS: u64 = 10_000_000_000;
const READ_WRITE_TIMEOUT_NS: u64 = 10_000_000_000;
const OPERATION_TIMEOUT_NS: u64 = 30_000_000_000;
const FIXTURE_BODY_PATH: &str = "tests/fixtures/provider-audit/france-seedlink-doc-v2.html";
const BODY_FILE_NAME: &str = "body.bin";
const TRANSPORT_FILE_NAME: &str = "transport.json";
const EXPECTED_REQUEST: &str = "GET /real-time-seedlink/ HTTP/1.1\r\nHost: seismology.epos-france.fr\r\nUser-Agent: eew-iteration0-france-seedlink-doc/2.0\r\nAccept: text/html, text/plain;q=0.8\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n";

pub(crate) fn run_fixture(
    root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let output = parse_fixture_arguments(root, arguments)?;
    validate_temporary_output_path(root, &output)?;
    let body = read_bounded_file(&root.join(FIXTURE_BODY_PATH), MAXIMUM_BODY_BYTES)?;
    let response_bytes = fixture_http_response(&body)?;
    let response = parse_response_bytes(
        &response_bytes,
        ResponseLimits {
            maximum_header_bytes: MAXIMUM_HEADER_BYTES,
            maximum_header_fields: MAXIMUM_HEADER_FIELDS,
            maximum_body_bytes: MAXIMUM_BODY_BYTES,
        },
    )
    .map_err(|source| {
        TaskError::Audit(format!("parse documentation fixture response: {source}"))
    })?;
    let clock: Arc<dyn LiveClock> = Arc::new(FixtureClock::new());
    let mut transport = FixtureTransport::new(response, response_bytes.len());
    execute_and_write(&output, "synthetic_fixture", clock.as_ref(), &mut transport)
}

pub(crate) fn run_live(
    root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let arguments = parse_live_arguments(root, arguments)?;
    if LIVE_REGISTRATION_SHA256.is_empty() {
        return Err(TaskError::Audit(
            "France documentation clarification v2 has no compiled live registration hash; no resolver, socket, or output was constructed"
                .to_owned(),
        ));
    }
    let registration = load_live_registration(root, &arguments.registration)?;
    validate_registered_temporary_output(root, &arguments.temporary_output, &registration)?;
    validate_temporary_output_path(root, &arguments.temporary_output)?;
    let now = OffsetDateTime::now_utc();
    ensure_registration_active(&registration, now)?;
    if !worktree_is_clean(root)? {
        return Err(TaskError::Audit(
            "France documentation clarification v2 requires a clean committed worktree before resolver construction"
                .to_owned(),
        ));
    }
    let clock: Arc<dyn LiveClock> = Arc::new(SystemLiveClock::new());
    let inner = HttpsTransport::production(Arc::clone(&clock))?;
    let mut transport = LiveDocumentationTransport { inner };
    execute_and_write(
        &arguments.temporary_output,
        "live_official_documentation",
        clock.as_ref(),
        &mut transport,
    )
}

#[derive(Debug)]
struct LiveArguments {
    registration: PathBuf,
    temporary_output: PathBuf,
}

fn parse_fixture_arguments(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<PathBuf, TaskError> {
    if arguments.next().as_deref() != Some(OsStr::new("--temporary-output")) {
        return Err(TaskError::Usage);
    }
    let output = arguments.next().ok_or(TaskError::Usage)?;
    if arguments.next().is_some() {
        return Err(TaskError::Usage);
    }
    resolve_workspace_path(root, Path::new(&output))
}

fn parse_live_arguments(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<LiveArguments, TaskError> {
    if arguments.next().as_deref() != Some(OsStr::new("--registration")) {
        return Err(TaskError::Usage);
    }
    let registration = arguments.next().ok_or(TaskError::Usage)?;
    if arguments.next().as_deref() != Some(OsStr::new("--temporary-output")) {
        return Err(TaskError::Usage);
    }
    let temporary_output = arguments.next().ok_or(TaskError::Usage)?;
    if arguments.next().is_some() {
        return Err(TaskError::Usage);
    }
    Ok(LiveArguments {
        registration: resolve_workspace_path(root, Path::new(&registration))?,
        temporary_output: resolve_workspace_path(root, Path::new(&temporary_output))?,
    })
}

fn resolve_workspace_path(root: &Path, path: &Path) -> Result<PathBuf, TaskError> {
    let relative = if path.is_absolute() {
        path.strip_prefix(root).map_err(|_| {
            TaskError::Audit(format!(
                "path `{}` is outside the workspace",
                path.display()
            ))
        })?
    } else {
        path
    };
    let mut normalized = PathBuf::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(TaskError::Audit(format!(
                    "path `{}` contains a disallowed component",
                    path.display()
                )));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(TaskError::Audit("path must name an output".to_owned()));
    }
    Ok(root.join(normalized))
}

fn validate_temporary_output_path(root: &Path, output: &Path) -> Result<(), TaskError> {
    let target = root.join("target");
    let relative = output.strip_prefix(&target).map_err(|_| {
        TaskError::Audit(
            "temporary output must be inside the workspace target directory".to_owned(),
        )
    })?;
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(TaskError::Audit(
            "temporary output must be a normalized descendant of target".to_owned(),
        ));
    }
    if output.exists() {
        return Err(TaskError::Audit(format!(
            "refusing to replace existing temporary output `{}`",
            output.display()
        )));
    }
    let parent = output.parent().ok_or_else(|| {
        TaskError::Audit("temporary output must have a parent directory".to_owned())
    })?;
    let parent_metadata = fs::symlink_metadata(parent)
        .map_err(|source| TaskError::Io("inspect temporary output parent", source))?;
    if !parent_metadata.is_dir() || parent_metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "temporary output parent must be a non-symlink directory".to_owned(),
        ));
    }
    Ok(())
}

fn read_bounded_file(path: &Path, maximum_bytes: usize) -> Result<Vec<u8>, TaskError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| TaskError::Io("inspect bounded file", source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(format!(
            "bounded input `{}` must be a regular non-symlink file",
            path.display()
        )));
    }
    let maximum_u64 = u64::try_from(maximum_bytes)
        .map_err(|_| TaskError::Audit("file limit does not fit u64".to_owned()))?;
    if metadata.len() > maximum_u64 {
        return Err(TaskError::Audit(format!(
            "bounded input `{}` exceeds {maximum_bytes} bytes",
            path.display()
        )));
    }
    let file = File::open(path).map_err(|source| TaskError::Io("open bounded file", source))?;
    let capacity = maximum_bytes
        .checked_add(1)
        .ok_or_else(|| TaskError::Audit("bounded file read capacity overflow".to_owned()))?;
    let mut bytes = Vec::new();
    file.take(
        u64::try_from(capacity).map_err(|_| {
            TaskError::Audit("bounded file read capacity does not fit u64".to_owned())
        })?,
    )
    .read_to_end(&mut bytes)
    .map_err(|source| TaskError::Io("read bounded file", source))?;
    if bytes.len() > maximum_bytes {
        return Err(TaskError::Audit(format!(
            "bounded input `{}` grew beyond {maximum_bytes} bytes",
            path.display()
        )));
    }
    Ok(bytes)
}

fn fixture_http_response(body: &[u8]) -> Result<Vec<u8>, TaskError> {
    let length = u64::try_from(body.len())
        .map_err(|_| TaskError::Audit("fixture body length does not fit u64".to_owned()))?;
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=UTF-8\r\nContent-Length: {length}\r\nSet-Cookie: language=fixture-secret; Path=/\r\nSet-Cookie: session-token=fixture-session-secret; Secure\r\nConnection: close\r\n\r\n"
    );
    let mut response = Vec::with_capacity(head.len().saturating_add(body.len()));
    response.extend_from_slice(head.as_bytes());
    response.extend_from_slice(body);
    Ok(response)
}

trait DocumentationTransport {
    fn get(&mut self, request: &HttpsRequest<'_>) -> DocumentationAttempt;
}

#[derive(Debug)]
struct DocumentationAttempt {
    transport: TransportRecord,
    result: Result<ParsedResponse, FailureRecord>,
}

struct LiveDocumentationTransport<R, C> {
    inner: HttpsTransport<R, C>,
}

impl<R, C> DocumentationTransport for LiveDocumentationTransport<R, C>
where
    R: Resolver,
    C: Connector,
{
    fn get(&mut self, request: &HttpsRequest<'_>) -> DocumentationAttempt {
        let attempt = self.inner.execute(request);
        DocumentationAttempt {
            transport: TransportRecord::live(attempt.evidence.redacted()),
            result: attempt.result.map_err(FailureRecord::from_transport),
        }
    }
}

#[derive(Debug)]
struct FixtureTransport {
    response: Option<ParsedResponse>,
    http_bytes: usize,
}

impl FixtureTransport {
    fn new(response: ParsedResponse, http_bytes: usize) -> Self {
        Self {
            response: Some(response),
            http_bytes,
        }
    }
}

impl DocumentationTransport for FixtureTransport {
    fn get(&mut self, request: &HttpsRequest<'_>) -> DocumentationAttempt {
        let rendered = render_request(request);
        let result = match rendered {
            Ok(rendered) if rendered == EXPECTED_REQUEST => self.response.take().ok_or_else(|| {
                FailureRecord::new(
                    "fixture",
                    "fixture_response_consumed",
                    "fixture response can be consumed only once",
                )
            }),
            Ok(_) => Err(FailureRecord::new(
                "fixture",
                "fixture_request_mismatch",
                "rendered request differs from the exact fixture request",
            )),
            Err(failure) => Err(FailureRecord::from_transport(failure)),
        };
        DocumentationAttempt {
            transport: TransportRecord::fixture(self.http_bytes),
            result,
        }
    }
}

fn execute_and_write(
    output: &Path,
    execution_mode: &'static str,
    clock: &dyn LiveClock,
    transport: &mut impl DocumentationTransport,
) -> Result<(), TaskError> {
    let started = ClockReading::read(clock)?;
    let deadline = started
        .monotonic_ns
        .checked_add(OPERATION_TIMEOUT_NS)
        .ok_or_else(|| TaskError::Audit("documentation deadline overflow".to_owned()))?;
    let request = HttpsRequest {
        host: HOST,
        url: URL,
        request_target: REQUEST_TARGET,
        user_agent: USER_AGENT,
        accept: ACCEPT,
        accept_encoding: ACCEPT_ENCODING,
        maximum_header_bytes: MAXIMUM_HEADER_BYTES,
        maximum_header_fields: MAXIMUM_HEADER_FIELDS,
        maximum_response_bytes: MAXIMUM_BODY_BYTES,
        connect_timeout_ns: CONNECT_TIMEOUT_NS,
        read_write_timeout_ns: READ_WRITE_TIMEOUT_NS,
        candidate_deadline_ns: deadline,
        total_deadline_ns: deadline,
    };
    let rendered_request = render_request(&request).map_err(|failure| {
        TaskError::Audit(format!(
            "render documentation request: {}: {}",
            failure.category, failure.detail
        ))
    })?;
    if rendered_request != EXPECTED_REQUEST {
        return Err(TaskError::Audit(
            "rendered documentation request differs from its frozen bytes".to_owned(),
        ));
    }
    reserve_temporary_output(output)?;
    let attempt = transport.get(&request);
    let completed = ClockReading::read(clock)?;
    let timing = TimingRecord::new(started, completed)?;
    let (http, body, failure) = match attempt.result {
        Ok(response) => evaluate_response(response),
        Err(failure) => (None, None, Some(failure)),
    };
    let executor_verdict = if failure.is_none() { "pass" } else { "fail" };
    let observation = TemporaryObservation {
        schema_version: TEMPORARY_SCHEMA_VERSION.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        execution_mode: execution_mode.to_owned(),
        evidence_class: "component_only".to_owned(),
        source_id: SOURCE_ID.to_owned(),
        request: RequestRecord {
            method: "GET".to_owned(),
            url: URL.to_owned(),
            host: HOST.to_owned(),
            request_target: REQUEST_TARGET.to_owned(),
            user_agent: USER_AGENT.to_owned(),
            accept: ACCEPT.to_owned(),
            accept_encoding: ACCEPT_ENCODING.to_owned(),
            connection_close: true,
            request_bytes: rendered_request.len(),
            request_sha256: sha256_hex(rendered_request.as_bytes()),
        },
        timing,
        transport: attempt.transport,
        http,
        failure,
        body_file: body.as_ref().map(|_| BODY_FILE_NAME.to_owned()),
        executor_verdict: executor_verdict.to_owned(),
        retention: RetentionRecord {
            body_temporary: body.is_some(),
            raw_headers_retained: false,
            cookie_values_or_attributes_retained: false,
            certificate_bytes_retained: false,
            resolved_addresses_retained: false,
            credentials_retained: false,
            provider_data_retained: false,
        },
        qualification: Qualification::all_false(),
    };
    validate_observation(&observation, body.as_deref())?;
    write_temporary_output(output, &observation, body.as_deref())?;
    if executor_verdict == "pass" {
        Ok(())
    } else {
        Err(TaskError::Audit(
            "documentation clarification transport failed; strict temporary failure evidence was written and no retry was attempted"
                .to_owned(),
        ))
    }
}

fn evaluate_response(
    response: ParsedResponse,
) -> (Option<HttpRecord>, Option<Vec<u8>>, Option<FailureRecord>) {
    let http = HttpRecord::from_response(&response);
    let failure = expected_validation_failure(&http)
        .map(|(category, detail)| FailureRecord::new("validation", category, detail));
    let body = failure.is_none().then_some(response.body);
    (Some(http), body, failure)
}

fn is_documentation_media_type(value: &str) -> bool {
    let media_type = value.split(';').next().map(str::trim);
    media_type.is_some_and(|media_type| {
        media_type.eq_ignore_ascii_case("text/html")
            || media_type.eq_ignore_ascii_case("text/plain")
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemporaryObservation {
    schema_version: String,
    protocol_version: String,
    execution_mode: String,
    evidence_class: String,
    source_id: String,
    request: RequestRecord,
    timing: TimingRecord,
    transport: TransportRecord,
    http: Option<HttpRecord>,
    failure: Option<FailureRecord>,
    body_file: Option<String>,
    executor_verdict: String,
    retention: RetentionRecord,
    qualification: Qualification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestRecord {
    method: String,
    url: String,
    host: String,
    request_target: String,
    user_agent: String,
    accept: String,
    accept_encoding: String,
    connection_close: bool,
    request_bytes: usize,
    request_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockReading {
    utc: String,
    monotonic_ns: u64,
}

impl ClockReading {
    fn read(clock: &dyn LiveClock) -> Result<Self, TaskError> {
        Ok(Self {
            utc: clock
                .utc_now()
                .format(&Rfc3339)
                .map_err(|source| TaskError::Audit(format!("format UTC evidence: {source}")))?,
            monotonic_ns: clock.monotonic_ns(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimingRecord {
    started_at_utc: String,
    completed_at_utc: String,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    duration_monotonic_ns: u64,
}

impl TimingRecord {
    fn new(started: ClockReading, completed: ClockReading) -> Result<Self, TaskError> {
        let duration = completed
            .monotonic_ns
            .checked_sub(started.monotonic_ns)
            .ok_or_else(|| {
                TaskError::Audit("documentation monotonic clock regressed".to_owned())
            })?;
        Ok(Self {
            started_at_utc: started.utc,
            completed_at_utc: completed.utc,
            started_monotonic_ns: started.monotonic_ns,
            completed_monotonic_ns: completed.monotonic_ns,
            duration_monotonic_ns: duration,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransportRecord {
    network_access: bool,
    requested_host: String,
    requested_url: String,
    resolved_address_count: usize,
    selected_address_is_first: bool,
    connected_peer_matches_selected: bool,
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

impl TransportRecord {
    fn live(evidence: RedactedTransportEvidence) -> Self {
        Self {
            network_access: evidence.dns_queries > 0,
            requested_host: evidence.requested_host,
            requested_url: evidence.requested_url,
            resolved_address_count: evidence.resolved_address_count,
            selected_address_is_first: evidence.selected_address_is_first,
            connected_peer_matches_selected: evidence.connected_peer_matches_selected,
            dns_queries: evidence.dns_queries,
            address_attempts: evidence.address_attempts,
            connections_opened: evidence.connections_opened,
            tls_protocol: evidence.tls_protocol,
            tls_cipher_suite: evidence.tls_cipher_suite,
            alpn_protocol: evidence.alpn_protocol,
            peer_certificate_sha256: evidence.peer_certificate_sha256,
            redirects_followed: evidence.redirects_followed,
            retries: evidence.retries,
            proxy_used: evidence.proxy_used,
            plaintext_fallback: evidence.plaintext_fallback,
            connection_reused: evidence.connection_reused,
            http_bytes_received: evidence.http_bytes_received,
            phases: evidence.phases,
        }
    }

    fn fixture(http_bytes: usize) -> Self {
        Self {
            network_access: false,
            requested_host: HOST.to_owned(),
            requested_url: URL.to_owned(),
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
            http_bytes_received: u64::try_from(http_bytes).unwrap_or(u64::MAX),
            phases: PhaseTimings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HttpRecord {
    version: String,
    status: u16,
    framing: String,
    media_type: Option<String>,
    content_encoding: Option<String>,
    location_header_present: bool,
    authentication_challenge_present: bool,
    set_cookie_names: Vec<String>,
    upgrade_present: bool,
    declared_content_length: Option<u64>,
    header_bytes: usize,
    header_fields: usize,
    body_bytes: usize,
    body_sha256: String,
}

impl HttpRecord {
    fn from_response(response: &ParsedResponse) -> Self {
        Self {
            version: response.http_version.to_owned(),
            status: response.status,
            framing: response.framing.name().to_owned(),
            media_type: response.media_type.clone(),
            content_encoding: response.content_encoding.clone(),
            location_header_present: response.location_header_present,
            authentication_challenge_present: response.authentication_challenge_present,
            set_cookie_names: response.set_cookie_names.clone(),
            upgrade_present: response.upgrade_present,
            declared_content_length: response.declared_content_length,
            header_bytes: response.header_bytes,
            header_fields: response.header_fields,
            body_bytes: response.body.len(),
            body_sha256: sha256_hex(&response.body),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FailureRecord {
    stage: String,
    category: String,
    detail: String,
}

impl FailureRecord {
    fn new(stage: &str, category: &str, detail: &str) -> Self {
        Self {
            stage: stage.to_owned(),
            category: category.to_owned(),
            detail: detail.to_owned(),
        }
    }

    fn from_transport(failure: TransportFailure) -> Self {
        Self {
            stage: failure.stage.to_owned(),
            category: failure.category.to_owned(),
            detail: failure.detail,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetentionRecord {
    body_temporary: bool,
    raw_headers_retained: bool,
    cookie_values_or_attributes_retained: bool,
    certificate_bytes_retained: bool,
    resolved_addresses_retained: bool,
    credentials_retained: bool,
    provider_data_retained: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Qualification {
    region_selected: bool,
    provider_qualified: bool,
    realtime_stream_inventory_claim: bool,
    latency_claim: bool,
    continuity_claim: bool,
    raw_retention_rights_established: bool,
    provider_contact_authorized: bool,
    earthquake_detector_exists: bool,
    warning_capability: bool,
    scientific_gate_satisfied: bool,
    public_candidate_gate_satisfied: bool,
    operationally_qualified: bool,
}

impl Qualification {
    const fn all_false() -> Self {
        Self {
            region_selected: false,
            provider_qualified: false,
            realtime_stream_inventory_claim: false,
            latency_claim: false,
            continuity_claim: false,
            raw_retention_rights_established: false,
            provider_contact_authorized: false,
            earthquake_detector_exists: false,
            warning_capability: false,
            scientific_gate_satisfied: false,
            public_candidate_gate_satisfied: false,
            operationally_qualified: false,
        }
    }

    fn any_true(&self) -> bool {
        self.region_selected
            || self.provider_qualified
            || self.realtime_stream_inventory_claim
            || self.latency_claim
            || self.continuity_claim
            || self.raw_retention_rights_established
            || self.provider_contact_authorized
            || self.earthquake_detector_exists
            || self.warning_capability
            || self.scientific_gate_satisfied
            || self.public_candidate_gate_satisfied
            || self.operationally_qualified
    }
}

fn validate_observation(
    observation: &TemporaryObservation,
    body: Option<&[u8]>,
) -> Result<(), TaskError> {
    if observation.schema_version != TEMPORARY_SCHEMA_VERSION
        || observation.protocol_version != PROTOCOL_VERSION
        || observation.evidence_class != "component_only"
        || observation.source_id != SOURCE_ID
    {
        return Err(TaskError::Audit(
            "temporary documentation evidence identity is invalid".to_owned(),
        ));
    }
    if !matches!(
        observation.execution_mode.as_str(),
        "synthetic_fixture" | "live_official_documentation"
    ) {
        return Err(TaskError::Audit(
            "temporary documentation execution mode is invalid".to_owned(),
        ));
    }
    validate_request_record(&observation.request)?;
    validate_timing(&observation.timing)?;
    validate_transport(
        &observation.transport,
        &observation.execution_mode,
        observation.http.is_some(),
        &observation.timing,
    )?;
    if observation.qualification.any_true() {
        return Err(TaskError::Audit(
            "temporary documentation evidence cannot set a qualification field".to_owned(),
        ));
    }
    if observation.retention.raw_headers_retained
        || observation.retention.cookie_values_or_attributes_retained
        || observation.retention.certificate_bytes_retained
        || observation.retention.resolved_addresses_retained
        || observation.retention.credentials_retained
        || observation.retention.provider_data_retained
    {
        return Err(TaskError::Audit(
            "temporary documentation evidence violates the retention boundary".to_owned(),
        ));
    }
    match observation.executor_verdict.as_str() {
        "pass" => {
            if observation.failure.is_some()
                || observation.body_file.as_deref() != Some(BODY_FILE_NAME)
                || !observation.retention.body_temporary
                || body.is_none()
            {
                return Err(TaskError::Audit(
                    "passing temporary evidence has inconsistent body or failure state".to_owned(),
                ));
            }
            validate_http(
                observation.http.as_ref().ok_or_else(|| {
                    TaskError::Audit("passing temporary evidence omitted HTTP evidence".to_owned())
                })?,
                body,
            )?;
        }
        "fail" => {
            let failure = observation.failure.as_ref().ok_or_else(|| {
                TaskError::Audit("failed temporary evidence omitted its failure".to_owned())
            })?;
            if observation.body_file.is_some()
                || observation.retention.body_temporary
                || body.is_some()
            {
                return Err(TaskError::Audit(
                    "failed temporary evidence has inconsistent body or failure state".to_owned(),
                ));
            }
            if failure.stage == "validation" {
                validate_failed_http(
                    observation.http.as_ref().ok_or_else(|| {
                        TaskError::Audit(
                            "validation failure omitted its bounded HTTP evidence".to_owned(),
                        )
                    })?,
                    failure,
                )?;
            } else if observation.http.is_some() {
                return Err(TaskError::Audit(
                    "transport failure cannot contain parsed HTTP evidence".to_owned(),
                ));
            }
        }
        _ => {
            return Err(TaskError::Audit(
                "temporary documentation executor verdict is invalid".to_owned(),
            ));
        }
    }
    Ok(())
}

fn validate_request_record(request: &RequestRecord) -> Result<(), TaskError> {
    let expected = HttpsRequest {
        host: HOST,
        url: URL,
        request_target: REQUEST_TARGET,
        user_agent: USER_AGENT,
        accept: ACCEPT,
        accept_encoding: ACCEPT_ENCODING,
        maximum_header_bytes: MAXIMUM_HEADER_BYTES,
        maximum_header_fields: MAXIMUM_HEADER_FIELDS,
        maximum_response_bytes: MAXIMUM_BODY_BYTES,
        connect_timeout_ns: CONNECT_TIMEOUT_NS,
        read_write_timeout_ns: READ_WRITE_TIMEOUT_NS,
        candidate_deadline_ns: OPERATION_TIMEOUT_NS,
        total_deadline_ns: OPERATION_TIMEOUT_NS,
    };
    let rendered = render_request(&expected).map_err(|failure| {
        TaskError::Audit(format!(
            "validate rendered request: {}: {}",
            failure.category, failure.detail
        ))
    })?;
    if request.method != "GET"
        || request.url != URL
        || request.host != HOST
        || request.request_target != REQUEST_TARGET
        || request.user_agent != USER_AGENT
        || request.accept != ACCEPT
        || request.accept_encoding != ACCEPT_ENCODING
        || !request.connection_close
        || request.request_bytes != rendered.len()
        || request.request_sha256 != sha256_hex(rendered.as_bytes())
    {
        return Err(TaskError::Audit(
            "temporary documentation request evidence is invalid".to_owned(),
        ));
    }
    Ok(())
}

fn validate_timing(timing: &TimingRecord) -> Result<(), TaskError> {
    OffsetDateTime::parse(&timing.started_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse start UTC: {source}")))?;
    OffsetDateTime::parse(&timing.completed_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse completion UTC: {source}")))?;
    let duration = timing
        .completed_monotonic_ns
        .checked_sub(timing.started_monotonic_ns)
        .ok_or_else(|| TaskError::Audit("temporary timing clock regressed".to_owned()))?;
    if duration != timing.duration_monotonic_ns || duration > OPERATION_TIMEOUT_NS {
        return Err(TaskError::Audit(
            "temporary documentation timing exceeds or contradicts its bounds".to_owned(),
        ));
    }
    Ok(())
}

fn validate_transport(
    transport: &TransportRecord,
    mode: &str,
    requires_complete_https: bool,
    timing: &TimingRecord,
) -> Result<(), TaskError> {
    if transport.requested_host != HOST
        || transport.requested_url != URL
        || transport.redirects_followed != 0
        || transport.retries != 0
        || transport.proxy_used
        || transport.plaintext_fallback
        || transport.connection_reused
    {
        return Err(TaskError::Audit(
            "temporary transport exceeds the direct one-shot contract".to_owned(),
        ));
    }
    validate_phase_timings(&transport.phases, timing)?;
    if mode == "synthetic_fixture" {
        if transport.network_access
            || transport.resolved_address_count != 0
            || transport.selected_address_is_first
            || transport.connected_peer_matches_selected
            || transport.dns_queries != 0
            || transport.address_attempts != 0
            || transport.connections_opened != 0
            || transport.tls_protocol.is_some()
            || transport.tls_cipher_suite.is_some()
            || transport.alpn_protocol.is_some()
            || transport.peer_certificate_sha256.is_some()
            || transport.phases != PhaseTimings::default()
        {
            return Err(TaskError::Audit(
                "synthetic fixture fabricated live transport evidence".to_owned(),
            ));
        }
    } else {
        validate_live_transport(transport, requires_complete_https)?;
    }
    Ok(())
}

fn validate_phase_timings(phases: &PhaseTimings, timing: &TimingRecord) -> Result<(), TaskError> {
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
            return Err(TaskError::Audit(
                "transport phase evidence resumes after an omitted phase".to_owned(),
            ));
        }
        let duration = phase
            .completed_monotonic_ns
            .checked_sub(phase.started_monotonic_ns)
            .ok_or_else(|| TaskError::Audit("transport phase clock regressed".to_owned()))?;
        if duration != phase.duration_monotonic_ns
            || duration > OPERATION_TIMEOUT_NS
            || phase.started_monotonic_ns < timing.started_monotonic_ns
            || phase.completed_monotonic_ns > timing.completed_monotonic_ns
            || prior_completed.is_some_and(|completed| phase.started_monotonic_ns < completed)
        {
            return Err(TaskError::Audit(
                "transport phase timing exceeds or contradicts its serial bounds".to_owned(),
            ));
        }
        prior_completed = Some(phase.completed_monotonic_ns);
    }
    Ok(())
}

fn validate_live_transport(
    transport: &TransportRecord,
    requires_complete_https: bool,
) -> Result<(), TaskError> {
    let tls_complete = matches!(
        transport.tls_protocol.as_deref(),
        Some("TLSv1_2" | "TLSv1_3")
    ) && transport.tls_cipher_suite.is_some()
        && transport
            .peer_certificate_sha256
            .as_deref()
            .is_some_and(is_lowercase_sha256);
    let tls_partially_populated = transport.tls_protocol.is_some()
        || transport.tls_cipher_suite.is_some()
        || transport.alpn_protocol.is_some()
        || transport.peer_certificate_sha256.is_some();
    let structure_invalid = transport.dns_queries > 1
        || transport.address_attempts > 1
        || transport.connections_opened > 1
        || transport.network_access != (transport.dns_queries == 1)
        || transport.phases.dns.is_some() != (transport.dns_queries == 1)
        || (transport.dns_queries == 0 && transport.resolved_address_count != 0)
        || transport.address_attempts > transport.dns_queries
        || transport.connections_opened > transport.address_attempts
        || (transport.resolved_address_count == 0 && transport.selected_address_is_first)
        || (transport.resolved_address_count > 0 && !transport.selected_address_is_first)
        || (transport.address_attempts == 1 && transport.resolved_address_count == 0)
        || transport.phases.tcp_connect.is_some() != (transport.address_attempts == 1)
        || (transport.connected_peer_matches_selected && transport.connections_opened != 1)
        || (tls_partially_populated && !tls_complete)
        || (tls_complete && !transport.connected_peer_matches_selected)
        || transport
            .alpn_protocol
            .as_deref()
            .is_some_and(|protocol| protocol != "http/1.1")
        || (transport.phases.tls_handshake.is_some() && transport.connections_opened != 1)
        || (tls_complete && transport.phases.tls_handshake.is_none())
        || transport.phases.request_write.is_some() != tls_complete
        || (transport.phases.response_header.is_some() && transport.phases.request_write.is_none())
        || (transport.phases.response_body.is_some() && transport.phases.response_header.is_none())
        || (transport.http_bytes_received > 0 && !tls_complete);
    let complete_invalid = requires_complete_https
        && (!transport.network_access
            || transport.resolved_address_count == 0
            || !transport.selected_address_is_first
            || !transport.connected_peer_matches_selected
            || transport.dns_queries != 1
            || transport.address_attempts != 1
            || transport.connections_opened != 1
            || !tls_complete
            || transport.phases.dns.is_none()
            || transport.phases.tcp_connect.is_none()
            || transport.phases.tls_handshake.is_none()
            || transport.phases.request_write.is_none()
            || transport.phases.response_header.is_none()
            || transport.phases.response_body.is_none()
            || transport.http_bytes_received == 0);
    if structure_invalid || complete_invalid {
        return Err(TaskError::Audit(
            "live temporary transport evidence is incomplete or inconsistent".to_owned(),
        ));
    }
    Ok(())
}

fn validate_http(http: &HttpRecord, body: Option<&[u8]>) -> Result<(), TaskError> {
    let body = body.ok_or_else(|| TaskError::Audit("HTTP body is absent".to_owned()))?;
    validate_http_shape(http)?;
    if expected_validation_failure(http).is_some()
        || body.is_empty()
        || body.len() > MAXIMUM_BODY_BYTES
        || http.body_bytes != body.len()
        || http.body_sha256 != sha256_hex(body)
        || !is_lowercase_sha256(&http.body_sha256)
    {
        return Err(TaskError::Audit(
            "temporary documentation HTTP evidence is invalid".to_owned(),
        ));
    }
    Ok(())
}

fn validate_failed_http(http: &HttpRecord, failure: &FailureRecord) -> Result<(), TaskError> {
    validate_http_shape(http)?;
    let (category, detail) = expected_validation_failure(http).ok_or_else(|| {
        TaskError::Audit("failed HTTP evidence does not reproduce a validation failure".to_owned())
    })?;
    if failure.category != category || failure.detail != detail {
        return Err(TaskError::Audit(
            "failed HTTP evidence contradicts its validation failure".to_owned(),
        ));
    }
    Ok(())
}

fn validate_http_shape(http: &HttpRecord) -> Result<(), TaskError> {
    let content_length_invalid = match http.framing.as_str() {
        "content_length" => http.declared_content_length != u64::try_from(http.body_bytes).ok(),
        "chunked" | "connection_close" => http.declared_content_length.is_some(),
        _ => true,
    };
    if http.version != "HTTP/1.1"
        || !(100..=599).contains(&http.status)
        || content_length_invalid
        || http.header_bytes > MAXIMUM_HEADER_BYTES
        || http.header_fields > MAXIMUM_HEADER_FIELDS
        || http.body_bytes > MAXIMUM_BODY_BYTES
        || !is_lowercase_sha256(&http.body_sha256)
        || http.set_cookie_names.iter().any(|name| {
            name.is_empty()
                || !name.bytes().all(|byte| {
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
                })
        })
    {
        return Err(TaskError::Audit(
            "temporary documentation HTTP shape is invalid".to_owned(),
        ));
    }
    Ok(())
}

fn expected_validation_failure(http: &HttpRecord) -> Option<(&'static str, &'static str)> {
    if http.location_header_present || (300..400).contains(&http.status) {
        Some((
            "redirect",
            "redirect status or Location header is forbidden",
        ))
    } else if http.authentication_challenge_present {
        Some((
            "authentication_challenge",
            "authentication or proxy challenge is forbidden",
        ))
    } else if http.upgrade_present {
        Some(("protocol_upgrade", "HTTP protocol upgrade is forbidden"))
    } else if http.status != 200 {
        Some((
            "unexpected_http_status",
            "documentation response status is not HTTP 200",
        ))
    } else if !http
        .media_type
        .as_deref()
        .is_some_and(is_documentation_media_type)
    {
        Some((
            "unexpected_media_type",
            "documentation response is not HTML or plain text",
        ))
    } else if http
        .content_encoding
        .as_deref()
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case(ACCEPT_ENCODING))
    {
        Some((
            "unexpected_content_encoding",
            "documentation response encoding is not identity",
        ))
    } else if http.body_bytes == 0 {
        Some((
            "empty_documentation_body",
            "documentation response body is empty",
        ))
    } else {
        None
    }
}

fn write_temporary_output(
    output: &Path,
    observation: &TemporaryObservation,
    body: Option<&[u8]>,
) -> Result<(), TaskError> {
    let metadata = fs::symlink_metadata(output)
        .map_err(|source| TaskError::Io("inspect reserved documentation directory", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "reserved documentation output is not a non-symlink directory".to_owned(),
        ));
    }
    if let Some(body) = body {
        write_new_file(&output.join(BODY_FILE_NAME), body, "write temporary body")?;
    }
    let mut json = serde_json::to_vec_pretty(observation)
        .map_err(|source| TaskError::Audit(format!("serialize temporary evidence: {source}")))?;
    json.push(b'\n');
    write_new_file(
        &output.join(TRANSPORT_FILE_NAME),
        &json,
        "write temporary transport evidence",
    )?;
    validate_written_output(output)?;
    Ok(())
}

fn reserve_temporary_output(output: &Path) -> Result<(), TaskError> {
    fs::create_dir(output)
        .map_err(|source| TaskError::Io("reserve temporary documentation directory", source))
}

fn write_new_file(path: &Path, bytes: &[u8], operation: &'static str) -> Result<(), TaskError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|source| TaskError::Io(operation, source))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|source| TaskError::Io(operation, source))
}

fn validate_written_output(output: &Path) -> Result<TemporaryObservation, TaskError> {
    let json_path = output.join(TRANSPORT_FILE_NAME);
    let json = read_bounded_file(
        &json_path,
        usize::try_from(MAXIMUM_TEMPORARY_JSON_BYTES)
            .map_err(|_| TaskError::Audit("temporary JSON limit does not fit usize".to_owned()))?,
    )?;
    let observation: TemporaryObservation = serde_json::from_slice(&json)
        .map_err(|source| TaskError::Audit(format!("read back temporary evidence: {source}")))?;
    let body = match observation.body_file.as_deref() {
        Some(BODY_FILE_NAME) => Some(read_bounded_file(
            &output.join(BODY_FILE_NAME),
            MAXIMUM_BODY_BYTES,
        )?),
        Some(_) => {
            return Err(TaskError::Audit(
                "temporary evidence names an unsupported body file".to_owned(),
            ));
        }
        None => None,
    };
    validate_observation(&observation, body.as_deref())?;
    Ok(observation)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn is_lowercase_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Debug)]
struct FixtureClock {
    next_monotonic_ns: std::sync::atomic::AtomicU64,
}

impl FixtureClock {
    fn new() -> Self {
        Self {
            next_monotonic_ns: std::sync::atomic::AtomicU64::new(1_000_000),
        }
    }
}

impl LiveClock for FixtureClock {
    fn monotonic_ns(&self) -> u64 {
        self.next_monotonic_ns
            .fetch_add(1_000, std::sync::atomic::Ordering::SeqCst)
    }

    fn utc_now(&self) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveRegistration {
    schema_version: String,
    registration_id: String,
    protocol_version: String,
    registered_at_utc: String,
    expires_at_utc: String,
    execution_authorized: bool,
    maximum_retrievals: u8,
    decision_commit: String,
    implementation_checkpoint_commit: String,
    implementation_evidence: ImplementationEvidence,
    immutable_predecessor: Predecessor,
    source: RegisteredSource,
    outputs: RegisteredOutputs,
    request: RegisteredRequest,
    qualification: Qualification,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImplementationEvidence {
    checkpoint_commit: String,
    machine_path: String,
    machine_bytes: u64,
    machine_sha256: String,
    human_path: String,
    human_bytes: u64,
    human_sha256: String,
    clean_gate_passed: bool,
    nextest_tests_passed: u16,
    nextest_tests_skipped: u16,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Predecessor {
    result_commit: String,
    result_sha256: String,
    authority_consumed: bool,
    retry_permitted: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredSource {
    source_id: String,
    url: String,
    host: String,
    request_target: String,
    provider_endpoint: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredOutputs {
    temporary_directory: String,
    create_new_only: bool,
    internal_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredRequest {
    method: String,
    user_agent: String,
    accept: String,
    accept_encoding: String,
    maximum_header_bytes: u64,
    maximum_header_fields: u64,
    maximum_body_bytes: u64,
    connect_timeout_seconds: u64,
    read_write_timeout_seconds: u64,
    operation_timeout_seconds: u64,
    dns_queries: u8,
    address_attempts: u8,
    connections: u8,
    redirects: u8,
    retries: u8,
    proxy: bool,
    credentials: bool,
    cookies_sent: bool,
    follow_up_requests: u8,
    provider_endpoint_requests: u8,
}

struct ValidatedRegistration {
    registered_at: OffsetDateTime,
    expires_at: OffsetDateTime,
    outputs: RegisteredOutputs,
}

fn validate_registered_temporary_output(
    root: &Path,
    observed: &Path,
    registration: &ValidatedRegistration,
) -> Result<(), TaskError> {
    if observed != root.join(&registration.outputs.temporary_directory) {
        return Err(TaskError::Audit(
            "temporary output differs from the exact registered path".to_owned(),
        ));
    }
    Ok(())
}

fn ensure_registration_active(
    registration: &ValidatedRegistration,
    now: OffsetDateTime,
) -> Result<(), TaskError> {
    if now < registration.registered_at || now > registration.expires_at {
        return Err(TaskError::Audit(
            "France documentation clarification v2 registration is outside its UTC validity window; no resolver or socket was constructed"
                .to_owned(),
        ));
    }
    Ok(())
}

fn load_live_registration(root: &Path, path: &Path) -> Result<ValidatedRegistration, TaskError> {
    if path != root.join(LIVE_REGISTRATION_PATH) {
        return Err(TaskError::Audit(format!(
            "live documentation executor accepts only `{LIVE_REGISTRATION_PATH}`"
        )));
    }
    let bytes = read_bounded_file(path, 65_536)?;
    let actual_hash = sha256_hex(&bytes);
    if actual_hash != LIVE_REGISTRATION_SHA256 {
        return Err(TaskError::Audit(format!(
            "live documentation registration hash mismatch: expected {LIVE_REGISTRATION_SHA256}, found {actual_hash}"
        )));
    }
    let document: LiveRegistration = serde_json::from_slice(&bytes).map_err(|source| {
        TaskError::Audit(format!("parse live documentation registration: {source}"))
    })?;
    validate_live_registration(root, document)
}

fn validate_live_registration(
    root: &Path,
    registration: LiveRegistration,
) -> Result<ValidatedRegistration, TaskError> {
    validate_live_registration_contract(&registration)?;
    validate_implementation_evidence(root, &registration.implementation_evidence)?;
    validated_registration_from_contract(registration)
}

fn validate_live_registration_contract(registration: &LiveRegistration) -> Result<(), TaskError> {
    if registration.schema_version != LIVE_REGISTRATION_SCHEMA_VERSION
        || registration.registration_id != LIVE_REGISTRATION_ID
        || registration.protocol_version != PROTOCOL_VERSION
        || !registration.execution_authorized
        || registration.maximum_retrievals != 1
        || registration.decision_commit != DECISION_COMMIT
        || registration.implementation_checkpoint_commit != IMPLEMENTATION_CHECKPOINT_COMMIT
        || registration.implementation_evidence.checkpoint_commit != EVIDENCE_CHECKPOINT_COMMIT
        || registration.implementation_evidence.machine_path != IMPLEMENTATION_MACHINE_EVIDENCE_PATH
        || registration.implementation_evidence.machine_bytes != 4_133
        || registration.implementation_evidence.machine_sha256
            != IMPLEMENTATION_MACHINE_EVIDENCE_SHA256
        || registration.implementation_evidence.human_path != IMPLEMENTATION_HUMAN_EVIDENCE_PATH
        || registration.implementation_evidence.human_bytes != 7_743
        || registration.implementation_evidence.human_sha256 != IMPLEMENTATION_HUMAN_EVIDENCE_SHA256
        || !registration.implementation_evidence.clean_gate_passed
        || registration.implementation_evidence.nextest_tests_passed != 154
        || registration.implementation_evidence.nextest_tests_skipped != 0
        || registration.immutable_predecessor.result_commit != PREDECESSOR_RESULT_COMMIT
        || registration.immutable_predecessor.result_sha256 != PREDECESSOR_RESULT_SHA256
        || !registration.immutable_predecessor.authority_consumed
        || registration.immutable_predecessor.retry_permitted
        || registration.source.source_id != SOURCE_ID
        || registration.source.url != URL
        || registration.source.host != HOST
        || registration.source.request_target != REQUEST_TARGET
        || registration.source.provider_endpoint
        || !registration.outputs.create_new_only
        || !registration.outputs.internal_only
        || registration.request.method != "GET"
        || registration.request.user_agent != USER_AGENT
        || registration.request.accept != ACCEPT
        || registration.request.accept_encoding != ACCEPT_ENCODING
        || registration.request.maximum_header_bytes
            != u64::try_from(MAXIMUM_HEADER_BYTES).unwrap_or(u64::MAX)
        || registration.request.maximum_header_fields
            != u64::try_from(MAXIMUM_HEADER_FIELDS).unwrap_or(u64::MAX)
        || registration.request.maximum_body_bytes
            != u64::try_from(MAXIMUM_BODY_BYTES).unwrap_or(u64::MAX)
        || registration.request.connect_timeout_seconds != 10
        || registration.request.read_write_timeout_seconds != 10
        || registration.request.operation_timeout_seconds != 30
        || registration.request.dns_queries != 1
        || registration.request.address_attempts != 1
        || registration.request.connections != 1
        || registration.request.redirects != 0
        || registration.request.retries != 0
        || registration.request.proxy
        || registration.request.credentials
        || registration.request.cookies_sent
        || registration.request.follow_up_requests != 0
        || registration.request.provider_endpoint_requests != 0
        || registration.qualification.any_true()
    {
        return Err(TaskError::Audit(
            "live documentation registration differs from the compiled contract".to_owned(),
        ));
    }
    Ok(())
}

fn validated_registration_from_contract(
    registration: LiveRegistration,
) -> Result<ValidatedRegistration, TaskError> {
    let registered_at = OffsetDateTime::parse(&registration.registered_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse registration start: {source}")))?;
    let expires_at = OffsetDateTime::parse(&registration.expires_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse registration expiry: {source}")))?;
    if registered_at >= expires_at {
        return Err(TaskError::Audit(
            "live documentation registration interval is empty".to_owned(),
        ));
    }
    Ok(ValidatedRegistration {
        registered_at,
        expires_at,
        outputs: registration.outputs,
    })
}

fn validate_implementation_evidence(
    root: &Path,
    evidence: &ImplementationEvidence,
) -> Result<(), TaskError> {
    for (path, expected_bytes, expected_sha256) in [
        (
            IMPLEMENTATION_MACHINE_EVIDENCE_PATH,
            evidence.machine_bytes,
            IMPLEMENTATION_MACHINE_EVIDENCE_SHA256,
        ),
        (
            IMPLEMENTATION_HUMAN_EVIDENCE_PATH,
            evidence.human_bytes,
            IMPLEMENTATION_HUMAN_EVIDENCE_SHA256,
        ),
    ] {
        validate_implementation_evidence_file(
            root,
            Path::new(path),
            expected_bytes,
            expected_sha256,
        )?;
    }
    Ok(())
}

fn validate_implementation_evidence_file(
    root: &Path,
    path: &Path,
    expected_bytes: u64,
    expected_sha256: &str,
) -> Result<(), TaskError> {
    let bytes = read_bounded_file(&root.join(path), 65_536)?;
    let actual_bytes = u64::try_from(bytes.len()).map_err(|_| {
        TaskError::Audit("implementation evidence length does not fit u64".to_owned())
    })?;
    if actual_bytes != expected_bytes || sha256_hex(&bytes) != expected_sha256 {
        return Err(TaskError::Audit(format!(
            "implementation evidence `{}` differs from its registered checkpoint",
            path.display()
        )));
    }
    Ok(())
}

fn worktree_is_clean(root: &Path) -> Result<bool, TaskError> {
    let output = Command::new("git")
        .arg("-c")
        .arg(format!("safe.directory={}", root.display()))
        .args(["status", "--porcelain", "--untracked-files=normal"])
        .current_dir(root)
        .output()
        .map_err(|source| TaskError::Io("inspect documentation worktree", source))?;
    if !output.status.success() {
        return Err(TaskError::Audit(
            "git could not inspect the documentation worktree".to_owned(),
        ));
    }
    Ok(output.stdout.is_empty())
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, fs, process::Command, sync::atomic::AtomicUsize};

    use serde_json::Value;

    use super::{
        BODY_FILE_NAME, DocumentationAttempt, DocumentationTransport, EXPECTED_REQUEST,
        FIXTURE_BODY_PATH, FailureRecord, FixtureClock, HOST, MAXIMUM_BODY_BYTES,
        MAXIMUM_HEADER_BYTES, MAXIMUM_HEADER_FIELDS, PhaseTimings, RegisteredOutputs, SOURCE_ID,
        TEMPORARY_SCHEMA_VERSION, TRANSPORT_FILE_NAME, TransportRecord, URL, ValidatedRegistration,
        ensure_registration_active, evaluate_response, execute_and_write, is_lowercase_sha256,
        parse_response_bytes, run_fixture, validate_failed_http,
        validate_implementation_evidence_file, validate_live_registration_contract,
        validate_live_transport, validate_phase_timings, validate_registered_temporary_output,
        validate_written_output, validated_registration_from_contract, worktree_is_clean,
    };
    use crate::provider_audit::http1::ResponseLimits;
    use crate::provider_audit::https::PhaseTiming;

    static TEST_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

    fn root() -> std::path::PathBuf {
        super::super::super::workspace_root().expect("workspace root must resolve")
    }

    fn fixture_output(root: &std::path::Path) -> (tempfile::TempDir, std::path::PathBuf) {
        let parent = tempfile::Builder::new()
            .prefix("france-doc-v2-test-")
            .tempdir_in(root.join("target"))
            .expect("test target directory must accept a temporary parent");
        let sequence = TEST_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let output = parent.path().join(format!("output-{sequence}"));
        (parent, output)
    }

    fn parse_http(bytes: &[u8]) -> super::ParsedResponse {
        parse_response_bytes(
            bytes,
            ResponseLimits {
                maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                maximum_header_fields: MAXIMUM_HEADER_FIELDS,
                maximum_body_bytes: MAXIMUM_BODY_BYTES,
            },
        )
        .expect("test response must be syntactically bounded")
    }

    fn synthetic_live_registration() -> super::LiveRegistration {
        super::LiveRegistration {
            schema_version: super::LIVE_REGISTRATION_SCHEMA_VERSION.to_owned(),
            registration_id: super::LIVE_REGISTRATION_ID.to_owned(),
            protocol_version: super::PROTOCOL_VERSION.to_owned(),
            registered_at_utc: "1970-01-01T00:00:00Z".to_owned(),
            expires_at_utc: "1970-01-01T00:00:01Z".to_owned(),
            execution_authorized: true,
            maximum_retrievals: 1,
            decision_commit: super::DECISION_COMMIT.to_owned(),
            implementation_checkpoint_commit: super::IMPLEMENTATION_CHECKPOINT_COMMIT.to_owned(),
            implementation_evidence: super::ImplementationEvidence {
                checkpoint_commit: super::EVIDENCE_CHECKPOINT_COMMIT.to_owned(),
                machine_path: super::IMPLEMENTATION_MACHINE_EVIDENCE_PATH.to_owned(),
                machine_bytes: 4_133,
                machine_sha256: super::IMPLEMENTATION_MACHINE_EVIDENCE_SHA256.to_owned(),
                human_path: super::IMPLEMENTATION_HUMAN_EVIDENCE_PATH.to_owned(),
                human_bytes: 7_743,
                human_sha256: super::IMPLEMENTATION_HUMAN_EVIDENCE_SHA256.to_owned(),
                clean_gate_passed: true,
                nextest_tests_passed: 154,
                nextest_tests_skipped: 0,
            },
            immutable_predecessor: super::Predecessor {
                result_commit: super::PREDECESSOR_RESULT_COMMIT.to_owned(),
                result_sha256: super::PREDECESSOR_RESULT_SHA256.to_owned(),
                authority_consumed: true,
                retry_permitted: false,
            },
            source: super::RegisteredSource {
                source_id: super::SOURCE_ID.to_owned(),
                url: super::URL.to_owned(),
                host: super::HOST.to_owned(),
                request_target: super::REQUEST_TARGET.to_owned(),
                provider_endpoint: false,
            },
            outputs: super::RegisteredOutputs {
                temporary_directory: "target/france-seedlink-documentation-clarification-v2"
                    .to_owned(),
                create_new_only: true,
                internal_only: true,
            },
            request: super::RegisteredRequest {
                method: "GET".to_owned(),
                user_agent: super::USER_AGENT.to_owned(),
                accept: super::ACCEPT.to_owned(),
                accept_encoding: super::ACCEPT_ENCODING.to_owned(),
                maximum_header_bytes: u64::try_from(super::MAXIMUM_HEADER_BYTES)
                    .expect("header bound fits u64"),
                maximum_header_fields: u64::try_from(super::MAXIMUM_HEADER_FIELDS)
                    .expect("header field bound fits u64"),
                maximum_body_bytes: u64::try_from(super::MAXIMUM_BODY_BYTES)
                    .expect("body bound fits u64"),
                connect_timeout_seconds: 10,
                read_write_timeout_seconds: 10,
                operation_timeout_seconds: 30,
                dns_queries: 1,
                address_attempts: 1,
                connections: 1,
                redirects: 0,
                retries: 0,
                proxy: false,
                credentials: false,
                cookies_sent: false,
                follow_up_requests: 0,
                provider_endpoint_requests: 0,
            },
            qualification: super::Qualification::all_false(),
        }
    }

    #[test]
    fn fixture_routes_exact_body_and_cookie_names_without_values() {
        let root = root();
        let (_parent, output) = fixture_output(&root);
        run_fixture(
            &root,
            [
                OsString::from("--temporary-output"),
                output.as_os_str().to_owned(),
            ]
            .into_iter(),
        )
        .expect("documentation fixture must pass");
        let observation = validate_written_output(&output).expect("fixture read-back must pass");
        let expected_body = fs::read(root.join(FIXTURE_BODY_PATH))
            .expect("committed fixture body must be readable");
        let actual_body =
            fs::read(output.join(BODY_FILE_NAME)).expect("temporary fixture body must be readable");
        assert_eq!(actual_body, expected_body);
        assert_eq!(observation.schema_version, TEMPORARY_SCHEMA_VERSION);
        assert_eq!(observation.source_id, SOURCE_ID);
        assert_eq!(observation.request.url, URL);
        assert_eq!(observation.request.host, HOST);
        assert!(is_lowercase_sha256(&observation.request.request_sha256));
        assert_eq!(
            observation
                .http
                .as_ref()
                .expect("passing fixture must have HTTP evidence")
                .set_cookie_names,
            ["language", "session-token"]
        );
        let json = fs::read_to_string(output.join(TRANSPORT_FILE_NAME))
            .expect("temporary JSON must be readable");
        assert!(!json.contains("fixture-secret"));
        assert!(!json.contains("fixture-session-secret"));
        assert!(!json.contains("127.0.0.1"));
    }

    #[test]
    fn fixture_request_bytes_are_exact_and_have_no_state_headers() {
        assert_eq!(
            EXPECTED_REQUEST,
            "GET /real-time-seedlink/ HTTP/1.1\r\nHost: seismology.epos-france.fr\r\nUser-Agent: eew-iteration0-france-seedlink-doc/2.0\r\nAccept: text/html, text/plain;q=0.8\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
        );
        let lowercase = EXPECTED_REQUEST.to_ascii_lowercase();
        for forbidden in [
            "cookie:",
            "authorization:",
            "proxy-authorization:",
            "referer:",
        ] {
            assert!(!lowercase.contains(forbidden));
        }
    }

    #[test]
    fn documentation_accepts_all_bounded_body_framings() {
        let cases: &[(&[u8], &str)] = &[
            (
                b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 4\r\n\r\ntest",
                "content_length",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ntest\r\n0\r\n\r\n",
                "chunked",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=UTF-8\r\nConnection: close\r\n\r\ntest",
                "connection_close",
            ),
        ];
        for (bytes, expected_framing) in cases {
            let (http, body, failure) = evaluate_response(parse_http(bytes));
            assert!(failure.is_none());
            assert_eq!(body.as_deref(), Some(b"test".as_slice()));
            assert_eq!(
                http.expect("accepted response must retain HTTP evidence")
                    .framing,
                *expected_framing
            );
        }
    }

    #[test]
    fn documentation_validation_failures_are_explicit_and_reproducible() {
        let cases: &[(&[u8], &str)] = &[
            (
                b"HTTP/1.1 302 Found\r\nContent-Type: text/html\r\nLocation: https://elsewhere.invalid/\r\nContent-Length: 1\r\n\r\nx",
                "redirect",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nWWW-Authenticate: Basic\r\nContent-Length: 1\r\n\r\nx",
                "authentication_challenge",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: Upgrade\r\nUpgrade: h2c\r\nContent-Length: 1\r\n\r\nx",
                "protocol_upgrade",
            ),
            (
                b"HTTP/1.1 500 Server Error\r\nContent-Type: text/html\r\nContent-Length: 1\r\n\r\nx",
                "unexpected_http_status",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1\r\n\r\nx",
                "unexpected_media_type",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Encoding: gzip\r\nContent-Length: 1\r\n\r\nx",
                "unexpected_content_encoding",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 0\r\n\r\n",
                "empty_documentation_body",
            ),
        ];
        for (bytes, expected_category) in cases {
            let (http, body, failure) = evaluate_response(parse_http(bytes));
            assert!(body.is_none());
            let http = http.expect("parsed failure must retain bounded HTTP evidence");
            let failure = failure.expect("forbidden response must fail");
            assert_eq!(failure.category, *expected_category);
            validate_failed_http(&http, &failure)
                .expect("strict reader must reproduce the failure category");
        }
    }

    #[test]
    fn malformed_cookie_oversized_and_truncated_responses_fail_before_evaluation() {
        let malformed_cookie = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: bad name=value\r\nContent-Length: 1\r\n\r\nx";
        assert!(
            parse_response_bytes(
                malformed_cookie,
                ResponseLimits {
                    maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                    maximum_header_fields: MAXIMUM_HEADER_FIELDS,
                    maximum_body_bytes: MAXIMUM_BODY_BYTES,
                }
            )
            .is_err()
        );

        let oversized = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n",
            MAXIMUM_BODY_BYTES + 1
        );
        assert!(
            parse_response_bytes(
                oversized.as_bytes(),
                ResponseLimits {
                    maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                    maximum_header_fields: MAXIMUM_HEADER_FIELDS,
                    maximum_body_bytes: MAXIMUM_BODY_BYTES,
                }
            )
            .is_err()
        );

        let truncated =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 4\r\n\r\ntes";
        assert!(
            parse_response_bytes(
                truncated,
                ResponseLimits {
                    maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                    maximum_header_fields: MAXIMUM_HEADER_FIELDS,
                    maximum_body_bytes: MAXIMUM_BODY_BYTES,
                }
            )
            .is_err()
        );
    }

    #[test]
    fn partial_dns_failure_is_valid_failure_evidence_but_not_a_complete_exchange() {
        let transport = TransportRecord {
            network_access: true,
            requested_host: HOST.to_owned(),
            requested_url: URL.to_owned(),
            resolved_address_count: 0,
            selected_address_is_first: false,
            connected_peer_matches_selected: false,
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
                dns: Some(PhaseTiming {
                    started_monotonic_ns: 10,
                    completed_monotonic_ns: 11,
                    duration_monotonic_ns: 1,
                }),
                ..PhaseTimings::default()
            },
        };
        validate_live_transport(&transport, false)
            .expect("bounded partial DNS evidence must be preservable");
        assert!(validate_live_transport(&transport, true).is_err());

        let mut fabricated = transport.clone();
        fabricated.network_access = false;
        fabricated.dns_queries = 0;
        fabricated.resolved_address_count = 1;
        fabricated.selected_address_is_first = true;
        fabricated.phases.dns = None;
        assert!(validate_live_transport(&fabricated, false).is_err());
    }

    #[test]
    fn phase_evidence_is_serial_and_inside_the_attempt_span() {
        let timing = super::TimingRecord {
            started_at_utc: "1970-01-01T00:00:00Z".to_owned(),
            completed_at_utc: "1970-01-01T00:00:00Z".to_owned(),
            started_monotonic_ns: 100,
            completed_monotonic_ns: 500,
            duration_monotonic_ns: 400,
        };
        let valid = PhaseTimings {
            dns: Some(PhaseTiming {
                started_monotonic_ns: 110,
                completed_monotonic_ns: 120,
                duration_monotonic_ns: 10,
            }),
            tcp_connect: Some(PhaseTiming {
                started_monotonic_ns: 120,
                completed_monotonic_ns: 130,
                duration_monotonic_ns: 10,
            }),
            ..PhaseTimings::default()
        };
        validate_phase_timings(&valid, &timing).expect("serial bounded phases must pass");

        let mut overlapping = valid.clone();
        let phase = overlapping.tcp_connect.as_mut().expect("test phase exists");
        phase.started_monotonic_ns = 119;
        phase.duration_monotonic_ns = 11;
        assert!(validate_phase_timings(&overlapping, &timing).is_err());

        let mut outside = valid.clone();
        let phase = outside.dns.as_mut().expect("test phase exists");
        phase.started_monotonic_ns = 99;
        phase.duration_monotonic_ns = 21;
        assert!(validate_phase_timings(&outside, &timing).is_err());

        let with_gap = PhaseTimings {
            dns: valid.dns,
            response_header: Some(PhaseTiming {
                started_monotonic_ns: 200,
                completed_monotonic_ns: 210,
                duration_monotonic_ns: 10,
            }),
            ..PhaseTimings::default()
        };
        assert!(validate_phase_timings(&with_gap, &timing).is_err());
    }

    #[test]
    fn transport_failure_writes_strict_create_new_evidence_without_a_body() {
        struct FailingTransport;

        impl DocumentationTransport for FailingTransport {
            fn get(&mut self, _request: &super::HttpsRequest<'_>) -> DocumentationAttempt {
                DocumentationAttempt {
                    transport: TransportRecord {
                        network_access: true,
                        requested_host: HOST.to_owned(),
                        requested_url: URL.to_owned(),
                        resolved_address_count: 0,
                        selected_address_is_first: false,
                        connected_peer_matches_selected: false,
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
                            dns: Some(PhaseTiming {
                                started_monotonic_ns: 1_000_100,
                                completed_monotonic_ns: 1_000_200,
                                duration_monotonic_ns: 100,
                            }),
                            ..PhaseTimings::default()
                        },
                    },
                    result: Err(FailureRecord::new(
                        "dns",
                        "dns_resolution_failed",
                        "synthetic resolver failure",
                    )),
                }
            }
        }

        let root = root();
        let (_parent, output) = fixture_output(&root);
        let result = execute_and_write(
            &output,
            "live_official_documentation",
            &FixtureClock::new(),
            &mut FailingTransport,
        );
        assert!(result.is_err());
        let observation = validate_written_output(&output)
            .expect("failure evidence must survive strict read-back");
        assert_eq!(observation.executor_verdict, "fail");
        assert!(observation.http.is_none());
        assert!(!output.join(BODY_FILE_NAME).exists());
    }

    #[test]
    fn registration_window_is_checked_with_an_injected_utc_value() {
        let start = time::OffsetDateTime::UNIX_EPOCH;
        let registration = ValidatedRegistration {
            registered_at: start,
            expires_at: start + time::Duration::seconds(10),
            outputs: RegisteredOutputs {
                temporary_directory: "target/test".to_owned(),
                create_new_only: true,
                internal_only: true,
            },
        };
        assert!(
            ensure_registration_active(&registration, start - time::Duration::nanoseconds(1))
                .is_err()
        );
        ensure_registration_active(&registration, start).expect("registration start is inclusive");
        ensure_registration_active(&registration, registration.expires_at)
            .expect("registered expiry instant is inclusive by the frozen policy");
        assert!(
            ensure_registration_active(
                &registration,
                registration.expires_at + time::Duration::nanoseconds(1)
            )
            .is_err()
        );
    }

    #[test]
    fn dirty_worktree_probe_rejects_untracked_state() {
        let root = root();
        let repository = tempfile::Builder::new()
            .prefix("france-doc-v2-dirty-")
            .tempdir_in(root.join("target"))
            .expect("target must accept a temporary repository");
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(repository.path())
            .status()
            .expect("git must be available to the preflight test");
        assert!(status.success());
        fs::write(repository.path().join("untracked.txt"), b"dirty")
            .expect("test must create untracked state");
        assert!(!worktree_is_clean(repository.path()).expect("git status must run"));
    }

    #[test]
    fn create_new_and_strict_reader_reject_replacement_and_unknown_fields() {
        let root = root();
        let (_parent, output) = fixture_output(&root);
        let arguments = || {
            [
                OsString::from("--temporary-output"),
                output.as_os_str().to_owned(),
            ]
            .into_iter()
        };
        run_fixture(&root, arguments()).expect("first fixture write must pass");
        assert!(run_fixture(&root, arguments()).is_err());

        let path = output.join(TRANSPORT_FILE_NAME);
        let mut value: Value = serde_json::from_slice(
            &fs::read(&path).expect("temporary JSON must be readable for mutation"),
        )
        .expect("temporary JSON must parse for mutation");
        value
            .as_object_mut()
            .expect("temporary JSON root must be an object")
            .insert("unexpected".to_owned(), Value::Bool(true));
        fs::write(
            &path,
            serde_json::to_vec_pretty(&value).expect("mutated JSON must serialize"),
        )
        .expect("test mutation must write");
        assert!(validate_written_output(&output).is_err());

        let (_incomplete_parent, incomplete) = fixture_output(&root);
        fs::create_dir(&incomplete).expect("test must reserve an incomplete output");
        assert!(
            run_fixture(
                &root,
                [
                    OsString::from("--temporary-output"),
                    incomplete.as_os_str().to_owned(),
                ]
                .into_iter(),
            )
            .is_err()
        );
        assert_eq!(
            fs::read_dir(&incomplete)
                .expect("incomplete directory must remain inspectable")
                .count(),
            0
        );
    }

    #[test]
    fn synthetic_live_registration_matches_the_compiled_contract() {
        assert!(is_lowercase_sha256(super::LIVE_REGISTRATION_SHA256));
        let registration = synthetic_live_registration();
        validate_live_registration_contract(&registration)
            .expect("synthetic registration must match the compiled contract");
        let registration = validated_registration_from_contract(registration)
            .expect("synthetic registration interval must validate");
        assert_eq!(
            registration.outputs.temporary_directory,
            "target/france-seedlink-documentation-clarification-v2"
        );
    }

    #[test]
    fn synthetic_registration_and_checkpoint_mutation_are_rejected() {
        let mut registration = synthetic_live_registration();
        registration.request.connections = 2;
        assert!(validate_live_registration_contract(&registration).is_err());

        let repository = tempfile::tempdir().expect("temporary evidence root must be created");
        let relative = std::path::Path::new("synthetic/evidence.txt");
        let path = repository.path().join(relative);
        fs::create_dir_all(path.parent().expect("evidence path has a parent"))
            .expect("evidence parent must be created");
        let evidence = b"project-authored synthetic documentation evidence";
        fs::write(&path, evidence).expect("synthetic evidence must be written");
        let expected_bytes = u64::try_from(evidence.len()).expect("evidence length fits u64");
        let expected_sha256 = super::sha256_hex(evidence);
        validate_implementation_evidence_file(
            repository.path(),
            relative,
            expected_bytes,
            &expected_sha256,
        )
        .expect("unchanged synthetic evidence must validate");
        fs::write(&path, b"changed").expect("synthetic evidence mutation must be written");
        assert!(
            validate_implementation_evidence_file(
                repository.path(),
                relative,
                expected_bytes,
                &expected_sha256,
            )
            .is_err()
        );
    }

    #[test]
    fn registered_output_policy_rejects_an_unregistered_output() {
        let root = root();
        let (_parent, output) = fixture_output(&root);
        let registration = synthetic_live_registration();
        validate_live_registration_contract(&registration)
            .expect("synthetic registration contract must validate");
        let registration = validated_registration_from_contract(registration)
            .expect("synthetic registration interval must validate");
        let error = validate_registered_temporary_output(&root, &output, &registration)
            .expect_err("an unregistered output must be rejected");
        assert_eq!(
            error.to_string(),
            "temporary output differs from the exact registered path"
        );
        assert!(!output.exists());
    }
}
