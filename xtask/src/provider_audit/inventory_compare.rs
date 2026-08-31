use std::{
    cell::Cell,
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fmt, fs,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    net::IpAddr,
    path::{Component, Path, PathBuf},
    process::Command,
    rc::Rc,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use self::parser::{
    InventoryRow, ParseLimits, REGISTERED_CHANNEL_FAMILIES, channel_family, parse_channel_text,
    validate_inventory_row,
};
use crate::{
    TaskError,
    parser_caller_limits::{
        SELECTED_INVENTORY_MAXIMUM_LINE_BYTES as MAXIMUM_LINE_BYTES,
        SELECTED_LARGE_MAXIMUM_INVENTORY_ROWS as MAXIMUM_ROWS,
        SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES as MAXIMUM_RESPONSE_BYTES,
    },
};

pub(crate) use crate::provider_audit::http1;
pub(crate) mod live;
pub(crate) mod parser;

const REGISTRATION_SCHEMA_VERSION: &str = "eew.region-inventory-comparison-registration/1";
const OBSERVATION_SCHEMA_VERSION: &str = "eew.region-inventory-comparison-observation/1";
const PROTOCOL_VERSION: &str = "eew.region-inventory-comparison-protocol/1";
const REGISTRATION_ID: &str = "iteration-0-geonet-nz-geofon-cx-inventory-comparison-2026-08-12";
const REGISTRATION_PATH: &str =
    "internal/audits/2026-08-12-two-region-inventory-comparison-registration.json";
const REGISTRATION_SHA256: &str =
    "fdbc36c8a1f2c68fb0df3ff9434f934e617ecd43ec4e7587e2dfb64a04e9d103";
const OUTPUT_DIRECTORY: &str = "internal/evidence/reports";
const FIXTURE_EXECUTION_MODE: &str = "synthetic_fixture";
const EVIDENCE_CLASS: &str = "component_only";
const COMPARISON_VERDICT: &str = "insufficient_evidence";
const REFERENCE_START: &str = "2026-08-12T00:00:00Z";
const REFERENCE_END: &str = "2026-08-13T00:00:00Z";
const FIXTURE_CLOCK_START: &str = "2026-08-12T23:30:00Z";
const USER_AGENT: &str = "eew-iteration0-inventory-compare/0.1";
const ACCEPT: &str = "text/plain";
const ACCEPT_ENCODING: &str = "identity";
const MAXIMUM_REGISTRATION_BYTES: u64 = 65_536;
const MAXIMUM_OBSERVATION_BYTES: usize = 67_108_864;
const MAXIMUM_TOTAL_RESPONSE_BYTES: usize = 16_777_216;
const CANDIDATE_DEADLINE_NS: u64 = 45_000_000_000;
const TOTAL_DEADLINE_NS: u64 = 90_000_000_000;
const CONNECT_TIMEOUT_SECONDS: u64 = 10;
const READ_TIMEOUT_SECONDS: u64 = 15;
const FIXTURE_REQUEST_DURATION_NS: u64 = 5_000_000;
const EMPTY_BYTES_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[derive(Debug, Clone, Copy)]
struct ExpectedCandidate {
    candidate_id: &'static str,
    provider: &'static str,
    network: &'static str,
    host: &'static str,
    url: &'static str,
    request_sha256: &'static str,
    fixture_path: &'static str,
}

const EXPECTED_CANDIDATES: [ExpectedCandidate; 2] = [
    ExpectedCandidate {
        candidate_id: "aotearoa_new_zealand_geonet_nrt",
        provider: "GeoNet",
        network: "NZ",
        host: "service-nrt.geonet.org.nz",
        url: "https://service-nrt.geonet.org.nz/fdsnws/station/1/query?network=NZ&channel=BH%3F%2CHH%3F%2CBN%3F%2CHN%3F&starttime=2026-08-12T00%3A00%3A00Z&endtime=2026-08-13T00%3A00%3A00Z&level=channel&includerestricted=false&format=text&nodata=204",
        request_sha256: "32453fd51ce17433f4ed16a97d25b2c5c448c96b6a4301d67f888f9854544e21",
        fixture_path: "tests/fixtures/inventory-compare/geonet-nz.txt",
    },
    ExpectedCandidate {
        candidate_id: "northern_chile_ipoc_geofon",
        provider: "GEOFON Data Centre",
        network: "CX",
        host: "geofon.gfz.de",
        url: "https://geofon.gfz.de/fdsnws/station/1/query?network=CX&channel=BH%3F%2CHH%3F%2CBN%3F%2CHN%3F&starttime=2026-08-12T00%3A00%3A00Z&endtime=2026-08-13T00%3A00%3A00Z&level=channel&includerestricted=false&format=text&nodata=204",
        request_sha256: "d573ddcbbc0ea5be92c0680f83b350ab17330879246bfc96f1573e3313a75101",
        fixture_path: "tests/fixtures/inventory-compare/geofon-cx.txt",
    },
];

pub(crate) fn run_live(
    root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let arguments = parse_arguments(root, arguments)?;
    if arguments.registration != root.join(REGISTRATION_PATH) {
        return live::run(root, arguments);
    }
    let registration = load_registration(root, &arguments.registration)?;
    validate_new_output(root, &arguments.output)?;
    if !registration.execution_authorized {
        return Err(TaskError::Audit(
            "the frozen inventory-comparison registration is not authorized; no DNS lookup, network request, or output write was attempted"
                .to_owned(),
        ));
    }
    Err(TaskError::Audit(
        "live HTTPS transport is intentionally absent from this locally bounded milestone"
            .to_owned(),
    ))
}

pub(crate) fn run_fixture(
    root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let arguments = parse_arguments(root, arguments)?;
    if live::is_successor_registration(root, &arguments.registration) {
        return live::run_successor_fixture(root, arguments);
    }
    let registration = load_registration(root, &arguments.registration)?;
    validate_new_output(root, &arguments.output)?;
    let git = read_git_state(root)?;
    let clock = ManualClock::new(parse_utc(FIXTURE_CLOCK_START, "fixture clock start")?);
    let mut transport = FixtureTransport::new(root.to_path_buf(), clock.clone());
    let observation = execute_fixture_comparison(&registration, &git, &clock, &mut transport)?;
    write_validated_observation(root, &arguments.output, &observation)
}

#[derive(Debug)]
struct Arguments {
    registration: PathBuf,
    output: PathBuf,
}

fn parse_arguments(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<Arguments, TaskError> {
    if arguments.next().as_deref() != Some(OsStr::new("--registration")) {
        return Err(TaskError::Usage);
    }
    let registration = arguments.next().ok_or(TaskError::Usage)?;
    if arguments.next().as_deref() != Some(OsStr::new("--output")) {
        return Err(TaskError::Usage);
    }
    let output = arguments.next().ok_or(TaskError::Usage)?;
    if arguments.next().is_some() {
        return Err(TaskError::Usage);
    }
    Ok(Arguments {
        registration: resolve_workspace_path(root, Path::new(&registration))?,
        output: resolve_workspace_path(root, Path::new(&output))?,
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
        return Err(TaskError::Audit("path must name a file".to_owned()));
    }
    Ok(root.join(normalized))
}

#[derive(Debug)]
struct RegistrationContract {
    registration_sha256: String,
    execution_authorized: bool,
    reference_start: OffsetDateTime,
    reference_end: OffsetDateTime,
}

fn load_registration(root: &Path, path: &Path) -> Result<RegistrationContract, TaskError> {
    let expected_path = root.join(REGISTRATION_PATH);
    if path != expected_path {
        return Err(TaskError::Audit(format!(
            "this executor accepts only the frozen registration `{REGISTRATION_PATH}`"
        )));
    }
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| TaskError::Io("inspect inventory-comparison registration", source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(format!(
            "registration `{}` must be a regular non-symlink file",
            path.display()
        )));
    }
    if metadata.len() > MAXIMUM_REGISTRATION_BYTES {
        return Err(TaskError::Audit(format!(
            "registration has {} bytes; maximum is {MAXIMUM_REGISTRATION_BYTES}",
            metadata.len()
        )));
    }
    let bytes = read_bounded_file(path, MAXIMUM_REGISTRATION_BYTES)
        .map_err(|source| TaskError::Io("read inventory-comparison registration", source))?;
    let registration_length = u64::try_from(bytes.len()).map_err(|_| {
        TaskError::Audit("registration length does not fit the validation schema".to_owned())
    })?;
    if registration_length > MAXIMUM_REGISTRATION_BYTES {
        return Err(TaskError::Audit(
            "registration grew beyond its byte limit while being read".to_owned(),
        ));
    }
    let actual_sha256 = sha256_hex(&bytes);
    if actual_sha256 != REGISTRATION_SHA256 {
        return Err(TaskError::Audit(format!(
            "frozen registration SHA-256 mismatch: expected {REGISTRATION_SHA256}, found {actual_sha256}"
        )));
    }
    let document: Value = serde_json::from_slice(&bytes).map_err(|source| {
        TaskError::Audit(format!("parse inventory-comparison registration: {source}"))
    })?;
    validate_registration_document(&document)?;
    Ok(RegistrationContract {
        registration_sha256: actual_sha256,
        execution_authorized: false,
        reference_start: parse_utc(REFERENCE_START, "reference start")?,
        reference_end: parse_utc(REFERENCE_END, "reference end")?,
    })
}

fn validate_registration_document(document: &Value) -> Result<(), TaskError> {
    require_json_string(document, "/schema_version", REGISTRATION_SCHEMA_VERSION)?;
    require_json_string(document, "/registration_id", REGISTRATION_ID)?;
    require_json_string(document, "/protocol_version", PROTOCOL_VERSION)?;
    require_json_string(document, "/release_stage", "r0_offline_research")?;
    require_json_string(document, "/evidence_class", EVIDENCE_CLASS)?;
    require_json_string(
        document,
        "/observation_mode",
        "live_provider_metadata_inventory_only",
    )?;
    require_json_string(
        document,
        "/execution_state",
        "frozen_pending_executor_and_human_review",
    )?;
    require_json_bool(document, "/execution_authorized", false)?;
    require_json_bool(
        document,
        "/planned_executor/live_execution_permitted_during_implementation_milestone",
        false,
    )?;
    require_json_string(
        document,
        "/planned_executor/required_result_schema_version",
        OBSERVATION_SCHEMA_VERSION,
    )?;
    require_json_string(
        document,
        "/retention/output_location",
        "internal/evidence/reports only",
    )?;
    require_json_bool(document, "/retention/raw_http_response_persisted", false)?;
    require_json_bool(document, "/retention/waveform_requested", false)?;
    require_json_bool(
        document,
        "/retention/public_redistribution_authorized",
        false,
    )?;
    require_json_u64(document, "/limits/requests", 2)?;
    require_json_bool(document, "/limits/serial_execution", true)?;
    require_json_u64(document, "/limits/maximum_connections_per_request", 1)?;
    require_json_u64(document, "/limits/redirects", 0)?;
    require_json_u64(document, "/limits/retries", 0)?;
    require_json_u64(
        document,
        "/limits/maximum_response_bytes_per_candidate",
        u64::try_from(MAXIMUM_RESPONSE_BYTES)
            .map_err(|_| TaskError::Audit("response limit conversion failed".to_owned()))?,
    )?;
    require_json_u64(
        document,
        "/limits/maximum_total_response_bytes",
        u64::try_from(MAXIMUM_TOTAL_RESPONSE_BYTES)
            .map_err(|_| TaskError::Audit("total response limit conversion failed".to_owned()))?,
    )?;
    require_json_u64(
        document,
        "/limits/maximum_line_bytes",
        u64::try_from(MAXIMUM_LINE_BYTES)
            .map_err(|_| TaskError::Audit("line limit conversion failed".to_owned()))?,
    )?;
    require_json_u64(
        document,
        "/limits/maximum_rows_per_candidate",
        u64::try_from(MAXIMUM_ROWS)
            .map_err(|_| TaskError::Audit("row limit conversion failed".to_owned()))?,
    )?;
    require_json_u64(
        document,
        "/limits/connect_timeout_seconds",
        CONNECT_TIMEOUT_SECONDS,
    )?;
    require_json_u64(
        document,
        "/limits/read_timeout_seconds",
        READ_TIMEOUT_SECONDS,
    )?;
    require_json_u64(
        document,
        "/limits/candidate_deadline_monotonic_seconds",
        CANDIDATE_DEADLINE_NS / 1_000_000_000,
    )?;
    require_json_u64(
        document,
        "/limits/total_deadline_monotonic_seconds",
        TOTAL_DEADLINE_NS / 1_000_000_000,
    )?;
    require_json_string(document, "/request_headers/user_agent", USER_AGENT)?;
    require_json_string(document, "/request_headers/accept", ACCEPT)?;
    require_json_string(
        document,
        "/request_headers/accept_encoding",
        ACCEPT_ENCODING,
    )?;
    require_json_bool(document, "/request_headers/cookies", false)?;
    require_json_bool(document, "/request_headers/credentials", false)?;
    require_json_string(
        document,
        "/response_invariants/duplicate_identity_epoch_policy",
        "fail_candidate",
    )?;
    require_json_string(
        document,
        "/response_invariants/unrequested_network_or_channel_policy",
        "fail_candidate",
    )?;
    require_json_string(
        document,
        "/response_invariants/invalid_numeric_or_timestamp_policy",
        "fail_candidate",
    )?;
    require_json_string(
        document,
        "/response_invariants/candidate_failure_comparison_verdict",
        COMPARISON_VERDICT,
    )?;
    require_json_string(
        document,
        "/review/human_maintainer_approval",
        "not_recorded",
    )?;
    require_json_string(document, "/review/legal_review", "not_completed")?;
    require_json_string(document, "/review/execution_verdict", "not_authorized")?;
    for field in [
        "region_selected",
        "provider_qualified",
        "realtime_stream_inventory_claim",
        "latency_claim",
        "availability_claim",
        "raw_retention_rights_established",
        "earthquake_detector_exists",
        "warning_capability",
        "scientific_gate_satisfied",
        "public_candidate_gate_satisfied",
    ] {
        require_json_bool(document, &format!("/qualification/{field}"), false)?;
    }

    let requests = document
        .pointer("/requests")
        .and_then(Value::as_array)
        .ok_or_else(|| TaskError::Audit("registration requests must be an array".to_owned()))?;
    if requests.len() != EXPECTED_CANDIDATES.len() {
        return Err(TaskError::Audit(format!(
            "registration must contain exactly {} requests",
            EXPECTED_CANDIDATES.len()
        )));
    }
    for (index, expected) in EXPECTED_CANDIDATES.iter().enumerate() {
        let request = &requests[index];
        require_value_string(request, "candidate_id", expected.candidate_id)?;
        require_value_string(request, "provider", expected.provider)?;
        require_value_string(request, "method", "GET")?;
        require_value_string(request, "url", expected.url)?;
        require_value_string(request, "canonical_request_sha256", expected.request_sha256)?;
        require_value_string(request, "network", expected.network)?;
        require_value_string(request, "service", "fdsnws-station")?;
        require_value_string(request, "service_specification", "1.1")?;
        require_value_string(
            request,
            "transport",
            "https_required_platform_trust_roots_no_redirect",
        )?;
        require_value_string(request, "level", "channel")?;
        require_value_bool(request, "include_restricted", false)?;
        require_value_string(request, "format", "text")?;
        require_value_u64(request, "no_data_status", 204)?;
        let families = request
            .get("channel_families")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                TaskError::Audit(format!(
                    "request `{}` channel_families must be an array",
                    expected.candidate_id
                ))
            })?;
        let expected_families = REGISTERED_CHANNEL_FAMILIES
            .iter()
            .map(|family| Value::String((*family).to_owned()))
            .collect::<Vec<_>>();
        if *families != expected_families {
            return Err(TaskError::Audit(format!(
                "request `{}` channel families differ from the frozen selector",
                expected.candidate_id
            )));
        }
        let canonical_request = format!("GET\n{}\n", expected.url);
        if sha256_hex(canonical_request.as_bytes()) != expected.request_sha256 {
            return Err(TaskError::Audit(format!(
                "compiled request hash for `{}` is inconsistent",
                expected.candidate_id
            )));
        }
    }
    Ok(())
}

