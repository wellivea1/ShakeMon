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
    parser::{
        MAX_GREETING_BYTES, MAX_RESPONSE_LINE_BYTES, RINGSERVER_V2020_INFO_DATA_OFFSET,
        RINGSERVER_V2020_INFO_MAX_EXTRACTED_BYTES, RINGSERVER_V2020_INFO_MAX_FRAGMENT_BYTES,
        SEEDLINK3_INFO_FRAME_BYTES, SEEDLINK3_INFO_MAX_FRAMES, SEEDLINK3_INFO_MAX_WIRE_BYTES,
        SEEDLINK3_INFO_RECORD_BYTES, SeedLink3InfoMarker, extract_ringserver_v2020_info_response,
        parse_seedlink_greeting, parse_seedlink3_info_frame,
    },
    streams_xml::{
        RINGSERVER_V2020_STREAMS_MAX_STATIONS, RINGSERVER_V2020_STREAMS_MAX_STREAMS,
        parse_ringserver_v2020_streams_xml,
    },
};
use crate::TaskError;

const TEMPORARY_SCHEMA_VERSION: &str = "eew.france-seedlink-streams-info-attempt/1";
const PROMOTED_SCHEMA_VERSION: &str = "eew.france-seedlink-streams-info-observation/1";
const PROTOCOL_VERSION: &str = "eew.france-seedlink-streams-info-protocol/1";
const PARSER_PROFILE: &str = "ringserver-v2020.075-seedlink3-streams-strict/1";
const LIVE_REGISTRATION_SCHEMA_VERSION: &str = "eew.france-seedlink-streams-info-registration/1";
const LIVE_REGISTRATION_ID: &str = "iteration-0-france-seedlink-streams-info-2026-08-13-v1";
const LIVE_REGISTRATION_PATH: &str =
    "internal/audits/2026-08-13-france-seedlink-streams-info-registration-v1.json";
const LIVE_REGISTRATION_SHA256: &str =
    "0fc430e01965a582b7ac5bb8317025d83329dfda2885553be563ebbfae7b9626";
const LIVE_TEMPORARY_DIRECTORY: &str = "target/france-seedlink-streams-info-v1";
const IMPLEMENTATION_CHECKPOINT_COMMIT: &str = "c6340df67e0e92ac969430edba3e0c570e901e1f";
const EVIDENCE_CHECKPOINT_COMMIT: &str = "b5ec900fa9ce40ab3a00b2d9bd253c2babd07758";
const IMPLEMENTATION_MACHINE_EVIDENCE_PATH: &str =
    "internal/evidence/reports/2026-08-13-france-seedlink-streams-info-implementation.json";
const IMPLEMENTATION_MACHINE_EVIDENCE_BYTES: u64 = 18_336;
const IMPLEMENTATION_MACHINE_EVIDENCE_SHA256: &str =
    "a47a2b92ba6238987d15ad23b22ce3f79344cd4b9220be8a68a15e88a47c4eee";
const IMPLEMENTATION_HUMAN_EVIDENCE_PATH: &str =
    "internal/evidence/reports/2026-08-13-france-seedlink-streams-info-implementation.md";
const IMPLEMENTATION_HUMAN_EVIDENCE_BYTES: u64 = 8_159;
const IMPLEMENTATION_HUMAN_EVIDENCE_SHA256: &str =
    "7b0eeb70bec820ea9c72a53f160717a6e0609e6fd22f729478217c29af88715b";
const IMPLEMENTATION_NEXTEST_TESTS: u16 = 219;

const DECISION_COMMIT: &str = "83254bbcc5a9492538ac9c12ada23b32dd9f76dc";
const DECISION_PATH: &str =
    "internal/decisions/0023-france-seedlink-streams-info-compatibility-preflight.md";
const DECISION_BYTES: u64 = 16_971;
const DECISION_SHA256: &str = "f78d1ddebe543c9771881334a08e6b5aa721079f2383537523810fb08927b933";
const SOURCE_REVIEW_MACHINE_PATH: &str =
    "internal/evidence/reports/2026-08-13-france-seedlink-streams-info-source-review.json";
const SOURCE_REVIEW_MACHINE_BYTES: u64 = 13_452;
const SOURCE_REVIEW_MACHINE_SHA256: &str =
    "95cfcb4cb83582297faeacd900a80bc99e583a00b529b2bc8b10df92395db63b";
const SOURCE_REVIEW_HUMAN_PATH: &str =
    "internal/evidence/reports/2026-08-13-france-seedlink-streams-info-source-review.md";
const SOURCE_REVIEW_HUMAN_BYTES: u64 = 7_058;
const SOURCE_REVIEW_HUMAN_SHA256: &str =
    "ca74ebff23571b7209d39f86a6a270557fa57ff00b280f154006d0bad15ccf19";
const PREDECESSOR_RESULT_COMMIT: &str = "f0f1dd0c3e3cfab5a482ef0f5503496d0659c87a";
const PREDECESSOR_RESULT_SHA256: &str =
    "8ad524a3cbbbb7891ef8ef3fcf3b34c9aefdd8cd1c3566af00feb7670e4c0427";
const OUTER_PARSER_COMMIT: &str = "0c08b1c1884a524df2721bcaf3238195452ec6a2";
const INNER_PARSER_COMMIT: &str = "23fdbc63dc607ee4e048fefccf09ff7eaa75c4cd";
const XML_PARSER_COMMIT: &str = "6974633c81f896ae1e14255981cd01837ead382f";

const SOURCE_ID: &str = "fr_realtime_seedlink_streams_info_compatibility";
const HOST: &str = "rtserve.resif.fr";
const PORT: u16 = 18_000;
const HELLO_COMMAND: &[u8] = b"HELLO\r";
const INFO_COMMAND: &[u8] = b"INFO STREAMS\r";
const LIVE_GREETING_BYTES: usize = 171;
const LIVE_GREETING_SHA256: &str =
    "db7090c1c60e527183c7fa06ef21954596b61c46b7a56a7157c8232d5ad7bf53";
const ATTEMPT_FILE_NAME: &str = "attempt.json";
const PARTIAL_ATTEMPT_FILE_NAME: &str = "attempt.json.partial";
const MAXIMUM_TEMPORARY_JSON_BYTES: usize = 131_072;
const MAXIMUM_PROMOTED_JSON_BYTES: usize = 262_144;
const MAXIMUM_RESOLVED_ADDRESSES: usize = 64;
const OPERATION_TIMEOUT_NS: u64 = 10_000_000_000;
const TOTAL_TIMEOUT_NS: u64 = 30_000_000_000;
const FIXTURE_GREETING: &[u8] =
    b"SeedLink v3.1 (project-authored INFO fixture)\r\nEEW deterministic STREAMS fixture\r\n";
const FIXTURE_XML: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"utf-8\"?>",
    "<seedlink software=\"SeedLink v3.1 (2020.075 RingServer) :: SLPROTO:3.1 CAP EXTREPLY NSWILDCARD BATCH WS:13\" organization=\"Project Fixture\" started=\"2024-02-29 12:34:56\">",
    "<station name=\"AAA\" network=\"ZZ\" description=\"ZZ Station\" begin_seq=\"000001\" end_seq=\"000002\" stream_check=\"enabled\">",
    "<stream location=\"\" seedname=\"BHZ\" type=\"D\" begin_time=\"2024-02-29 12:00:00\" end_time=\"2024-02-29 13:00:00\"/>",
    "<stream location=\"00\" seedname=\"BHN\" type=\"D\" begin_time=\"2024-02-29 12:00:00\" end_time=\"2024-02-29 13:00:00\"/>",
    "</station></seedlink>"
);

pub(crate) fn run_fixture(
    root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let arguments = parse_fixture_arguments(root, arguments)?;
    validate_temporary_output_path(root, &arguments.temporary_output)?;
    validate_fixture_result_path(root, &arguments.result_output)?;
    if arguments
        .result_output
        .starts_with(&arguments.temporary_output)
    {
        return Err(TaskError::Audit(
            "fixture result output must be outside the temporary attempt directory".to_owned(),
        ));
    }

    let response = build_fixture_info_response(FIXTURE_XML.as_bytes())?;
    let clock: Arc<dyn LiveClock> = Arc::new(FixtureClock::new());
    let probe = FixtureProbe::default();
    let resolver = FixtureResolver::new(probe.clone());
    let connector = FixtureConnector::new(FIXTURE_GREETING, &response, probe.clone());
    let context = ExecutionContext::fixture();
    let mut transport = StreamsInfoTransport::new(
        resolver,
        connector,
        Arc::clone(&clock),
        false,
        context.expected_greeting_sha256.clone(),
        SEEDLINK3_INFO_MAX_WIRE_BYTES,
    );
    let mut store = FileAttemptStore;
    execute_and_write(
        &arguments.temporary_output,
        &context,
        clock.as_ref(),
        &mut transport,
        &mut store,
    )?;
    probe.validate()?;
    promote_temporary_output(
        &arguments.temporary_output,
        &arguments.result_output,
        clock.as_ref(),
    )
}

pub(crate) fn run_live(
    root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let arguments = parse_live_arguments(root, arguments)?;
    if LIVE_REGISTRATION_SHA256.is_empty()
        || IMPLEMENTATION_CHECKPOINT_COMMIT.is_empty()
        || EVIDENCE_CHECKPOINT_COMMIT.is_empty()
        || IMPLEMENTATION_MACHINE_EVIDENCE_SHA256.is_empty()
        || IMPLEMENTATION_HUMAN_EVIDENCE_SHA256.is_empty()
    {
        return Err(TaskError::Audit(
            "France SeedLink STREAMS INFO v1 has no compiled live registration and implementation evidence; no output, resolver, or socket was constructed"
                .to_owned(),
        ));
    }
    let registration = load_live_registration(root, &arguments.registration)?;
    if arguments.temporary_output != root.join(&registration.temporary_directory) {
        return Err(TaskError::Audit(
            "temporary output differs from the exact STREAMS INFO registration".to_owned(),
        ));
    }
    validate_temporary_output_path(root, &arguments.temporary_output)?;
    ensure_registration_active(&registration, OffsetDateTime::now_utc())?;
    if !worktree_is_clean(root)? {
        return Err(TaskError::Audit(
            "France SeedLink STREAMS INFO v1 requires a clean committed worktree before output or resolver construction"
                .to_owned(),
        ));
    }

    let context = ExecutionContext::live();
    let clock: Arc<dyn LiveClock> = Arc::new(SystemLiveClock::new());
    let mut transport = StreamsInfoTransport::new(
        SystemResolver,
        SystemConnector,
        Arc::clone(&clock),
        true,
        context.expected_greeting_sha256.clone(),
        SEEDLINK3_INFO_MAX_WIRE_BYTES,
    );
    let mut store = FileAttemptStore;
    execute_and_write(
        &arguments.temporary_output,
        &context,
        clock.as_ref(),
        &mut transport,
        &mut store,
    )
}

#[derive(Debug)]
struct FixtureArguments {
    temporary_output: PathBuf,
    result_output: PathBuf,
}

#[derive(Debug)]
struct LiveArguments {
    registration: PathBuf,
    temporary_output: PathBuf,
}

