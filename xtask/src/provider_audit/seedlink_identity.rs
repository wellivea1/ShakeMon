use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    https::{
        AuditStream, Connector, LiveClock, PhaseTiming, Resolver, SystemConnector, SystemLiveClock,
        SystemResolver,
    },
    parser::{MAX_GREETING_BYTES, MAX_RESPONSE_LINE_BYTES, parse_seedlink_greeting},
};
use crate::TaskError;

const TEMPORARY_SCHEMA_VERSION: &str = "eew.france-seedlink-identity-temporary-observation/1";
const PROTOCOL_VERSION: &str = "eew.france-seedlink-identity-protocol/1";
const LIVE_REGISTRATION_SCHEMA_VERSION: &str = "eew.france-seedlink-identity-registration/1";
const LIVE_REGISTRATION_ID: &str = "iteration-0-france-seedlink-identity-2026-08-13-v1";
const LIVE_REGISTRATION_PATH: &str =
    "internal/audits/2026-08-13-france-seedlink-identity-registration-v1.json";
const LIVE_REGISTRATION_SHA256: &str =
    "e033489dcf8b7352935dff18c83fdf4fca94ca35ed451ca652ade67fcf181bd7";
const LIVE_TEMPORARY_DIRECTORY: &str = "target/france-seedlink-identity-v1";
const IMPLEMENTATION_CHECKPOINT_COMMIT: &str = "25cb5b82f545ed983e394196326da5a6442e979d";
const EVIDENCE_CHECKPOINT_COMMIT: &str = "b086bd4f37ccedce349763d1785370bc86575951";
const IMPLEMENTATION_MACHINE_EVIDENCE_PATH: &str =
    "internal/evidence/reports/2026-08-13-france-seedlink-identity-v1-implementation.json";
const IMPLEMENTATION_MACHINE_EVIDENCE_BYTES: u64 = 9_305;
const IMPLEMENTATION_MACHINE_EVIDENCE_SHA256: &str =
    "f75391f840876799d8d7bc87c30e73291286568a6ce0fc7cd64f5482b3ebc15b";
const IMPLEMENTATION_HUMAN_EVIDENCE_PATH: &str =
    "internal/evidence/reports/2026-08-13-france-seedlink-identity-v1-implementation.md";
const IMPLEMENTATION_HUMAN_EVIDENCE_BYTES: u64 = 6_813;
const IMPLEMENTATION_HUMAN_EVIDENCE_SHA256: &str =
    "0379501111984edd261e69b9a34edc94682c802cd06be781fc00721c2a572692";
const IMPLEMENTATION_NEXTEST_TESTS: u16 = 172;

const DECISION_COMMIT: &str = "30f50296f0d6b3a6280e2f06f68aac0e0b9bd65b";
const PREDECESSOR_RESULT_COMMIT: &str = "5cc9e09447cbcd663704361ad618301dbf92dc61";
const PREDECESSOR_RESULT_SHA256: &str =
    "c4047ff86d459db467e651a7f0c4d4a71c0c8fd1c6e1cc375cd7f07c5c234985";
const SOURCE_ID: &str = "fr_realtime_seedlink_endpoint_identity";
const HOST: &str = "rtserve.resif.fr";
const PORT: u16 = 18_000;
const COMMAND: &[u8] = b"HELLO\r\n";
const COMMAND_NAME: &str = "HELLO";
const ATTEMPT_FILE_NAME: &str = "attempt.json";
const PARTIAL_FILE_NAME: &str = "attempt.json.partial";
const MAXIMUM_TEMPORARY_JSON_BYTES: usize = 65_536;
const MAXIMUM_RESOLVED_ADDRESSES: usize = 64;
const OPERATION_TIMEOUT_NS: u64 = 10_000_000_000;
const TOTAL_TIMEOUT_NS: u64 = 20_000_000_000;
const FIXTURE_GREETING: &[u8] =
    b"SeedLink v3.1 (project-authored fixture)\r\nEEW deterministic identity fixture\r\n";

pub(crate) fn run_fixture(
    root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let output = parse_fixture_arguments(root, arguments)?;
    validate_temporary_output_path(root, &output)?;
    let clock: Arc<dyn LiveClock> = Arc::new(FixtureClock::new());
    let probe = FixtureProbe::default();
    let resolver = FixtureResolver::new(probe.clone());
    let connector = FixtureConnector::new(FIXTURE_GREETING, probe.clone());
    let mut transport = IdentityTransport::new(resolver, connector, Arc::clone(&clock), false);
    let result = execute_and_write(
        &output,
        ExecutionContext::fixture(),
        clock.as_ref(),
        &mut transport,
    );
    probe.validate()?;
    result
}