fn require_json_string(document: &Value, pointer: &str, expected: &str) -> Result<(), TaskError> {
    let actual = document.pointer(pointer).and_then(Value::as_str);
    if actual != Some(expected) {
        return Err(TaskError::Audit(format!(
            "registration field `{pointer}` must equal `{expected}`"
        )));
    }
    Ok(())
}

fn require_json_bool(document: &Value, pointer: &str, expected: bool) -> Result<(), TaskError> {
    let actual = document.pointer(pointer).and_then(Value::as_bool);
    if actual != Some(expected) {
        return Err(TaskError::Audit(format!(
            "registration field `{pointer}` must equal `{expected}`"
        )));
    }
    Ok(())
}

fn require_json_u64(document: &Value, pointer: &str, expected: u64) -> Result<(), TaskError> {
    let actual = document.pointer(pointer).and_then(Value::as_u64);
    if actual != Some(expected) {
        return Err(TaskError::Audit(format!(
            "registration field `{pointer}` must equal `{expected}`"
        )));
    }
    Ok(())
}

fn require_value_string(value: &Value, field: &str, expected: &str) -> Result<(), TaskError> {
    if value.get(field).and_then(Value::as_str) != Some(expected) {
        return Err(TaskError::Audit(format!(
            "registration request field `{field}` must equal `{expected}`"
        )));
    }
    Ok(())
}

fn require_value_bool(value: &Value, field: &str, expected: bool) -> Result<(), TaskError> {
    if value.get(field).and_then(Value::as_bool) != Some(expected) {
        return Err(TaskError::Audit(format!(
            "registration request field `{field}` must equal `{expected}`"
        )));
    }
    Ok(())
}

fn require_value_u64(value: &Value, field: &str, expected: u64) -> Result<(), TaskError> {
    if value.get(field).and_then(Value::as_u64) != Some(expected) {
        return Err(TaskError::Audit(format!(
            "registration request field `{field}` must equal `{expected}`"
        )));
    }
    Ok(())
}

fn validate_new_output(root: &Path, output: &Path) -> Result<(), TaskError> {
    let output_directory = root.join(OUTPUT_DIRECTORY);
    if output.parent() != Some(output_directory.as_path())
        || output.extension() != Some(OsStr::new("json"))
    {
        return Err(TaskError::Audit(format!(
            "output must be a JSON file directly beneath `{OUTPUT_DIRECTORY}`"
        )));
    }
    for directory in [
        root.join("internal"),
        root.join("internal/evidence"),
        output_directory,
    ] {
        let metadata = fs::symlink_metadata(&directory)
            .map_err(|source| TaskError::Io("inspect evidence output directory", source))?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(TaskError::Audit(format!(
                "evidence directory `{}` must be a real directory",
                directory.display()
            )));
        }
    }
    if output.exists() {
        return Err(TaskError::Audit(format!(
            "refusing to replace existing evidence `{}`",
            output.display()
        )));
    }
    Ok(())
}

#[derive(Debug)]
struct GitState {
    implementation_commit: String,
    worktree_clean_before_output: bool,
}

fn read_git_state(root: &Path) -> Result<GitState, TaskError> {
    let commit_output = Command::new("git")
        .arg("-c")
        .arg(format!("safe.directory={}", root.display()))
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(root)
        .output()
        .map_err(|source| TaskError::Io("start git revision query", source))?;
    if !commit_output.status.success() {
        return Err(TaskError::Audit(
            "git could not resolve the implementation commit".to_owned(),
        ));
    }
    let implementation_commit = String::from_utf8(commit_output.stdout)
        .map_err(|_| TaskError::Audit("git revision output was not UTF-8".to_owned()))?
        .trim()
        .to_owned();
    validate_commit_identifier(&implementation_commit).map_err(TaskError::Audit)?;
    let status_output = Command::new("git")
        .arg("-c")
        .arg(format!("safe.directory={}", root.display()))
        .args(["status", "--porcelain", "--untracked-files=normal"])
        .current_dir(root)
        .output()
        .map_err(|source| TaskError::Io("start git worktree query", source))?;
    if !status_output.status.success() {
        return Err(TaskError::Audit(
            "git could not inspect the implementation worktree".to_owned(),
        ));
    }
    Ok(GitState {
        implementation_commit,
        worktree_clean_before_output: status_output.stdout.is_empty(),
    })
}

#[derive(Clone)]
struct ManualClock {
    base_utc: OffsetDateTime,
    monotonic_ns: Rc<Cell<u64>>,
}

impl ManualClock {
    fn new(base_utc: OffsetDateTime) -> Self {
        Self {
            base_utc,
            monotonic_ns: Rc::new(Cell::new(0)),
        }
    }

    fn advance(&self, nanoseconds: u64) -> Result<(), CompareError> {
        let next = self
            .monotonic_ns
            .get()
            .checked_add(nanoseconds)
            .ok_or_else(|| CompareError::new("clock_overflow", "manual clock overflow"))?;
        self.monotonic_ns.set(next);
        Ok(())
    }
}