fn parse_fixture_arguments(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<FixtureArguments, TaskError> {
    if arguments.next().as_deref() != Some(OsStr::new("--temporary-output")) {
        return Err(TaskError::Usage);
    }
    let temporary_output = arguments.next().ok_or(TaskError::Usage)?;
    if arguments.next().as_deref() != Some(OsStr::new("--result-output")) {
        return Err(TaskError::Usage);
    }
    let result_output = arguments.next().ok_or(TaskError::Usage)?;
    if arguments.next().is_some() {
        return Err(TaskError::Usage);
    }
    Ok(FixtureArguments {
        temporary_output: resolve_workspace_path(root, Path::new(&temporary_output))?,
        result_output: resolve_workspace_path(root, Path::new(&result_output))?,
    })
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
    validate_new_target_descendant(root, output, "temporary STREAMS INFO output")?;
    if output.extension().is_some() {
        return Err(TaskError::Audit(
            "temporary STREAMS INFO output must be a directory path without an extension"
                .to_owned(),
        ));
    }
    Ok(())
}

fn validate_fixture_result_path(root: &Path, output: &Path) -> Result<(), TaskError> {
    validate_new_target_descendant(root, output, "STREAMS INFO fixture result")?;
    if output.extension() != Some(OsStr::new("json")) {
        return Err(TaskError::Audit(
            "STREAMS INFO fixture result must have a .json extension".to_owned(),
        ));
    }
    let partial = partial_result_path(output)?;
    if partial.exists() {
        return Err(TaskError::Audit(format!(
            "refusing to replace incomplete STREAMS INFO result `{}`",
            partial.display()
        )));
    }
    Ok(())
}

fn validate_new_target_descendant(
    root: &Path,
    output: &Path,
    label: &str,
) -> Result<(), TaskError> {
    let target = root.join("target");
    let relative = output
        .strip_prefix(&target)
        .map_err(|_| TaskError::Audit(format!("{label} must be inside target")))?;
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(TaskError::Audit(format!(
            "{label} must be a normalized target descendant"
        )));
    }
    if output.exists() {
        return Err(TaskError::Audit(format!(
            "refusing to replace existing {label} `{}`",
            output.display()
        )));
    }
    let parent = output
        .parent()
        .ok_or_else(|| TaskError::Audit(format!("{label} must have a parent")))?;
    let metadata = fs::symlink_metadata(parent)
        .map_err(|source| TaskError::Io("inspect STREAMS INFO output parent", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(format!(
            "{label} parent must be a non-symlink directory"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExecutionContext {
    mode: &'static str,
    registration_id: Option<&'static str>,
    registration_sha256: Option<&'static str>,
    expected_greeting_sha256: String,
    expected_greeting_bytes: usize,
    authority_consumed: bool,
}

impl ExecutionContext {
    fn fixture() -> Self {
        Self {
            mode: "synthetic_fixture",
            registration_id: None,
            registration_sha256: None,
            expected_greeting_sha256: sha256_hex(FIXTURE_GREETING),
            expected_greeting_bytes: FIXTURE_GREETING.len(),
            authority_consumed: false,
        }
    }

    fn live() -> Self {
        Self {
            mode: "live_provider_metadata_compatibility",
            registration_id: Some(LIVE_REGISTRATION_ID),
            registration_sha256: Some(LIVE_REGISTRATION_SHA256),
            expected_greeting_sha256: LIVE_GREETING_SHA256.to_owned(),
            expected_greeting_bytes: LIVE_GREETING_BYTES,
            authority_consumed: true,
        }
    }
}

trait StreamsInfoExchange {
    fn exchange(&mut self, deadline_monotonic_ns: u64) -> ExchangeAttempt;
}

struct StreamsInfoTransport<R, C> {
    resolver: R,
    connector: C,
    clock: Arc<dyn LiveClock>,
    network_access: bool,
    expected_greeting_sha256: String,
    response_allocation_limit: usize,
}

impl<R, C> StreamsInfoTransport<R, C>
where
    R: Resolver,
    C: Connector,
{
    fn new(
        resolver: R,
        connector: C,
        clock: Arc<dyn LiveClock>,
        network_access: bool,
        expected_greeting_sha256: String,
        response_allocation_limit: usize,
    ) -> Self {
        Self {
            resolver,
            connector,
            clock,
            network_access,
            expected_greeting_sha256,
            response_allocation_limit,
        }
    }

    fn perform_exchange(&mut self, deadline: u64) -> ExchangeAttempt {
        let mut evidence = TransportRecord::initial(self.network_access);
        let dns_started = self.clock.monotonic_ns();
        let dns_timeout = match remaining_timeout(dns_started, deadline) {
            Ok(timeout) => timeout,
            Err(failure) => return ExchangeAttempt::failed(evidence, failure),
        };
        evidence.dns_queries = 1;
        let addresses = self.resolver.resolve(HOST, PORT, dns_timeout);
        let dns_completed = self.clock.monotonic_ns();
        if let Err(failure) =
            record_phase(&mut evidence.phases.dns, dns_started, dns_completed, "dns")
        {
            return ExchangeAttempt::failed(evidence, failure);
        }
        let addresses = match addresses {
            Ok(addresses) => addresses,
            Err(source) => {
                return ExchangeAttempt::failed(
                    evidence,
                    io_failure("dns", "dns_failure", &source),
                );
            }
        };
        let addresses = match deduplicate_addresses(addresses) {
            Ok(addresses) => addresses,
            Err(failure) => return ExchangeAttempt::failed(evidence, failure),
        };
        evidence.resolved_address_count = addresses.len();
        let Some(selected) = addresses.first().copied() else {
            return ExchangeAttempt::failed(
                evidence,
                FailureRecord::new("dns", "no_resolved_address"),
            );
        };
        evidence.selected_address_is_first = true;

        let connect_started = self.clock.monotonic_ns();
        let connect_timeout = match remaining_timeout(connect_started, deadline) {
            Ok(timeout) => timeout,
            Err(failure) => return ExchangeAttempt::failed(evidence, failure),
        };
        evidence.address_attempts = 1;
        let stream = self.connector.connect(selected, connect_timeout);
        let connect_completed = self.clock.monotonic_ns();
        if let Err(failure) = record_phase(
            &mut evidence.phases.tcp_connect,
            connect_started,
            connect_completed,
            "tcp_connect",
        ) {
            return ExchangeAttempt::failed(evidence, failure);
        }
        let mut stream = match stream {
            Ok(stream) => {
                evidence.connections_opened = 1;
                stream
            }
            Err(source) => {
                return ExchangeAttempt::failed(
                    evidence,
                    io_failure("tcp_connect", "connect_failure", &source),
                );
            }
        };

        let peer_started = self.clock.monotonic_ns();
        let peer = stream.peer_addr();
        let peer_completed = self.clock.monotonic_ns();
        if let Err(failure) = record_phase(
            &mut evidence.phases.peer_validation,
            peer_started,
            peer_completed,
            "peer_validation",
        ) {
            return ExchangeAttempt::failed(evidence, failure);
        }
        let peer = match peer {
            Ok(peer) => peer,
            Err(source) => {
                return ExchangeAttempt::failed(
                    evidence,
                    io_failure("peer_validation", "peer_address_failure", &source),
                );
            }
        };
        if peer != selected {
            return ExchangeAttempt::failed(
                evidence,
                FailureRecord::new("peer_validation", "peer_address_mismatch"),
            );
        }
        evidence.connected_peer_matches_selected = true;

        let hello_started = self.clock.monotonic_ns();
        evidence.hello_write_attempts = 1;
        let hello_result = write_command(
            &mut stream,
            self.clock.as_ref(),
            deadline,
            HELLO_COMMAND,
            "hello_write",
            &mut evidence.hello_bytes_written,
        );
        let hello_completed = self.clock.monotonic_ns();
        if let Err(failure) = record_phase(
            &mut evidence.phases.hello_write,
            hello_started,
            hello_completed,
            "hello_write",
        ) {
            return ExchangeAttempt::failed(evidence, failure);
        }
        if let Err(failure) = hello_result {
            return ExchangeAttempt::failed(evidence, failure);
        }
        evidence.hello_fully_written = true;

        evidence.greeting_line_read_attempts = 1;
        let line_one_started = self.clock.monotonic_ns();
        let line_one = read_bounded_line(
            &mut stream,
            self.clock.as_ref(),
            deadline,
            1,
            &mut evidence.greeting_bytes_received,
        );
        let line_one_completed = self.clock.monotonic_ns();
        if let Err(failure) = record_phase(
            &mut evidence.phases.greeting_line_one,
            line_one_started,
            line_one_completed,
            "greeting_line_one",
        ) {
            return ExchangeAttempt::failed(evidence, failure);
        }
        let line_one = match line_one {
            Ok(line) => {
                evidence.greeting_lines_completed = 1;
                line
            }
            Err(failure) => return ExchangeAttempt::failed(evidence, failure),
        };

        evidence.greeting_line_read_attempts = 2;
        let line_two_started = self.clock.monotonic_ns();
        let line_two = read_bounded_line(
            &mut stream,
            self.clock.as_ref(),
            deadline,
            2,
            &mut evidence.greeting_bytes_received,
        );
        let line_two_completed = self.clock.monotonic_ns();
        if let Err(failure) = record_phase(
            &mut evidence.phases.greeting_line_two,
            line_two_started,
            line_two_completed,
            "greeting_line_two",
        ) {
            return ExchangeAttempt::failed(evidence, failure);
        }
        let line_two = match line_two {
            Ok(line) => {
                evidence.greeting_lines_completed = 2;
                line
            }
            Err(failure) => return ExchangeAttempt::failed(evidence, failure),
        };

        let greeting_started = self.clock.monotonic_ns();
        let greeting_result =
            validate_greeting(&line_one, &line_two, &self.expected_greeting_sha256);
        let greeting_completed = self.clock.monotonic_ns();
        if let Err(failure) = record_phase(
            &mut evidence.phases.greeting_validation,
            greeting_started,
            greeting_completed,
            "greeting_validation",
        ) {
            return ExchangeAttempt::failed(evidence, failure);
        }
        let greeting = match greeting_result {
            Ok(greeting) => greeting,
            Err(failure) => return ExchangeAttempt::failed(evidence, failure),
        };
        evidence.exact_greeting_match = true;
        drop(line_one);
        drop(line_two);

        let info_write_started = self.clock.monotonic_ns();
        evidence.info_write_attempts = 1;
        let info_write_result = write_command(
            &mut stream,
            self.clock.as_ref(),
            deadline,
            INFO_COMMAND,
            "info_write",
            &mut evidence.info_bytes_written,
        );
        let info_write_completed = self.clock.monotonic_ns();
        if let Err(failure) = record_phase(
            &mut evidence.phases.info_write,
            info_write_started,
            info_write_completed,
            "info_write",
        ) {
            return ExchangeAttempt::failed(evidence, failure);
        }
        if let Err(failure) = info_write_result {
            return ExchangeAttempt::failed(evidence, failure);
        }
        evidence.info_fully_written = true;

        let response_started = self.clock.monotonic_ns();
        let response = read_info_response(
            &mut stream,
            self.clock.as_ref(),
            deadline,
            self.response_allocation_limit,
            &mut evidence,
        );
        let response_completed = self.clock.monotonic_ns();
        if let Err(failure) = record_phase(
            &mut evidence.phases.info_response_read,
            response_started,
            response_completed,
            "info_response_read",
        ) {
            return ExchangeAttempt::failed(evidence, failure);
        }
        let response = match response {
            Ok(response) => response,
            Err(failure) => return ExchangeAttempt::failed(evidence, failure),
        };

        let parse_started = self.clock.monotonic_ns();
        let parsed = parse_response_summary(&response, &greeting);
        let parse_completed = self.clock.monotonic_ns();
        if let Err(failure) = record_phase(
            &mut evidence.phases.response_parse,
            parse_started,
            parse_completed,
            "response_parse",
        ) {
            return ExchangeAttempt::failed(evidence, failure);
        }
        match parsed {
            Ok(summary) => ExchangeAttempt {
                transport: evidence,
                result: Ok(summary),
            },
            Err(failure) => ExchangeAttempt::failed(evidence, failure),
        }
    }
}

impl<R, C> StreamsInfoExchange for StreamsInfoTransport<R, C>
where
    R: Resolver,
    C: Connector,
{
    fn exchange(&mut self, deadline_monotonic_ns: u64) -> ExchangeAttempt {
        self.perform_exchange(deadline_monotonic_ns)
    }
}

fn remaining_timeout(now: u64, deadline: u64) -> Result<Duration, FailureRecord> {
    let remaining = deadline
        .checked_sub(now)
        .filter(|value| *value > 0)
        .ok_or_else(|| FailureRecord::new("deadline", "total_timeout"))?;
    Ok(Duration::from_nanos(remaining.min(OPERATION_TIMEOUT_NS)))
}

fn record_phase(
    target: &mut Option<PhaseTiming>,
    started: u64,
    completed: u64,
    stage: &'static str,
) -> Result<(), FailureRecord> {
    let duration = completed
        .checked_sub(started)
        .ok_or_else(|| FailureRecord::new(stage, "monotonic_clock_regression"))?;
    *target = Some(PhaseTiming {
        started_monotonic_ns: started,
        completed_monotonic_ns: completed,
        duration_monotonic_ns: duration,
    });
    Ok(())
}

fn deduplicate_addresses(addresses: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, FailureRecord> {
    if addresses.len() > MAXIMUM_RESOLVED_ADDRESSES {
        return Err(FailureRecord::new("dns", "resolved_address_bound"));
    }
    let mut unique = Vec::with_capacity(addresses.len());
    for address in addresses {
        if !unique.contains(&address) {
            unique.push(address);
        }
    }
    Ok(unique)
}

fn write_command(
    stream: &mut impl AuditStream,
    clock: &dyn LiveClock,
    deadline: u64,
    command: &[u8],
    stage: &'static str,
    bytes_written: &mut usize,
) -> Result<(), FailureRecord> {
    while *bytes_written < command.len() {
        let timeout = remaining_timeout(clock.monotonic_ns(), deadline)?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|source| io_failure(stage, "write_timeout_configuration", &source))?;
        let written = stream
            .write(&command[*bytes_written..])
            .map_err(|source| io_failure(stage, "command_write_failure", &source))?;
        if written == 0 {
            return Err(FailureRecord::new(stage, "write_zero"));
        }
        *bytes_written = bytes_written
            .checked_add(written)
            .ok_or_else(|| FailureRecord::new(stage, "command_count_overflow"))?;
        if *bytes_written > command.len() {
            return Err(FailureRecord::new(stage, "command_write_overflow"));
        }
    }
    let timeout = remaining_timeout(clock.monotonic_ns(), deadline)?;
    stream
        .set_write_timeout(Some(timeout))
        .and_then(|()| stream.flush())
        .map_err(|source| io_failure(stage, "command_flush_failure", &source))
}

fn read_bounded_line(
    stream: &mut impl AuditStream,
    clock: &dyn LiveClock,
    deadline: u64,
    line_number: u8,
    response_bytes_received: &mut usize,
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
                if line_number == 1 {
                    "incomplete_greeting_line_one"
                } else {
                    "incomplete_greeting_line_two"
                },
            ));
        }
        *response_bytes_received = response_bytes_received
            .checked_add(1)
            .ok_or_else(|| FailureRecord::new("greeting_read", "response_count_overflow"))?;
        line.push(byte[0]);
        if byte[0] == b'\n' {
            if line.ends_with(b"\r\n") {
                return Ok(line);
            }
            return Err(FailureRecord::new("greeting_read", "bare_line_feed"));
        }
        if byte[0] != b'\r' && !(byte[0].is_ascii_graphic() || byte[0] == b' ') {
            return Err(FailureRecord::new(
                "greeting_read",
                "non_printable_greeting",
            ));
        }
        if line.len() >= 2 && line[line.len() - 2] == b'\r' {
            return Err(FailureRecord::new(
                "greeting_read",
                "invalid_carriage_return",
            ));
        }
    }
    Err(FailureRecord::new("greeting_read", "response_line_bound"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GreetingSummary {
    response_bytes: usize,
    response_sha256: String,
}

fn validate_greeting(
    line_one: &[u8],
    line_two: &[u8],
    expected_sha256: &str,
) -> Result<GreetingSummary, FailureRecord> {
    let length = line_one
        .len()
        .checked_add(line_two.len())
        .ok_or_else(|| FailureRecord::new("greeting_validation", "greeting_count_overflow"))?;
    if length == 0 || length > MAX_GREETING_BYTES {
        return Err(FailureRecord::new("greeting_validation", "greeting_length"));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| FailureRecord::new("greeting_validation", "allocation_failure"))?;
    bytes.extend_from_slice(line_one);
    bytes.extend_from_slice(line_two);
    if parse_seedlink_greeting(&bytes).is_err() {
        return Err(FailureRecord::new(
            "greeting_validation",
            "invalid_greeting",
        ));
    }
    let response_sha256 = sha256_hex(&bytes);
    if response_sha256 != expected_sha256 {
        return Err(FailureRecord::new(
            "greeting_validation",
            "greeting_identity_mismatch",
        ));
    }
    Ok(GreetingSummary {
        response_bytes: length,
        response_sha256,
    })
}

fn read_info_response(
    stream: &mut impl AuditStream,
    clock: &dyn LiveClock,
    deadline: u64,
    allocation_limit: usize,
    evidence: &mut TransportRecord,
) -> Result<Vec<u8>, FailureRecord> {
    let mut response = Vec::new();
    loop {
        if evidence.info_frames_completed >= SEEDLINK3_INFO_MAX_FRAMES {
            return Err(FailureRecord::new("info_read", "frame_bound"));
        }
        let next_length = response
            .len()
            .checked_add(SEEDLINK3_INFO_FRAME_BYTES)
            .ok_or_else(|| FailureRecord::new("info_read", "response_count_overflow"))?;
        if next_length > SEEDLINK3_INFO_MAX_WIRE_BYTES || next_length > allocation_limit {
            return Err(FailureRecord::new("info_read", "allocation_failure"));
        }
        response
            .try_reserve_exact(SEEDLINK3_INFO_FRAME_BYTES)
            .map_err(|_| FailureRecord::new("info_read", "allocation_failure"))?;
        evidence.info_frame_read_attempts = evidence
            .info_frame_read_attempts
            .checked_add(1)
            .ok_or_else(|| FailureRecord::new("info_read", "frame_count_overflow"))?;
        let mut frame = [0_u8; SEEDLINK3_INFO_FRAME_BYTES];
        read_exact_frame(stream, clock, deadline, &mut frame, evidence)?;
        let marker = parse_seedlink3_info_frame(&frame)
            .map_err(|_| FailureRecord::new("info_read", "invalid_outer_frame"))?
            .marker;
        response.extend_from_slice(&frame);
        evidence.info_frames_completed = evidence
            .info_frames_completed
            .checked_add(1)
            .ok_or_else(|| FailureRecord::new("info_read", "frame_count_overflow"))?;
        evidence.info_wire_bytes_received = response.len();
        match marker {
            SeedLink3InfoMarker::Final => {
                evidence.final_frame_observed = true;
                return Ok(response);
            }
            SeedLink3InfoMarker::Continued => {
                if evidence.info_frames_completed == SEEDLINK3_INFO_MAX_FRAMES {
                    return Err(FailureRecord::new("info_read", "missing_final_frame"));
                }
            }
        }
    }
}

fn read_exact_frame(
    stream: &mut impl AuditStream,
    clock: &dyn LiveClock,
    deadline: u64,
    frame: &mut [u8; SEEDLINK3_INFO_FRAME_BYTES],
    evidence: &mut TransportRecord,
) -> Result<(), FailureRecord> {
    let mut filled = 0_usize;
    while filled < frame.len() {
        let timeout = remaining_timeout(clock.monotonic_ns(), deadline)?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|source| io_failure("info_read", "read_timeout_configuration", &source))?;
        evidence.info_read_calls = evidence
            .info_read_calls
            .checked_add(1)
            .ok_or_else(|| FailureRecord::new("info_read", "read_count_overflow"))?;
        let read = stream
            .read(&mut frame[filled..])
            .map_err(|source| io_failure("info_read", "info_read_failure", &source))?;
        if read == 0 {
            return Err(FailureRecord::new("info_read", "incomplete_info_frame"));
        }
        evidence.info_wire_bytes_received = evidence
            .info_wire_bytes_received
            .checked_add(read)
            .ok_or_else(|| FailureRecord::new("info_read", "response_count_overflow"))?;
        filled = filled
            .checked_add(read)
            .ok_or_else(|| FailureRecord::new("info_read", "response_count_overflow"))?;
    }
    Ok(())
}

fn parse_response_summary(
    response: &[u8],
    greeting: &GreetingSummary,
) -> Result<CompatibilityRecord, FailureRecord> {
    let response_sha256 = sha256_hex(response);
    let extracted = extract_ringserver_v2020_info_response(response)
        .map_err(|_| FailureRecord::new("response_parse", "strict_transport_rejection"))?;
    let xml_bytes = extracted.bytes.len();
    let xml_sha256 = sha256_hex(&extracted.bytes);
    let streams = parse_ringserver_v2020_streams_xml(&extracted.bytes)
        .map_err(|_| FailureRecord::new("response_parse", "strict_xml_rejection"))?;
    Ok(CompatibilityRecord {
        parser_profile: PARSER_PROFILE.to_owned(),
        exact_expected_greeting_match: true,
        greeting_response_bytes: greeting.response_bytes,
        greeting_response_sha256: greeting.response_sha256.clone(),
        info_frames: extracted.records,
        info_wire_bytes: response.len(),
        info_wire_sha256: response_sha256,
        xml_bytes,
        xml_sha256,
        unqualified_station_element_count: streams.stations.len(),
        unqualified_stream_element_count: streams.stream_count,
        classification: "ringserver_streams_structure_observed_unqualified".to_owned(),
    })
}

fn io_failure(stage: &'static str, category: &'static str, source: &io::Error) -> FailureRecord {
    let normalized = match source.kind() {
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
    FailureRecord::new_with_io_kind(stage, category, normalized)
}

#[derive(Debug)]
struct ExchangeAttempt {
    transport: TransportRecord,
    result: Result<CompatibilityRecord, FailureRecord>,
}

impl ExchangeAttempt {
    fn failed(transport: TransportRecord, failure: FailureRecord) -> Self {
        Self {
            transport,
            result: Err(failure),
        }
    }
}

trait AttemptStore {
    fn reserve(&mut self, output: &Path) -> Result<(), TaskError>;
    fn finalize(
        &mut self,
        output: &Path,
        observation: &TemporaryObservation,
    ) -> Result<(), TaskError>;
}

struct FileAttemptStore;

impl AttemptStore for FileAttemptStore {
    fn reserve(&mut self, output: &Path) -> Result<(), TaskError> {
        fs::create_dir(output)
            .map_err(|source| TaskError::Io("reserve temporary STREAMS INFO directory", source))
    }

    fn finalize(
        &mut self,
        output: &Path,
        observation: &TemporaryObservation,
    ) -> Result<(), TaskError> {
        write_temporary_output(output, observation)
    }
}

fn execute_and_write(
    output: &Path,
    context: &ExecutionContext,
    clock: &dyn LiveClock,
    transport: &mut impl StreamsInfoExchange,
    store: &mut impl AttemptStore,
) -> Result<(), TaskError> {
    store.reserve(output)?;
    let started = ClockReading::read(clock)?;
    let deadline = started
        .monotonic_ns
        .checked_add(TOTAL_TIMEOUT_NS)
        .ok_or_else(|| TaskError::Audit("STREAMS INFO total deadline overflow".to_owned()))?;
    let attempt = transport.exchange(deadline);
    let completed = ClockReading::read(clock)?;
    let timing = TimingRecord::new(started, completed)?;
    let result = if timing.duration_monotonic_ns > TOTAL_TIMEOUT_NS {
        Err(FailureRecord::new("deadline", "total_timeout"))
    } else {
        attempt.result
    };
    let (compatibility, failure) = match result {
        Ok(compatibility) => (Some(compatibility), None),
        Err(failure) => (None, Some(failure)),
    };
    let verdict = if failure.is_none() { "pass" } else { "fail" };
    let execution = ExecutionCounts::from_transport(&attempt.transport);
    let observation = TemporaryObservation {
        schema_version: TEMPORARY_SCHEMA_VERSION.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        execution_mode: context.mode.to_owned(),
        evidence_class: "component_only".to_owned(),
        source_id: SOURCE_ID.to_owned(),
        lineage: LineageRecord::current(),
        authority: AuthorityRecord {
            registration_id: context.registration_id.map(str::to_owned),
            registration_sha256: context.registration_sha256.map(str::to_owned),
            maximum_attempts: u8::from(context.authority_consumed),
            authority_consumed: context.authority_consumed,
            retry_permitted: false,
        },
        request: RequestRecord::expected(context),
        timing,
        transport: attempt.transport,
        execution,
        compatibility,
        failure,
        executor_verdict: verdict.to_owned(),
        retention: RetentionRecord::for_verdict(verdict),
        qualification: Qualification::all_false(),
    };
    validate_observation(&observation)?;
    store.finalize(output, &observation)?;
    if verdict == "pass" {
        Ok(())
    } else {
        Err(TaskError::Audit(
            "SeedLink STREAMS INFO exchange failed; strict temporary failure evidence was finalized and no retry was attempted"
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
    lineage: LineageRecord,
    authority: AuthorityRecord,
    request: RequestRecord,
    timing: TimingRecord,
    transport: TransportRecord,
    execution: ExecutionCounts,
    compatibility: Option<CompatibilityRecord>,
    failure: Option<FailureRecord>,
    executor_verdict: String,
    retention: RetentionRecord,
    qualification: Qualification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LineageRecord {
    decision_commit: String,
    decision_path: String,
    decision_bytes: u64,
    decision_sha256: String,
    source_review_machine_path: String,
    source_review_machine_bytes: u64,
    source_review_machine_sha256: String,
    source_review_human_path: String,
    source_review_human_bytes: u64,
    source_review_human_sha256: String,
    outer_parser_commit: String,
    inner_parser_commit: String,
    xml_parser_commit: String,
    implementation_checkpoint_commit: Option<String>,
    evidence_checkpoint_commit: Option<String>,
    predecessor_result_commit: String,
    predecessor_result_sha256: String,
    predecessor_authority_consumed: bool,
}

impl LineageRecord {
    fn current() -> Self {
        Self {
            decision_commit: DECISION_COMMIT.to_owned(),
            decision_path: DECISION_PATH.to_owned(),
            decision_bytes: DECISION_BYTES,
            decision_sha256: DECISION_SHA256.to_owned(),
            source_review_machine_path: SOURCE_REVIEW_MACHINE_PATH.to_owned(),
            source_review_machine_bytes: SOURCE_REVIEW_MACHINE_BYTES,
            source_review_machine_sha256: SOURCE_REVIEW_MACHINE_SHA256.to_owned(),
            source_review_human_path: SOURCE_REVIEW_HUMAN_PATH.to_owned(),
            source_review_human_bytes: SOURCE_REVIEW_HUMAN_BYTES,
            source_review_human_sha256: SOURCE_REVIEW_HUMAN_SHA256.to_owned(),
            outer_parser_commit: OUTER_PARSER_COMMIT.to_owned(),
            inner_parser_commit: INNER_PARSER_COMMIT.to_owned(),
            xml_parser_commit: XML_PARSER_COMMIT.to_owned(),
            implementation_checkpoint_commit: (!IMPLEMENTATION_CHECKPOINT_COMMIT.is_empty())
                .then(|| IMPLEMENTATION_CHECKPOINT_COMMIT.to_owned()),
            evidence_checkpoint_commit: (!EVIDENCE_CHECKPOINT_COMMIT.is_empty())
                .then(|| EVIDENCE_CHECKPOINT_COMMIT.to_owned()),
            predecessor_result_commit: PREDECESSOR_RESULT_COMMIT.to_owned(),
            predecessor_result_sha256: PREDECESSOR_RESULT_SHA256.to_owned(),
            predecessor_authority_consumed: true,
        }
    }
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
    hello_command_bytes: usize,
    hello_command_sha256: String,
    expected_greeting_bytes: usize,
    expected_greeting_sha256: String,
    info_command_bytes: usize,
    info_command_sha256: String,
    maximum_response_lines: u8,
    maximum_line_bytes_including_crlf: usize,
    maximum_greeting_bytes: usize,
    maximum_resolved_addresses: usize,
    maximum_info_frames: usize,
    info_frame_bytes: usize,
    maximum_info_wire_bytes: usize,
    maximum_xml_bytes: usize,
    operation_timeout_seconds: u64,
    total_timeout_seconds: u64,
}

impl RequestRecord {
    fn expected(context: &ExecutionContext) -> Self {
        Self {
            host: HOST.to_owned(),
            port: PORT,
            transport: "plaintext_tcp_unauthenticated".to_owned(),
            server_authenticated: false,
            hello_command_bytes: HELLO_COMMAND.len(),
            hello_command_sha256: sha256_hex(HELLO_COMMAND),
            expected_greeting_bytes: context.expected_greeting_bytes,
            expected_greeting_sha256: context.expected_greeting_sha256.clone(),
            info_command_bytes: INFO_COMMAND.len(),
            info_command_sha256: sha256_hex(INFO_COMMAND),
            maximum_response_lines: 2,
            maximum_line_bytes_including_crlf: MAX_RESPONSE_LINE_BYTES,
            maximum_greeting_bytes: MAX_GREETING_BYTES,
            maximum_resolved_addresses: MAXIMUM_RESOLVED_ADDRESSES,
            maximum_info_frames: SEEDLINK3_INFO_MAX_FRAMES,
            info_frame_bytes: SEEDLINK3_INFO_FRAME_BYTES,
            maximum_info_wire_bytes: SEEDLINK3_INFO_MAX_WIRE_BYTES,
            maximum_xml_bytes: RINGSERVER_V2020_INFO_MAX_EXTRACTED_BYTES,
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
                .map_err(|source| TaskError::Audit(format!("format STREAMS INFO UTC: {source}")))?,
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
            .ok_or_else(|| TaskError::Audit("STREAMS INFO monotonic clock regressed".to_owned()))?;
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
struct ExchangePhaseTimings {
    dns: Option<PhaseTiming>,
    tcp_connect: Option<PhaseTiming>,
    peer_validation: Option<PhaseTiming>,
    hello_write: Option<PhaseTiming>,
    greeting_line_one: Option<PhaseTiming>,
    greeting_line_two: Option<PhaseTiming>,
    greeting_validation: Option<PhaseTiming>,
    info_write: Option<PhaseTiming>,
    info_response_read: Option<PhaseTiming>,
    response_parse: Option<PhaseTiming>,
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
    hello_write_attempts: u8,
    hello_bytes_written: usize,
    hello_fully_written: bool,
    greeting_line_read_attempts: u8,
    greeting_lines_completed: u8,
    greeting_bytes_received: usize,
    exact_greeting_match: bool,
    info_write_attempts: u8,
    info_bytes_written: usize,
    info_fully_written: bool,
    info_frame_read_attempts: usize,
    info_frames_completed: usize,
    info_read_calls: usize,
    info_wire_bytes_received: usize,
    final_frame_observed: bool,
    retries: u8,
    alternate_address_attempts: u8,
    fallback_used: bool,
    proxy_used: bool,
    phases: ExchangePhaseTimings,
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
            hello_write_attempts: 0,
            hello_bytes_written: 0,
            hello_fully_written: false,
            greeting_line_read_attempts: 0,
            greeting_lines_completed: 0,
            greeting_bytes_received: 0,
            exact_greeting_match: false,
            info_write_attempts: 0,
            info_bytes_written: 0,
            info_fully_written: false,
            info_frame_read_attempts: 0,
            info_frames_completed: 0,
            info_read_calls: 0,
            info_wire_bytes_received: 0,
            final_frame_observed: false,
            retries: 0,
            alternate_address_attempts: 0,
            fallback_used: false,
            proxy_used: false,
            phases: ExchangePhaseTimings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionCounts {
    hello_commands_completed: u8,
    info_streams_commands_completed: u8,
    capabilities_commands: u8,
    slproto_commands: u8,
    useragent_commands: u8,
    station_commands: u8,
    select_commands: u8,
    data_commands: u8,
    fetch_commands: u8,
    time_commands: u8,
    end_commands: u8,
    endfetch_commands: u8,
    bye_commands: u8,
    heartbeat_commands: u8,
    credential_or_authentication_commands: u8,
    provider_data_packets_requested: u8,
    waveform_requests: u8,
}

impl ExecutionCounts {
    fn from_transport(transport: &TransportRecord) -> Self {
        Self {
            hello_commands_completed: u8::from(transport.hello_fully_written),
            info_streams_commands_completed: u8::from(transport.info_fully_written),
            capabilities_commands: 0,
            slproto_commands: 0,
            useragent_commands: 0,
            station_commands: 0,
            select_commands: 0,
            data_commands: 0,
            fetch_commands: 0,
            time_commands: 0,
            end_commands: 0,
            endfetch_commands: 0,
            bye_commands: 0,
            heartbeat_commands: 0,
            credential_or_authentication_commands: 0,
            provider_data_packets_requested: 0,
            waveform_requests: 0,
        }
    }

    fn forbidden_count(&self) -> u16 {
        [
            self.capabilities_commands,
            self.slproto_commands,
            self.useragent_commands,
            self.station_commands,
            self.select_commands,
            self.data_commands,
            self.fetch_commands,
            self.time_commands,
            self.end_commands,
            self.endfetch_commands,
            self.bye_commands,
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
struct CompatibilityRecord {
    parser_profile: String,
    exact_expected_greeting_match: bool,
    greeting_response_bytes: usize,
    greeting_response_sha256: String,
    info_frames: usize,
    info_wire_bytes: usize,
    info_wire_sha256: String,
    xml_bytes: usize,
    xml_sha256: String,
    unqualified_station_element_count: usize,
    unqualified_stream_element_count: usize,
    classification: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FailureRecord {
    stage: String,
    category: String,
    io_kind: Option<String>,
}

impl FailureRecord {
    fn new(stage: &str, category: &str) -> Self {
        Self {
            stage: stage.to_owned(),
            category: category.to_owned(),
            io_kind: None,
        }
    }

    fn new_with_io_kind(stage: &str, category: &str, io_kind: &str) -> Self {
        Self {
            stage: stage.to_owned(),
            category: category.to_owned(),
            io_kind: Some(io_kind.to_owned()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetentionRecord {
    hashes_and_unqualified_counts_retained: bool,
    raw_greeting_retained: bool,
    greeting_text_retained: bool,
    raw_info_frames_retained: bool,
    miniseed_records_retained: bool,
    xml_retained: bool,
    provider_source_identifiers_retained: bool,
    provider_timestamps_retained: bool,
    provider_sequences_retained: bool,
    resolved_addresses_retained: bool,
    partial_provider_error_content_retained: bool,
    credentials_retained: bool,
    waveform_bytes_retained: bool,
}

impl RetentionRecord {
    fn for_verdict(verdict: &str) -> Self {
        Self {
            hashes_and_unqualified_counts_retained: verdict == "pass",
            raw_greeting_retained: false,
            greeting_text_retained: false,
            raw_info_frames_retained: false,
            miniseed_records_retained: false,
            xml_retained: false,
            provider_source_identifiers_retained: false,
            provider_timestamps_retained: false,
            provider_sequences_retained: false,
            resolved_addresses_retained: false,
            partial_provider_error_content_retained: false,
            credentials_retained: false,
            waveform_bytes_retained: false,
        }
    }

    fn forbidden_retention(&self) -> bool {
        self.raw_greeting_retained
            || self.greeting_text_retained
            || self.raw_info_frames_retained
            || self.miniseed_records_retained
            || self.xml_retained
            || self.provider_source_identifiers_retained
            || self.provider_timestamps_retained
            || self.provider_sequences_retained
            || self.resolved_addresses_retained
            || self.partial_provider_error_content_retained
            || self.credentials_retained
            || self.waveform_bytes_retained
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Qualification {
    region_selected: bool,
    provider_qualified: bool,
    public_access_established: bool,
    provider_terms_fully_established: bool,
    inventory_accepted: bool,
    inventory_completeness_claim: bool,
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
            provider_terms_fully_established: false,
            inventory_accepted: false,
            inventory_completeness_claim: false,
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
            || self.provider_terms_fully_established
            || self.inventory_accepted
            || self.inventory_completeness_claim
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
    let context = match observation.execution_mode.as_str() {
        "synthetic_fixture" => ExecutionContext::fixture(),
        "live_provider_metadata_compatibility" => ExecutionContext::live(),
        _ => {
            return Err(TaskError::Audit(
                "temporary STREAMS INFO execution mode is invalid".to_owned(),
            ));
        }
    };
    if observation.schema_version != TEMPORARY_SCHEMA_VERSION
        || observation.protocol_version != PROTOCOL_VERSION
        || observation.evidence_class != "component_only"
        || observation.source_id != SOURCE_ID
        || observation.lineage != LineageRecord::current()
        || observation.request != RequestRecord::expected(&context)
        || observation.execution != ExecutionCounts::from_transport(&observation.transport)
        || observation.execution.forbidden_count() != 0
        || observation.qualification.any_true()
    {
        return Err(TaskError::Audit(
            "temporary STREAMS INFO evidence violates its frozen identity or claim boundary"
                .to_owned(),
        ));
    }
    validate_authority(&context, &observation.authority)?;
    validate_timing(&observation.timing)?;
    validate_transport(
        &observation.transport,
        &observation.execution_mode,
        &observation.timing,
        observation.compatibility.is_some(),
    )?;
    if observation.retention.forbidden_retention() {
        return Err(TaskError::Audit(
            "temporary STREAMS INFO evidence violates its no-retention boundary".to_owned(),
        ));
    }
    match observation.executor_verdict.as_str() {
        "pass" => {
            if observation.failure.is_some()
                || !observation.retention.hashes_and_unqualified_counts_retained
                || observation.timing.duration_monotonic_ns > TOTAL_TIMEOUT_NS
            {
                return Err(TaskError::Audit(
                    "passing STREAMS INFO evidence has inconsistent failure, retention, or timing state"
                        .to_owned(),
                ));
            }
            validate_compatibility(
                observation.compatibility.as_ref().ok_or_else(|| {
                    TaskError::Audit(
                        "passing STREAMS INFO evidence omitted its compatibility summary"
                            .to_owned(),
                    )
                })?,
                &context,
            )?;
        }
        "fail" => {
            if observation.compatibility.is_some()
                || observation.failure.is_none()
                || observation.retention.hashes_and_unqualified_counts_retained
            {
                return Err(TaskError::Audit(
                    "failed STREAMS INFO evidence retained a result or omitted failure state"
                        .to_owned(),
                ));
            }
            validate_failure(observation.failure.as_ref().ok_or_else(|| {
                TaskError::Audit("failed STREAMS INFO evidence omitted its failure".to_owned())
            })?)?;
        }
        _ => {
            return Err(TaskError::Audit(
                "temporary STREAMS INFO executor verdict is invalid".to_owned(),
            ));
        }
    }
    Ok(())
}

fn validate_authority(
    context: &ExecutionContext,
    authority: &AuthorityRecord,
) -> Result<(), TaskError> {
    let valid = if context.authority_consumed {
        authority.registration_id.as_deref() == context.registration_id
            && authority.registration_sha256.as_deref() == context.registration_sha256
            && authority.maximum_attempts == 1
            && authority.authority_consumed
            && !authority.retry_permitted
    } else {
        authority.registration_id.is_none()
            && authority.registration_sha256.is_none()
            && authority.maximum_attempts == 0
            && !authority.authority_consumed
            && !authority.retry_permitted
    };
    if valid {
        Ok(())
    } else {
        Err(TaskError::Audit(
            "temporary STREAMS INFO authority evidence is inconsistent".to_owned(),
        ))
    }
}

fn validate_timing(timing: &TimingRecord) -> Result<(), TaskError> {
    OffsetDateTime::parse(&timing.started_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse STREAMS INFO start UTC: {source}")))?;
    OffsetDateTime::parse(&timing.completed_at_utc, &Rfc3339).map_err(|source| {
        TaskError::Audit(format!("parse STREAMS INFO completion UTC: {source}"))
    })?;
    let duration = timing
        .completed_monotonic_ns
        .checked_sub(timing.started_monotonic_ns)
        .ok_or_else(|| TaskError::Audit("temporary STREAMS INFO clock regressed".to_owned()))?;
    if duration != timing.duration_monotonic_ns {
        return Err(TaskError::Audit(
            "temporary STREAMS INFO timing contradicts its monotonic readings".to_owned(),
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
    let completed_wire_bytes = transport
        .info_frames_completed
        .checked_mul(SEEDLINK3_INFO_FRAME_BYTES)
        .ok_or_else(|| TaskError::Audit("STREAMS INFO wire accounting overflow".to_owned()))?;
    let structure_invalid = transport.requested_host != HOST
        || transport.requested_port != PORT
        || !transport.plaintext
        || transport.server_authenticated
        || transport.network_access != (mode == "live_provider_metadata_compatibility")
        || transport.resolved_address_count > MAXIMUM_RESOLVED_ADDRESSES
        || transport.dns_queries > 1
        || transport.address_attempts > 1
        || transport.connections_opened > 1
        || transport.hello_write_attempts > 1
        || transport.hello_bytes_written > HELLO_COMMAND.len()
        || transport.greeting_line_read_attempts > 2
        || transport.greeting_lines_completed > transport.greeting_line_read_attempts
        || transport.greeting_bytes_received > MAX_GREETING_BYTES
        || transport.info_write_attempts > 1
        || transport.info_bytes_written > INFO_COMMAND.len()
        || transport.info_frame_read_attempts > SEEDLINK3_INFO_MAX_FRAMES
        || transport.info_frames_completed > transport.info_frame_read_attempts
        || transport.info_frames_completed > SEEDLINK3_INFO_MAX_FRAMES
        || transport.info_wire_bytes_received > SEEDLINK3_INFO_MAX_WIRE_BYTES
        || transport.info_wire_bytes_received < completed_wire_bytes
        || transport.info_wire_bytes_received
            > completed_wire_bytes.saturating_add(SEEDLINK3_INFO_FRAME_BYTES)
        || transport.info_read_calls > transport.info_wire_bytes_received.saturating_add(1)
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
        || transport.hello_write_attempts > u8::from(transport.connected_peer_matches_selected)
        || (transport.hello_fully_written
            && (transport.hello_write_attempts != 1
                || transport.hello_bytes_written != HELLO_COMMAND.len()))
        || (!transport.hello_fully_written && transport.greeting_line_read_attempts != 0)
        || (transport.exact_greeting_match && transport.greeting_lines_completed != 2)
        || transport.info_write_attempts > u8::from(transport.exact_greeting_match)
        || (transport.info_fully_written
            && (transport.info_write_attempts != 1
                || transport.info_bytes_written != INFO_COMMAND.len()))
        || (!transport.info_fully_written && transport.info_frame_read_attempts != 0)
        || (transport.final_frame_observed
            && (transport.info_frames_completed == 0
                || transport.info_wire_bytes_received != completed_wire_bytes));
    if structure_invalid {
        return Err(TaskError::Audit(
            "temporary STREAMS INFO transport exceeds its one-shot boundary".to_owned(),
        ));
    }
    validate_phase_timings(&transport.phases, timing)?;
    let expected_phase_presence = [
        transport.dns_queries == 1,
        transport.address_attempts == 1,
        transport.connections_opened == 1,
        transport.hello_write_attempts == 1,
        transport.greeting_line_read_attempts >= 1,
        transport.greeting_line_read_attempts == 2,
        transport.greeting_lines_completed == 2,
        transport.info_write_attempts == 1,
        transport.info_fully_written,
        transport.final_frame_observed,
    ];
    let actual_phase_presence = [
        transport.phases.dns.is_some(),
        transport.phases.tcp_connect.is_some(),
        transport.phases.peer_validation.is_some(),
        transport.phases.hello_write.is_some(),
        transport.phases.greeting_line_one.is_some(),
        transport.phases.greeting_line_two.is_some(),
        transport.phases.greeting_validation.is_some(),
        transport.phases.info_write.is_some(),
        transport.phases.info_response_read.is_some(),
        transport.phases.response_parse.is_some(),
    ];
    if expected_phase_presence != actual_phase_presence {
        return Err(TaskError::Audit(
            "temporary STREAMS INFO phase presence contradicts transport counts".to_owned(),
        ));
    }
    if succeeded
        && (transport.resolved_address_count == 0
            || !transport.selected_address_is_first
            || !transport.connected_peer_matches_selected
            || transport.dns_queries != 1
            || transport.address_attempts != 1
            || transport.connections_opened != 1
            || !transport.hello_fully_written
            || transport.greeting_line_read_attempts != 2
            || transport.greeting_lines_completed != 2
            || !transport.exact_greeting_match
            || !transport.info_fully_written
            || transport.info_frames_completed == 0
            || !transport.final_frame_observed)
    {
        return Err(TaskError::Audit(
            "passing STREAMS INFO transport is incomplete".to_owned(),
        ));
    }
    Ok(())
}

fn validate_phase_timings(
    phases: &ExchangePhaseTimings,
    timing: &TimingRecord,
) -> Result<(), TaskError> {
    let ordered = [
        phases.dns.as_ref(),
        phases.tcp_connect.as_ref(),
        phases.peer_validation.as_ref(),
        phases.hello_write.as_ref(),
        phases.greeting_line_one.as_ref(),
        phases.greeting_line_two.as_ref(),
        phases.greeting_validation.as_ref(),
        phases.info_write.as_ref(),
        phases.info_response_read.as_ref(),
        phases.response_parse.as_ref(),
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
                "STREAMS INFO phase evidence resumes after an omitted phase".to_owned(),
            ));
        }
        let duration = phase
            .completed_monotonic_ns
            .checked_sub(phase.started_monotonic_ns)
            .ok_or_else(|| TaskError::Audit("STREAMS INFO phase clock regressed".to_owned()))?;
        if duration != phase.duration_monotonic_ns
            || phase.started_monotonic_ns < timing.started_monotonic_ns
            || phase.completed_monotonic_ns > timing.completed_monotonic_ns
            || prior_completed.is_some_and(|prior| phase.started_monotonic_ns < prior)
        {
            return Err(TaskError::Audit(
                "STREAMS INFO phase timing exceeds or contradicts serial bounds".to_owned(),
            ));
        }
        prior_completed = Some(phase.completed_monotonic_ns);
    }
    Ok(())
}

fn validate_compatibility(
    compatibility: &CompatibilityRecord,
    context: &ExecutionContext,
) -> Result<(), TaskError> {
    let wire_bytes = compatibility
        .info_frames
        .checked_mul(SEEDLINK3_INFO_FRAME_BYTES)
        .ok_or_else(|| TaskError::Audit("STREAMS INFO result accounting overflow".to_owned()))?;
    if compatibility.parser_profile != PARSER_PROFILE
        || !compatibility.exact_expected_greeting_match
        || compatibility.greeting_response_bytes != context.expected_greeting_bytes
        || compatibility.greeting_response_sha256 != context.expected_greeting_sha256
        || !is_lowercase_sha256(&compatibility.greeting_response_sha256)
        || compatibility.info_frames == 0
        || compatibility.info_frames > SEEDLINK3_INFO_MAX_FRAMES
        || compatibility.info_wire_bytes != wire_bytes
        || compatibility.info_wire_bytes > SEEDLINK3_INFO_MAX_WIRE_BYTES
        || !is_lowercase_sha256(&compatibility.info_wire_sha256)
        || compatibility.xml_bytes == 0
        || compatibility.xml_bytes > RINGSERVER_V2020_INFO_MAX_EXTRACTED_BYTES
        || !is_lowercase_sha256(&compatibility.xml_sha256)
        || compatibility.unqualified_station_element_count > RINGSERVER_V2020_STREAMS_MAX_STATIONS
        || compatibility.unqualified_stream_element_count > RINGSERVER_V2020_STREAMS_MAX_STREAMS
        || compatibility.unqualified_station_element_count
            > compatibility.unqualified_stream_element_count
        || compatibility.classification != "ringserver_streams_structure_observed_unqualified"
    {
        return Err(TaskError::Audit(
            "temporary STREAMS INFO result violates its hash, count, or claim boundary".to_owned(),
        ));
    }
    Ok(())
}

fn validate_failure(failure: &FailureRecord) -> Result<(), TaskError> {
    let allowed_pair = matches!(
        (failure.stage.as_str(), failure.category.as_str()),
        ("deadline", "total_timeout")
            | ("dns", "monotonic_clock_regression")
            | ("dns", "dns_failure")
            | ("dns", "no_resolved_address")
            | ("dns", "resolved_address_bound")
            | ("tcp_connect", "monotonic_clock_regression")
            | ("tcp_connect", "connect_failure")
            | ("peer_validation", "monotonic_clock_regression")
            | ("peer_validation", "peer_address_failure")
            | ("peer_validation", "peer_address_mismatch")
            | ("hello_write", "monotonic_clock_regression")
            | ("hello_write", "write_timeout_configuration")
            | ("hello_write", "command_write_failure")
            | ("hello_write", "write_zero")
            | ("hello_write", "command_count_overflow")
            | ("hello_write", "command_write_overflow")
            | ("hello_write", "command_flush_failure")
            | ("greeting_line_one", "monotonic_clock_regression")
            | ("greeting_line_two", "monotonic_clock_regression")
            | ("greeting_read", "read_timeout_configuration")
            | ("greeting_read", "greeting_read_failure")
            | ("greeting_read", "incomplete_greeting_line_one")
            | ("greeting_read", "incomplete_greeting_line_two")
            | ("greeting_read", "response_count_overflow")
            | ("greeting_read", "bare_line_feed")
            | ("greeting_read", "non_printable_greeting")
            | ("greeting_read", "invalid_carriage_return")
            | ("greeting_read", "response_line_bound")
            | ("greeting_validation", "monotonic_clock_regression")
            | ("greeting_validation", "greeting_count_overflow")
            | ("greeting_validation", "greeting_length")
            | ("greeting_validation", "allocation_failure")
            | ("greeting_validation", "invalid_greeting")
            | ("greeting_validation", "greeting_identity_mismatch")
            | ("info_write", "monotonic_clock_regression")
            | ("info_write", "write_timeout_configuration")
            | ("info_write", "command_write_failure")
            | ("info_write", "write_zero")
            | ("info_write", "command_count_overflow")
            | ("info_write", "command_write_overflow")
            | ("info_write", "command_flush_failure")
            | ("info_response_read", "monotonic_clock_regression")
            | ("info_read", "frame_bound")
            | ("info_read", "response_count_overflow")
            | ("info_read", "allocation_failure")
            | ("info_read", "frame_count_overflow")
            | ("info_read", "read_timeout_configuration")
            | ("info_read", "read_count_overflow")
            | ("info_read", "info_read_failure")
            | ("info_read", "incomplete_info_frame")
            | ("info_read", "invalid_outer_frame")
            | ("info_read", "missing_final_frame")
            | ("response_parse", "monotonic_clock_regression")
            | ("response_parse", "strict_transport_rejection")
            | ("response_parse", "strict_xml_rejection")
    );
    let io_kind_allowed = failure.io_kind.as_deref().is_none_or(|kind| {
        matches!(
            kind,
            "not_found"
                | "permission_denied"
                | "connection_refused"
                | "connection_reset"
                | "connection_aborted"
                | "not_connected"
                | "address_in_use"
                | "address_not_available"
                | "broken_pipe"
                | "already_exists"
                | "would_block"
                | "invalid_input"
                | "invalid_data"
                | "timed_out"
                | "write_zero"
                | "interrupted"
                | "unexpected_eof"
                | "out_of_memory"
                | "other"
        )
    });
    if !allowed_pair || !io_kind_allowed {
        return Err(TaskError::Audit(
            "temporary STREAMS INFO failure contains an unknown or content-bearing value"
                .to_owned(),
        ));
    }
    Ok(())
}

fn write_temporary_output(
    output: &Path,
    observation: &TemporaryObservation,
) -> Result<(), TaskError> {
    let metadata = fs::symlink_metadata(output)
        .map_err(|source| TaskError::Io("inspect reserved STREAMS INFO directory", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "reserved STREAMS INFO output is not a non-symlink directory".to_owned(),
        ));
    }
    let json = canonical_json(observation, MAXIMUM_TEMPORARY_JSON_BYTES, "attempt")?;
    let partial = output.join(PARTIAL_ATTEMPT_FILE_NAME);
    let final_path = output.join(ATTEMPT_FILE_NAME);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .map_err(|source| TaskError::Io("create partial STREAMS INFO evidence", source))?;
    file.write_all(&json)
        .and_then(|()| file.sync_all())
        .map_err(|source| TaskError::Io("write partial STREAMS INFO evidence", source))?;
    drop(file);
    fs::rename(&partial, &final_path)
        .map_err(|source| TaskError::Io("atomically finalize STREAMS INFO evidence", source))?;
    let _observation = read_temporary_output(output)?;
    Ok(())
}

fn read_temporary_output(output: &Path) -> Result<TemporaryObservation, TaskError> {
    let bytes = read_temporary_output_bytes(output)?;
    let observation: TemporaryObservation = serde_json::from_slice(&bytes)
        .map_err(|source| TaskError::Audit(format!("parse STREAMS INFO evidence: {source}")))?;
    validate_observation(&observation)?;
    Ok(observation)
}

fn read_temporary_output_bytes(output: &Path) -> Result<Vec<u8>, TaskError> {
    let metadata = fs::symlink_metadata(output)
        .map_err(|source| TaskError::Io("inspect STREAMS INFO evidence directory", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "STREAMS INFO evidence path is not a non-symlink directory".to_owned(),
        ));
    }
    let mut entries = fs::read_dir(output)
        .map_err(|source| TaskError::Io("read STREAMS INFO evidence directory", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| TaskError::Io("read STREAMS INFO evidence entry", source))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    if entries.len() != 1 || entries[0].file_name() != OsStr::new(ATTEMPT_FILE_NAME) {
        return Err(TaskError::Audit(
            "STREAMS INFO evidence is incomplete or contains an unexpected entry".to_owned(),
        ));
    }
    read_bounded_regular_file(&entries[0].path(), MAXIMUM_TEMPORARY_JSON_BYTES)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PromotedObservation {
    schema_version: String,
    recorded_at_utc: String,
    evidence_class: String,
    attempt_bytes: usize,
    attempt_sha256: String,
    attempt: TemporaryObservation,
    cleanup: CleanupRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CleanupRecord {
    files_deleted: u8,
    bytes_deleted: usize,
    temporary_directory_absent: bool,
    raw_provider_bytes_deleted: usize,
    raw_provider_bytes_retained: bool,
}

fn promote_temporary_output(
    temporary_output: &Path,
    result_output: &Path,
    clock: &dyn LiveClock,
) -> Result<(), TaskError> {
    let attempt_bytes = read_temporary_output_bytes(temporary_output)?;
    let attempt: TemporaryObservation =
        serde_json::from_slice(&attempt_bytes).map_err(|source| {
            TaskError::Audit(format!("parse promoted STREAMS INFO attempt: {source}"))
        })?;
    validate_observation(&attempt)?;
    let recorded_at_utc = clock.utc_now().format(&Rfc3339).map_err(|source| {
        TaskError::Audit(format!("format promoted STREAMS INFO UTC: {source}"))
    })?;
    let promoted = PromotedObservation {
        schema_version: PROMOTED_SCHEMA_VERSION.to_owned(),
        recorded_at_utc,
        evidence_class: "component_only".to_owned(),
        attempt_bytes: attempt_bytes.len(),
        attempt_sha256: sha256_hex(&attempt_bytes),
        attempt,
        cleanup: CleanupRecord {
            files_deleted: 1,
            bytes_deleted: attempt_bytes.len(),
            temporary_directory_absent: true,
            raw_provider_bytes_deleted: 0,
            raw_provider_bytes_retained: false,
        },
    };
    validate_promoted_observation(&promoted)?;
    let result_json = canonical_json(&promoted, MAXIMUM_PROMOTED_JSON_BYTES, "promoted result")?;
    let partial = partial_result_path(result_output)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .map_err(|source| TaskError::Io("create partial promoted STREAMS INFO result", source))?;
    file.write_all(&result_json)
        .and_then(|()| file.sync_all())
        .map_err(|source| TaskError::Io("write partial promoted STREAMS INFO result", source))?;
    drop(file);

    fs::remove_file(temporary_output.join(ATTEMPT_FILE_NAME))
        .map_err(|source| TaskError::Io("delete temporary STREAMS INFO attempt", source))?;
    fs::remove_dir(temporary_output)
        .map_err(|source| TaskError::Io("delete temporary STREAMS INFO directory", source))?;
    if temporary_output.exists() {
        return Err(TaskError::Audit(
            "temporary STREAMS INFO directory remained after cleanup".to_owned(),
        ));
    }
    fs::rename(&partial, result_output).map_err(|source| {
        TaskError::Io("atomically finalize promoted STREAMS INFO result", source)
    })?;
    let _promoted = read_promoted_output(result_output)?;
    Ok(())
}

fn validate_promoted_observation(observation: &PromotedObservation) -> Result<(), TaskError> {
    OffsetDateTime::parse(&observation.recorded_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse promoted STREAMS INFO UTC: {source}")))?;
    validate_observation(&observation.attempt)?;
    let canonical_attempt = canonical_json(
        &observation.attempt,
        MAXIMUM_TEMPORARY_JSON_BYTES,
        "attempt",
    )?;
    if observation.schema_version != PROMOTED_SCHEMA_VERSION
        || observation.evidence_class != "component_only"
        || observation.attempt_bytes != canonical_attempt.len()
        || observation.attempt_sha256 != sha256_hex(&canonical_attempt)
        || !is_lowercase_sha256(&observation.attempt_sha256)
        || observation.cleanup.files_deleted != 1
        || observation.cleanup.bytes_deleted != observation.attempt_bytes
        || !observation.cleanup.temporary_directory_absent
        || observation.cleanup.raw_provider_bytes_deleted != 0
        || observation.cleanup.raw_provider_bytes_retained
    {
        return Err(TaskError::Audit(
            "promoted STREAMS INFO result violates its attempt or cleanup boundary".to_owned(),
        ));
    }
    Ok(())
}

fn read_promoted_output(path: &Path) -> Result<PromotedObservation, TaskError> {
    let bytes = read_bounded_regular_file(path, MAXIMUM_PROMOTED_JSON_BYTES)?;
    let observation: PromotedObservation = serde_json::from_slice(&bytes).map_err(|source| {
        TaskError::Audit(format!("parse promoted STREAMS INFO result: {source}"))
    })?;
    validate_promoted_observation(&observation)?;
    Ok(observation)
}

fn partial_result_path(result: &Path) -> Result<PathBuf, TaskError> {
    let file_name = result
        .file_name()
        .ok_or_else(|| TaskError::Audit("STREAMS INFO result must name a file".to_owned()))?;
    let mut partial_name = file_name.to_os_string();
    partial_name.push(".partial");
    Ok(result.with_file_name(partial_name))
}

fn canonical_json(
    value: &impl Serialize,
    maximum_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, TaskError> {
    let mut json = serde_json::to_vec_pretty(value)
        .map_err(|source| TaskError::Audit(format!("serialize STREAMS INFO {label}: {source}")))?;
    json.push(b'\n');
    if json.len() > maximum_bytes {
        return Err(TaskError::Audit(format!(
            "STREAMS INFO {label} exceeds its {maximum_bytes}-byte bound"
        )));
    }
    Ok(json)
}

fn read_bounded_regular_file(path: &Path, maximum_bytes: usize) -> Result<Vec<u8>, TaskError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| TaskError::Io("inspect bounded STREAMS INFO file", source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(format!(
            "bounded STREAMS INFO input `{}` must be a regular non-symlink file",
            path.display()
        )));
    }
    if metadata.len() > u64::try_from(maximum_bytes).unwrap_or(u64::MAX) {
        return Err(TaskError::Audit(format!(
            "bounded STREAMS INFO input `{}` exceeds {maximum_bytes} bytes",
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
        .map_err(|source| TaskError::Io("read bounded STREAMS INFO file", source))?;
    if bytes.len() > maximum_bytes {
        return Err(TaskError::Audit(format!(
            "bounded STREAMS INFO input `{}` grew beyond {maximum_bytes} bytes",
            path.display()
        )));
    }
    Ok(bytes)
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

fn build_fixture_info_response(xml: &[u8]) -> Result<Vec<u8>, TaskError> {
    if xml.is_empty() || xml.len() > RINGSERVER_V2020_INFO_MAX_EXTRACTED_BYTES {
        return Err(TaskError::Audit(
            "project-authored STREAMS fixture XML is outside its parser bound".to_owned(),
        ));
    }
    let chunk_count = xml.len().div_ceil(RINGSERVER_V2020_INFO_MAX_FRAGMENT_BYTES);
    if chunk_count == 0 || chunk_count > SEEDLINK3_INFO_MAX_FRAMES {
        return Err(TaskError::Audit(
            "project-authored STREAMS fixture frame count is outside its bound".to_owned(),
        ));
    }
    let capacity = chunk_count
        .checked_mul(SEEDLINK3_INFO_FRAME_BYTES)
        .ok_or_else(|| TaskError::Audit("STREAMS fixture accounting overflow".to_owned()))?;
    let mut response = Vec::new();
    response.try_reserve_exact(capacity).map_err(|source| {
        TaskError::Audit(format!(
            "reserve project-authored STREAMS fixture: {source}"
        ))
    })?;
    for (index, fragment) in xml
        .chunks(RINGSERVER_V2020_INFO_MAX_FRAGMENT_BYTES)
        .enumerate()
    {
        let sequence = index
            .checked_add(1)
            .ok_or_else(|| TaskError::Audit("STREAMS fixture sequence overflow".to_owned()))?;
        let sequence_text = format!("{sequence:06}");
        if sequence_text.len() != 6 {
            return Err(TaskError::Audit(
                "STREAMS fixture sequence exceeded six digits".to_owned(),
            ));
        }
        let sample_count = u16::try_from(fragment.len()).map_err(|_| {
            TaskError::Audit("STREAMS fixture fragment length exceeds u16".to_owned())
        })?;
        let mut record = [0_u8; SEEDLINK3_INFO_RECORD_BYTES];
        record[..6].copy_from_slice(sequence_text.as_bytes());
        record[6] = b'D';
        record[7] = b' ';
        record[8..13].copy_from_slice(b"INFO ");
        record[13..15].copy_from_slice(b"  ");
        record[15..18].copy_from_slice(b"INF");
        record[18..20].copy_from_slice(b"SL");
        record[20..22].copy_from_slice(&2024_u16.to_be_bytes());
        record[22..24].copy_from_slice(&60_u16.to_be_bytes());
        record[24] = 12;
        record[25] = 34;
        record[26] = 56;
        record[28..30].copy_from_slice(&7_890_u16.to_be_bytes());
        record[30..32].copy_from_slice(&sample_count.to_be_bytes());
        record[39] = 1;
        record[44..46].copy_from_slice(&56_u16.to_be_bytes());
        record[46..48].copy_from_slice(&48_u16.to_be_bytes());
        record[48..50].copy_from_slice(&1_000_u16.to_be_bytes());
        record[53] = 1;
        record[54] = 9;
        let fragment_end = RINGSERVER_V2020_INFO_DATA_OFFSET
            .checked_add(fragment.len())
            .ok_or_else(|| TaskError::Audit("STREAMS fixture fragment overflow".to_owned()))?;
        record[RINGSERVER_V2020_INFO_DATA_OFFSET..fragment_end].copy_from_slice(fragment);

        let mut frame = [0_u8; SEEDLINK3_INFO_FRAME_BYTES];
        frame[..6].copy_from_slice(b"SLINFO");
        frame[6] = b' ';
        frame[7] = if sequence == chunk_count { b' ' } else { b'*' };
        frame[8..].copy_from_slice(&record);
        response.extend_from_slice(&frame);
    }
    Ok(response)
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
    stream_drops: usize,
    response_bytes_read: usize,
}

impl FixtureProbe {
    fn validate(&self) -> Result<(), TaskError> {
        let state = self
            .inner
            .lock()
            .map_err(|_| TaskError::Audit("STREAMS fixture probe lock was poisoned".to_owned()))?;
        let mut expected = Vec::with_capacity(HELLO_COMMAND.len() + INFO_COMMAND.len());
        expected.extend_from_slice(HELLO_COMMAND);
        expected.extend_from_slice(INFO_COMMAND);
        if state.resolver_calls != 1
            || state.connector_calls != [fixture_first_address()]
            || state.writes != expected
            || state.flushes != 2
            || state.stream_drops != 1
        {
            return Err(TaskError::Audit(
                "STREAMS fixture did not exercise the exact resolver, first-address, HELLO, and INFO contract"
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
            .map_err(|_| io::Error::other("STREAMS fixture resolver lock was poisoned"))?;
        state.resolver_calls = state.resolver_calls.saturating_add(1);
        Ok(vec![
            fixture_first_address(),
            fixture_first_address(),
            fixture_second_address(),
        ])
    }
}

#[derive(Debug)]
struct FixtureConnector {
    response: Vec<u8>,
    probe: FixtureProbe,
    maximum_read_chunk: usize,
    maximum_write_chunk: usize,
}

impl FixtureConnector {
    fn new(greeting: &[u8], info_response: &[u8], probe: FixtureProbe) -> Self {
        Self::with_chunks(greeting, info_response, probe, 37, 3)
    }

    fn with_chunks(
        greeting: &[u8],
        info_response: &[u8],
        probe: FixtureProbe,
        maximum_read_chunk: usize,
        maximum_write_chunk: usize,
    ) -> Self {
        let mut response = Vec::with_capacity(greeting.len() + info_response.len());
        response.extend_from_slice(greeting);
        response.extend_from_slice(info_response);
        Self {
            response,
            probe,
            maximum_read_chunk,
            maximum_write_chunk,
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
            .map_err(|_| io::Error::other("STREAMS fixture connector lock was poisoned"))?;
        state.connector_calls.push(address);
        drop(state);
        Ok(FixtureStream {
            response: self.response.clone(),
            position: 0,
            peer: address,
            probe: self.probe.clone(),
            maximum_read_chunk: self.maximum_read_chunk,
            maximum_write_chunk: self.maximum_write_chunk,
        })
    }
}

#[derive(Debug)]
struct FixtureStream {
    response: Vec<u8>,
    position: usize,
    peer: SocketAddr,
    probe: FixtureProbe,
    maximum_read_chunk: usize,
    maximum_write_chunk: usize,
}

impl Read for FixtureStream {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let remaining = self.response.get(self.position..).unwrap_or_default();
        let count = remaining
            .len()
            .min(output.len())
            .min(self.maximum_read_chunk);
        if count == 0 {
            return Ok(0);
        }
        output[..count].copy_from_slice(&remaining[..count]);
        self.position = self.position.saturating_add(count);
        let mut state = self
            .probe
            .inner
            .lock()
            .map_err(|_| io::Error::other("STREAMS fixture read lock was poisoned"))?;
        state.response_bytes_read = state.response_bytes_read.saturating_add(count);
        Ok(count)
    }
}

impl Write for FixtureStream {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        let count = input.len().min(self.maximum_write_chunk);
        if count == 0 {
            return Ok(0);
        }
        let mut state = self
            .probe
            .inner
            .lock()
            .map_err(|_| io::Error::other("STREAMS fixture stream lock was poisoned"))?;
        let mut expected = Vec::with_capacity(HELLO_COMMAND.len() + INFO_COMMAND.len());
        expected.extend_from_slice(HELLO_COMMAND);
        expected.extend_from_slice(INFO_COMMAND);
        let end = state
            .writes
            .len()
            .checked_add(count)
            .ok_or_else(|| io::Error::other("STREAMS fixture write length overflow"))?;
        if end > expected.len() || expected.get(state.writes.len()..end) != Some(&input[..count]) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "fixture received bytes outside the exact command sequence",
            ));
        }
        state.writes.extend_from_slice(&input[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut state = self
            .probe
            .inner
            .lock()
            .map_err(|_| io::Error::other("STREAMS fixture stream lock was poisoned"))?;
        let valid_boundary = state.writes.as_slice() == HELLO_COMMAND
            || (state.writes.starts_with(HELLO_COMMAND)
                && state.writes.len() == HELLO_COMMAND.len() + INFO_COMMAND.len());
        if !valid_boundary {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "fixture command was incomplete at flush",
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

impl Drop for FixtureStream {
    fn drop(&mut self) {
        if let Ok(mut state) = self.probe.inner.lock() {
            state.stream_drops = state.stream_drops.saturating_add(1);
        }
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
    decision: RegisteredArtifact,
    source_review_machine: RegisteredArtifact,
    source_review_human: RegisteredArtifact,
    implementation_checkpoint_commit: String,
    implementation_evidence: ImplementationEvidence,
    parser_evidence: ParserEvidence,
    immutable_predecessor: ImmutablePredecessor,
    source: RegisteredSource,
    output: RegisteredOutput,
    request: RegisteredRequest,
    retention: RegisteredRetention,
    qualification: Qualification,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredArtifact {
    path: String,
    commit: String,
    bytes: u64,
    sha256: String,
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
struct ParserEvidence {
    outer_commit: String,
    outer_machine_path: String,
    outer_machine_sha256: String,
    inner_commit: String,
    inner_machine_path: String,
    inner_machine_sha256: String,
    xml_commit: String,
    xml_machine_path: String,
    xml_machine_sha256: String,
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
    credentials_required: bool,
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
    hello_command_hex: String,
    hello_command_bytes: usize,
    hello_command_sha256: String,
    required_greeting_bytes: usize,
    required_greeting_sha256: String,
    info_command_hex: String,
    info_command_bytes: usize,
    info_command_sha256: String,
    maximum_resolved_addresses: usize,
    maximum_info_frames: usize,
    info_frame_bytes: usize,
    maximum_info_wire_bytes: usize,
    maximum_xml_bytes: usize,
    dns_queries: u8,
    address_attempts: u8,
    connections: u8,
    retries: u8,
    alternate_address_attempts: u8,
    operation_timeout_seconds: u64,
    total_timeout_seconds: u64,
    hello_commands: u8,
    info_streams_commands: u8,
    all_other_commands: u8,
    provider_data_requests: u8,
    waveform_requests: u8,
    credentials: bool,
    proxy: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredRetention {
    hashes_and_unqualified_counts_only: bool,
    raw_greeting: bool,
    greeting_text: bool,
    raw_info_frames: bool,
    miniseed_records: bool,
    xml: bool,
    source_identifiers: bool,
    producer_timestamps: bool,
    producer_sequences: bool,
    addresses: bool,
    credentials: bool,
    waveform_bytes: bool,
}

#[derive(Debug)]
struct ValidatedRegistration {
    registered_at: OffsetDateTime,
    expires_at: OffsetDateTime,
    temporary_directory: String,
}

fn load_live_registration(root: &Path, path: &Path) -> Result<ValidatedRegistration, TaskError> {
    if path != root.join(LIVE_REGISTRATION_PATH) {
        return Err(TaskError::Audit(format!(
            "live STREAMS INFO executor accepts only `{LIVE_REGISTRATION_PATH}`"
        )));
    }
    let bytes = read_bounded_regular_file(path, MAXIMUM_TEMPORARY_JSON_BYTES)?;
    let actual_hash = sha256_hex(&bytes);
    if actual_hash != LIVE_REGISTRATION_SHA256 {
        return Err(TaskError::Audit(
            "live STREAMS INFO registration hash differs from the compiled authority".to_owned(),
        ));
    }
    let registration: LiveRegistration = serde_json::from_slice(&bytes).map_err(|source| {
        TaskError::Audit(format!("parse live STREAMS INFO registration: {source}"))
    })?;
    validate_live_registration(root, registration)
}

fn validate_live_registration(
    root: &Path,
    registration: LiveRegistration,
) -> Result<ValidatedRegistration, TaskError> {
    let context = ExecutionContext::live();
    let expected_request = RequestRecord::expected(&context);
    let request_valid = registration.request.hello_command_hex == hex::encode(HELLO_COMMAND)
        && registration.request.hello_command_bytes == HELLO_COMMAND.len()
        && registration.request.hello_command_sha256 == expected_request.hello_command_sha256
        && registration.request.required_greeting_bytes == LIVE_GREETING_BYTES
        && registration.request.required_greeting_sha256 == LIVE_GREETING_SHA256
        && registration.request.info_command_hex == hex::encode(INFO_COMMAND)
        && registration.request.info_command_bytes == INFO_COMMAND.len()
        && registration.request.info_command_sha256 == expected_request.info_command_sha256
        && registration.request.maximum_resolved_addresses == MAXIMUM_RESOLVED_ADDRESSES
        && registration.request.maximum_info_frames == SEEDLINK3_INFO_MAX_FRAMES
        && registration.request.info_frame_bytes == SEEDLINK3_INFO_FRAME_BYTES
        && registration.request.maximum_info_wire_bytes == SEEDLINK3_INFO_MAX_WIRE_BYTES
        && registration.request.maximum_xml_bytes == RINGSERVER_V2020_INFO_MAX_EXTRACTED_BYTES
        && registration.request.dns_queries == 1
        && registration.request.address_attempts == 1
        && registration.request.connections == 1
        && registration.request.retries == 0
        && registration.request.alternate_address_attempts == 0
        && registration.request.operation_timeout_seconds == OPERATION_TIMEOUT_NS / 1_000_000_000
        && registration.request.total_timeout_seconds == TOTAL_TIMEOUT_NS / 1_000_000_000
        && registration.request.hello_commands == 1
        && registration.request.info_streams_commands == 1
        && registration.request.all_other_commands == 0
        && registration.request.provider_data_requests == 0
        && registration.request.waveform_requests == 0
        && !registration.request.credentials
        && !registration.request.proxy;
    let retention_valid = registration.retention.hashes_and_unqualified_counts_only
        && !registration.retention.raw_greeting
        && !registration.retention.greeting_text
        && !registration.retention.raw_info_frames
        && !registration.retention.miniseed_records
        && !registration.retention.xml
        && !registration.retention.source_identifiers
        && !registration.retention.producer_timestamps
        && !registration.retention.producer_sequences
        && !registration.retention.addresses
        && !registration.retention.credentials
        && !registration.retention.waveform_bytes;
    if registration.schema_version != LIVE_REGISTRATION_SCHEMA_VERSION
        || registration.registration_id != LIVE_REGISTRATION_ID
        || registration.protocol_version != PROTOCOL_VERSION
        || !registration.execution_authorized
        || registration.maximum_attempts != 1
        || registration.decision.path != DECISION_PATH
        || registration.decision.commit != DECISION_COMMIT
        || registration.decision.bytes != DECISION_BYTES
        || registration.decision.sha256 != DECISION_SHA256
        || registration.source_review_machine.path != SOURCE_REVIEW_MACHINE_PATH
        || registration.source_review_machine.commit != DECISION_COMMIT
        || registration.source_review_machine.bytes != SOURCE_REVIEW_MACHINE_BYTES
        || registration.source_review_machine.sha256 != SOURCE_REVIEW_MACHINE_SHA256
        || registration.source_review_human.path != SOURCE_REVIEW_HUMAN_PATH
        || registration.source_review_human.commit != DECISION_COMMIT
        || registration.source_review_human.bytes != SOURCE_REVIEW_HUMAN_BYTES
        || registration.source_review_human.sha256 != SOURCE_REVIEW_HUMAN_SHA256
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
        || registration.parser_evidence.outer_commit != OUTER_PARSER_COMMIT
        || registration.parser_evidence.outer_machine_path
            != "internal/evidence/reports/2026-08-13-seedlink3-info-framing-implementation.json"
        || registration.parser_evidence.outer_machine_sha256
            != "912e1c3ba7713a4383c1cfce619798800cc493a33a94a27b557cf85e481f22f0"
        || registration.parser_evidence.inner_commit != INNER_PARSER_COMMIT
        || registration.parser_evidence.inner_machine_path
            != "internal/evidence/reports/2026-08-13-ringserver-miniseed2-info-implementation.json"
        || registration.parser_evidence.inner_machine_sha256
            != "b42655789b7ed6ff1db7bf1a8234b64c71737714bc8f79de600f7066eefe9f9d"
        || registration.parser_evidence.xml_commit != XML_PARSER_COMMIT
        || registration.parser_evidence.xml_machine_path
            != "internal/evidence/reports/2026-08-13-ringserver-streams-xml-implementation.json"
        || registration.parser_evidence.xml_machine_sha256
            != "8542d13f082bc3bac528af3198f79a288a5c582dfe918ab502602cf5cef0dc3f"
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
        || registration.source.credentials_required
        || !registration.output.create_new_only
        || !registration.output.internal_only
        || registration.output.temporary_directory != LIVE_TEMPORARY_DIRECTORY
        || !request_valid
        || !retention_valid
        || registration.qualification.any_true()
    {
        return Err(TaskError::Audit(
            "live STREAMS INFO registration differs from the compiled contract".to_owned(),
        ));
    }
    for artifact in [
        &registration.decision,
        &registration.source_review_machine,
        &registration.source_review_human,
    ] {
        validate_registered_artifact(root, artifact)?;
    }
    validate_implementation_evidence(root, &registration.implementation_evidence)?;
    validate_parser_evidence(root, &registration.parser_evidence)?;
    let registered_at =
        OffsetDateTime::parse(&registration.registered_at_utc, &Rfc3339).map_err(|source| {
            TaskError::Audit(format!("parse STREAMS INFO registration start: {source}"))
        })?;
    let expires_at =
        OffsetDateTime::parse(&registration.expires_at_utc, &Rfc3339).map_err(|source| {
            TaskError::Audit(format!("parse STREAMS INFO registration expiry: {source}"))
        })?;
    if registered_at >= expires_at {
        return Err(TaskError::Audit(
            "live STREAMS INFO registration interval is empty".to_owned(),
        ));
    }
    Ok(ValidatedRegistration {
        registered_at,
        expires_at,
        temporary_directory: registration.output.temporary_directory,
    })
}

fn validate_registered_artifact(
    root: &Path,
    artifact: &RegisteredArtifact,
) -> Result<(), TaskError> {
    let bytes = read_bounded_regular_file(&root.join(&artifact.path), MAXIMUM_PROMOTED_JSON_BYTES)?;
    let length = u64::try_from(bytes.len())
        .map_err(|_| TaskError::Audit("registered artifact length exceeds u64".to_owned()))?;
    if length != artifact.bytes || sha256_hex(&bytes) != artifact.sha256 {
        return Err(TaskError::Audit(format!(
            "registered STREAMS INFO artifact `{}` differs from its checkpoint",
            artifact.path
        )));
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
        let bytes = read_bounded_regular_file(&root.join(path), MAXIMUM_PROMOTED_JSON_BYTES)?;
        let actual_bytes = u64::try_from(bytes.len()).map_err(|_| {
            TaskError::Audit("STREAMS INFO implementation evidence length exceeds u64".to_owned())
        })?;
        if actual_bytes != expected_bytes || sha256_hex(&bytes) != expected_sha256 {
            return Err(TaskError::Audit(format!(
                "STREAMS INFO implementation evidence `{path}` differs from its checkpoint"
            )));
        }
    }
    Ok(())
}

fn validate_parser_evidence(root: &Path, evidence: &ParserEvidence) -> Result<(), TaskError> {
    for (path, expected_sha256) in [
        (
            evidence.outer_machine_path.as_str(),
            evidence.outer_machine_sha256.as_str(),
        ),
        (
            evidence.inner_machine_path.as_str(),
            evidence.inner_machine_sha256.as_str(),
        ),
        (
            evidence.xml_machine_path.as_str(),
            evidence.xml_machine_sha256.as_str(),
        ),
    ] {
        let bytes = read_bounded_regular_file(&root.join(path), MAXIMUM_PROMOTED_JSON_BYTES)?;
        if sha256_hex(&bytes) != expected_sha256 {
            return Err(TaskError::Audit(format!(
                "STREAMS INFO parser evidence `{path}` differs from its checkpoint"
            )));
        }
    }
    Ok(())
}

fn ensure_registration_active(
    registration: &ValidatedRegistration,
    now: OffsetDateTime,
) -> Result<(), TaskError> {
    if now < registration.registered_at || now > registration.expires_at {
        return Err(TaskError::Audit(
            "France SeedLink STREAMS INFO registration is outside its UTC validity window; no output, resolver, or socket was constructed"
                .to_owned(),
        ));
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
        .map_err(|source| TaskError::Io("inspect STREAMS INFO worktree", source))?;
    if !output.status.success() {
        return Err(TaskError::Audit(
            "git could not inspect the STREAMS INFO worktree".to_owned(),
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
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    use proptest::prelude::*;
    use serde_json::Value;
    use tempfile::{TempDir, tempdir};

    use super::{
        ATTEMPT_FILE_NAME, AttemptStore, CompatibilityRecord, DECISION_PATH, ExchangeAttempt,
        ExecutionContext, FIXTURE_GREETING, FIXTURE_XML, FailureRecord, FileAttemptStore,
        FixtureClock, FixtureConnector, FixtureProbe, FixtureResolver, HELLO_COMMAND, INFO_COMMAND,
        LIVE_REGISTRATION_PATH, MAXIMUM_PROMOTED_JSON_BYTES, MAXIMUM_TEMPORARY_JSON_BYTES,
        PREDECESSOR_RESULT_SHA256, RINGSERVER_V2020_INFO_DATA_OFFSET, SEEDLINK3_INFO_FRAME_BYTES,
        SEEDLINK3_INFO_MAX_FRAMES, SEEDLINK3_INFO_MAX_WIRE_BYTES, SEEDLINK3_INFO_RECORD_BYTES,
        StreamsInfoExchange, StreamsInfoTransport, TEMPORARY_SCHEMA_VERSION, TOTAL_TIMEOUT_NS,
        TemporaryObservation, ValidatedRegistration, build_fixture_info_response,
        ensure_registration_active, execute_and_write, fixture_first_address,
        load_live_registration, parse_response_summary, read_promoted_output,
        read_temporary_output, remaining_timeout, run_fixture, run_live, sha256_hex,
        validate_failure, validate_observation, validate_promoted_observation, worktree_is_clean,
    };
    use crate::{
        TaskError,
        provider_audit::https::{AuditStream, Connector, LiveClock, Resolver},
    };
    use time::OffsetDateTime;

    fn test_root() -> Result<TempDir, TaskError> {
        let root =
            tempdir().map_err(|source| TaskError::Io("create STREAMS INFO test root", source))?;
        fs::create_dir(root.path().join("target"))
            .map_err(|source| TaskError::Io("create STREAMS INFO test target", source))?;
        Ok(root)
    }

    fn fixture_arguments(temporary: &str, result: &str) -> impl Iterator<Item = OsString> {
        [
            OsString::from("--temporary-output"),
            OsString::from(temporary),
            OsString::from("--result-output"),
            OsString::from(result),
        ]
        .into_iter()
    }

    fn live_arguments() -> impl Iterator<Item = OsString> {
        [
            OsString::from("--registration"),
            OsString::from(LIVE_REGISTRATION_PATH),
            OsString::from("--temporary-output"),
            OsString::from("target/france-seedlink-streams-info-v1"),
        ]
        .into_iter()
    }

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    fn transport_for(
        greeting: &[u8],
        response: &[u8],
        allocation_limit: usize,
    ) -> (
        StreamsInfoTransport<FixtureResolver, FixtureConnector>,
        FixtureProbe,
        Arc<dyn LiveClock>,
    ) {
        let clock: Arc<dyn LiveClock> = Arc::new(FixtureClock::new());
        let probe = FixtureProbe::default();
        let resolver = FixtureResolver::new(probe.clone());
        let connector = FixtureConnector::new(greeting, response, probe.clone());
        let transport = StreamsInfoTransport::new(
            resolver,
            connector,
            Arc::clone(&clock),
            false,
            sha256_hex(FIXTURE_GREETING),
            allocation_limit,
        );
        (transport, probe, clock)
    }

    fn failure<'a>(
        attempt: &'a ExchangeAttempt,
        label: &str,
    ) -> Result<&'a FailureRecord, TaskError> {
        attempt.result.as_ref().err().ok_or_else(|| {
            TaskError::Audit(format!("{label} unexpectedly produced a successful result"))
        })
    }

    #[derive(Debug)]
    struct FaultResolver {
        error_kind: Option<io::ErrorKind>,
    }

    impl Resolver for FaultResolver {
        fn resolve(
            &mut self,
            _host: &str,
            _port: u16,
            _timeout: Duration,
        ) -> io::Result<Vec<SocketAddr>> {
            if let Some(kind) = self.error_kind {
                Err(io::Error::new(kind, "test resolver failure"))
            } else {
                Ok(vec![
                    fixture_first_address(),
                    super::fixture_second_address(),
                ])
            }
        }
    }

    #[derive(Debug)]
    struct FaultConnector {
        connect_error_kind: Option<io::ErrorKind>,
        response: Vec<u8>,
        peer: SocketAddr,
        read_error_at: Option<usize>,
        write_error_at: Option<usize>,
    }

    impl Connector for FaultConnector {
        type Stream = FaultStream;

        fn connect(
            &mut self,
            _address: SocketAddr,
            _timeout: Duration,
        ) -> io::Result<Self::Stream> {
            if let Some(kind) = self.connect_error_kind {
                return Err(io::Error::new(kind, "test connector failure"));
            }
            Ok(FaultStream {
                response: self.response.clone(),
                position: 0,
                peer: self.peer,
                read_error_at: self.read_error_at,
                write_error_at: self.write_error_at,
                written: 0,
            })
        }
    }

    #[derive(Debug)]
    struct FaultStream {
        response: Vec<u8>,
        position: usize,
        peer: SocketAddr,
        read_error_at: Option<usize>,
        write_error_at: Option<usize>,
        written: usize,
    }

    impl Read for FaultStream {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if self.read_error_at.is_some_and(|at| self.position >= at) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "test read timeout"));
            }
            let remaining = self.response.get(self.position..).unwrap_or_default();
            let count = remaining.len().min(output.len()).min(17);
            if count == 0 {
                return Ok(0);
            }
            output[..count].copy_from_slice(&remaining[..count]);
            self.position = self.position.saturating_add(count);
            Ok(count)
        }
    }

    impl Write for FaultStream {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            if self.write_error_at.is_some_and(|at| self.written >= at) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "test write timeout",
                ));
            }
            let count = input.len().min(2);
            self.written = self.written.saturating_add(count);
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl AuditStream for FaultStream {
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

    fn fault_transport(
        resolver_error: Option<io::ErrorKind>,
        connect_error: Option<io::ErrorKind>,
        peer: SocketAddr,
        response: &[u8],
        read_error_at: Option<usize>,
        write_error_at: Option<usize>,
    ) -> StreamsInfoTransport<FaultResolver, FaultConnector> {
        StreamsInfoTransport::new(
            FaultResolver {
                error_kind: resolver_error,
            },
            FaultConnector {
                connect_error_kind: connect_error,
                response: response.to_vec(),
                peer,
                read_error_at,
                write_error_at,
            },
            Arc::new(FixtureClock::new()),
            false,
            sha256_hex(FIXTURE_GREETING),
            SEEDLINK3_INFO_MAX_WIRE_BYTES,
        )
    }

    #[test]
    fn fixture_promotes_canonical_no_retention_result() -> Result<(), TaskError> {
        let root = test_root()?;
        run_fixture(
            root.path(),
            fixture_arguments("target/attempt-one", "target/result-one.json"),
        )?;
        run_fixture(
            root.path(),
            fixture_arguments("target/attempt-two", "target/result-two.json"),
        )?;
        let first = fs::read(root.path().join("target/result-one.json"))
            .map_err(|source| TaskError::Io("read first STREAMS INFO result", source))?;
        let second = fs::read(root.path().join("target/result-two.json"))
            .map_err(|source| TaskError::Io("read second STREAMS INFO result", source))?;
        assert_eq!(first, second);
        assert!(!root.path().join("target/attempt-one").exists());
        assert!(!root.path().join("target/attempt-two").exists());

        let result = read_promoted_output(&root.path().join("target/result-one.json"))?;
        let compatibility =
            result.attempt.compatibility.as_ref().ok_or_else(|| {
                TaskError::Audit("fixture result omitted compatibility".to_owned())
            })?;
        assert_eq!(
            result.schema_version,
            "eew.france-seedlink-streams-info-observation/1"
        );
        assert_eq!(result.attempt.schema_version, TEMPORARY_SCHEMA_VERSION);
        assert_eq!(compatibility.unqualified_station_element_count, 1);
        assert_eq!(compatibility.unqualified_stream_element_count, 2);
        assert_eq!(compatibility.info_frames, 2);
        assert_eq!(
            compatibility.info_wire_bytes,
            2 * SEEDLINK3_INFO_FRAME_BYTES
        );
        assert_eq!(result.attempt.lineage.decision_path, DECISION_PATH);
        assert_eq!(
            result.attempt.lineage.predecessor_result_sha256,
            PREDECESSOR_RESULT_SHA256
        );
        assert_eq!(
            result.attempt.request.hello_command_sha256,
            sha256_hex(HELLO_COMMAND)
        );
        assert_eq!(
            result.attempt.request.info_command_sha256,
            sha256_hex(INFO_COMMAND)
        );
        assert!(result.cleanup.temporary_directory_absent);
        for forbidden in [
            b"Project Fixture".as_slice(),
            b"SeedLink v3.1 (project-authored INFO fixture)".as_slice(),
            b"AAA".as_slice(),
            b"BHZ".as_slice(),
            b"2024-02-29".as_slice(),
            b"SLINFO".as_slice(),
            b"<?xml".as_slice(),
        ] {
            assert!(!contains_bytes(&first, forbidden));
        }
        Ok(())
    }

    #[test]
    fn exact_final_frame_stops_reading_and_drops_the_connection() -> Result<(), TaskError> {
        let response = build_fixture_info_response(FIXTURE_XML.as_bytes())?;
        let mut response_with_trailing = response.clone();
        response_with_trailing.extend_from_slice(b"forbidden trailing provider bytes");
        let (mut transport, probe, _clock) = transport_for(
            FIXTURE_GREETING,
            &response_with_trailing,
            SEEDLINK3_INFO_MAX_WIRE_BYTES,
        );
        let attempt = transport.exchange(TOTAL_TIMEOUT_NS);
        assert!(attempt.result.is_ok());
        let state = probe
            .inner
            .lock()
            .map_err(|_| TaskError::Audit("fixture probe lock was poisoned".to_owned()))?;
        assert_eq!(
            state.response_bytes_read,
            FIXTURE_GREETING.len() + response.len()
        );
        assert_eq!(state.stream_drops, 1);
        assert_eq!(state.connector_calls, [fixture_first_address()]);
        Ok(())
    }

    #[test]
    fn greeting_mismatch_stops_before_info_and_retains_no_text() -> Result<(), TaskError> {
        let response = build_fixture_info_response(FIXTURE_XML.as_bytes())?;
        let changed = b"SeedLink v3.1 (changed fixture)\r\nDifferent organization\r\n";
        let (mut transport, probe, _clock) =
            transport_for(changed, &response, SEEDLINK3_INFO_MAX_WIRE_BYTES);
        let attempt = transport.exchange(TOTAL_TIMEOUT_NS);
        let failure = failure(&attempt, "changed greeting")?;
        assert_eq!(failure.stage, "greeting_validation");
        assert_eq!(failure.category, "greeting_identity_mismatch");
        assert_eq!(attempt.transport.info_write_attempts, 0);
        assert_eq!(attempt.transport.info_frame_read_attempts, 0);
        let state = probe
            .inner
            .lock()
            .map_err(|_| TaskError::Audit("fixture probe lock was poisoned".to_owned()))?;
        assert_eq!(state.writes, HELLO_COMMAND);
        assert_eq!(state.connector_calls, [fixture_first_address()]);
        assert_eq!(state.stream_drops, 1);
        Ok(())
    }

    #[test]
    fn dns_connect_peer_write_read_and_total_failures_are_typed_without_retry()
    -> Result<(), TaskError> {
        let response = build_fixture_info_response(FIXTURE_XML.as_bytes())?;
        let mut complete_response = Vec::with_capacity(FIXTURE_GREETING.len() + response.len());
        complete_response.extend_from_slice(FIXTURE_GREETING);
        complete_response.extend_from_slice(&response);

        let mut dns = fault_transport(
            Some(io::ErrorKind::TimedOut),
            None,
            fixture_first_address(),
            &complete_response,
            None,
            None,
        );
        let dns_attempt = dns.exchange(TOTAL_TIMEOUT_NS);
        let dns_failure = failure(&dns_attempt, "DNS timeout")?;
        assert_eq!(dns_failure.category, "dns_failure");
        assert_eq!(dns_failure.io_kind.as_deref(), Some("timed_out"));
        assert_eq!(dns_attempt.transport.address_attempts, 0);

        let mut connect = fault_transport(
            None,
            Some(io::ErrorKind::TimedOut),
            fixture_first_address(),
            &complete_response,
            None,
            None,
        );
        let connect_attempt = connect.exchange(TOTAL_TIMEOUT_NS);
        let connect_failure = failure(&connect_attempt, "connect timeout")?;
        assert_eq!(connect_failure.category, "connect_failure");
        assert_eq!(connect_failure.io_kind.as_deref(), Some("timed_out"));
        assert_eq!(connect_attempt.transport.address_attempts, 1);
        assert_eq!(connect_attempt.transport.connections_opened, 0);

        let mut peer = fault_transport(
            None,
            None,
            super::fixture_second_address(),
            &complete_response,
            None,
            None,
        );
        let peer_attempt = peer.exchange(TOTAL_TIMEOUT_NS);
        assert_eq!(
            failure(&peer_attempt, "peer mismatch")?.category,
            "peer_address_mismatch"
        );
        assert_eq!(peer_attempt.transport.hello_write_attempts, 0);

        let mut hello_write = fault_transport(
            None,
            None,
            fixture_first_address(),
            &complete_response,
            None,
            Some(0),
        );
        let hello_write_attempt = hello_write.exchange(TOTAL_TIMEOUT_NS);
        let hello_write_failure = failure(&hello_write_attempt, "HELLO write timeout")?;
        assert_eq!(hello_write_failure.category, "command_write_failure");
        assert_eq!(hello_write_failure.io_kind.as_deref(), Some("timed_out"));
        assert_eq!(hello_write_attempt.transport.greeting_line_read_attempts, 0);

        let mut greeting_read = fault_transport(
            None,
            None,
            fixture_first_address(),
            &complete_response,
            Some(0),
            None,
        );
        let greeting_read_attempt = greeting_read.exchange(TOTAL_TIMEOUT_NS);
        let greeting_read_failure = failure(&greeting_read_attempt, "greeting read timeout")?;
        assert_eq!(greeting_read_failure.category, "greeting_read_failure");
        assert_eq!(greeting_read_failure.io_kind.as_deref(), Some("timed_out"));
        assert_eq!(greeting_read_attempt.transport.info_write_attempts, 0);

        let mut info_write = fault_transport(
            None,
            None,
            fixture_first_address(),
            &complete_response,
            None,
            Some(HELLO_COMMAND.len()),
        );
        let info_write_attempt = info_write.exchange(TOTAL_TIMEOUT_NS);
        let info_write_failure = failure(&info_write_attempt, "INFO write timeout")?;
        assert_eq!(info_write_failure.stage, "info_write");
        assert_eq!(info_write_failure.category, "command_write_failure");
        assert_eq!(info_write_attempt.transport.info_frame_read_attempts, 0);

        let mut info_read = fault_transport(
            None,
            None,
            fixture_first_address(),
            &complete_response,
            Some(FIXTURE_GREETING.len()),
            None,
        );
        let info_read_attempt = info_read.exchange(TOTAL_TIMEOUT_NS);
        let info_read_failure = failure(&info_read_attempt, "INFO read timeout")?;
        assert_eq!(info_read_failure.category, "info_read_failure");
        assert_eq!(info_read_failure.io_kind.as_deref(), Some("timed_out"));
        assert_eq!(info_read_attempt.transport.retries, 0);
        assert_eq!(info_read_attempt.transport.alternate_address_attempts, 0);

        let mut total = fault_transport(
            None,
            None,
            fixture_first_address(),
            &complete_response,
            None,
            None,
        );
        let total_attempt = total.exchange(0);
        assert_eq!(
            failure(&total_attempt, "total timeout")?.category,
            "total_timeout"
        );
        assert_eq!(total_attempt.transport.dns_queries, 0);
        Ok(())
    }

    #[test]
    fn stream_closure_finalizes_strict_content_free_failure_evidence() -> Result<(), TaskError> {
        let root = test_root()?;
        let output = root.path().join("target/truncated-attempt");
        let mut response = build_fixture_info_response(FIXTURE_XML.as_bytes())?;
        let removed = response.pop();
        assert!(removed.is_some());
        let (mut transport, _probe, clock) =
            transport_for(FIXTURE_GREETING, &response, SEEDLINK3_INFO_MAX_WIRE_BYTES);
        let mut store = FileAttemptStore;
        let result = execute_and_write(
            &output,
            &ExecutionContext::fixture(),
            clock.as_ref(),
            &mut transport,
            &mut store,
        );
        assert!(result.is_err());
        let observation = read_temporary_output(&output)?;
        let failure = observation
            .failure
            .as_ref()
            .ok_or_else(|| TaskError::Audit("truncated attempt omitted failure".to_owned()))?;
        assert_eq!(failure.category, "incomplete_info_frame");
        assert!(observation.compatibility.is_none());
        assert!(!observation.retention.hashes_and_unqualified_counts_retained);
        let bytes = fs::read(output.join(ATTEMPT_FILE_NAME))
            .map_err(|source| TaskError::Io("read truncated STREAMS INFO attempt", source))?;
        assert!(!contains_bytes(&bytes, b"Project Fixture"));
        assert!(!contains_bytes(&bytes, b"AAA"));
        assert!(!contains_bytes(&bytes, b"BHZ"));
        assert!(!contains_bytes(&bytes, b"SLINFO"));
        Ok(())
    }

    #[test]
    fn strict_outer_inner_error_and_xml_failures_are_distinct() -> Result<(), TaskError> {
        let response = build_fixture_info_response(FIXTURE_XML.as_bytes())?;
        let greeting = super::GreetingSummary {
            response_bytes: FIXTURE_GREETING.len(),
            response_sha256: sha256_hex(FIXTURE_GREETING),
        };

        let mut outer = response.clone();
        outer[0] = b'X';
        let outer_failure = parse_response_summary(&outer, &greeting)
            .err()
            .ok_or_else(|| TaskError::Audit("invalid outer frame passed".to_owned()))?;
        assert_eq!(outer_failure.category, "strict_transport_rejection");

        let mut inner = response;
        inner[8 + 8] = b'X';
        let inner_failure = parse_response_summary(&inner, &greeting)
            .err()
            .ok_or_else(|| TaskError::Audit("invalid inner record passed".to_owned()))?;
        assert_eq!(inner_failure.category, "strict_transport_rejection");

        let error_xml = build_fixture_info_response(b"<not-the-producer-shape/>")?;
        let xml_failure = parse_response_summary(&error_xml, &greeting)
            .err()
            .ok_or_else(|| TaskError::Audit("invalid XML passed".to_owned()))?;
        assert_eq!(xml_failure.category, "strict_xml_rejection");

        let mut error_record = build_fixture_info_response(FIXTURE_XML.as_bytes())?;
        error_record[8 + 15..8 + 18].copy_from_slice(b"ERR");
        let error_failure = parse_response_summary(&error_record, &greeting)
            .err()
            .ok_or_else(|| TaskError::Audit("ERR channel passed".to_owned()))?;
        assert_eq!(error_failure.category, "strict_transport_rejection");
        Ok(())
    }

    #[test]
    fn allocation_and_missing_final_bounds_fail_explicitly() -> Result<(), TaskError> {
        let response = build_fixture_info_response(FIXTURE_XML.as_bytes())?;
        let (mut allocation_transport, _probe, _clock) =
            transport_for(FIXTURE_GREETING, &response, SEEDLINK3_INFO_FRAME_BYTES - 1);
        let allocation_attempt = allocation_transport.exchange(TOTAL_TIMEOUT_NS);
        assert_eq!(
            failure(&allocation_attempt, "allocation bound")?.category,
            "allocation_failure"
        );
        assert_eq!(allocation_attempt.transport.info_frames_completed, 0);

        let mut continued_frame = [0_u8; SEEDLINK3_INFO_FRAME_BYTES];
        continued_frame[..6].copy_from_slice(b"SLINFO");
        continued_frame[6] = b' ';
        continued_frame[7] = b'*';
        let mut response = Vec::new();
        response
            .try_reserve_exact(SEEDLINK3_INFO_MAX_WIRE_BYTES)
            .map_err(|source| {
                TaskError::Audit(format!("reserve maximum test response: {source}"))
            })?;
        for _ in 0..SEEDLINK3_INFO_MAX_FRAMES {
            response.extend_from_slice(&continued_frame);
        }
        let (mut maximum_transport, _probe, _clock) =
            transport_for(FIXTURE_GREETING, &response, SEEDLINK3_INFO_MAX_WIRE_BYTES);
        let maximum_attempt = maximum_transport.exchange(TOTAL_TIMEOUT_NS);
        assert_eq!(
            failure(&maximum_attempt, "missing final marker")?.category,
            "missing_final_frame"
        );
        assert_eq!(
            maximum_attempt.transport.info_frames_completed,
            SEEDLINK3_INFO_MAX_FRAMES
        );
        assert_eq!(
            maximum_attempt.transport.info_wire_bytes_received,
            SEEDLINK3_INFO_MAX_WIRE_BYTES
        );
        Ok(())
    }

    struct FailingFinalizeStore;

    impl AttemptStore for FailingFinalizeStore {
        fn reserve(&mut self, output: &std::path::Path) -> Result<(), TaskError> {
            fs::create_dir(output)
                .map_err(|source| TaskError::Io("reserve failing test store", source))
        }

        fn finalize(
            &mut self,
            _output: &std::path::Path,
            _observation: &TemporaryObservation,
        ) -> Result<(), TaskError> {
            Err(TaskError::Io(
                "simulated STREAMS INFO storage failure",
                io::Error::other("simulated storage failure"),
            ))
        }
    }

    #[test]
    fn simulated_storage_failure_leaves_a_nonreusable_reserved_directory() -> Result<(), TaskError>
    {
        let root = test_root()?;
        let output = root.path().join("target/storage-failure");
        let response = build_fixture_info_response(FIXTURE_XML.as_bytes())?;
        let (mut transport, _probe, clock) =
            transport_for(FIXTURE_GREETING, &response, SEEDLINK3_INFO_MAX_WIRE_BYTES);
        let mut store = FailingFinalizeStore;
        let result = execute_and_write(
            &output,
            &ExecutionContext::fixture(),
            clock.as_ref(),
            &mut transport,
            &mut store,
        );
        assert!(result.is_err());
        assert!(output.is_dir());
        assert!(read_temporary_output(&output).is_err());
        assert!(fs::create_dir(&output).is_err());
        Ok(())
    }

    struct NeverExchange {
        called: Arc<AtomicBool>,
    }

    impl StreamsInfoExchange for NeverExchange {
        fn exchange(&mut self, _deadline_monotonic_ns: u64) -> ExchangeAttempt {
            self.called.store(true, Ordering::SeqCst);
            ExchangeAttempt::failed(
                super::TransportRecord::initial(false),
                FailureRecord::new("deadline", "total_timeout"),
            )
        }
    }

    struct FailingReserveStore;

    impl AttemptStore for FailingReserveStore {
        fn reserve(&mut self, _output: &std::path::Path) -> Result<(), TaskError> {
            Err(TaskError::Io(
                "simulated STREAMS INFO reservation failure",
                io::Error::other("simulated reservation failure"),
            ))
        }

        fn finalize(
            &mut self,
            _output: &std::path::Path,
            _observation: &TemporaryObservation,
        ) -> Result<(), TaskError> {
            Err(TaskError::Audit(
                "finalize must not run after reservation failure".to_owned(),
            ))
        }
    }

    #[test]
    fn reservation_failure_stops_before_exchange_construction() -> Result<(), TaskError> {
        let root = test_root()?;
        let called = Arc::new(AtomicBool::new(false));
        let mut exchange = NeverExchange {
            called: Arc::clone(&called),
        };
        let mut store = FailingReserveStore;
        let result = execute_and_write(
            &root.path().join("target/reservation-failure"),
            &ExecutionContext::fixture(),
            &FixtureClock::new(),
            &mut exchange,
            &mut store,
        );
        assert!(result.is_err());
        assert!(!called.load(Ordering::SeqCst));
        Ok(())
    }

    #[test]
    fn strict_attempt_and_promoted_readers_reject_mutation() -> Result<(), TaskError> {
        let root = test_root()?;
        let output = root.path().join("target/strict-attempt");
        let response = build_fixture_info_response(FIXTURE_XML.as_bytes())?;
        let (mut transport, _probe, clock) =
            transport_for(FIXTURE_GREETING, &response, SEEDLINK3_INFO_MAX_WIRE_BYTES);
        let mut store = FileAttemptStore;
        execute_and_write(
            &output,
            &ExecutionContext::fixture(),
            clock.as_ref(),
            &mut transport,
            &mut store,
        )?;
        let observation = read_temporary_output(&output)?;
        let mut unknown = serde_json::to_value(&observation).map_err(|source| {
            TaskError::Audit(format!("serialize unknown-field test: {source}"))
        })?;
        let object = unknown
            .as_object_mut()
            .ok_or_else(|| TaskError::Audit("attempt did not serialize as an object".to_owned()))?;
        object.insert("unknown".to_owned(), Value::Bool(true));
        assert!(serde_json::from_value::<TemporaryObservation>(unknown).is_err());

        let mut unsupported = observation.clone();
        unsupported.schema_version = "unsupported".to_owned();
        assert!(validate_observation(&unsupported).is_err());
        fs::write(output.join("unexpected"), b"x")
            .map_err(|source| TaskError::Io("write unexpected attempt entry", source))?;
        assert!(read_temporary_output(&output).is_err());

        let incomplete = root.path().join("target/incomplete-attempt");
        fs::create_dir(&incomplete)
            .map_err(|source| TaskError::Io("create incomplete attempt", source))?;
        fs::write(incomplete.join("attempt.json.partial"), b"{}")
            .map_err(|source| TaskError::Io("write incomplete attempt", source))?;
        assert!(read_temporary_output(&incomplete).is_err());

        run_fixture(
            root.path(),
            fixture_arguments("target/promote-attempt", "target/promoted.json"),
        )?;
        let mut promoted = read_promoted_output(&root.path().join("target/promoted.json"))?;
        let compatibility = promoted.attempt.compatibility.as_mut().ok_or_else(|| {
            TaskError::Audit("promoted attempt omitted compatibility before mutation".to_owned())
        })?;
        compatibility.info_wire_sha256 = "0".repeat(64);
        assert!(validate_promoted_observation(&promoted).is_err());
        let mut promoted = read_promoted_output(&root.path().join("target/promoted.json"))?;
        promoted.cleanup.raw_provider_bytes_retained = true;
        assert!(validate_promoted_observation(&promoted).is_err());
        assert!(!promoted.attempt.qualification.any_true());
        Ok(())
    }

    #[test]
    fn live_mode_missing_or_tampered_registration_and_deadlines_fail_closed()
    -> Result<(), TaskError> {
        let root = test_root()?;
        let error = run_live(root.path(), live_arguments())
            .err()
            .ok_or_else(|| {
                TaskError::Audit("missing registration unexpectedly passed".to_owned())
            })?;
        assert!(
            error
                .to_string()
                .contains("inspect bounded STREAMS INFO file")
        );
        assert!(
            !root
                .path()
                .join("target/france-seedlink-streams-info-v1")
                .exists()
        );

        let registration_path = root.path().join(LIVE_REGISTRATION_PATH);
        let parent = registration_path
            .parent()
            .ok_or_else(|| TaskError::Audit("registration path omitted parent".to_owned()))?;
        fs::create_dir_all(parent)
            .map_err(|source| TaskError::Io("create tampered registration parent", source))?;
        fs::write(&registration_path, b"{}\n")
            .map_err(|source| TaskError::Io("write tampered registration", source))?;
        assert!(load_live_registration(root.path(), &registration_path).is_err());

        let active = ValidatedRegistration {
            registered_at: OffsetDateTime::UNIX_EPOCH,
            expires_at: OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(10),
            temporary_directory: "target/unused".to_owned(),
        };
        assert!(ensure_registration_active(&active, OffsetDateTime::UNIX_EPOCH).is_ok());
        assert!(
            ensure_registration_active(
                &active,
                OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(11)
            )
            .is_err()
        );
        assert_eq!(
            remaining_timeout(TOTAL_TIMEOUT_NS, TOTAL_TIMEOUT_NS)
                .err()
                .ok_or_else(|| TaskError::Audit("expired timeout passed".to_owned()))?
                .category,
            "total_timeout"
        );
        Ok(())
    }

    #[test]
    fn compiled_registration_and_evidence_identities_are_frozen() {
        assert_eq!(
            super::LIVE_REGISTRATION_SHA256,
            "0fc430e01965a582b7ac5bb8317025d83329dfda2885553be563ebbfae7b9626"
        );
        assert_eq!(
            super::IMPLEMENTATION_CHECKPOINT_COMMIT,
            "c6340df67e0e92ac969430edba3e0c570e901e1f"
        );
        assert_eq!(
            super::EVIDENCE_CHECKPOINT_COMMIT,
            "b5ec900fa9ce40ab3a00b2d9bd253c2babd07758"
        );
        assert_eq!(super::IMPLEMENTATION_MACHINE_EVIDENCE_BYTES, 18_336);
        assert_eq!(super::IMPLEMENTATION_HUMAN_EVIDENCE_BYTES, 8_159);
        assert_eq!(super::IMPLEMENTATION_NEXTEST_TESTS, 219);
        assert_eq!(super::LIVE_REGISTRATION_SHA256.len(), 64);
        assert_eq!(super::IMPLEMENTATION_MACHINE_EVIDENCE_SHA256.len(), 64);
        assert_eq!(super::IMPLEMENTATION_HUMAN_EVIDENCE_SHA256.len(), 64);
    }

    #[test]
    fn dirty_worktree_probe_rejects_untracked_state() -> Result<(), TaskError> {
        let root =
            tempdir().map_err(|source| TaskError::Io("create dirty-worktree root", source))?;
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(root.path())
            .status()
            .map_err(|source| TaskError::Io("initialize dirty-worktree repository", source))?;
        if !status.success() {
            return Err(TaskError::Audit(
                "git init failed in dirty-worktree test".to_owned(),
            ));
        }
        assert!(worktree_is_clean(root.path())?);
        fs::write(root.path().join("untracked"), b"not clean")
            .map_err(|source| TaskError::Io("write dirty-worktree marker", source))?;
        assert!(!worktree_is_clean(root.path())?);
        Ok(())
    }

    #[test]
    fn failure_schema_rejects_unknown_or_content_bearing_categories() {
        assert!(
            validate_failure(&FailureRecord::new("info_read", "incomplete_info_frame")).is_ok()
        );
        assert!(validate_failure(&FailureRecord::new("provider", "secret response text")).is_err());
        assert!(
            validate_failure(&FailureRecord::new_with_io_kind(
                "dns",
                "dns_failure",
                "provider.example secret"
            ))
            .is_err()
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        #[test]
        fn arbitrary_bounded_partial_io_preserves_the_canonical_summary(
            read_chunk in 1_usize..=64,
            write_chunk in 1_usize..=13,
        ) {
            let response = build_fixture_info_response(FIXTURE_XML.as_bytes())
                .map_err(|error| TestCaseError::fail(error.to_string()))?;
            let clock: Arc<dyn LiveClock> = Arc::new(FixtureClock::new());
            let probe = FixtureProbe::default();
            let resolver = FixtureResolver::new(probe.clone());
            let connector = FixtureConnector::with_chunks(
                FIXTURE_GREETING,
                &response,
                probe,
                read_chunk,
                write_chunk,
            );
            let mut transport = StreamsInfoTransport::new(
                resolver,
                connector,
                clock,
                false,
                sha256_hex(FIXTURE_GREETING),
                SEEDLINK3_INFO_MAX_WIRE_BYTES,
            );
            let attempt = transport.exchange(TOTAL_TIMEOUT_NS);
            let summary: CompatibilityRecord = attempt.result
                .map_err(|failure| TestCaseError::fail(format!("unexpected failure: {failure:?}")))?;
            prop_assert_eq!(summary.unqualified_station_element_count, 1);
            prop_assert_eq!(summary.unqualified_stream_element_count, 2);
            prop_assert_eq!(summary.info_wire_sha256, sha256_hex(&response));
        }
    }

    #[test]
    fn implementation_limits_remain_bound_to_parser_constants() {
        assert_eq!(SEEDLINK3_INFO_MAX_WIRE_BYTES, 266_240);
        assert_eq!(SEEDLINK3_INFO_MAX_FRAMES, 512);
        assert_eq!(SEEDLINK3_INFO_FRAME_BYTES, 520);
        assert_eq!(SEEDLINK3_INFO_RECORD_BYTES, 512);
        assert_eq!(RINGSERVER_V2020_INFO_DATA_OFFSET, 56);
        let temporary_bound = MAXIMUM_TEMPORARY_JSON_BYTES;
        let promoted_bound = MAXIMUM_PROMOTED_JSON_BYTES;
        assert!(temporary_bound < promoted_bound);
    }
}