pub(crate) fn run_live(
    root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let arguments = parse_live_arguments(root, arguments)?;
    if LIVE_REGISTRATION_SHA256.is_empty()
        || IMPLEMENTATION_CHECKPOINT_COMMIT.is_empty()
        || EVIDENCE_CHECKPOINT_COMMIT.is_empty()
    {
        return Err(TaskError::Audit(
            "France SeedLink identity v1 has no compiled live registration and implementation evidence; no output, resolver, or socket was constructed"
                .to_owned(),
        ));
    }
    let registration = load_live_registration(root, &arguments.registration)?;
    validate_registered_temporary_output(root, &arguments.temporary_output, &registration)?;
    validate_temporary_output_path(root, &arguments.temporary_output)?;
    ensure_registration_active(&registration, OffsetDateTime::now_utc())?;
    if !worktree_is_clean(root)? {
        return Err(TaskError::Audit(
            "France SeedLink identity v1 requires a clean committed worktree before resolver construction"
                .to_owned(),
        ));
    }

    let clock: Arc<dyn LiveClock> = Arc::new(SystemLiveClock::new());
    let mut transport =
        IdentityTransport::new(SystemResolver, SystemConnector, Arc::clone(&clock), true);
    execute_and_write(
        &arguments.temporary_output,
        ExecutionContext::live(),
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
        TaskError::Audit("temporary identity output must be inside target".to_owned())
    })?;
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(TaskError::Audit(
            "temporary identity output must be a normalized target descendant".to_owned(),
        ));
    }
    if output.exists() {
        return Err(TaskError::Audit(format!(
            "refusing to replace existing temporary identity output `{}`",
            output.display()
        )));
    }
    let parent = output.parent().ok_or_else(|| {
        TaskError::Audit("temporary identity output must have a parent".to_owned())
    })?;
    let metadata = fs::symlink_metadata(parent)
        .map_err(|source| TaskError::Io("inspect identity output parent", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "temporary identity output parent must be a non-symlink directory".to_owned(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExecutionContext {
    mode: &'static str,
    registration_id: Option<&'static str>,
    registration_sha256: Option<&'static str>,
    authority_consumed: bool,
}

impl ExecutionContext {
    const fn fixture() -> Self {
        Self {
            mode: "synthetic_fixture",
            registration_id: None,
            registration_sha256: None,
            authority_consumed: false,
        }
    }

    const fn live() -> Self {
        Self {
            mode: "live_provider_identity",
            registration_id: Some(LIVE_REGISTRATION_ID),
            registration_sha256: Some(LIVE_REGISTRATION_SHA256),
            authority_consumed: true,
        }
    }
}

trait IdentityExchange {
    fn exchange(&mut self, deadline_monotonic_ns: u64) -> IdentityAttempt;
}

struct IdentityTransport<R, C> {
    resolver: R,
    connector: C,
    clock: Arc<dyn LiveClock>,
    network_access: bool,
}

impl<R, C> IdentityTransport<R, C>
where
    R: Resolver,
    C: Connector,
{
    fn new(resolver: R, connector: C, clock: Arc<dyn LiveClock>, network_access: bool) -> Self {
        Self {
            resolver,
            connector,
            clock,
            network_access,
        }
    }

    fn perform_exchange(&mut self, deadline: u64) -> IdentityAttempt {
        let mut evidence = TransportRecord::initial(self.network_access);
        let dns_started = self.clock.monotonic_ns();
        let dns_timeout = match remaining_timeout(dns_started, deadline) {
            Ok(timeout) => timeout,
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        };
        evidence.dns_queries = 1;
        let addresses = self.resolver.resolve(HOST, PORT, dns_timeout);
        let dns_completed = self.clock.monotonic_ns();
        match measured_phase(dns_started, dns_completed, "dns") {
            Ok(phase) => evidence.phases.dns = Some(phase),
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        }
        let addresses = match addresses {
            Ok(addresses) => addresses,
            Err(source) => {
                return IdentityAttempt::failed(
                    evidence,
                    io_failure("dns", "dns_failure", &source),
                );
            }
        };
        let addresses = match deduplicate_addresses(addresses) {
            Ok(addresses) => addresses,
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        };
        evidence.resolved_address_count = addresses.len();
        let Some(selected) = addresses.first().copied() else {
            return IdentityAttempt::failed(
                evidence,
                FailureRecord::new(
                    "dns",
                    "no_resolved_address",
                    "DNS resolution returned no address",
                ),
            );
        };
        evidence.selected_address_is_first = true;

        let connect_started = self.clock.monotonic_ns();
        let connect_timeout = match remaining_timeout(connect_started, deadline) {
            Ok(timeout) => timeout,
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        };
        evidence.address_attempts = 1;
        let stream = self.connector.connect(selected, connect_timeout);
        let connect_completed = self.clock.monotonic_ns();
        match measured_phase(connect_started, connect_completed, "tcp_connect") {
            Ok(phase) => evidence.phases.tcp_connect = Some(phase),
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        }
        let mut stream = match stream {
            Ok(stream) => {
                evidence.connections_opened = 1;
                stream
            }
            Err(source) => {
                return IdentityAttempt::failed(
                    evidence,
                    io_failure("tcp_connect", "connect_failure", &source),
                );
            }
        };

        let peer_started = self.clock.monotonic_ns();
        let peer = stream.peer_addr();
        let peer_completed = self.clock.monotonic_ns();
        match measured_phase(peer_started, peer_completed, "peer_validation") {
            Ok(phase) => evidence.phases.peer_validation = Some(phase),
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        }
        let peer = match peer {
            Ok(peer) => peer,
            Err(source) => {
                return IdentityAttempt::failed(
                    evidence,
                    io_failure("peer_validation", "peer_address_failure", &source),
                );
            }
        };
        if peer != selected {
            return IdentityAttempt::failed(
                evidence,
                FailureRecord::new(
                    "peer_validation",
                    "peer_address_mismatch",
                    "connected peer did not match the selected first resolver address",
                ),
            );
        }
        evidence.connected_peer_matches_selected = true;

        evidence.command_write_attempts = 1;
        let write_started = self.clock.monotonic_ns();
        let write_result = configure_write_and_send(&mut stream, self.clock.as_ref(), deadline);
        let write_completed = self.clock.monotonic_ns();
        match measured_phase(write_started, write_completed, "request_write") {
            Ok(phase) => evidence.phases.request_write = Some(phase),
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        }
        if let Err(failure) = write_result {
            return IdentityAttempt::failed(evidence, failure);
        }
        evidence.command_fully_written = true;

        evidence.response_line_read_attempts = 1;
        let first_started = self.clock.monotonic_ns();
        let first = read_bounded_line(
            &mut stream,
            self.clock.as_ref(),
            deadline,
            1,
            &mut evidence.response_bytes_received,
        );
        let first_completed = self.clock.monotonic_ns();
        match measured_phase(first_started, first_completed, "greeting_line_one") {
            Ok(phase) => evidence.phases.greeting_line_one = Some(phase),
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        }
        let first = match first {
            Ok(line) => {
                evidence.response_lines_completed = 1;
                line
            }
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        };

        evidence.response_line_read_attempts = 2;
        let second_started = self.clock.monotonic_ns();
        let second = read_bounded_line(
            &mut stream,
            self.clock.as_ref(),
            deadline,
            2,
            &mut evidence.response_bytes_received,
        );
        let second_completed = self.clock.monotonic_ns();
        match measured_phase(second_started, second_completed, "greeting_line_two") {
            Ok(phase) => evidence.phases.greeting_line_two = Some(phase),
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        }
        let second = match second {
            Ok(line) => {
                evidence.response_lines_completed = 2;
                line
            }
            Err(failure) => return IdentityAttempt::failed(evidence, failure),
        };

        let mut greeting_bytes = Vec::with_capacity(first.len().saturating_add(second.len()));
        greeting_bytes.extend_from_slice(&first);
        greeting_bytes.extend_from_slice(&second);
        let parsed = match parse_seedlink_greeting(&greeting_bytes) {
            Ok(parsed) => parsed,
            Err(source) => {
                return IdentityAttempt::failed(
                    evidence,
                    FailureRecord::new("greeting", "invalid_greeting", &source.to_string()),
                );
            }
        };
        let response_bytes = greeting_bytes.len();
        let response_sha256 = sha256_hex(&greeting_bytes);
        IdentityAttempt {
            transport: evidence,
            result: Ok(IdentityRecord {
                server_line: parsed.server_line,
                organization_line: parsed.organization_line,
                protocol_major: parsed.protocol_major,
                protocol_minor: parsed.protocol_minor,
                response_bytes,
                response_sha256,
                classification: "seedlink_protocol_identity_observed_unqualified".to_owned(),
            }),
        }
    }
}

impl<R, C> IdentityExchange for IdentityTransport<R, C>
where
    R: Resolver,
    C: Connector,
{
    fn exchange(&mut self, deadline_monotonic_ns: u64) -> IdentityAttempt {
        self.perform_exchange(deadline_monotonic_ns)
    }
}

fn remaining_timeout(now: u64, deadline: u64) -> Result<Duration, FailureRecord> {
    let remaining = deadline
        .checked_sub(now)
        .filter(|value| *value > 0)
        .ok_or_else(|| {
            FailureRecord::new(
                "deadline",
                "total_timeout",
                "identity exchange reached its total monotonic deadline",
            )
        })?;
    Ok(Duration::from_nanos(remaining.min(OPERATION_TIMEOUT_NS)))
}

fn measured_phase(
    started: u64,
    completed: u64,
    stage: &'static str,
) -> Result<PhaseTiming, FailureRecord> {
    let duration = completed.checked_sub(started).ok_or_else(|| {
        FailureRecord::new(
            stage,
            "monotonic_clock_regression",
            "identity monotonic clock moved backwards",
        )
    })?;
    Ok(PhaseTiming {
        started_monotonic_ns: started,
        completed_monotonic_ns: completed,
        duration_monotonic_ns: duration,
    })
}

fn deduplicate_addresses(addresses: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, FailureRecord> {
    if addresses.len() > MAXIMUM_RESOLVED_ADDRESSES {
        return Err(FailureRecord::new(
            "dns",
            "resolved_address_bound",
            "DNS result exceeded the registered address-count bound",
        ));
    }
    let mut unique = Vec::with_capacity(addresses.len());
    for address in addresses {
        if !unique.contains(&address) {
            unique.push(address);
        }
    }
    Ok(unique)
}

fn configure_write_and_send(
    stream: &mut impl AuditStream,
    clock: &dyn LiveClock,
    deadline: u64,
) -> Result<(), FailureRecord> {
    let timeout = remaining_timeout(clock.monotonic_ns(), deadline)?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|source| io_failure("request_write", "write_timeout_configuration", &source))?;
    stream
        .write_all(COMMAND)
        .and_then(|()| stream.flush())
        .map_err(|source| io_failure("request_write", "command_write_failure", &source))
}

fn read_bounded_line(
    stream: &mut impl AuditStream,
    clock: &dyn LiveClock,
    deadline: u64,
    line_number: u8,
    response_bytes_received: &mut u64,
) -> Result<Vec<u8>, FailureRecord> {
    let mut line = Vec::with_capacity(128);
    while line.len() < MAX_RESPONSE_LINE_BYTES {
        let timeout = remaining_timeout(clock.monotonic_ns(), deadline)?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|source| io_failure("greeting_read", "read_timeout_configuration", &source))?;
        let mut byte = [0_u8; 1];
        let read = stream
            .read(&mut byte)
            .map_err(|source| io_failure("greeting_read", "greeting_read_failure", &source))?;
        if read == 0 {
            return Err(FailureRecord::new(
                "greeting_read",
                "incomplete_greeting",
                &format!("connection closed before greeting line {line_number} completed"),
            ));
        }
        *response_bytes_received = response_bytes_received.checked_add(1).ok_or_else(|| {
            FailureRecord::new(
                "greeting_read",
                "response_count_overflow",
                "response byte counter overflowed",
            )
        })?;
        line.push(byte[0]);
        if byte[0] == b'\n' {
            if line.ends_with(b"\r\n") {
                return Ok(line);
            }
            return Err(FailureRecord::new(
                "greeting_read",
                "bare_line_feed",
                &format!("greeting line {line_number} used a bare line feed"),
            ));
        }
        if byte[0] != b'\r' && !(byte[0].is_ascii_graphic() || byte[0] == b' ') {
            return Err(FailureRecord::new(
                "greeting_read",
                "non_printable_greeting",
                &format!("greeting line {line_number} contained non-printable ASCII"),
            ));
        }
        if line.len() >= 2 && line[line.len() - 2] == b'\r' {
            return Err(FailureRecord::new(
                "greeting_read",
                "invalid_carriage_return",
                &format!("greeting line {line_number} contained an unpaired carriage return"),
            ));
        }
    }
    Err(FailureRecord::new(
        "greeting_read",
        "response_line_bound",
        &format!(
            "greeting line {line_number} exceeded {MAX_RESPONSE_LINE_BYTES} bytes including CRLF"
        ),
    ))
}

fn io_failure(stage: &'static str, category: &'static str, source: &io::Error) -> FailureRecord {
    let kind = match source.kind() {
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::ConnectionRefused => "connection_refused",
        io::ErrorKind::ConnectionReset => "connection_reset",
        io::ErrorKind::ConnectionAborted => "connection_aborted",
        io::ErrorKind::NotConnected => "not_connected",
        io::ErrorKind::AddrInUse => "address_in_use",
        io::ErrorKind::AddrNotAvailable => "address_not_available",
        io::ErrorKind::BrokenPipe => "broken_pipe",
        io::ErrorKind::AlreadyExists => "already_exists",
        io::ErrorKind::WouldBlock => "would_block",
        io::ErrorKind::InvalidInput => "invalid_input",
        io::ErrorKind::InvalidData => "invalid_data",
        io::ErrorKind::TimedOut => "timed_out",
        io::ErrorKind::WriteZero => "write_zero",
        io::ErrorKind::Interrupted => "interrupted",
        io::ErrorKind::UnexpectedEof => "unexpected_eof",
        io::ErrorKind::OutOfMemory => "out_of_memory",
        _ => "other",
    };
    FailureRecord::new(
        stage,
        category,
        &format!("I/O operation failed with kind `{kind}`"),
    )
}

#[derive(Debug)]
struct IdentityAttempt {
    transport: TransportRecord,
    result: Result<IdentityRecord, FailureRecord>,
}

impl IdentityAttempt {
    fn failed(transport: TransportRecord, failure: FailureRecord) -> Self {
        Self {
            transport,
            result: Err(failure),
        }
    }
}

fn execute_and_write(
    output: &Path,
    context: ExecutionContext,
    clock: &dyn LiveClock,
    transport: &mut impl IdentityExchange,
) -> Result<(), TaskError> {
    reserve_temporary_output(output)?;
    let started = ClockReading::read(clock)?;
    let deadline = started
        .monotonic_ns
        .checked_add(TOTAL_TIMEOUT_NS)
        .ok_or_else(|| TaskError::Audit("identity total deadline overflow".to_owned()))?;
    let attempt = transport.exchange(deadline);
    let completed = ClockReading::read(clock)?;
    let timing = TimingRecord::new(started, completed)?;
    let result = if timing.duration_monotonic_ns > TOTAL_TIMEOUT_NS {
        Err(FailureRecord::new(
            "deadline",
            "total_timeout",
            "identity exchange exceeded its total monotonic deadline",
        ))
    } else {
        attempt.result
    };
    let (identity, failure) = match result {
        Ok(identity) => (Some(identity), None),
        Err(failure) => (None, Some(failure)),
    };
    let verdict = if failure.is_none() { "pass" } else { "fail" };
    let observation = TemporaryObservation {
        schema_version: TEMPORARY_SCHEMA_VERSION.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        execution_mode: context.mode.to_owned(),
        evidence_class: "component_only".to_owned(),
        source_id: SOURCE_ID.to_owned(),
        authority: AuthorityRecord {
            registration_id: context.registration_id.map(str::to_owned),
            registration_sha256: context.registration_sha256.map(str::to_owned),
            maximum_attempts: u8::from(context.authority_consumed),
            authority_consumed: context.authority_consumed,
            retry_permitted: false,
        },
        request: RequestRecord::expected(),
        timing,
        transport: attempt.transport,
        execution: ExecutionCounts::identity_only(),
        identity,
        failure,
        executor_verdict: verdict.to_owned(),
        retention: RetentionRecord {
            validated_identity_fields_retained: verdict == "pass",
            raw_response_file_retained: false,
            partial_response_text_retained: false,
            resolved_addresses_retained: false,
            credentials_retained: false,
            provider_data_packets_retained: false,
        },
        qualification: Qualification::all_false(),
    };
    validate_observation(&observation)?;
    write_temporary_output(output, &observation)?;
    if verdict == "pass" {
        Ok(())
    } else {
        Err(TaskError::Audit(
            "SeedLink identity exchange failed; strict temporary failure evidence was finalized and no retry was attempted"
                .to_owned(),
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemporaryObservation {
    schema_version: String,
    protocol_version: String,
    execution_mode: String,
    evidence_class: String,
    source_id: String,
    authority: AuthorityRecord,
    request: RequestRecord,
    timing: TimingRecord,
    transport: TransportRecord,
    execution: ExecutionCounts,
    identity: Option<IdentityRecord>,
    failure: Option<FailureRecord>,
    executor_verdict: String,
    retention: RetentionRecord,
    qualification: Qualification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorityRecord {
    registration_id: Option<String>,
    registration_sha256: Option<String>,
    maximum_attempts: u8,
    authority_consumed: bool,
    retry_permitted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestRecord {
    host: String,
    port: u16,
    transport: String,
    server_authenticated: bool,
    command_name: String,
    command_bytes: usize,
    command_sha256: String,
    maximum_response_lines: u8,
    maximum_line_bytes_including_crlf: usize,
    maximum_response_bytes: usize,
    operation_timeout_seconds: u64,
    total_timeout_seconds: u64,
}

impl RequestRecord {
    fn expected() -> Self {
        Self {
            host: HOST.to_owned(),
            port: PORT,
            transport: "plaintext_tcp".to_owned(),
            server_authenticated: false,
            command_name: COMMAND_NAME.to_owned(),
            command_bytes: COMMAND.len(),
            command_sha256: sha256_hex(COMMAND),
            maximum_response_lines: 2,
            maximum_line_bytes_including_crlf: MAX_RESPONSE_LINE_BYTES,
            maximum_response_bytes: MAX_GREETING_BYTES,
            operation_timeout_seconds: OPERATION_TIMEOUT_NS / 1_000_000_000,
            total_timeout_seconds: TOTAL_TIMEOUT_NS / 1_000_000_000,
        }
    }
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
                .map_err(|source| TaskError::Audit(format!("format identity UTC: {source}")))?,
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
            .ok_or_else(|| TaskError::Audit("identity monotonic clock regressed".to_owned()))?;
        Ok(Self {
            started_at_utc: started.utc,
            completed_at_utc: completed.utc,
            started_monotonic_ns: started.monotonic_ns,
            completed_monotonic_ns: completed.monotonic_ns,
            duration_monotonic_ns: duration,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct IdentityPhaseTimings {
    dns: Option<PhaseTiming>,
    tcp_connect: Option<PhaseTiming>,
    peer_validation: Option<PhaseTiming>,
    request_write: Option<PhaseTiming>,
    greeting_line_one: Option<PhaseTiming>,
    greeting_line_two: Option<PhaseTiming>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransportRecord {
    network_access: bool,
    requested_host: String,
    requested_port: u16,
    plaintext: bool,
    server_authenticated: bool,
    resolved_address_count: usize,
    selected_address_is_first: bool,
    connected_peer_matches_selected: bool,
    dns_queries: u8,
    address_attempts: u8,
    connections_opened: u8,
    command_write_attempts: u8,
    command_fully_written: bool,
    response_line_read_attempts: u8,
    response_lines_completed: u8,
    response_bytes_received: u64,
    retries: u8,
    alternate_address_attempts: u8,
    fallback_used: bool,
    proxy_used: bool,
    phases: IdentityPhaseTimings,
}

impl TransportRecord {
    fn initial(network_access: bool) -> Self {
        Self {
            network_access,
            requested_host: HOST.to_owned(),
            requested_port: PORT,
            plaintext: true,
            server_authenticated: false,
            resolved_address_count: 0,
            selected_address_is_first: false,
            connected_peer_matches_selected: false,
            dns_queries: 0,
            address_attempts: 0,
            connections_opened: 0,
            command_write_attempts: 0,
            command_fully_written: false,
            response_line_read_attempts: 0,
            response_lines_completed: 0,
            response_bytes_received: 0,
            retries: 0,
            alternate_address_attempts: 0,
            fallback_used: false,
            proxy_used: false,
            phases: IdentityPhaseTimings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionCounts {
    hello_commands: u8,
    slproto_commands: u8,
    useragent_commands: u8,
    info_commands: u8,
    station_commands: u8,
    select_commands: u8,
    data_commands: u8,
    fetch_commands: u8,
    time_commands: u8,
    end_commands: u8,
    endfetch_commands: u8,
    heartbeat_commands: u8,
    credential_or_authentication_commands: u8,
    provider_data_packets_requested: u8,
    waveform_requests: u8,
}

impl ExecutionCounts {
    const fn identity_only() -> Self {
        Self {
            hello_commands: 1,
            slproto_commands: 0,
            useragent_commands: 0,
            info_commands: 0,
            station_commands: 0,
            select_commands: 0,
            data_commands: 0,
            fetch_commands: 0,
            time_commands: 0,
            end_commands: 0,
            endfetch_commands: 0,
            heartbeat_commands: 0,
            credential_or_authentication_commands: 0,
            provider_data_packets_requested: 0,
            waveform_requests: 0,
        }
    }

    fn forbidden_count(&self) -> u16 {
        [
            self.slproto_commands,
            self.useragent_commands,
            self.info_commands,
            self.station_commands,
            self.select_commands,
            self.data_commands,
            self.fetch_commands,
            self.time_commands,
            self.end_commands,
            self.endfetch_commands,
            self.heartbeat_commands,
            self.credential_or_authentication_commands,
            self.provider_data_packets_requested,
            self.waveform_requests,
        ]
        .into_iter()
        .map(u16::from)
        .sum()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityRecord {
    server_line: String,
    organization_line: String,
    protocol_major: u16,
    protocol_minor: u16,
    response_bytes: usize,
    response_sha256: String,
    classification: String,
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetentionRecord {
    validated_identity_fields_retained: bool,
    raw_response_file_retained: bool,
    partial_response_text_retained: bool,
    resolved_addresses_retained: bool,
    credentials_retained: bool,
    provider_data_packets_retained: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Qualification {
    region_selected: bool,
    provider_qualified: bool,
    public_access_established: bool,
    provider_terms_established: bool,
    raw_capture_authorized: bool,
    realtime_stream_inventory_claim: bool,
    latency_claim: bool,
    continuity_claim: bool,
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
            public_access_established: false,
            provider_terms_established: false,
            raw_capture_authorized: false,
            realtime_stream_inventory_claim: false,
            latency_claim: false,
            continuity_claim: false,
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
            || self.public_access_established
            || self.provider_terms_established
            || self.raw_capture_authorized
            || self.realtime_stream_inventory_claim
            || self.latency_claim
            || self.continuity_claim
            || self.earthquake_detector_exists
            || self.warning_capability
            || self.scientific_gate_satisfied
            || self.public_candidate_gate_satisfied
            || self.operationally_qualified
    }
}

fn validate_observation(observation: &TemporaryObservation) -> Result<(), TaskError> {
    if observation.schema_version != TEMPORARY_SCHEMA_VERSION
        || observation.protocol_version != PROTOCOL_VERSION
        || observation.evidence_class != "component_only"
        || observation.source_id != SOURCE_ID
        || !matches!(
            observation.execution_mode.as_str(),
            "synthetic_fixture" | "live_provider_identity"
        )
        || observation.request != RequestRecord::expected()
        || observation.execution != ExecutionCounts::identity_only()
        || observation.execution.forbidden_count() != 0
        || observation.qualification.any_true()
    {
        return Err(TaskError::Audit(
            "temporary identity evidence violates its frozen identity or claim boundary".to_owned(),
        ));
    }
    validate_authority(&observation.execution_mode, &observation.authority)?;
    validate_timing(&observation.timing)?;
    validate_transport(
        &observation.transport,
        &observation.execution_mode,
        &observation.timing,
        observation.identity.is_some(),
    )?;
    if observation.retention.raw_response_file_retained
        || observation.retention.partial_response_text_retained
        || observation.retention.resolved_addresses_retained
        || observation.retention.credentials_retained
        || observation.retention.provider_data_packets_retained
    {
        return Err(TaskError::Audit(
            "temporary identity evidence violates its retention boundary".to_owned(),
        ));
    }
    match observation.executor_verdict.as_str() {
        "pass" => {
            if observation.failure.is_some()
                || !observation.retention.validated_identity_fields_retained
                || observation.timing.duration_monotonic_ns > TOTAL_TIMEOUT_NS
            {
                return Err(TaskError::Audit(
                    "passing identity evidence has inconsistent failure or retention state"
                        .to_owned(),
                ));
            }
            validate_identity(observation.identity.as_ref().ok_or_else(|| {
                TaskError::Audit("passing identity evidence omitted the identity".to_owned())
            })?)?;
        }
        "fail" => {
            if observation.identity.is_some()
                || observation.failure.is_none()
                || observation.retention.validated_identity_fields_retained
            {
                return Err(TaskError::Audit(
                    "failed identity evidence retained identity text or omitted failure state"
                        .to_owned(),
                ));
            }
            validate_failure(observation.failure.as_ref().ok_or_else(|| {
                TaskError::Audit("failed identity evidence omitted failure details".to_owned())
            })?)?;
        }
        _ => {
            return Err(TaskError::Audit(
                "temporary identity executor verdict is invalid".to_owned(),
            ));
        }
    }
    Ok(())
}

fn validate_authority(mode: &str, authority: &AuthorityRecord) -> Result<(), TaskError> {
    let valid = match mode {
        "synthetic_fixture" => {
            authority.registration_id.is_none()
                && authority.registration_sha256.is_none()
                && authority.maximum_attempts == 0
                && !authority.authority_consumed
                && !authority.retry_permitted
        }
        "live_provider_identity" => {
            authority.registration_id.as_deref() == Some(LIVE_REGISTRATION_ID)
                && authority.registration_sha256.as_deref() == Some(LIVE_REGISTRATION_SHA256)
                && authority.maximum_attempts == 1
                && authority.authority_consumed
                && !authority.retry_permitted
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(TaskError::Audit(
            "temporary identity authority evidence is inconsistent".to_owned(),
        ))
    }
}

fn validate_timing(timing: &TimingRecord) -> Result<(), TaskError> {
    OffsetDateTime::parse(&timing.started_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse identity start UTC: {source}")))?;
    OffsetDateTime::parse(&timing.completed_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse identity completion UTC: {source}")))?;
    let duration = timing
        .completed_monotonic_ns
        .checked_sub(timing.started_monotonic_ns)
        .ok_or_else(|| TaskError::Audit("temporary identity clock regressed".to_owned()))?;
    if duration != timing.duration_monotonic_ns {
        return Err(TaskError::Audit(
            "temporary identity timing contradicts its monotonic readings".to_owned(),
        ));
    }
    Ok(())
}

fn validate_transport(
    transport: &TransportRecord,
    mode: &str,
    timing: &TimingRecord,
    succeeded: bool,
) -> Result<(), TaskError> {
    let structure_invalid = transport.requested_host != HOST
        || transport.requested_port != PORT
        || !transport.plaintext
        || transport.server_authenticated
        || transport.network_access != (mode == "live_provider_identity")
        || transport.resolved_address_count > MAXIMUM_RESOLVED_ADDRESSES
        || transport.dns_queries > 1
        || transport.address_attempts > 1
        || transport.connections_opened > 1
        || transport.command_write_attempts > 1
        || transport.response_line_read_attempts > 2
        || transport.response_lines_completed > transport.response_line_read_attempts
        || transport.response_bytes_received
            > u64::try_from(MAX_GREETING_BYTES).unwrap_or(u64::MAX)
        || transport.retries != 0
        || transport.alternate_address_attempts != 0
        || transport.fallback_used
        || transport.proxy_used
        || (transport.dns_queries == 0 && transport.resolved_address_count != 0)
        || (transport.resolved_address_count == 0 && transport.selected_address_is_first)
        || (transport.resolved_address_count > 0 && !transport.selected_address_is_first)
        || transport.address_attempts > transport.dns_queries
        || transport.connections_opened > transport.address_attempts
        || (transport.connected_peer_matches_selected && transport.connections_opened != 1)
        || transport.command_write_attempts > u8::from(transport.connected_peer_matches_selected)
        || (transport.command_fully_written && transport.command_write_attempts != 1)
        || transport.response_line_read_attempts
            > if transport.command_fully_written {
                2
            } else {
                0
            }
        || (transport.response_lines_completed > 0 && transport.response_bytes_received == 0);
    if structure_invalid {
        return Err(TaskError::Audit(
            "temporary identity transport exceeds its one-shot boundary".to_owned(),
        ));
    }
    validate_phase_timings(&transport.phases, timing)?;
    if transport.phases.dns.is_some() != (transport.dns_queries == 1)
        || transport.phases.tcp_connect.is_some() != (transport.address_attempts == 1)
        || transport.phases.peer_validation.is_some() != (transport.connections_opened == 1)
        || transport.phases.request_write.is_some() != (transport.command_write_attempts == 1)
        || transport.phases.greeting_line_one.is_some()
            != (transport.response_line_read_attempts >= 1)
        || transport.phases.greeting_line_two.is_some()
            != (transport.response_line_read_attempts == 2)
    {
        return Err(TaskError::Audit(
            "temporary identity phase presence contradicts transport counts".to_owned(),
        ));
    }
    if succeeded
        && (transport.resolved_address_count == 0
            || !transport.selected_address_is_first
            || !transport.connected_peer_matches_selected
            || transport.dns_queries != 1
            || transport.address_attempts != 1
            || transport.connections_opened != 1
            || transport.command_write_attempts != 1
            || !transport.command_fully_written
            || transport.response_line_read_attempts != 2
            || transport.response_lines_completed != 2)
    {
        return Err(TaskError::Audit(
            "passing identity transport is incomplete".to_owned(),
        ));
    }
    Ok(())
}

fn validate_phase_timings(
    phases: &IdentityPhaseTimings,
    timing: &TimingRecord,
) -> Result<(), TaskError> {
    let ordered = [
        phases.dns.as_ref(),
        phases.tcp_connect.as_ref(),
        phases.peer_validation.as_ref(),
        phases.request_write.as_ref(),
        phases.greeting_line_one.as_ref(),
        phases.greeting_line_two.as_ref(),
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
                "identity phase evidence resumes after an omitted phase".to_owned(),
            ));
        }
        let duration = phase
            .completed_monotonic_ns
            .checked_sub(phase.started_monotonic_ns)
            .ok_or_else(|| TaskError::Audit("identity phase clock regressed".to_owned()))?;
        if duration != phase.duration_monotonic_ns
            || phase.started_monotonic_ns < timing.started_monotonic_ns
            || phase.completed_monotonic_ns > timing.completed_monotonic_ns
            || prior_completed.is_some_and(|prior| phase.started_monotonic_ns < prior)
        {
            return Err(TaskError::Audit(
                "identity phase timing exceeds or contradicts serial bounds".to_owned(),
            ));
        }
        prior_completed = Some(phase.completed_monotonic_ns);
    }
    Ok(())
}

fn validate_identity(identity: &IdentityRecord) -> Result<(), TaskError> {
    let mut bytes = Vec::with_capacity(identity.response_bytes);
    bytes.extend_from_slice(identity.server_line.as_bytes());
    bytes.extend_from_slice(b"\r\n");
    bytes.extend_from_slice(identity.organization_line.as_bytes());
    bytes.extend_from_slice(b"\r\n");
    let parsed = parse_seedlink_greeting(&bytes)
        .map_err(|source| TaskError::Audit(format!("reparse identity greeting: {source}")))?;
    if parsed.protocol_major != identity.protocol_major
        || parsed.protocol_minor != identity.protocol_minor
        || identity.response_bytes != bytes.len()
        || identity.response_sha256 != sha256_hex(&bytes)
        || !is_lowercase_sha256(&identity.response_sha256)
        || identity.classification != "seedlink_protocol_identity_observed_unqualified"
    {
        return Err(TaskError::Audit(
            "temporary identity record fails byte or version verification".to_owned(),
        ));
    }
    Ok(())
}

fn validate_failure(failure: &FailureRecord) -> Result<(), TaskError> {
    let fields = [&failure.stage, &failure.category, &failure.detail];
    if fields.iter().any(|field| {
        field.is_empty()
            || field.len() > 256
            || !field
                .bytes()
                .all(|byte| byte.is_ascii_graphic() || byte == b' ')
    }) {
        return Err(TaskError::Audit(
            "temporary identity failure is empty, oversized, or non-printable".to_owned(),
        ));
    }
    Ok(())
}

fn reserve_temporary_output(output: &Path) -> Result<(), TaskError> {
    fs::create_dir(output)
        .map_err(|source| TaskError::Io("reserve temporary identity directory", source))
}

fn write_temporary_output(
    output: &Path,
    observation: &TemporaryObservation,
) -> Result<(), TaskError> {
    let metadata = fs::symlink_metadata(output)
        .map_err(|source| TaskError::Io("inspect reserved identity directory", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "reserved identity output is not a non-symlink directory".to_owned(),
        ));
    }
    let mut json = serde_json::to_vec_pretty(observation)
        .map_err(|source| TaskError::Audit(format!("serialize identity evidence: {source}")))?;
    json.push(b'\n');
    if json.len() > MAXIMUM_TEMPORARY_JSON_BYTES {
        return Err(TaskError::Audit(
            "temporary identity JSON exceeds its registered bound".to_owned(),
        ));
    }

    let partial = output.join(PARTIAL_FILE_NAME);
    let final_path = output.join(ATTEMPT_FILE_NAME);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .map_err(|source| TaskError::Io("create partial identity evidence", source))?;
    file.write_all(&json)
        .and_then(|()| file.sync_all())
        .map_err(|source| TaskError::Io("write partial identity evidence", source))?;
    drop(file);
    fs::rename(&partial, &final_path)
        .map_err(|source| TaskError::Io("atomically finalize identity evidence", source))?;
    let _observation = read_temporary_output(output)?;
    Ok(())
}

fn read_temporary_output(output: &Path) -> Result<TemporaryObservation, TaskError> {
    let metadata = fs::symlink_metadata(output)
        .map_err(|source| TaskError::Io("inspect identity evidence directory", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "identity evidence path is not a non-symlink directory".to_owned(),
        ));
    }
    let mut entries = fs::read_dir(output)
        .map_err(|source| TaskError::Io("read identity evidence directory", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| TaskError::Io("read identity evidence entry", source))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    if entries.len() != 1 || entries[0].file_name() != OsStr::new(ATTEMPT_FILE_NAME) {
        return Err(TaskError::Audit(
            "identity evidence is incomplete or contains an unexpected entry".to_owned(),
        ));
    }
    let path = entries[0].path();
    let metadata = fs::symlink_metadata(&path)
        .map_err(|source| TaskError::Io("inspect identity evidence file", source))?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() > u64::try_from(MAXIMUM_TEMPORARY_JSON_BYTES).unwrap_or(u64::MAX)
    {
        return Err(TaskError::Audit(
            "identity evidence must be one bounded regular non-symlink file".to_owned(),
        ));
    }
    let mut bytes = Vec::new();
    File::open(&path)
        .and_then(|file| {
            file.take(
                u64::try_from(MAXIMUM_TEMPORARY_JSON_BYTES)
                    .unwrap_or(u64::MAX)
                    .saturating_add(1),
            )
            .read_to_end(&mut bytes)
        })
        .map_err(|source| TaskError::Io("read identity evidence file", source))?;
    if bytes.len() > MAXIMUM_TEMPORARY_JSON_BYTES {
        return Err(TaskError::Audit(
            "identity evidence grew beyond its read bound".to_owned(),
        ));
    }
    let observation: TemporaryObservation = serde_json::from_slice(&bytes)
        .map_err(|source| TaskError::Audit(format!("parse identity evidence: {source}")))?;
    validate_observation(&observation)?;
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

#[derive(Debug, Clone, Default)]
struct FixtureProbe {
    inner: Arc<Mutex<FixtureProbeState>>,
}

#[derive(Debug, Default)]
struct FixtureProbeState {
    resolver_calls: usize,
    connector_calls: Vec<SocketAddr>,
    writes: Vec<u8>,
    flushes: usize,
}

impl FixtureProbe {
    fn validate(&self) -> Result<(), TaskError> {
        let state = self
            .inner
            .lock()
            .map_err(|_| TaskError::Audit("fixture probe lock was poisoned".to_owned()))?;
        if state.resolver_calls != 1
            || state.connector_calls != [fixture_first_address()]
            || state.writes != COMMAND
            || state.flushes != 1
        {
            return Err(TaskError::Audit(
                "identity fixture did not exercise the exact resolver, first-address, and HELLO contract"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct FixtureResolver {
    probe: FixtureProbe,
}

impl FixtureResolver {
    fn new(probe: FixtureProbe) -> Self {
        Self { probe }
    }
}

impl Resolver for FixtureResolver {
    fn resolve(
        &mut self,
        host: &str,
        port: u16,
        _timeout: Duration,
    ) -> io::Result<Vec<SocketAddr>> {
        if host != HOST || port != PORT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "fixture resolver received an unexpected endpoint",
            ));
        }
        let mut state = self
            .probe
            .inner
            .lock()
            .map_err(|_| io::Error::other("fixture resolver probe lock was poisoned"))?;
        state.resolver_calls = state.resolver_calls.saturating_add(1);
        Ok(vec![fixture_first_address(), fixture_second_address()])
    }
}

#[derive(Debug)]
struct FixtureConnector {
    greeting: Vec<u8>,
    probe: FixtureProbe,
}

impl FixtureConnector {
    fn new(greeting: &[u8], probe: FixtureProbe) -> Self {
        Self {
            greeting: greeting.to_vec(),
            probe,
        }
    }
}

impl Connector for FixtureConnector {
    type Stream = FixtureStream;

    fn connect(&mut self, address: SocketAddr, _timeout: Duration) -> io::Result<Self::Stream> {
        let mut state = self
            .probe
            .inner
            .lock()
            .map_err(|_| io::Error::other("fixture connector probe lock was poisoned"))?;
        state.connector_calls.push(address);
        drop(state);
        Ok(FixtureStream {
            greeting: self.greeting.clone(),
            position: 0,
            peer: address,
            probe: self.probe.clone(),
        })
    }
}

#[derive(Debug)]
struct FixtureStream {
    greeting: Vec<u8>,
    position: usize,
    peer: SocketAddr,
    probe: FixtureProbe,
}

impl Read for FixtureStream {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let remaining = self.greeting.get(self.position..).unwrap_or_default();
        let count = remaining.len().min(output.len());
        if count == 0 {
            return Ok(0);
        }
        output[..count].copy_from_slice(&remaining[..count]);
        self.position = self.position.saturating_add(count);
        Ok(count)
    }
}

impl Write for FixtureStream {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        let mut state = self
            .probe
            .inner
            .lock()
            .map_err(|_| io::Error::other("fixture stream probe lock was poisoned"))?;
        let end = state
            .writes
            .len()
            .checked_add(input.len())
            .ok_or_else(|| io::Error::other("fixture write length overflow"))?;
        if end > COMMAND.len() || COMMAND.get(state.writes.len()..end) != Some(input) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "fixture received bytes outside the exact HELLO command",
            ));
        }
        state.writes.extend_from_slice(input);
        Ok(input.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut state = self
            .probe
            .inner
            .lock()
            .map_err(|_| io::Error::other("fixture stream probe lock was poisoned"))?;
        if state.writes != COMMAND {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "fixture HELLO command was incomplete at flush",
            ));
        }
        state.flushes = state.flushes.saturating_add(1);
        Ok(())
    }
}

impl AuditStream for FixtureStream {
    fn set_read_timeout(&self, _timeout: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn set_write_timeout(&self, _timeout: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn peer_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.peer)
    }
}

const fn fixture_first_address() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), PORT)
}

const fn fixture_second_address() -> SocketAddr {
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), PORT)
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
    maximum_attempts: u8,
    decision_commit: String,
    implementation_checkpoint_commit: String,
    implementation_evidence: ImplementationEvidence,
    immutable_predecessor: ImmutablePredecessor,
    source: RegisteredSource,
    output: RegisteredOutput,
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
struct ImmutablePredecessor {
    result_commit: String,
    result_sha256: String,
    authority_consumed: bool,
    retry_permitted: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredSource {
    source_id: String,
    host: String,
    port: u16,
    provider_endpoint: bool,
    plaintext: bool,
    authenticated: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredOutput {
    temporary_directory: String,
    create_new_only: bool,
    internal_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredRequest {
    command_name: String,
    command_bytes: usize,
    command_sha256: String,
    response_lines: u8,
    maximum_line_bytes_including_crlf: usize,
    maximum_response_bytes: usize,
    maximum_resolved_addresses: usize,
    dns_queries: u8,
    address_attempts: u8,
    connections: u8,
    retries: u8,
    alternate_address_attempts: u8,
    operation_timeout_seconds: u64,
    total_timeout_seconds: u64,
    info_commands: u8,
    data_commands: u8,
    waveform_requests: u8,
    credentials: bool,
    proxy: bool,
}

#[derive(Debug)]
struct ValidatedRegistration {
    registered_at: OffsetDateTime,
    expires_at: OffsetDateTime,
    temporary_directory: String,
}

fn validate_registered_temporary_output(
    root: &Path,
    observed: &Path,
    registration: &ValidatedRegistration,
) -> Result<(), TaskError> {
    if observed != root.join(&registration.temporary_directory) {
        return Err(TaskError::Audit(
            "temporary output differs from the exact identity registration".to_owned(),
        ));
    }
    Ok(())
}

fn load_live_registration(root: &Path, path: &Path) -> Result<ValidatedRegistration, TaskError> {
    if path != root.join(LIVE_REGISTRATION_PATH) {
        return Err(TaskError::Audit(format!(
            "live identity executor accepts only `{LIVE_REGISTRATION_PATH}`"
        )));
    }
    let bytes = read_bounded_file(path, MAXIMUM_TEMPORARY_JSON_BYTES)?;
    let actual_hash = sha256_hex(&bytes);
    if actual_hash != LIVE_REGISTRATION_SHA256 {
        return Err(TaskError::Audit(format!(
            "live identity registration hash mismatch: expected {LIVE_REGISTRATION_SHA256}, found {actual_hash}"
        )));
    }
    let registration: LiveRegistration = serde_json::from_slice(&bytes).map_err(|source| {
        TaskError::Audit(format!("parse live identity registration: {source}"))
    })?;
    validate_live_registration(root, registration)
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
    let request = RequestRecord::expected();
    if registration.schema_version != LIVE_REGISTRATION_SCHEMA_VERSION
        || registration.registration_id != LIVE_REGISTRATION_ID
        || registration.protocol_version != PROTOCOL_VERSION
        || !registration.execution_authorized
        || registration.maximum_attempts != 1
        || registration.decision_commit != DECISION_COMMIT
        || registration.implementation_checkpoint_commit != IMPLEMENTATION_CHECKPOINT_COMMIT
        || registration.implementation_evidence.checkpoint_commit != EVIDENCE_CHECKPOINT_COMMIT
        || registration.implementation_evidence.machine_path != IMPLEMENTATION_MACHINE_EVIDENCE_PATH
        || registration.implementation_evidence.machine_bytes
            != IMPLEMENTATION_MACHINE_EVIDENCE_BYTES
        || registration.implementation_evidence.machine_sha256
            != IMPLEMENTATION_MACHINE_EVIDENCE_SHA256
        || registration.implementation_evidence.human_path != IMPLEMENTATION_HUMAN_EVIDENCE_PATH
        || registration.implementation_evidence.human_bytes != IMPLEMENTATION_HUMAN_EVIDENCE_BYTES
        || registration.implementation_evidence.human_sha256 != IMPLEMENTATION_HUMAN_EVIDENCE_SHA256
        || !registration.implementation_evidence.clean_gate_passed
        || registration.implementation_evidence.nextest_tests_passed != IMPLEMENTATION_NEXTEST_TESTS
        || registration.implementation_evidence.nextest_tests_skipped != 0
        || registration.immutable_predecessor.result_commit != PREDECESSOR_RESULT_COMMIT
        || registration.immutable_predecessor.result_sha256 != PREDECESSOR_RESULT_SHA256
        || !registration.immutable_predecessor.authority_consumed
        || registration.immutable_predecessor.retry_permitted
        || registration.source.source_id != SOURCE_ID
        || registration.source.host != HOST
        || registration.source.port != PORT
        || !registration.source.provider_endpoint
        || !registration.source.plaintext
        || registration.source.authenticated
        || !registration.output.create_new_only
        || !registration.output.internal_only
        || registration.output.temporary_directory != LIVE_TEMPORARY_DIRECTORY
        || registration.request.command_name != COMMAND_NAME
        || registration.request.command_bytes != COMMAND.len()
        || registration.request.command_sha256 != request.command_sha256
        || registration.request.response_lines != 2
        || registration.request.maximum_line_bytes_including_crlf != MAX_RESPONSE_LINE_BYTES
        || registration.request.maximum_response_bytes != MAX_GREETING_BYTES
        || registration.request.maximum_resolved_addresses != MAXIMUM_RESOLVED_ADDRESSES
        || registration.request.dns_queries != 1
        || registration.request.address_attempts != 1
        || registration.request.connections != 1
        || registration.request.retries != 0
        || registration.request.alternate_address_attempts != 0
        || registration.request.operation_timeout_seconds != OPERATION_TIMEOUT_NS / 1_000_000_000
        || registration.request.total_timeout_seconds != TOTAL_TIMEOUT_NS / 1_000_000_000
        || registration.request.info_commands != 0
        || registration.request.data_commands != 0
        || registration.request.waveform_requests != 0
        || registration.request.credentials
        || registration.request.proxy
        || registration.qualification.any_true()
    {
        return Err(TaskError::Audit(
            "live identity registration differs from the compiled contract".to_owned(),
        ));
    }
    Ok(())
}

fn validated_registration_from_contract(
    registration: LiveRegistration,
) -> Result<ValidatedRegistration, TaskError> {
    let registered_at =
        OffsetDateTime::parse(&registration.registered_at_utc, &Rfc3339).map_err(|source| {
            TaskError::Audit(format!("parse identity registration start: {source}"))
        })?;
    let expires_at =
        OffsetDateTime::parse(&registration.expires_at_utc, &Rfc3339).map_err(|source| {
            TaskError::Audit(format!("parse identity registration expiry: {source}"))
        })?;
    if registered_at >= expires_at {
        return Err(TaskError::Audit(
            "live identity registration interval is empty".to_owned(),
        ));
    }
    Ok(ValidatedRegistration {
        registered_at,
        expires_at,
        temporary_directory: registration.output.temporary_directory,
    })
}

fn ensure_registration_active(
    registration: &ValidatedRegistration,
    now: OffsetDateTime,
) -> Result<(), TaskError> {
    if now < registration.registered_at || now > registration.expires_at {
        return Err(TaskError::Audit(
            "France SeedLink identity registration is outside its UTC validity window; no resolver or socket was constructed"
                .to_owned(),
        ));
    }
    Ok(())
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
    let bytes = read_bounded_file(&root.join(path), MAXIMUM_TEMPORARY_JSON_BYTES)?;
    let actual_bytes = u64::try_from(bytes.len()).map_err(|_| {
        TaskError::Audit("identity implementation evidence length exceeds u64".to_owned())
    })?;
    if actual_bytes != expected_bytes || sha256_hex(&bytes) != expected_sha256 {
        return Err(TaskError::Audit(format!(
            "identity implementation evidence `{}` differs from its checkpoint",
            path.display()
        )));
    }
    Ok(())
}

fn read_bounded_file(path: &Path, maximum_bytes: usize) -> Result<Vec<u8>, TaskError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| TaskError::Io("inspect bounded identity file", source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(format!(
            "bounded identity input `{}` must be a regular non-symlink file",
            path.display()
        )));
    }
    if metadata.len() > u64::try_from(maximum_bytes).unwrap_or(u64::MAX) {
        return Err(TaskError::Audit(format!(
            "bounded identity input `{}` exceeds {maximum_bytes} bytes",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| {
            file.take(
                u64::try_from(maximum_bytes)
                    .unwrap_or(u64::MAX)
                    .saturating_add(1),
            )
            .read_to_end(&mut bytes)
        })
        .map_err(|source| TaskError::Io("read bounded identity file", source))?;
    if bytes.len() > maximum_bytes {
        return Err(TaskError::Audit(format!(
            "bounded identity input `{}` grew beyond {maximum_bytes} bytes",
            path.display()
        )));
    }
    Ok(bytes)
}

fn worktree_is_clean(root: &Path) -> Result<bool, TaskError> {
    let output = Command::new("git")
        .arg("-c")
        .arg(format!("safe.directory={}", root.display()))
        .args(["status", "--porcelain", "--untracked-files=normal"])
        .current_dir(root)
        .output()
        .map_err(|source| TaskError::Io("inspect identity worktree", source))?;
    if !output.status.success() {
        return Err(TaskError::Audit(
            "git could not inspect the identity worktree".to_owned(),
        ));
    }
    Ok(output.stdout.is_empty())
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        fs,
        io::{self, Read, Write},
        net::SocketAddr,
        process::Command,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use serde_json::Value;
    use tempfile::tempdir;
    use time::OffsetDateTime;

    use super::{
        ATTEMPT_FILE_NAME, COMMAND, ExecutionContext, FIXTURE_GREETING, FixtureClock, HOST,
        IdentityTransport, LIVE_TEMPORARY_DIRECTORY, MAX_RESPONSE_LINE_BYTES, PARTIAL_FILE_NAME,
        PORT, TEMPORARY_SCHEMA_VERSION, ValidatedRegistration, execute_and_write,
        fixture_first_address, fixture_second_address, read_temporary_output, run_fixture,
        validate_implementation_evidence_file, validate_live_registration_contract,
        validate_registered_temporary_output, validate_temporary_output_path,
        validated_registration_from_contract, worktree_is_clean, write_temporary_output,
    };
    use crate::provider_audit::https::{AuditStream, Connector, LiveClock, Resolver};

    fn fixture_arguments(output: &str) -> impl Iterator<Item = OsString> {
        [OsString::from("--temporary-output"), OsString::from(output)].into_iter()
    }

    fn workspace() -> tempfile::TempDir {
        let root = tempdir().expect("temporary workspace must be created");
        fs::create_dir(root.path().join("target")).expect("target directory must be created");
        root
    }

    fn synthetic_live_registration() -> super::LiveRegistration {
        let request = super::RequestRecord::expected();
        super::LiveRegistration {
            schema_version: super::LIVE_REGISTRATION_SCHEMA_VERSION.to_owned(),
            registration_id: super::LIVE_REGISTRATION_ID.to_owned(),
            protocol_version: super::PROTOCOL_VERSION.to_owned(),
            registered_at_utc: "1970-01-01T00:00:00Z".to_owned(),
            expires_at_utc: "1970-01-01T00:00:01Z".to_owned(),
            execution_authorized: true,
            maximum_attempts: 1,
            decision_commit: super::DECISION_COMMIT.to_owned(),
            implementation_checkpoint_commit: super::IMPLEMENTATION_CHECKPOINT_COMMIT.to_owned(),
            implementation_evidence: super::ImplementationEvidence {
                checkpoint_commit: super::EVIDENCE_CHECKPOINT_COMMIT.to_owned(),
                machine_path: super::IMPLEMENTATION_MACHINE_EVIDENCE_PATH.to_owned(),
                machine_bytes: super::IMPLEMENTATION_MACHINE_EVIDENCE_BYTES,
                machine_sha256: super::IMPLEMENTATION_MACHINE_EVIDENCE_SHA256.to_owned(),
                human_path: super::IMPLEMENTATION_HUMAN_EVIDENCE_PATH.to_owned(),
                human_bytes: super::IMPLEMENTATION_HUMAN_EVIDENCE_BYTES,
                human_sha256: super::IMPLEMENTATION_HUMAN_EVIDENCE_SHA256.to_owned(),
                clean_gate_passed: true,
                nextest_tests_passed: super::IMPLEMENTATION_NEXTEST_TESTS,
                nextest_tests_skipped: 0,
            },
            immutable_predecessor: super::ImmutablePredecessor {
                result_commit: super::PREDECESSOR_RESULT_COMMIT.to_owned(),
                result_sha256: super::PREDECESSOR_RESULT_SHA256.to_owned(),
                authority_consumed: true,
                retry_permitted: false,
            },
            source: super::RegisteredSource {
                source_id: super::SOURCE_ID.to_owned(),
                host: super::HOST.to_owned(),
                port: super::PORT,
                provider_endpoint: true,
                plaintext: true,
                authenticated: false,
            },
            output: super::RegisteredOutput {
                temporary_directory: super::LIVE_TEMPORARY_DIRECTORY.to_owned(),
                create_new_only: true,
                internal_only: true,
            },
            request: super::RegisteredRequest {
                command_name: super::COMMAND_NAME.to_owned(),
                command_bytes: super::COMMAND.len(),
                command_sha256: request.command_sha256,
                response_lines: 2,
                maximum_line_bytes_including_crlf: super::MAX_RESPONSE_LINE_BYTES,
                maximum_response_bytes: super::MAX_GREETING_BYTES,
                maximum_resolved_addresses: super::MAXIMUM_RESOLVED_ADDRESSES,
                dns_queries: 1,
                address_attempts: 1,
                connections: 1,
                retries: 0,
                alternate_address_attempts: 0,
                operation_timeout_seconds: super::OPERATION_TIMEOUT_NS / 1_000_000_000,
                total_timeout_seconds: super::TOTAL_TIMEOUT_NS / 1_000_000_000,
                info_commands: 0,
                data_commands: 0,
                waveform_requests: 0,
                credentials: false,
                proxy: false,
            },
            qualification: super::Qualification::all_false(),
        }
    }

    #[test]
    fn fixture_round_trip_is_strict_and_deterministic() {
        let root = workspace();
        run_fixture(root.path(), fixture_arguments("target/identity-a"))
            .expect("identity fixture must pass");
        run_fixture(root.path(), fixture_arguments("target/identity-b"))
            .expect("repeated identity fixture must pass");

        let first = fs::read(root.path().join("target/identity-a/attempt.json"))
            .expect("first fixture evidence must be readable");
        let second = fs::read(root.path().join("target/identity-b/attempt.json"))
            .expect("second fixture evidence must be readable");
        assert_eq!(first, second);

        let observation = read_temporary_output(&root.path().join("target/identity-a"))
            .expect("strict fixture read-back must pass");
        assert_eq!(observation.schema_version, TEMPORARY_SCHEMA_VERSION);
        assert_eq!(observation.executor_verdict, "pass");
        let identity = observation.identity.expect("fixture identity must exist");
        assert_eq!((identity.protocol_major, identity.protocol_minor), (3, 1));
        assert_eq!(observation.execution.hello_commands, 1);
        assert_eq!(observation.execution.forbidden_count(), 0);
        assert!(!observation.transport.network_access);
        assert_eq!(observation.transport.resolved_address_count, 2);
        assert_eq!(
            usize::try_from(observation.transport.response_bytes_received)
                .expect("bounded fixture response length must fit usize"),
            FIXTURE_GREETING.len()
        );
    }

    #[test]
    fn fixture_refuses_reuse_and_paths_outside_target() {
        let root = workspace();
        run_fixture(root.path(), fixture_arguments("target/identity"))
            .expect("first fixture must pass");
        assert!(run_fixture(root.path(), fixture_arguments("target/identity")).is_err());
        assert!(run_fixture(root.path(), fixture_arguments("outside")).is_err());
        assert!(validate_temporary_output_path(root.path(), root.path()).is_err());
    }

    #[test]
    fn incomplete_and_unknown_field_outputs_are_rejected() {
        let root = workspace();
        let incomplete = root.path().join("target/incomplete");
        fs::create_dir(&incomplete).expect("incomplete output directory must be created");
        fs::write(incomplete.join(PARTIAL_FILE_NAME), b"partial")
            .expect("partial marker must be written");
        assert!(read_temporary_output(&incomplete).is_err());

        let valid = root.path().join("target/valid");
        run_fixture(root.path(), fixture_arguments("target/valid"))
            .expect("valid fixture must pass");
        let mut value: Value = serde_json::from_slice(
            &fs::read(valid.join(ATTEMPT_FILE_NAME)).expect("valid JSON must be readable"),
        )
        .expect("valid JSON must parse");
        value["unexpected"] = Value::Bool(true);
        let unknown = root.path().join("target/unknown");
        fs::create_dir(&unknown).expect("unknown-field directory must be created");
        fs::write(
            unknown.join(ATTEMPT_FILE_NAME),
            serde_json::to_vec_pretty(&value).expect("unknown JSON must serialize"),
        )
        .expect("unknown JSON must be written");
        assert!(read_temporary_output(&unknown).is_err());

        value
            .as_object_mut()
            .expect("fixture JSON must be an object")
            .remove("unexpected");
        value["schema_version"] = Value::String("unsupported/99".to_owned());
        let unsupported = root.path().join("target/unsupported");
        fs::create_dir(&unsupported).expect("unsupported-version directory must be created");
        fs::write(
            unsupported.join(ATTEMPT_FILE_NAME),
            serde_json::to_vec_pretty(&value).expect("unsupported JSON must serialize"),
        )
        .expect("unsupported JSON must be written");
        assert!(read_temporary_output(&unsupported).is_err());

        value["schema_version"] = Value::String(TEMPORARY_SCHEMA_VERSION.to_owned());
        value["identity"]["response_sha256"] = Value::String("0".repeat(64));
        let corrupt = root.path().join("target/corrupt");
        fs::create_dir(&corrupt).expect("corrupt identity directory must be created");
        fs::write(
            corrupt.join(ATTEMPT_FILE_NAME),
            serde_json::to_vec_pretty(&value).expect("corrupt JSON must serialize"),
        )
        .expect("corrupt JSON must be written");
        assert!(read_temporary_output(&corrupt).is_err());
    }

    #[test]
    fn simulated_storage_failure_leaves_consumed_incomplete_directory() {
        let root = workspace();
        let source = root.path().join("target/source");
        run_fixture(root.path(), fixture_arguments("target/source"))
            .expect("source fixture must pass");
        let observation = read_temporary_output(&source).expect("source must read back");

        let failed = root.path().join("target/storage-failure");
        fs::create_dir(&failed).expect("reserved output must be created");
        fs::create_dir(failed.join(PARTIAL_FILE_NAME))
            .expect("conflicting partial path must be created");
        assert!(write_temporary_output(&failed, &observation).is_err());
        assert!(failed.exists());
        assert!(read_temporary_output(&failed).is_err());
    }

    #[derive(Debug)]
    struct StaticResolver {
        addresses: Vec<SocketAddr>,
        calls: Arc<Mutex<usize>>,
        failure: Option<io::ErrorKind>,
    }

    impl Resolver for StaticResolver {
        fn resolve(
            &mut self,
            host: &str,
            port: u16,
            _timeout: Duration,
        ) -> io::Result<Vec<SocketAddr>> {
            assert_eq!((host, port), (HOST, PORT));
            let mut calls = self.calls.lock().expect("resolver calls lock must work");
            *calls += 1;
            if let Some(kind) = self.failure {
                Err(io::Error::new(kind, "injected resolver failure"))
            } else {
                Ok(self.addresses.clone())
            }
        }
    }

    #[derive(Debug)]
    struct TestConnector {
        response: Vec<u8>,
        peer: SocketAddr,
        calls: Arc<Mutex<Vec<SocketAddr>>>,
        connect_failure: Option<io::ErrorKind>,
        read_failure: Option<io::ErrorKind>,
        writes: Arc<Mutex<Vec<u8>>>,
    }

    impl Connector for TestConnector {
        type Stream = TestStream;

        fn connect(&mut self, address: SocketAddr, _timeout: Duration) -> io::Result<TestStream> {
            self.calls
                .lock()
                .expect("connector calls lock must work")
                .push(address);
            if let Some(kind) = self.connect_failure {
                return Err(io::Error::new(kind, "injected connect failure"));
            }
            Ok(TestStream {
                response: self.response.clone(),
                position: 0,
                peer: self.peer,
                read_failure: self.read_failure.take(),
                writes: Arc::clone(&self.writes),
            })
        }
    }

    #[derive(Debug)]
    struct TestStream {
        response: Vec<u8>,
        position: usize,
        peer: SocketAddr,
        read_failure: Option<io::ErrorKind>,
        writes: Arc<Mutex<Vec<u8>>>,
    }

    impl Read for TestStream {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if let Some(kind) = self.read_failure.take() {
                return Err(io::Error::new(kind, "injected read failure"));
            }
            let remaining = self.response.get(self.position..).unwrap_or_default();
            let count = remaining.len().min(output.len());
            if count > 0 {
                output[..count].copy_from_slice(&remaining[..count]);
                self.position += count;
            }
            Ok(count)
        }
    }

    impl Write for TestStream {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            self.writes
                .lock()
                .expect("writes lock must work")
                .extend_from_slice(input);
            Ok(input.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl AuditStream for TestStream {
        fn set_read_timeout(&self, _timeout: Option<Duration>) -> io::Result<()> {
            Ok(())
        }

        fn set_write_timeout(&self, _timeout: Option<Duration>) -> io::Result<()> {
            Ok(())
        }

        fn peer_addr(&self) -> io::Result<SocketAddr> {
            Ok(self.peer)
        }
    }

    #[derive(Debug)]
    struct JumpClock {
        next: std::sync::atomic::AtomicU64,
    }

    impl JumpClock {
        fn new() -> Self {
            Self {
                next: std::sync::atomic::AtomicU64::new(0),
            }
        }
    }

    impl LiveClock for JumpClock {
        fn monotonic_ns(&self) -> u64 {
            self.next.fetch_add(
                super::TOTAL_TIMEOUT_NS.saturating_add(1),
                std::sync::atomic::Ordering::SeqCst,
            )
        }

        fn utc_now(&self) -> OffsetDateTime {
            OffsetDateTime::UNIX_EPOCH
        }
    }

    type TestTransportParts = (
        IdentityTransport<StaticResolver, TestConnector>,
        Arc<Mutex<usize>>,
        Arc<Mutex<Vec<SocketAddr>>>,
        Arc<Mutex<Vec<u8>>>,
    );

    fn test_transport(
        addresses: Vec<SocketAddr>,
        response: &[u8],
        peer: SocketAddr,
    ) -> TestTransportParts {
        let resolver_calls = Arc::new(Mutex::new(0));
        let connector_calls = Arc::new(Mutex::new(Vec::new()));
        let writes = Arc::new(Mutex::new(Vec::new()));
        let resolver = StaticResolver {
            addresses,
            calls: Arc::clone(&resolver_calls),
            failure: None,
        };
        let connector = TestConnector {
            response: response.to_vec(),
            peer,
            calls: Arc::clone(&connector_calls),
            connect_failure: None,
            read_failure: None,
            writes: Arc::clone(&writes),
        };
        let clock: Arc<dyn LiveClock> = Arc::new(FixtureClock::new());
        (
            IdentityTransport::new(resolver, connector, clock, true),
            resolver_calls,
            connector_calls,
            writes,
        )
    }

    #[test]
    fn transport_uses_resolver_order_peer_match_and_exact_command() {
        let first = fixture_first_address();
        let second = fixture_second_address();
        let (mut transport, resolver_calls, connector_calls, writes) =
            test_transport(vec![first, second, first], FIXTURE_GREETING, first);
        let attempt = transport.perform_exchange(u64::MAX);
        assert!(attempt.result.is_ok());
        assert_eq!(*resolver_calls.lock().expect("resolver lock"), 1);
        assert_eq!(
            *connector_calls.lock().expect("connector lock"),
            vec![first]
        );
        assert_eq!(*writes.lock().expect("writes lock"), COMMAND);
        assert_eq!(attempt.transport.resolved_address_count, 2);
        assert_eq!(attempt.transport.alternate_address_attempts, 0);
    }

    #[test]
    fn connect_failure_never_uses_second_address() {
        let first = fixture_first_address();
        let second = fixture_second_address();
        let (mut transport, _resolver_calls, connector_calls, _writes) =
            test_transport(vec![first, second], FIXTURE_GREETING, first);
        transport.connector.connect_failure = Some(io::ErrorKind::ConnectionRefused);
        let attempt = transport.perform_exchange(u64::MAX);
        let failure = attempt
            .result
            .expect_err("connect failure must be retained");
        assert_eq!(failure.category, "connect_failure");
        assert_eq!(
            *connector_calls.lock().expect("connector lock"),
            vec![first]
        );
        assert_eq!(attempt.transport.address_attempts, 1);
        assert_eq!(attempt.transport.connections_opened, 0);
    }

    #[test]
    fn dns_peer_read_and_greeting_failures_are_typed_without_identity_text() {
        let first = fixture_first_address();
        let (mut dns_transport, _, _, _) = test_transport(vec![first], FIXTURE_GREETING, first);
        dns_transport.resolver.failure = Some(io::ErrorKind::TimedOut);
        let dns = dns_transport.perform_exchange(u64::MAX);
        assert_eq!(
            dns.result.expect_err("DNS failure expected").category,
            "dns_failure"
        );

        let (mut peer_transport, _, _, writes) =
            test_transport(vec![first], FIXTURE_GREETING, fixture_second_address());
        let peer = peer_transport.perform_exchange(u64::MAX);
        assert_eq!(
            peer.result.expect_err("peer failure expected").category,
            "peer_address_mismatch"
        );
        assert!(writes.lock().expect("writes lock").is_empty());

        let (mut read_transport, _, _, _) = test_transport(vec![first], FIXTURE_GREETING, first);
        read_transport.connector.read_failure = Some(io::ErrorKind::TimedOut);
        let read = read_transport.perform_exchange(u64::MAX);
        assert_eq!(
            read.result.expect_err("read failure expected").category,
            "greeting_read_failure"
        );
        assert_eq!(read.transport.response_bytes_received, 0);

        let malformed = b"SeedLink v3.1\nsecret partial text\n";
        let (mut malformed_transport, _, _, _) = test_transport(vec![first], malformed, first);
        let malformed = malformed_transport.perform_exchange(u64::MAX);
        let failure = malformed
            .result
            .expect_err("malformed response must be rejected");
        assert_eq!(failure.category, "bare_line_feed");
        assert!(!failure.detail.contains("secret"));
    }

    #[test]
    fn oversized_and_incomplete_lines_fail_without_unbounded_reads() {
        let first = fixture_first_address();
        let oversized = vec![b'A'; MAX_RESPONSE_LINE_BYTES + 5];
        let (mut oversized_transport, _, _, _) = test_transport(vec![first], &oversized, first);
        let oversized = oversized_transport.perform_exchange(u64::MAX);
        assert_eq!(
            oversized
                .result
                .expect_err("oversized line must fail")
                .category,
            "response_line_bound"
        );
        assert_eq!(
            oversized.transport.response_bytes_received,
            MAX_RESPONSE_LINE_BYTES as u64
        );

        let (mut incomplete_transport, _, _, _) =
            test_transport(vec![first], b"SeedLink v3.1\r\npartial", first);
        let incomplete = incomplete_transport.perform_exchange(u64::MAX);
        assert_eq!(
            incomplete
                .result
                .expect_err("incomplete line must fail")
                .category,
            "incomplete_greeting"
        );
        assert_eq!(incomplete.transport.response_lines_completed, 1);
    }

    #[test]
    fn failed_exchange_is_written_as_strict_failure_evidence() {
        let root = workspace();
        let output = root.path().join("target/failure");
        let first = fixture_first_address();
        let (mut transport, _, _, _) = test_transport(vec![first], b"bad\n", first);
        transport.network_access = false;
        let clock: Arc<dyn LiveClock> = Arc::new(FixtureClock::new());
        transport.clock = Arc::clone(&clock);
        let result = execute_and_write(
            &output,
            ExecutionContext::fixture(),
            clock.as_ref(),
            &mut transport,
        );
        assert!(result.is_err(), "expected failure, received {result:?}");
        let names = fs::read_dir(&output)
            .expect("failure output directory must exist")
            .map(|entry| {
                entry
                    .expect("failure output entry must be readable")
                    .file_name()
            })
            .collect::<Vec<_>>();
        assert_eq!(names, [OsString::from(ATTEMPT_FILE_NAME)], "{result:?}");
        let observation = read_temporary_output(&output).expect("failure evidence must read back");
        assert_eq!(observation.executor_verdict, "fail");
        assert!(observation.identity.is_none());
        assert!(!observation.retention.partial_response_text_retained);
        assert_eq!(
            observation.failure.expect("failure must exist").category,
            "bare_line_feed"
        );
    }

    #[test]
    fn expired_total_deadline_writes_failure_without_resolver_construction() {
        let root = workspace();
        let output = root.path().join("target/deadline-failure");
        let first = fixture_first_address();
        let (mut transport, resolver_calls, _, _) =
            test_transport(vec![first], FIXTURE_GREETING, first);
        transport.network_access = false;
        let clock: Arc<dyn LiveClock> = Arc::new(JumpClock::new());
        transport.clock = Arc::clone(&clock);
        let result = execute_and_write(
            &output,
            ExecutionContext::fixture(),
            clock.as_ref(),
            &mut transport,
        );
        assert!(result.is_err(), "expected timeout, received {result:?}");
        assert_eq!(*resolver_calls.lock().expect("resolver lock"), 0);
        let observation = read_temporary_output(&output).expect("timeout evidence must read back");
        assert_eq!(observation.transport.dns_queries, 0);
        assert_eq!(
            observation
                .failure
                .expect("timeout must be recorded")
                .category,
            "total_timeout"
        );
    }

    #[test]
    fn synthetic_live_registration_matches_the_compiled_contract() {
        assert_eq!(
            super::LIVE_REGISTRATION_SHA256,
            "e033489dcf8b7352935dff18c83fdf4fca94ca35ed451ca652ade67fcf181bd7"
        );
        let registration = synthetic_live_registration();
        validate_live_registration_contract(&registration)
            .expect("synthetic identity registration must match the compiled contract");
        let registration = validated_registration_from_contract(registration)
            .expect("synthetic identity registration interval must validate");
        assert_eq!(registration.temporary_directory, LIVE_TEMPORARY_DIRECTORY);
    }

    #[test]
    fn synthetic_registration_and_checkpoint_mutation_are_rejected() {
        let mut registration = synthetic_live_registration();
        registration.request.connections = 2;
        assert!(validate_live_registration_contract(&registration).is_err());

        let root = workspace();
        let relative = std::path::Path::new("synthetic/evidence.txt");
        let path = root.path().join(relative);
        fs::create_dir_all(path.parent().expect("evidence path has a parent"))
            .expect("evidence parent must be created");
        let evidence = b"project-authored synthetic identity evidence";
        fs::write(&path, evidence).expect("synthetic evidence must be written");
        let expected_bytes = u64::try_from(evidence.len()).expect("evidence length fits u64");
        let expected_sha256 = super::sha256_hex(evidence);
        validate_implementation_evidence_file(
            root.path(),
            relative,
            expected_bytes,
            &expected_sha256,
        )
        .expect("unchanged synthetic evidence must validate");
        fs::write(&path, b"changed").expect("synthetic evidence mutation must be written");
        assert!(
            validate_implementation_evidence_file(
                root.path(),
                relative,
                expected_bytes,
                &expected_sha256,
            )
            .is_err()
        );
    }

    #[test]
    fn registered_output_policy_rejects_an_unregistered_output() {
        let root = workspace();
        let output = root.path().join("target/unregistered");
        let registration = synthetic_live_registration();
        validate_live_registration_contract(&registration)
            .expect("synthetic identity registration contract must validate");
        let registration = validated_registration_from_contract(registration)
            .expect("synthetic identity registration interval must validate");
        let error = validate_registered_temporary_output(root.path(), &output, &registration)
            .expect_err("unregistered output must be rejected");
        assert_eq!(
            error.to_string(),
            "temporary output differs from the exact identity registration"
        );
        assert!(!output.exists());
    }

    #[test]
    fn dirty_worktree_probe_rejects_untracked_state() {
        let repository = tempdir().expect("temporary repository must be created");
        let initialized = Command::new("git")
            .arg("init")
            .current_dir(repository.path())
            .status()
            .expect("git init must start");
        assert!(initialized.success());
        assert!(worktree_is_clean(repository.path()).expect("empty repository must inspect"));
        fs::write(repository.path().join("untracked.txt"), b"untracked")
            .expect("untracked marker must be written");
        assert!(!worktree_is_clean(repository.path()).expect("dirty repository must inspect"));
    }

    #[test]
    fn registration_window_is_strict() {
        let registration = ValidatedRegistration {
            registered_at: OffsetDateTime::UNIX_EPOCH,
            expires_at: OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(60),
            temporary_directory: "target/example".to_owned(),
        };
        assert!(
            super::ensure_registration_active(&registration, OffsetDateTime::UNIX_EPOCH).is_ok()
        );
        assert!(
            super::ensure_registration_active(
                &registration,
                OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(61),
            )
            .is_err()
        );
    }
}