trait ComparisonClock {
    fn read(&self) -> Result<ClockReading, CompareError>;
}

impl ComparisonClock for ManualClock {
    fn read(&self) -> Result<ClockReading, CompareError> {
        let monotonic_ns = self.monotonic_ns.get();
        let delta = i64::try_from(monotonic_ns).map_err(|_| {
            CompareError::new("clock_overflow", "manual clock exceeds signed nanoseconds")
        })?;
        let utc = self
            .base_utc
            .checked_add(Duration::nanoseconds(delta))
            .ok_or_else(|| CompareError::new("clock_overflow", "manual UTC clock overflow"))?;
        Ok(ClockReading {
            utc: format_utc(utc)?,
            monotonic_ns,
        })
    }
}

#[derive(Debug, Clone)]
struct ClockReading {
    utc: String,
    monotonic_ns: u64,
}

#[derive(Debug)]
struct TransportRequest<'a> {
    candidate: &'a ExpectedCandidate,
    user_agent: &'static str,
    accept: &'static str,
    accept_encoding: &'static str,
    connect_timeout_seconds: u64,
    read_timeout_seconds: u64,
    maximum_response_bytes: usize,
}

trait InventoryTransport {
    fn get(
        &mut self,
        request: &TransportRequest<'_>,
    ) -> Result<TransportResponse, TransportFailure>;
}

#[derive(Debug)]
struct TransportFailure {
    category: &'static str,
    detail: String,
}

impl TransportFailure {
    fn new(category: &'static str, detail: impl Into<String>) -> Self {
        Self {
            category,
            detail: detail.into(),
        }
    }
}

#[derive(Debug)]
struct TransportResponse {
    evidence_kind: &'static str,
    final_url: String,
    resolved_ips: Vec<String>,
    tls_protocol: Option<String>,
    peer_certificate_sha256: Option<String>,
    connections_opened: u8,
    redirects_followed: u8,
    retries: u8,
    location_header_present: bool,
    authentication_challenge_present: bool,
    set_cookie_present: bool,
    status: u16,
    media_type: Option<String>,
    content_encoding: Option<String>,
    declared_content_length: Option<u64>,
    body: Vec<u8>,
    input_artifact: Option<InputArtifact>,
}

struct FixtureTransport {
    root: PathBuf,
    clock: ManualClock,
    request_order: Vec<String>,
}

impl FixtureTransport {
    fn new(root: PathBuf, clock: ManualClock) -> Self {
        Self {
            root,
            clock,
            request_order: Vec::new(),
        }
    }
}

impl InventoryTransport for FixtureTransport {
    fn get(
        &mut self,
        request: &TransportRequest<'_>,
    ) -> Result<TransportResponse, TransportFailure> {
        if request.user_agent != USER_AGENT
            || request.accept != ACCEPT
            || request.accept_encoding != ACCEPT_ENCODING
            || request.connect_timeout_seconds != CONNECT_TIMEOUT_SECONDS
            || request.read_timeout_seconds != READ_TIMEOUT_SECONDS
            || request.maximum_response_bytes != MAXIMUM_RESPONSE_BYTES
        {
            return Err(TransportFailure::new(
                "fixture_request_contract",
                "executor request differs from the frozen request contract",
            ));
        }
        let path = self.root.join(request.candidate.fixture_path);
        let metadata = fs::symlink_metadata(&path).map_err(|source| {
            TransportFailure::new("fixture_io", format!("inspect fixture: {source}"))
        })?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(TransportFailure::new(
                "fixture_type",
                "fixture must be a regular non-symlink file",
            ));
        }
        if metadata.len()
            > u64::try_from(request.maximum_response_bytes).map_err(|_| {
                TransportFailure::new("fixture_bound", "response bound does not fit u64")
            })?
        {
            return Err(TransportFailure::new(
                "fixture_too_large",
                "fixture exceeds the registered response bound",
            ));
        }
        let maximum_response_bytes =
            u64::try_from(request.maximum_response_bytes).map_err(|_| {
                TransportFailure::new("fixture_bound", "response bound does not fit u64")
            })?;
        let body = read_bounded_file(&path, maximum_response_bytes).map_err(|source| {
            TransportFailure::new("fixture_io", format!("read fixture: {source}"))
        })?;
        let body_length = u64::try_from(body.len()).map_err(|_| {
            TransportFailure::new("fixture_bound", "fixture length does not fit u64")
        })?;
        if body_length > maximum_response_bytes {
            return Err(TransportFailure::new(
                "fixture_too_large",
                "fixture grew beyond the registered response bound while being read",
            ));
        }
        self.clock
            .advance(FIXTURE_REQUEST_DURATION_NS)
            .map_err(|error| TransportFailure::new("fixture_clock", error.to_string()))?;
        self.request_order
            .push(request.candidate.candidate_id.to_owned());
        let byte_length = u64::try_from(body.len()).map_err(|_| {
            TransportFailure::new("fixture_bound", "fixture length does not fit result schema")
        })?;
        let hash = sha256_hex(&body);
        Ok(TransportResponse {
            evidence_kind: FIXTURE_EXECUTION_MODE,
            final_url: request.candidate.url.to_owned(),
            resolved_ips: Vec::new(),
            tls_protocol: None,
            peer_certificate_sha256: None,
            connections_opened: 0,
            redirects_followed: 0,
            retries: 0,
            location_header_present: false,
            authentication_challenge_present: false,
            set_cookie_present: false,
            status: 200,
            media_type: Some("text/plain".to_owned()),
            content_encoding: Some(ACCEPT_ENCODING.to_owned()),
            declared_content_length: Some(byte_length),
            body,
            input_artifact: Some(InputArtifact {
                path: request.candidate.fixture_path.to_owned(),
                byte_length,
                sha256: hash,
                synthetic: true,
            }),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CompareError {
    category: &'static str,
    detail: String,
}

impl CompareError {
    fn new(category: &'static str, detail: impl Into<String>) -> Self {
        Self {
            category,
            detail: detail.into(),
        }
    }

    fn category(&self) -> &'static str {
        self.category
    }
}

impl fmt::Display for CompareError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.category, self.detail)
    }
}

impl From<CompareError> for TaskError {
    fn from(source: CompareError) -> Self {
        Self::Audit(source.to_string())
    }
}

impl From<crate::provider_audit::https::EvidenceValidationError> for CompareError {
    fn from(source: crate::provider_audit::https::EvidenceValidationError) -> Self {
        Self::new(source.category(), source.detail())
    }
}

fn execute_fixture_comparison(
    registration: &RegistrationContract,
    git: &GitState,
    clock: &impl ComparisonClock,
    transport: &mut impl InventoryTransport,
) -> Result<ComparisonObservation, CompareError> {
    let total_started = clock.read()?;
    let mut total_response_bytes = 0_usize;
    let mut candidates = Vec::with_capacity(EXPECTED_CANDIDATES.len());
    let mut failures = Vec::new();

    for expected in &EXPECTED_CANDIDATES {
        let started = clock.read()?;
        let request = TransportRequest {
            candidate: expected,
            user_agent: USER_AGENT,
            accept: ACCEPT,
            accept_encoding: ACCEPT_ENCODING,
            connect_timeout_seconds: CONNECT_TIMEOUT_SECONDS,
            read_timeout_seconds: READ_TIMEOUT_SECONDS,
            maximum_response_bytes: MAXIMUM_RESPONSE_BYTES,
        };
        let response = transport.get(&request);
        let completed = clock.read()?;
        let duration_monotonic_ns = checked_elapsed(&started, &completed)?;
        let mut candidate = match response {
            Ok(response) => {
                total_response_bytes = total_response_bytes
                    .checked_add(response.body.len())
                    .ok_or_else(|| {
                        CompareError::new("response_size_overflow", "total response size overflow")
                    })?;
                observe_response(
                    expected,
                    registration,
                    started,
                    completed,
                    duration_monotonic_ns,
                    response,
                    total_response_bytes,
                )?
            }
            Err(error) => failed_candidate(
                expected,
                CandidateTiming {
                    started,
                    completed,
                    duration_monotonic_ns,
                },
                None,
                None,
                error.category,
                &error.detail,
            ),
        };
        if duration_monotonic_ns > CANDIDATE_DEADLINE_NS && candidate.outcome != "failed" {
            candidate.outcome = "failed".to_owned();
            candidate.failure = Some(Failure {
                candidate_id: expected.candidate_id.to_owned(),
                stage: "deadline".to_owned(),
                category: "candidate_deadline_exceeded".to_owned(),
                detail: "candidate exceeded the frozen monotonic deadline".to_owned(),
                retryable: false,
            });
        }
        if let Some(failure) = candidate.failure.clone() {
            failures.push(failure);
        }
        let failed = candidate.outcome == "failed";
        candidates.push(candidate);
        if failed {
            break;
        }
    }

    let total_completed = clock.read()?;
    let total_duration = checked_elapsed(&total_started, &total_completed)?;
    if total_duration > TOTAL_DEADLINE_NS && failures.is_empty() {
        let candidate_id = candidates
            .last()
            .map_or("unattributed", |candidate| candidate.candidate_id.as_str());
        failures.push(Failure {
            candidate_id: candidate_id.to_owned(),
            stage: "deadline".to_owned(),
            category: "total_deadline_exceeded".to_owned(),
            detail: "comparison exceeded the frozen total monotonic deadline".to_owned(),
            retryable: false,
        });
        if let Some(candidate) = candidates.last_mut() {
            candidate.outcome = "failed".to_owned();
            candidate.failure = failures.last().cloned();
        }
    }
    let executor_verdict = if failures.is_empty() && candidates.len() == EXPECTED_CANDIDATES.len() {
        "pass"
    } else {
        "fail"
    };
    let observation = ComparisonObservation {
        schema_version: OBSERVATION_SCHEMA_VERSION.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        registration_id: REGISTRATION_ID.to_owned(),
        registration_sha256: registration.registration_sha256.clone(),
        implementation_commit: git.implementation_commit.clone(),
        worktree_clean_before_output: git.worktree_clean_before_output,
        execution_mode: FIXTURE_EXECUTION_MODE.to_owned(),
        evidence_class: EVIDENCE_CLASS.to_owned(),
        network_access: false,
        provider_bytes_received: false,
        started_at_utc: total_started.utc,
        completed_at_utc: total_completed.utc,
        started_monotonic_ns: total_started.monotonic_ns,
        completed_monotonic_ns: total_completed.monotonic_ns,
        duration_monotonic_ns: total_duration,
        registered_request_order: EXPECTED_CANDIDATES
            .iter()
            .map(|candidate| candidate.candidate_id.to_owned())
            .collect(),
        requests_attempted: candidates.len(),
        total_response_bytes: u64::try_from(total_response_bytes).map_err(|_| {
            CompareError::new(
                "response_size_overflow",
                "response size does not fit result schema",
            )
        })?,
        candidates,
        failure_count: failures.len(),
        failures,
        executor_verdict: executor_verdict.to_owned(),
        comparison_verdict: COMPARISON_VERDICT.to_owned(),
        retention: ObservationRetention::frozen(),
        qualification: ObservationQualification::all_false(),
    };
    validate_observation(&observation)?;
    Ok(observation)
}

fn observe_response(
    expected: &ExpectedCandidate,
    registration: &RegistrationContract,
    started: ClockReading,
    completed: ClockReading,
    duration_monotonic_ns: u64,
    response: TransportResponse,
    total_response_bytes: usize,
) -> Result<CandidateObservation, CompareError> {
    let response_sha256 = sha256_hex(&response.body);
    let response_bytes = u64::try_from(response.body.len()).map_err(|_| {
        CompareError::new(
            "response_size_overflow",
            "response size does not fit result schema",
        )
    })?;
    let transport = TransportEvidence {
        evidence_kind: response.evidence_kind.to_owned(),
        requested_host: expected.host.to_owned(),
        final_url: response.final_url.clone(),
        resolved_ips: response.resolved_ips.clone(),
        tls_protocol: response.tls_protocol.clone(),
        peer_certificate_sha256: response.peer_certificate_sha256.clone(),
        connections_opened: response.connections_opened,
        redirects_followed: response.redirects_followed,
        retries: response.retries,
        location_header_present: response.location_header_present,
        authentication_challenge_present: response.authentication_challenge_present,
        set_cookie_present: response.set_cookie_present,
    };
    let http = HttpEvidence {
        status: response.status,
        media_type: response.media_type.clone(),
        content_encoding: response.content_encoding.clone(),
        declared_content_length: response.declared_content_length,
        response_bytes,
        response_sha256,
    };
    let validation = validate_response(expected, registration, &response, total_response_bytes);
    match validation {
        Ok(rows) => successful_candidate(
            expected,
            CandidateTiming {
                started,
                completed,
                duration_monotonic_ns,
            },
            transport,
            http,
            response.input_artifact,
            rows,
            response.status,
        ),
        Err(error) => Ok(failed_candidate(
            expected,
            CandidateTiming {
                started,
                completed,
                duration_monotonic_ns,
            },
            Some(transport),
            Some((http, response.input_artifact)),
            error.category,
            &error.detail,
        )),
    }
}

fn validate_response(
    expected: &ExpectedCandidate,
    registration: &RegistrationContract,
    response: &TransportResponse,
    total_response_bytes: usize,
) -> Result<Vec<InventoryRow>, CompareError> {
    if response.evidence_kind != FIXTURE_EXECUTION_MODE {
        return Err(CompareError::new(
            "transport_evidence_kind",
            "local executor received non-fixture transport evidence",
        ));
    }
    if response.final_url != expected.url {
        return Err(CompareError::new(
            "unexpected_final_url",
            "transport final URL differs from the frozen request",
        ));
    }
    if !response.resolved_ips.is_empty()
        || response.tls_protocol.is_some()
        || response.peer_certificate_sha256.is_some()
        || response.connections_opened != 0
    {
        return Err(CompareError::new(
            "fabricated_live_transport_evidence",
            "synthetic fixture execution must not report DNS, TLS, certificate, or connection observations",
        ));
    }
    if response.redirects_followed != 0 || response.location_header_present {
        return Err(CompareError::new(
            "redirect",
            "redirect evidence is forbidden by the frozen registration",
        ));
    }
    if response.retries != 0 {
        return Err(CompareError::new(
            "retry",
            "retry evidence is forbidden by the frozen registration",
        ));
    }
    if response.authentication_challenge_present {
        return Err(CompareError::new(
            "authentication_challenge",
            "authentication challenge is forbidden",
        ));
    }
    if response.set_cookie_present {
        return Err(CompareError::new(
            "cookie",
            "Set-Cookie is forbidden by the frozen registration",
        ));
    }
    if response.body.len() > MAXIMUM_RESPONSE_BYTES {
        return Err(CompareError::new(
            "response_too_large",
            "response exceeds the per-candidate byte limit",
        ));
    }
    if total_response_bytes > MAXIMUM_TOTAL_RESPONSE_BYTES {
        return Err(CompareError::new(
            "total_response_too_large",
            "responses exceed the total byte limit",
        ));
    }
    if response
        .declared_content_length
        .is_some_and(|length| usize::try_from(length) != Ok(response.body.len()))
    {
        return Err(CompareError::new(
            "content_length_mismatch",
            "declared content length differs from received bytes",
        ));
    }
    if response
        .content_encoding
        .as_deref()
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case(ACCEPT_ENCODING))
    {
        return Err(CompareError::new(
            "unexpected_content_encoding",
            "response content encoding is not identity",
        ));
    }
    if let Some(artifact) = &response.input_artifact {
        if !artifact.synthetic
            || artifact.path != expected.fixture_path
            || artifact.byte_length != u64::try_from(response.body.len()).unwrap_or(u64::MAX)
            || artifact.sha256 != sha256_hex(&response.body)
        {
            return Err(CompareError::new(
                "fixture_provenance_mismatch",
                "fixture artifact provenance does not match response bytes",
            ));
        }
    } else {
        return Err(CompareError::new(
            "missing_fixture_provenance",
            "synthetic fixture response omitted fixture provenance",
        ));
    }
    match response.status {
        200 => {
            if !response
                .media_type
                .as_deref()
                .is_some_and(is_plain_text_media_type)
            {
                return Err(CompareError::new(
                    "unexpected_media_type",
                    "HTTP 200 response is not text/plain",
                ));
            }
            parse_channel_text(
                &response.body,
                parser_limits(expected.network, registration),
            )
            .map_err(|error| CompareError::new(error.category(), error.to_string()))
        }
        204 => {
            if !response.body.is_empty() {
                return Err(CompareError::new(
                    "body_on_no_content",
                    "HTTP 204 response carried a body",
                ));
            }
            Ok(Vec::new())
        }
        _ => Err(CompareError::new(
            "unexpected_http_status",
            format!("HTTP status {} is not registered", response.status),
        )),
    }
}

struct CandidateTiming {
    started: ClockReading,
    completed: ClockReading,
    duration_monotonic_ns: u64,
}

fn successful_candidate(
    expected: &ExpectedCandidate,
    timing: CandidateTiming,
    transport: TransportEvidence,
    http: HttpEvidence,
    input_artifact: Option<InputArtifact>,
    rows: Vec<InventoryRow>,
    status: u16,
) -> Result<CandidateObservation, CompareError> {
    let (station_count, family_summaries, missing_families) = summarize_rows(&rows);
    let normalized_rows_sha256 = normalized_rows_sha256(&rows)?;
    let outcome = if status == 204 {
        "no_content_204"
    } else if rows.is_empty() {
        "empty_inventory_200"
    } else {
        "inventory_rows"
    };
    Ok(CandidateObservation {
        candidate_id: expected.candidate_id.to_owned(),
        provider: expected.provider.to_owned(),
        network: expected.network.to_owned(),
        url: expected.url.to_owned(),
        canonical_request_sha256: expected.request_sha256.to_owned(),
        started_at_utc: timing.started.utc,
        completed_at_utc: timing.completed.utc,
        started_monotonic_ns: timing.started.monotonic_ns,
        completed_monotonic_ns: timing.completed.monotonic_ns,
        duration_monotonic_ns: timing.duration_monotonic_ns,
        outcome: outcome.to_owned(),
        transport: Some(transport),
        http: Some(http),
        input_artifact,
        row_count: rows.len(),
        station_count,
        family_summaries,
        missing_families,
        normalized_rows_sha256,
        rows,
        failure: None,
    })
}

fn failed_candidate(
    expected: &ExpectedCandidate,
    timing: CandidateTiming,
    transport: Option<TransportEvidence>,
    response: Option<(HttpEvidence, Option<InputArtifact>)>,
    category: &str,
    detail: &str,
) -> CandidateObservation {
    let (http, input_artifact) =
        response.map_or((None, None), |(http, artifact)| (Some(http), artifact));
    CandidateObservation {
        candidate_id: expected.candidate_id.to_owned(),
        provider: expected.provider.to_owned(),
        network: expected.network.to_owned(),
        url: expected.url.to_owned(),
        canonical_request_sha256: expected.request_sha256.to_owned(),
        started_at_utc: timing.started.utc,
        completed_at_utc: timing.completed.utc,
        started_monotonic_ns: timing.started.monotonic_ns,
        completed_monotonic_ns: timing.completed.monotonic_ns,
        duration_monotonic_ns: timing.duration_monotonic_ns,
        outcome: "failed".to_owned(),
        transport,
        http,
        input_artifact,
        row_count: 0,
        station_count: 0,
        family_summaries: empty_family_summaries(),
        missing_families: REGISTERED_CHANNEL_FAMILIES
            .iter()
            .map(|family| (*family).to_owned())
            .collect(),
        normalized_rows_sha256: sha256_hex(b"[]"),
        rows: Vec::new(),
        failure: Some(Failure {
            candidate_id: expected.candidate_id.to_owned(),
            stage: "request_or_validation".to_owned(),
            category: category.to_owned(),
            detail: detail.to_owned(),
            retryable: false,
        }),
    }
}

fn parser_limits<'a>(network: &'a str, registration: &RegistrationContract) -> ParseLimits<'a> {
    ParseLimits {
        expected_network: network,
        channel_families: &REGISTERED_CHANNEL_FAMILIES,
        reference_start: registration.reference_start,
        reference_end: registration.reference_end,
        maximum_response_bytes: MAXIMUM_RESPONSE_BYTES,
        maximum_line_bytes: MAXIMUM_LINE_BYTES,
        maximum_rows: MAXIMUM_ROWS,
    }
}

fn summarize_rows(rows: &[InventoryRow]) -> (usize, Vec<FamilySummary>, Vec<String>) {
    let stations = rows
        .iter()
        .map(|row| (row.network.as_str(), row.station.as_str()))
        .collect::<BTreeSet<_>>();
    let mut summaries = Vec::with_capacity(REGISTERED_CHANNEL_FAMILIES.len());
    let mut missing = Vec::new();
    for family in REGISTERED_CHANNEL_FAMILIES {
        let matching_rows = rows
            .iter()
            .filter(|row| channel_family(&row.channel, &[family]).is_ok())
            .collect::<Vec<_>>();
        let family_stations = matching_rows
            .iter()
            .map(|row| (row.network.as_str(), row.station.as_str()))
            .collect::<BTreeSet<_>>();
        if matching_rows.is_empty() {
            missing.push(family.to_owned());
        }
        summaries.push(FamilySummary {
            family: family.to_owned(),
            row_count: matching_rows.len(),
            station_count: family_stations.len(),
        });
    }
    (stations.len(), summaries, missing)
}

fn empty_family_summaries() -> Vec<FamilySummary> {
    REGISTERED_CHANNEL_FAMILIES
        .iter()
        .map(|family| FamilySummary {
            family: (*family).to_owned(),
            row_count: 0,
            station_count: 0,
        })
        .collect()
}

fn normalized_rows_sha256(rows: &[InventoryRow]) -> Result<String, CompareError> {
    let bytes = serde_json::to_vec(rows).map_err(|source| {
        CompareError::new(
            "normalized_rows_serialization",
            format!("serialize normalized rows: {source}"),
        )
    })?;
    Ok(sha256_hex(&bytes))
}

fn is_plain_text_media_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("text/plain"))
}

fn checked_elapsed(started: &ClockReading, completed: &ClockReading) -> Result<u64, CompareError> {
    completed
        .monotonic_ns
        .checked_sub(started.monotonic_ns)
        .ok_or_else(|| CompareError::new("clock_regression", "monotonic clock moved backwards"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ComparisonObservation {
    schema_version: String,
    protocol_version: String,
    registration_id: String,
    registration_sha256: String,
    implementation_commit: String,
    worktree_clean_before_output: bool,
    execution_mode: String,
    evidence_class: String,
    network_access: bool,
    provider_bytes_received: bool,
    started_at_utc: String,
    completed_at_utc: String,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    duration_monotonic_ns: u64,
    registered_request_order: Vec<String>,
    requests_attempted: usize,
    total_response_bytes: u64,
    candidates: Vec<CandidateObservation>,
    failure_count: usize,
    failures: Vec<Failure>,
    executor_verdict: String,
    comparison_verdict: String,
    retention: ObservationRetention,
    qualification: ObservationQualification,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidateObservation {
    candidate_id: String,
    provider: String,
    network: String,
    url: String,
    canonical_request_sha256: String,
    started_at_utc: String,
    completed_at_utc: String,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    duration_monotonic_ns: u64,
    outcome: String,
    transport: Option<TransportEvidence>,
    http: Option<HttpEvidence>,
    input_artifact: Option<InputArtifact>,
    row_count: usize,
    station_count: usize,
    family_summaries: Vec<FamilySummary>,
    missing_families: Vec<String>,
    normalized_rows_sha256: String,
    rows: Vec<InventoryRow>,
    failure: Option<Failure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransportEvidence {
    evidence_kind: String,
    requested_host: String,
    final_url: String,
    resolved_ips: Vec<String>,
    tls_protocol: Option<String>,
    peer_certificate_sha256: Option<String>,
    connections_opened: u8,
    redirects_followed: u8,
    retries: u8,
    location_header_present: bool,
    authentication_challenge_present: bool,
    set_cookie_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HttpEvidence {
    status: u16,
    media_type: Option<String>,
    content_encoding: Option<String>,
    declared_content_length: Option<u64>,
    response_bytes: u64,
    response_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InputArtifact {
    path: String,
    byte_length: u64,
    sha256: String,
    synthetic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FamilySummary {
    family: String,
    row_count: usize,
    station_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Failure {
    candidate_id: String,
    stage: String,
    category: String,
    detail: String,
    retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObservationRetention {
    raw_http_response_persisted: bool,
    raw_http_response_sha256_persisted: bool,
    normalized_station_channel_metadata_persisted: bool,
    waveform_requested: bool,
    waveform_persisted: bool,
    credentials_persisted: bool,
    public_redistribution_authorized: bool,
}

impl ObservationRetention {
    fn frozen() -> Self {
        Self {
            raw_http_response_persisted: false,
            raw_http_response_sha256_persisted: true,
            normalized_station_channel_metadata_persisted: true,
            waveform_requested: false,
            waveform_persisted: false,
            credentials_persisted: false,
            public_redistribution_authorized: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObservationQualification {
    synthetic_fixture_only: bool,
    region_selected: bool,
    provider_qualified: bool,
    realtime_stream_inventory_claim: bool,
    latency_claim: bool,
    availability_claim: bool,
    raw_retention_rights_established: bool,
    earthquake_detector_exists: bool,
    warning_capability: bool,
    scientific_gate_satisfied: bool,
    public_candidate_gate_satisfied: bool,
}

impl ObservationQualification {
    fn all_false() -> Self {
        Self {
            synthetic_fixture_only: true,
            region_selected: false,
            provider_qualified: false,
            realtime_stream_inventory_claim: false,
            latency_claim: false,
            availability_claim: false,
            raw_retention_rights_established: false,
            earthquake_detector_exists: false,
            warning_capability: false,
            scientific_gate_satisfied: false,
            public_candidate_gate_satisfied: false,
        }
    }
}

fn write_validated_observation(
    root: &Path,
    output: &Path,
    observation: &ComparisonObservation,
) -> Result<(), TaskError> {
    validate_new_output(root, output)?;
    let mut bytes = serde_json::to_vec_pretty(observation).map_err(|source| {
        TaskError::Audit(format!(
            "serialize inventory-comparison observation: {source}"
        ))
    })?;
    bytes.push(b'\n');
    let parsed = validate_observation_bytes(&bytes).map_err(TaskError::from)?;
    validate_fixture_sources(root, &parsed).map_err(TaskError::from)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|source| TaskError::Io("create inventory-comparison evidence", source))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|source| TaskError::Io("write inventory-comparison evidence", source))
}

fn validate_observation_bytes(bytes: &[u8]) -> Result<ComparisonObservation, CompareError> {
    if bytes.len() > MAXIMUM_OBSERVATION_BYTES {
        return Err(CompareError::new(
            "observation_too_large",
            "observation exceeds the parser byte limit",
        ));
    }
    let observation: ComparisonObservation = serde_json::from_slice(bytes).map_err(|source| {
        CompareError::new(
            "observation_json",
            format!("parse strict observation JSON: {source}"),
        )
    })?;
    validate_observation(&observation)?;
    Ok(observation)
}

fn validate_observation(observation: &ComparisonObservation) -> Result<(), CompareError> {
    require_equal(
        "schema_version",
        &observation.schema_version,
        OBSERVATION_SCHEMA_VERSION,
    )?;
    require_equal(
        "protocol_version",
        &observation.protocol_version,
        PROTOCOL_VERSION,
    )?;
    require_equal(
        "registration_id",
        &observation.registration_id,
        REGISTRATION_ID,
    )?;
    require_equal(
        "registration_sha256",
        &observation.registration_sha256,
        REGISTRATION_SHA256,
    )?;
    validate_commit_identifier(&observation.implementation_commit)
        .map_err(|detail| CompareError::new("implementation_commit", detail))?;
    require_equal(
        "execution_mode",
        &observation.execution_mode,
        FIXTURE_EXECUTION_MODE,
    )?;
    require_equal(
        "evidence_class",
        &observation.evidence_class,
        EVIDENCE_CLASS,
    )?;
    if observation.network_access || observation.provider_bytes_received {
        return Err(CompareError::new(
            "claim_boundary",
            "synthetic observation cannot report network access or provider bytes",
        ));
    }
    let started_utc = parse_utc_compare(&observation.started_at_utc, "started_at_utc")?;
    let completed_utc = parse_utc_compare(&observation.completed_at_utc, "completed_at_utc")?;
    if completed_utc < started_utc {
        return Err(CompareError::new(
            "utc_order",
            "observation UTC completion precedes start",
        ));
    }
    let duration = observation
        .completed_monotonic_ns
        .checked_sub(observation.started_monotonic_ns)
        .ok_or_else(|| {
            CompareError::new("monotonic_order", "observation monotonic clock regressed")
        })?;
    if duration != observation.duration_monotonic_ns {
        return Err(CompareError::new(
            "duration_mismatch",
            "observation duration is inconsistent",
        ));
    }
    if duration > TOTAL_DEADLINE_NS
        && !observation.failures.iter().any(|failure| {
            matches!(
                failure.category.as_str(),
                "total_deadline_exceeded" | "candidate_deadline_exceeded"
            )
        })
    {
        return Err(CompareError::new(
            "total_deadline",
            "an over-deadline observation lacks an explicit deadline failure",
        ));
    }
    let expected_order = EXPECTED_CANDIDATES
        .iter()
        .map(|candidate| candidate.candidate_id.to_owned())
        .collect::<Vec<_>>();
    if observation.registered_request_order != expected_order {
        return Err(CompareError::new(
            "request_order",
            "registered request order differs from the frozen order",
        ));
    }
    if observation.requests_attempted != observation.candidates.len()
        || observation.requests_attempted > EXPECTED_CANDIDATES.len()
    {
        return Err(CompareError::new(
            "request_count",
            "requests_attempted is inconsistent with candidate results",
        ));
    }
    let mut prior_completed = observation.started_monotonic_ns;
    let mut total_response_bytes = 0_u64;
    let mut nested_failures = Vec::new();
    for (index, candidate) in observation.candidates.iter().enumerate() {
        let expected = &EXPECTED_CANDIDATES[index];
        validate_candidate(candidate, expected)?;
        if candidate.started_monotonic_ns < prior_completed
            || candidate.started_monotonic_ns < observation.started_monotonic_ns
            || candidate.completed_monotonic_ns > observation.completed_monotonic_ns
        {
            return Err(CompareError::new(
                "serial_timing",
                "candidate monotonic spans overlap or escape the observation span",
            ));
        }
        prior_completed = candidate.completed_monotonic_ns;
        if let Some(http) = &candidate.http {
            total_response_bytes = total_response_bytes
                .checked_add(http.response_bytes)
                .ok_or_else(|| {
                    CompareError::new("response_size_overflow", "result byte count overflow")
                })?;
        }
        if let Some(failure) = &candidate.failure {
            nested_failures.push(failure.clone());
        }
    }
    if total_response_bytes != observation.total_response_bytes
        || total_response_bytes
            > u64::try_from(MAXIMUM_TOTAL_RESPONSE_BYTES).map_err(|_| {
                CompareError::new("response_limit", "total response limit does not fit u64")
            })?
    {
        return Err(CompareError::new(
            "total_response_bytes",
            "total response bytes are inconsistent or exceed the limit",
        ));
    }
    if observation.failure_count != observation.failures.len()
        || observation.failures != nested_failures
    {
        return Err(CompareError::new(
            "failure_summary",
            "top-level failures do not exactly match candidate failures",
        ));
    }
    for failure in &observation.failures {
        validate_failure(failure)?;
    }
    let success = observation.failures.is_empty()
        && observation.candidates.len() == EXPECTED_CANDIDATES.len()
        && observation
            .candidates
            .iter()
            .all(|candidate| candidate.outcome != "failed");
    require_equal(
        "executor_verdict",
        &observation.executor_verdict,
        if success { "pass" } else { "fail" },
    )?;
    require_equal(
        "comparison_verdict",
        &observation.comparison_verdict,
        COMPARISON_VERDICT,
    )?;
    if observation.retention != ObservationRetention::frozen() {
        return Err(CompareError::new(
            "retention",
            "observation retention flags differ from the frozen policy",
        ));
    }
    if observation.qualification != ObservationQualification::all_false() {
        return Err(CompareError::new(
            "qualification",
            "observation qualification flags exceed synthetic fixture evidence",
        ));
    }
    Ok(())
}

fn validate_candidate(
    candidate: &CandidateObservation,
    expected: &ExpectedCandidate,
) -> Result<(), CompareError> {
    require_equal(
        "candidate_id",
        &candidate.candidate_id,
        expected.candidate_id,
    )?;
    require_equal("provider", &candidate.provider, expected.provider)?;
    require_equal("network", &candidate.network, expected.network)?;
    require_equal("url", &candidate.url, expected.url)?;
    require_equal(
        "canonical_request_sha256",
        &candidate.canonical_request_sha256,
        expected.request_sha256,
    )?;
    let started_utc = parse_utc_compare(&candidate.started_at_utc, "candidate started_at_utc")?;
    let completed_utc =
        parse_utc_compare(&candidate.completed_at_utc, "candidate completed_at_utc")?;
    if completed_utc < started_utc {
        return Err(CompareError::new(
            "candidate_utc_order",
            "candidate UTC completion precedes start",
        ));
    }
    let duration = candidate
        .completed_monotonic_ns
        .checked_sub(candidate.started_monotonic_ns)
        .ok_or_else(|| {
            CompareError::new(
                "candidate_clock_regression",
                "candidate monotonic clock regressed",
            )
        })?;
    if duration != candidate.duration_monotonic_ns {
        return Err(CompareError::new(
            "candidate_duration",
            "candidate duration is inconsistent",
        ));
    }
    if duration > CANDIDATE_DEADLINE_NS
        && candidate
            .failure
            .as_ref()
            .map(|failure| failure.category.as_str())
            != Some("candidate_deadline_exceeded")
    {
        return Err(CompareError::new(
            "candidate_deadline",
            "an over-deadline candidate lacks an explicit deadline failure",
        ));
    }
    let rows_sorted = candidate.rows.windows(2).all(|pair| pair[0] < pair[1]);
    if !rows_sorted && candidate.rows.len() > 1 {
        return Err(CompareError::new(
            "canonical_row_order",
            "rows are not strictly ordered or contain a duplicate",
        ));
    }
    let registration = RegistrationContract {
        registration_sha256: REGISTRATION_SHA256.to_owned(),
        execution_authorized: false,
        reference_start: parse_utc_compare(REFERENCE_START, "reference start")?,
        reference_end: parse_utc_compare(REFERENCE_END, "reference end")?,
    };
    for row in &candidate.rows {
        validate_inventory_row(row, parser_limits(expected.network, &registration))
            .map_err(|error| CompareError::new(error.category(), error.to_string()))?;
    }
    if candidate.row_count != candidate.rows.len() {
        return Err(CompareError::new(
            "row_count",
            "row_count does not match normalized rows",
        ));
    }
    let (station_count, summaries, missing) = summarize_rows(&candidate.rows);
    if candidate.station_count != station_count
        || candidate.family_summaries != summaries
        || candidate.missing_families != missing
    {
        return Err(CompareError::new(
            "derived_summary",
            "station or channel-family summary does not match rows",
        ));
    }
    if candidate.normalized_rows_sha256 != normalized_rows_sha256(&candidate.rows)? {
        return Err(CompareError::new(
            "normalized_rows_hash",
            "normalized row hash does not match rows",
        ));
    }
    match (
        &candidate.transport,
        &candidate.http,
        &candidate.input_artifact,
    ) {
        (Some(transport), Some(http), Some(artifact)) => {
            validate_fixture_transport(
                transport,
                expected,
                candidate
                    .failure
                    .as_ref()
                    .map(|failure| failure.category.as_str()),
            )?;
            validate_http(http, candidate, artifact)?;
        }
        (None, None, None) if candidate.outcome == "failed" => {}
        _ => {
            return Err(CompareError::new(
                "candidate_evidence_shape",
                "candidate transport, HTTP, and fixture evidence are inconsistent",
            ));
        }
    }
    match (&*candidate.outcome, &candidate.failure) {
        ("failed", Some(failure)) => validate_failure(failure),
        ("inventory_rows", None) if !candidate.rows.is_empty() => Ok(()),
        ("empty_inventory_200" | "no_content_204", None) if candidate.rows.is_empty() => Ok(()),
        _ => Err(CompareError::new(
            "candidate_outcome",
            "candidate outcome, rows, and failure are inconsistent",
        )),
    }
}

fn validate_fixture_transport(
    transport: &TransportEvidence,
    expected: &ExpectedCandidate,
    failure_category: Option<&str>,
) -> Result<(), CompareError> {
    require_equal(
        "transport evidence_kind",
        &transport.evidence_kind,
        FIXTURE_EXECUTION_MODE,
    )?;
    require_equal(
        "transport requested_host",
        &transport.requested_host,
        expected.host,
    )?;
    require_equal("transport final_url", &transport.final_url, expected.url)?;
    let fabricated_live = !transport.resolved_ips.is_empty()
        || transport.tls_protocol.is_some()
        || transport.peer_certificate_sha256.is_some()
        || transport.connections_opened != 0;
    let redirect = transport.redirects_followed != 0 || transport.location_header_present;
    let retry = transport.retries != 0;
    let authentication = transport.authentication_challenge_present;
    let cookie = transport.set_cookie_present;
    let forbidden_matches_failure = (!fabricated_live
        || failure_category == Some("fabricated_live_transport_evidence"))
        && (!redirect || failure_category == Some("redirect"))
        && (!retry || failure_category == Some("retry"))
        && (!authentication || failure_category == Some("authentication_challenge"))
        && (!cookie || failure_category == Some("cookie"));
    if !forbidden_matches_failure {
        return Err(CompareError::new(
            "fixture_transport",
            "synthetic transport evidence contains an unclassified live-network or forbidden field",
        ));
    }
    for address in &transport.resolved_ips {
        let _parsed = address.parse::<IpAddr>().map_err(|_| {
            CompareError::new("resolved_ip", "resolved IP is not a valid IP address")
        })?;
    }
    Ok(())
}

fn validate_http(
    http: &HttpEvidence,
    candidate: &CandidateObservation,
    artifact: &InputArtifact,
) -> Result<(), CompareError> {
    let failure_category = candidate
        .failure
        .as_ref()
        .map(|failure| failure.category.as_str());
    validate_sha256(&http.response_sha256, "response_sha256")?;
    validate_sha256(&artifact.sha256, "fixture sha256")?;
    if !artifact.synthetic
        || artifact.byte_length != http.response_bytes
        || artifact.sha256 != http.response_sha256
        || http.response_bytes
            > u64::try_from(MAXIMUM_RESPONSE_BYTES).map_err(|_| {
                CompareError::new("response_limit", "response limit does not fit u64")
            })?
    {
        return Err(CompareError::new(
            "http_fixture_integrity",
            "HTTP size/hash fields do not match fixture provenance",
        ));
    }
    if http
        .declared_content_length
        .is_some_and(|length| length != http.response_bytes)
        && failure_category != Some("content_length_mismatch")
    {
        return Err(CompareError::new(
            "content_length",
            "unclassified declared content-length mismatch",
        ));
    }
    if http
        .content_encoding
        .as_deref()
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case(ACCEPT_ENCODING))
        && failure_category != Some("unexpected_content_encoding")
    {
        return Err(CompareError::new(
            "content_encoding",
            "content encoding is not identity",
        ));
    }
    match http.status {
        200 => {
            if !http
                .media_type
                .as_deref()
                .is_some_and(is_plain_text_media_type)
                && failure_category != Some("unexpected_media_type")
            {
                return Err(CompareError::new(
                    "media_type",
                    "HTTP 200 evidence is not text/plain",
                ));
            }
            if candidate.outcome == "no_content_204" {
                return Err(CompareError::new(
                    "http_outcome",
                    "HTTP 200 cannot have a 204 outcome",
                ));
            }
        }
        204 => {
            if http.response_bytes != 0
                || http.response_sha256 != EMPTY_BYTES_SHA256
                || candidate.outcome != "no_content_204"
            {
                if failure_category == Some("body_on_no_content") && candidate.outcome == "failed" {
                    return Ok(());
                }
                return Err(CompareError::new(
                    "http_no_content",
                    "HTTP 204 evidence must have an empty body commitment",
                ));
            }
        }
        _ => {
            if failure_category == Some("unexpected_http_status") && candidate.outcome == "failed" {
                return Ok(());
            }
            return Err(CompareError::new(
                "http_status",
                "observation contains an unsupported HTTP status",
            ));
        }
    }
    Ok(())
}

fn validate_failure(failure: &Failure) -> Result<(), CompareError> {
    if !EXPECTED_CANDIDATES
        .iter()
        .any(|candidate| candidate.candidate_id == failure.candidate_id)
        || failure.stage.is_empty()
        || failure.category.is_empty()
        || failure.detail.is_empty()
        || failure.retryable
        || failure
            .stage
            .chars()
            .chain(failure.category.chars())
            .chain(failure.detail.chars())
            .any(char::is_control)
    {
        return Err(CompareError::new(
            "failure_record",
            "failure record is malformed, retryable, or outside the registration",
        ));
    }
    Ok(())
}

fn validate_fixture_sources(
    root: &Path,
    observation: &ComparisonObservation,
) -> Result<(), CompareError> {
    for candidate in &observation.candidates {
        let Some(artifact) = &candidate.input_artifact else {
            if candidate.outcome == "failed" && candidate.http.is_none() {
                continue;
            }
            return Err(CompareError::new(
                "fixture_source",
                "candidate omitted fixture source provenance",
            ));
        };
        let expected = EXPECTED_CANDIDATES
            .iter()
            .find(|expected| expected.candidate_id == candidate.candidate_id)
            .ok_or_else(|| CompareError::new("fixture_source", "candidate is not registered"))?;
        if artifact.path != expected.fixture_path {
            return Err(CompareError::new(
                "fixture_source",
                "fixture path differs from the reviewed synthetic path",
            ));
        }
        let path = root.join(&artifact.path);
        let metadata = fs::symlink_metadata(&path).map_err(|source| {
            CompareError::new(
                "fixture_source",
                format!("inspect fixture source: {source}"),
            )
        })?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(CompareError::new(
                "fixture_source",
                "fixture source is not a regular non-symlink file",
            ));
        }
        let bytes = read_bounded_file(
            &path,
            u64::try_from(MAXIMUM_RESPONSE_BYTES).map_err(|_| {
                CompareError::new("fixture_source", "response bound does not fit u64")
            })?,
        )
        .map_err(|source| {
            CompareError::new("fixture_source", format!("read fixture source: {source}"))
        })?;
        if u64::try_from(bytes.len()) != Ok(artifact.byte_length)
            || sha256_hex(&bytes) != artifact.sha256
        {
            return Err(CompareError::new(
                "fixture_source_integrity",
                "current fixture source does not match observation provenance",
            ));
        }
    }
    Ok(())
}

fn require_equal(field: &str, actual: &str, expected: &str) -> Result<(), CompareError> {
    if actual != expected {
        return Err(CompareError::new(
            "field_mismatch",
            format!("{field} must equal `{expected}`"),
        ));
    }
    Ok(())
}

fn validate_sha256(value: &str, field: &str) -> Result<(), CompareError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(CompareError::new(
            "hash_format",
            format!("{field} is not a lowercase SHA-256 value"),
        ));
    }
    Ok(())
}

fn validate_commit_identifier(value: &str) -> Result<(), String> {
    if !matches!(value.len(), 40 | 64)
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(
            "implementation commit must be a 40- or 64-character lowercase Git object identifier"
                .to_owned(),
        );
    }
    Ok(())
}

fn parse_utc(value: &str, field: &str) -> Result<OffsetDateTime, TaskError> {
    parse_utc_compare(value, field).map_err(TaskError::from)
}

fn parse_utc_compare(value: &str, field: &str) -> Result<OffsetDateTime, CompareError> {
    let parsed = OffsetDateTime::parse(value, &Rfc3339).map_err(|_| {
        CompareError::new("timestamp", format!("{field} is not an RFC 3339 timestamp"))
    })?;
    if parsed.offset() != UtcOffset::UTC {
        return Err(CompareError::new(
            "timestamp",
            format!("{field} is not UTC"),
        ));
    }
    Ok(parsed)
}

fn format_utc(timestamp: OffsetDateTime) -> Result<String, CompareError> {
    timestamp
        .format(&Rfc3339)
        .map_err(|source| CompareError::new("timestamp", format!("format UTC timestamp: {source}")))
}

fn read_bounded_file(path: &Path, maximum_bytes: u64) -> io::Result<Vec<u8>> {
    let read_limit = maximum_bytes
        .checked_add(1)
        .ok_or_else(|| io::Error::other("bounded read limit overflow"))?;
    let file = File::open(path)?;
    let mut reader = file.take(read_limit);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, fs};

    use serde_json::Value;
    use tempfile::tempdir;
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};

    use super::{
        ACCEPT, ACCEPT_ENCODING, CANDIDATE_DEADLINE_NS, COMPARISON_VERDICT, ComparisonClock,
        ComparisonObservation, EVIDENCE_CLASS, EXPECTED_CANDIDATES, FIXTURE_EXECUTION_MODE,
        GitState, HttpEvidence, InputArtifact, InventoryTransport, MAXIMUM_RESPONSE_BYTES,
        ManualClock, OBSERVATION_SCHEMA_VERSION, PROTOCOL_VERSION, REGISTRATION_ID,
        REGISTRATION_SHA256, RegistrationContract, TransportFailure, TransportRequest,
        TransportResponse, USER_AGENT, execute_fixture_comparison, sha256_hex,
        validate_fixture_sources, validate_new_output, validate_observation_bytes,
    };
    use crate::provider_audit::inventory_compare::parser::FDSN_CHANNEL_TEXT_HEADER;

    fn registration() -> RegistrationContract {
        RegistrationContract {
            registration_sha256: REGISTRATION_SHA256.to_owned(),
            execution_authorized: false,
            reference_start: OffsetDateTime::parse("2026-08-12T00:00:00Z", &Rfc3339)
                .expect("test reference start must parse"),
            reference_end: OffsetDateTime::parse("2026-08-13T00:00:00Z", &Rfc3339)
                .expect("test reference end must parse"),
        }
    }

    fn git() -> GitState {
        GitState {
            implementation_commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            worktree_clean_before_output: true,
        }
    }

    fn valid_body(network: &str, station: &str, channel: &str) -> Vec<u8> {
        format!(
            "{FDSN_CHANNEL_TEXT_HEADER}\n{network}|{station}||{channel}|-41.0|174.0|100.0|0.0|0.0|-90.0|Synthetic|1.0|1.0|counts|100.0|2026-01-01T00:00:00Z|\n"
        )
        .into_bytes()
    }

    fn response(candidate_index: usize, body: Vec<u8>) -> TransportResponse {
        let expected = &EXPECTED_CANDIDATES[candidate_index];
        let length = u64::try_from(body.len()).expect("test body length must fit u64");
        let hash = sha256_hex(&body);
        TransportResponse {
            evidence_kind: FIXTURE_EXECUTION_MODE,
            final_url: expected.url.to_owned(),
            resolved_ips: Vec::new(),
            tls_protocol: None,
            peer_certificate_sha256: None,
            connections_opened: 0,
            redirects_followed: 0,
            retries: 0,
            location_header_present: false,
            authentication_challenge_present: false,
            set_cookie_present: false,
            status: 200,
            media_type: Some("text/plain; charset=utf-8".to_owned()),
            content_encoding: Some("identity".to_owned()),
            declared_content_length: Some(length),
            body,
            input_artifact: Some(InputArtifact {
                path: expected.fixture_path.to_owned(),
                byte_length: length,
                sha256: hash,
                synthetic: true,
            }),
        }
    }

    struct ScriptedTransport {
        clock: ManualClock,
        responses: VecDeque<Result<TransportResponse, TransportFailure>>,
        order: Vec<String>,
        advance_ns: u64,
    }

    impl InventoryTransport for ScriptedTransport {
        fn get(
            &mut self,
            request: &TransportRequest<'_>,
        ) -> Result<TransportResponse, TransportFailure> {
            assert_eq!(request.user_agent, USER_AGENT);
            assert_eq!(request.accept, ACCEPT);
            assert_eq!(request.accept_encoding, ACCEPT_ENCODING);
            assert_eq!(request.maximum_response_bytes, MAXIMUM_RESPONSE_BYTES);
            self.order.push(request.candidate.candidate_id.to_owned());
            self.clock
                .advance(self.advance_ns)
                .expect("test clock must advance");
            self.responses
                .pop_front()
                .expect("scripted response must exist")
        }
    }

    fn execute_with_responses(
        responses: Vec<Result<TransportResponse, TransportFailure>>,
    ) -> (ComparisonObservation, Vec<String>) {
        let clock = ManualClock::new(
            OffsetDateTime::parse("2026-08-12T23:30:00Z", &Rfc3339).expect("test clock must parse"),
        );
        let mut transport = ScriptedTransport {
            clock: clock.clone(),
            responses: responses.into(),
            order: Vec::new(),
            advance_ns: 1_000,
        };
        let observation =
            execute_fixture_comparison(&registration(), &git(), &clock, &mut transport)
                .expect("scripted execution must produce a validated observation");
        (observation, transport.order)
    }

    #[test]
    fn executor_is_serial_deterministic_and_canonical() {
        let first_body = format!(
            "{FDSN_CHANNEL_TEXT_HEADER}\nNZ|ZZZ||HNZ|-41.0|174.0|1.0|0.0|0.0|-90.0|Synthetic|1|1|counts|200|2026-01-01T00:00:00Z|\nNZ|AAA|00|BHZ|-42.0|175.0|2.0|0.0|0.0|-90.0|Synthetic|1|1|unknown|100|2026-01-01T00:00:00Z|\n"
        )
        .into_bytes();
        let second_body = valid_body("CX", "SYN02", "HHZ");
        let (first, order) = execute_with_responses(vec![
            Ok(response(0, first_body.clone())),
            Ok(response(1, second_body.clone())),
        ]);
        let (second, second_order) = execute_with_responses(vec![
            Ok(response(0, first_body)),
            Ok(response(1, second_body)),
        ]);
        assert_eq!(
            order,
            vec![
                EXPECTED_CANDIDATES[0].candidate_id,
                EXPECTED_CANDIDATES[1].candidate_id
            ]
        );
        assert_eq!(order, second_order);
        assert_eq!(first.executor_verdict, "pass");
        assert_eq!(first.comparison_verdict, COMPARISON_VERDICT);
        assert_eq!(first.candidates[0].rows[0].station, "AAA");
        assert_eq!(
            serde_json::to_vec(&first).expect("observation must serialize"),
            serde_json::to_vec(&second).expect("observation must serialize")
        );
    }

    #[test]
    fn no_content_is_explicit_and_empty() {
        let mut no_content = response(0, Vec::new());
        no_content.status = 204;
        no_content.media_type = None;
        let (observation, _) = execute_with_responses(vec![
            Ok(no_content),
            Ok(response(1, valid_body("CX", "SYN02", "BHZ"))),
        ]);
        assert_eq!(observation.candidates[0].outcome, "no_content_204");
        assert_eq!(observation.candidates[0].row_count, 0);
    }

    #[test]
    fn transport_failure_stops_without_retrying_second_candidate() {
        let (observation, order) = execute_with_responses(vec![Err(TransportFailure::new(
            "simulated_transport",
            "injected local failure",
        ))]);
        assert_eq!(order, vec![EXPECTED_CANDIDATES[0].candidate_id]);
        assert_eq!(observation.requests_attempted, 1);
        assert_eq!(observation.executor_verdict, "fail");
        assert_eq!(observation.failures[0].category, "simulated_transport");
    }

    #[test]
    fn corrupt_metadata_and_duplicate_identity_fail_explicitly() {
        let corrupt = valid_body("NZ", "SYN01", "EHZ");
        let (observation, order) = execute_with_responses(vec![Ok(response(0, corrupt))]);
        assert_eq!(order.len(), 1);
        assert_eq!(observation.failures[0].category, "unrequested_channel");

        let row = "NZ|SYN01||HHZ|-41.0|174.0|100.0|0.0|0.0|-90.0|Synthetic|1.0|1.0|counts|100.0|2026-01-01T00:00:00Z|";
        let duplicate = format!("{FDSN_CHANNEL_TEXT_HEADER}\n{row}\n{row}\n").into_bytes();
        let (observation, _) = execute_with_responses(vec![Ok(response(0, duplicate))]);
        assert_eq!(observation.failures[0].category, "duplicate_identity_epoch");
    }

    #[test]
    fn forbidden_transport_and_http_conditions_fail_closed() {
        let mut redirected = response(0, valid_body("NZ", "SYN01", "HHZ"));
        redirected.location_header_present = true;
        let (observation, _) = execute_with_responses(vec![Ok(redirected)]);
        assert_eq!(observation.failures[0].category, "redirect");

        let mut compressed = response(0, valid_body("NZ", "SYN01", "HHZ"));
        compressed.content_encoding = Some("gzip".to_owned());
        let (observation, _) = execute_with_responses(vec![Ok(compressed)]);
        assert_eq!(
            observation.failures[0].category,
            "unexpected_content_encoding"
        );

        let mut auth = response(0, valid_body("NZ", "SYN01", "HHZ"));
        auth.authentication_challenge_present = true;
        let (observation, _) = execute_with_responses(vec![Ok(auth)]);
        assert_eq!(observation.failures[0].category, "authentication_challenge");

        let mut cookie = response(0, valid_body("NZ", "SYN01", "HHZ"));
        cookie.set_cookie_present = true;
        let (observation, _) = execute_with_responses(vec![Ok(cookie)]);
        assert_eq!(observation.failures[0].category, "cookie");

        let mut retried = response(0, valid_body("NZ", "SYN01", "HHZ"));
        retried.retries = 1;
        let (observation, _) = execute_with_responses(vec![Ok(retried)]);
        assert_eq!(observation.failures[0].category, "retry");

        let mut wrong_status = response(0, valid_body("NZ", "SYN01", "HHZ"));
        wrong_status.status = 503;
        let (observation, _) = execute_with_responses(vec![Ok(wrong_status)]);
        assert_eq!(observation.failures[0].category, "unexpected_http_status");

        let mut wrong_media = response(0, valid_body("NZ", "SYN01", "HHZ"));
        wrong_media.media_type = Some("application/xml".to_owned());
        let (observation, _) = execute_with_responses(vec![Ok(wrong_media)]);
        assert_eq!(observation.failures[0].category, "unexpected_media_type");

        let mut wrong_length = response(0, valid_body("NZ", "SYN01", "HHZ"));
        wrong_length.declared_content_length = Some(1);
        let (observation, _) = execute_with_responses(vec![Ok(wrong_length)]);
        assert_eq!(observation.failures[0].category, "content_length_mismatch");

        let mut body_on_204 = response(0, valid_body("NZ", "SYN01", "HHZ"));
        body_on_204.status = 204;
        let (observation, _) = execute_with_responses(vec![Ok(body_on_204)]);
        assert_eq!(observation.failures[0].category, "body_on_no_content");
    }

    #[test]
    fn candidate_deadline_failure_is_explicit() {
        let clock = ManualClock::new(
            OffsetDateTime::parse("2026-08-12T23:30:00Z", &Rfc3339).expect("test clock must parse"),
        );
        let mut transport = ScriptedTransport {
            clock: clock.clone(),
            responses: vec![Ok(response(0, valid_body("NZ", "SYN01", "HHZ")))].into(),
            order: Vec::new(),
            advance_ns: CANDIDATE_DEADLINE_NS + 1,
        };
        let observation =
            execute_fixture_comparison(&registration(), &git(), &clock, &mut transport)
                .expect("over-deadline execution must produce a failure observation");
        assert_eq!(observation.executor_verdict, "fail");
        assert_eq!(
            observation.failures[0].category,
            "candidate_deadline_exceeded"
        );
    }

    #[test]
    fn strict_result_validator_rejects_unknown_version_hash_and_summary_changes() {
        let (observation, _) = execute_with_responses(vec![
            Ok(response(0, valid_body("NZ", "SYN01", "HHZ"))),
            Ok(response(1, valid_body("CX", "SYN02", "BHZ"))),
        ]);
        let valid = serde_json::to_vec(&observation).expect("observation must serialize");
        validate_observation_bytes(&valid).expect("valid observation must pass");

        let mut document: Value = serde_json::from_slice(&valid).expect("JSON must parse");
        document["schema_version"] = Value::String("unsupported/9".to_owned());
        let bytes = serde_json::to_vec(&document).expect("mutated JSON must serialize");
        assert_eq!(
            validate_observation_bytes(&bytes)
                .expect_err("unsupported schema must fail")
                .category,
            "field_mismatch"
        );

        let mut document: Value = serde_json::from_slice(&valid).expect("JSON must parse");
        document["candidates"][0]["normalized_rows_sha256"] = Value::String("0".repeat(64));
        let bytes = serde_json::to_vec(&document).expect("mutated JSON must serialize");
        assert_eq!(
            validate_observation_bytes(&bytes)
                .expect_err("mismatched hash must fail")
                .category,
            "normalized_rows_hash"
        );

        let mut document: Value = serde_json::from_slice(&valid).expect("JSON must parse");
        document["candidates"][0]["http"]["response_sha256"] = Value::String("0".repeat(64));
        let bytes = serde_json::to_vec(&document).expect("mutated JSON must serialize");
        assert_eq!(
            validate_observation_bytes(&bytes)
                .expect_err("mismatched response commitment must fail")
                .category,
            "http_fixture_integrity"
        );

        let mut document: Value = serde_json::from_slice(&valid).expect("JSON must parse");
        document["candidates"][0]["row_count"] = Value::from(99_u64);
        let bytes = serde_json::to_vec(&document).expect("mutated JSON must serialize");
        assert_eq!(
            validate_observation_bytes(&bytes)
                .expect_err("mismatched count must fail")
                .category,
            "row_count"
        );
    }

    #[test]
    fn strict_result_validator_rejects_unknown_fields() {
        let (observation, _) = execute_with_responses(vec![
            Ok(response(0, valid_body("NZ", "SYN01", "HHZ"))),
            Ok(response(1, valid_body("CX", "SYN02", "BHZ"))),
        ]);
        let mut document = serde_json::to_value(&observation).expect("observation must serialize");
        document["unexpected"] = Value::Bool(true);
        let bytes = serde_json::to_vec(&document).expect("mutated JSON must serialize");
        assert_eq!(
            validate_observation_bytes(&bytes)
                .expect_err("unknown field must fail")
                .category,
            "observation_json"
        );
        assert_eq!(
            validate_observation_bytes(b"{\"schema_version\":")
                .expect_err("incomplete JSON must fail")
                .category,
            "observation_json"
        );
    }

    #[test]
    fn fixture_source_verifier_detects_missing_or_changed_bytes() {
        let directory = tempdir().expect("temporary directory must exist");
        for (index, expected) in EXPECTED_CANDIDATES.iter().enumerate() {
            let path = directory.path().join(expected.fixture_path);
            fs::create_dir_all(path.parent().expect("fixture path must have parent"))
                .expect("fixture parent must be created");
            fs::write(
                &path,
                valid_body(expected.network, &format!("SYN0{index}"), "HHZ"),
            )
            .expect("fixture must be written");
        }
        let body0 = fs::read(directory.path().join(EXPECTED_CANDIDATES[0].fixture_path))
            .expect("fixture must read");
        let body1 = fs::read(directory.path().join(EXPECTED_CANDIDATES[1].fixture_path))
            .expect("fixture must read");
        let (observation, _) =
            execute_with_responses(vec![Ok(response(0, body0)), Ok(response(1, body1))]);
        validate_fixture_sources(directory.path(), &observation)
            .expect("matching fixture sources must pass");
        fs::write(
            directory.path().join(EXPECTED_CANDIDATES[0].fixture_path),
            b"changed",
        )
        .expect("fixture mutation must write");
        assert_eq!(
            validate_fixture_sources(directory.path(), &observation)
                .expect_err("changed fixture must fail")
                .category,
            "fixture_source_integrity"
        );
    }

    #[test]
    fn machine_result_carries_only_synthetic_unqualified_claims() {
        let (observation, _) = execute_with_responses(vec![
            Ok(response(0, valid_body("NZ", "SYN01", "HHZ"))),
            Ok(response(1, valid_body("CX", "SYN02", "BHZ"))),
        ]);
        assert_eq!(observation.schema_version, OBSERVATION_SCHEMA_VERSION);
        assert_eq!(observation.protocol_version, PROTOCOL_VERSION);
        assert_eq!(observation.registration_id, REGISTRATION_ID);
        assert_eq!(observation.execution_mode, FIXTURE_EXECUTION_MODE);
        assert_eq!(observation.evidence_class, EVIDENCE_CLASS);
        assert!(!observation.network_access);
        assert!(!observation.provider_bytes_received);
        assert!(!observation.qualification.warning_capability);
        assert!(!observation.qualification.region_selected);
    }

    #[test]
    fn http_evidence_shape_is_strictly_serializable() {
        let evidence = HttpEvidence {
            status: 204,
            media_type: None,
            content_encoding: None,
            declared_content_length: Some(0),
            response_bytes: 0,
            response_sha256: super::EMPTY_BYTES_SHA256.to_owned(),
        };
        let bytes = serde_json::to_vec(&evidence).expect("HTTP evidence must serialize");
        let parsed: HttpEvidence =
            serde_json::from_slice(&bytes).expect("HTTP evidence must deserialize");
        assert_eq!(parsed, evidence);
    }

    #[test]
    fn comparison_clock_keeps_utc_and_monotonic_values_separate() {
        let clock = ManualClock::new(
            OffsetDateTime::parse("2026-08-12T23:30:00Z", &Rfc3339).expect("test clock must parse"),
        );
        let first = clock.read().expect("clock must read");
        clock.advance(42).expect("clock must advance");
        let second = clock.read().expect("clock must read");
        assert_eq!(second.monotonic_ns - first.monotonic_ns, 42);
        assert_ne!(first.utc, second.utc);
    }

    #[test]
    fn output_scope_is_json_create_new_and_internal_only() {
        let directory = tempdir().expect("temporary directory must exist");
        let root = directory.path();
        fs::create_dir_all(root.join("internal/evidence/reports"))
            .expect("evidence directory must be created");
        let valid = root.join("internal/evidence/reports/result.json");
        validate_new_output(root, &valid).expect("new in-scope JSON output must pass");
        assert!(validate_new_output(root, &root.join("result.json")).is_err());
        assert!(
            validate_new_output(root, &root.join("internal/evidence/reports/result.txt")).is_err()
        );
        fs::write(&valid, b"existing").expect("existing output must be created");
        assert!(validate_new_output(root, &valid).is_err());
    }
}
