use std::{env, fs, fs::OpenOptions, io::Write, path::Path, sync::Arc, time::Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    Arguments, COMPARISON_VERDICT, EVIDENCE_CLASS, EXPECTED_CANDIDATES, ExpectedCandidate,
    GitState, MAXIMUM_LINE_BYTES, MAXIMUM_OBSERVATION_BYTES, MAXIMUM_REGISTRATION_BYTES,
    MAXIMUM_RESPONSE_BYTES, MAXIMUM_ROWS, MAXIMUM_TOTAL_RESPONSE_BYTES,
    REGISTERED_CHANNEL_FAMILIES, format_utc, normalized_rows_sha256, read_bounded_file,
    read_git_state, require_json_bool, require_json_string, require_json_u64, sha256_hex,
    summarize_rows, validate_commit_identifier, validate_new_output,
};
use crate::TaskError;
use crate::provider_audit::inventory_compare::{
    http1::ParsedResponse,
    parser::{InventoryRow, ParseLimits, parse_channel_text},
};

mod https;
mod successor;

const REGISTRATION_SCHEMA_VERSION: &str = "eew.region-inventory-comparison-registration/2";
const REGISTRATION_ID: &str =
    "iteration-0-geonet-nz-geofon-cx-inventory-comparison-live-2026-08-13";
const REGISTRATION_PATH: &str =
    "internal/audits/2026-08-13-two-region-inventory-comparison-registration-v2.json";
const REGISTRATION_SHA256: &str =
    "b9cf9d084b08c18f818ca57e3f8e029a93fd1e105233b4be7f53f1a97137b450";
const PROTOCOL_VERSION: &str = "eew.region-inventory-comparison-protocol/2";
const OBSERVATION_SCHEMA_VERSION: &str = "eew.region-inventory-comparison-observation/2";
const EXECUTION_MODE: &str = "live_provider_metadata_inventory_only";
const USER_AGENT: &str = "eew-iteration0-inventory-compare/0.2";
const ACCEPT: &str = "text/plain";
const ACCEPT_ENCODING: &str = "identity";
const OUTPUT_PATH: &str =
    "internal/evidence/reports/2026-08-13-two-region-inventory-comparison-live-v2.json";
const SOURCE_REVIEW_PATH: &str =
    "internal/evidence/reports/2026-08-13-provider-source-recheck-v2.json";
const SOURCE_REVIEW_SCHEMA_VERSION: &str = "eew.provider-source-recheck/1";
const MAXIMUM_SOURCE_REVIEW_BYTES: u64 = 131_072;
const MAXIMUM_REMOTE_SOURCE_BYTES: u64 = 2_097_152;
const SOURCE_REVIEW_CLAIM_BOUNDARY: &str = "official documentation recheck only; no provider permission, waveform right, service guarantee, scientific qualification, region selection, or warning capability is established";
const MAXIMUM_HEADER_BYTES: usize = 65_536;
const MAXIMUM_HEADER_FIELDS: usize = 64;
const CONNECT_TIMEOUT_NS: u64 = 10_000_000_000;
const READ_WRITE_TIMEOUT_NS: u64 = 15_000_000_000;
const CANDIDATE_DEADLINE_NS: u64 = 45_000_000_000;
const TOTAL_DEADLINE_NS: u64 = 90_000_000_000;
const REFERENCE_START: &str = "2026-08-12T00:00:00Z";
const REFERENCE_END: &str = "2026-08-13T00:00:00Z";

#[derive(Debug, Clone, Copy)]
struct ExpectedSourceDocument {
    url: &'static str,
    registered_sha256: &'static str,
}

const EXPECTED_SOURCE_DOCUMENTS: [ExpectedSourceDocument; 8] = [
    ExpectedSourceDocument {
        url: "https://www.geonet.org.nz/data/access/FDSN",
        registered_sha256: "dd670da4a67d4216109f4689523d27171f43c88ededb95f4eb2d6e29d7fa8359",
    },
    ExpectedSourceDocument {
        url: "https://www.geonet.org.nz/policy",
        registered_sha256: "4370ffa84e39b3d9ee88443f6ad24daea13fcddd672d11dbe5f630af3b383b32",
    },
    ExpectedSourceDocument {
        url: "https://www.geonet.org.nz/data/types/seismic_waveforms",
        registered_sha256: "938c51b0809e32695625fa368574603b44e4943947f2f64d66099640b46ca484",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/waveform/webservices/fdsnws.php",
        registered_sha256: "8107a944b070928fa58ef755491e686bfea6df4daa38fc8a0d4b169dcdbbc08b",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/waveform/archive/network.php?ncode=CX",
        registered_sha256: "3b07cbe3b4bf75a95d4b1d79df550453aee7d04d96036a7b4edf39228fe2b36b",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/imprint/",
        registered_sha256: "97c2332b191db9a58e306e90fd6e4352d218a082c9519abb95ac057d30709ee4",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/waveform/seedlink.php",
        registered_sha256: "d3b0c1814d6258e5bcf737f7c773f93643cfc953b626ea888725ad8bbd2ec5de",
    },
    ExpectedSourceDocument {
        url: "https://www.fdsn.org/webservices/",
        registered_sha256: "3300433d9942035ddce09f7fdbb283ad112515d819ebae11962ec590b870de66",
    },
];

pub(super) fn run(root: &Path, arguments: Arguments) -> Result<(), TaskError> {
    if arguments.registration == root.join(successor::REGISTRATION_PATH) {
        return successor::run_live(root, arguments);
    }
    let registration = load_registration(root, &arguments.registration)?;
    validate_exact_output(root, &arguments.output)?;
    if !registration.execution_authorized {
        return Err(TaskError::Audit(
            "version-2 inventory comparison is not authorized; no resolver, DNS lookup, socket, or output write was attempted"
                .to_owned(),
        ));
    }
    let now = OffsetDateTime::now_utc();
    if now < registration.registered_at || now > registration.expires_at {
        return Err(TaskError::Audit(
            "version-2 inventory-comparison authorization is outside its UTC validity window; no resolver, DNS lookup, socket, or output write was attempted"
                .to_owned(),
        ));
    }
    let git = read_git_state(root)?;
    if !git.worktree_clean_before_output {
        return Err(TaskError::Audit(
            "live inventory comparison requires a clean committed worktree before resolver or output construction"
                .to_owned(),
        ));
    }
    let source_review = load_source_review(root, now)?;
    let clock: Arc<dyn LiveClock> = Arc::new(SystemLiveClock::new());
    let mut transport = https::HttpsTransport::production(Arc::clone(&clock))?;
    let observation = execute_comparison(
        &registration,
        &source_review,
        &git,
        clock.as_ref(),
        &mut transport,
    )?;
    let passed = observation.executor_verdict == "pass";
    write_observation(&arguments.output, &observation)?;
    if passed {
        Ok(())
    } else {
        Err(TaskError::Audit(
            "live inventory comparison failed; append-only failure evidence was written and no retry was attempted"
                .to_owned(),
        ))
    }
}

pub(super) fn successor_registration_path() -> &'static str {
    successor::REGISTRATION_PATH
}

pub(super) fn run_successor_fixture(root: &Path, arguments: Arguments) -> Result<(), TaskError> {
    successor::run_fixture(root, arguments)
}

#[derive(Debug)]
struct LiveRegistration {
    sha256: String,
    execution_authorized: bool,
    registered_at: OffsetDateTime,
    expires_at: OffsetDateTime,
    reference_start: OffsetDateTime,
    reference_end: OffsetDateTime,
}

fn load_registration(root: &Path, path: &Path) -> Result<LiveRegistration, TaskError> {
    let expected_path = root.join(REGISTRATION_PATH);
    if path != expected_path {
        return Err(TaskError::Audit(format!(
            "live executor accepts only `{REGISTRATION_PATH}` or the preserved unauthorized version-1 registration"
        )));
    }
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| TaskError::Io("inspect version-2 registration", source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "version-2 registration must be a regular non-symlink file".to_owned(),
        ));
    }
    if metadata.len() > MAXIMUM_REGISTRATION_BYTES {
        return Err(TaskError::Audit(format!(
            "version-2 registration exceeds {MAXIMUM_REGISTRATION_BYTES} bytes"
        )));
    }
    let bytes = read_bounded_file(path, MAXIMUM_REGISTRATION_BYTES)
        .map_err(|source| TaskError::Io("read version-2 registration", source))?;
    let actual_sha256 = sha256_hex(&bytes);
    if actual_sha256 != REGISTRATION_SHA256 {
        return Err(TaskError::Audit(format!(
            "version-2 registration SHA-256 mismatch: expected {REGISTRATION_SHA256}, found {actual_sha256}"
        )));
    }
    let document: Value = serde_json::from_slice(&bytes)
        .map_err(|source| TaskError::Audit(format!("parse version-2 registration: {source}")))?;
    validate_registration_document(&document)?;
    Ok(LiveRegistration {
        sha256: actual_sha256,
        execution_authorized: true,
        registered_at: parse_utc_pointer(&document, "/registered_at_utc")?,
        expires_at: parse_utc_pointer(&document, "/expires_at_utc")?,
        reference_start: parse_utc_pointer(&document, "/reference_interval_utc/start")?,
        reference_end: parse_utc_pointer(&document, "/reference_interval_utc/end")?,
    })
}

fn validate_registration_document(document: &Value) -> Result<(), TaskError> {
    require_json_string(document, "/schema_version", REGISTRATION_SCHEMA_VERSION)?;
    require_json_string(document, "/registration_id", REGISTRATION_ID)?;
    require_json_string(document, "/protocol_version", PROTOCOL_VERSION)?;
    require_json_string(document, "/release_stage", "r0_offline_research")?;
    require_json_string(document, "/evidence_class", EVIDENCE_CLASS)?;
    require_json_string(document, "/observation_mode", EXECUTION_MODE)?;
    require_json_bool(document, "/execution_authorized", true)?;
    require_json_u64(document, "/maximum_executions", 1)?;
    require_json_string(
        document,
        "/executor/required_result_schema_version",
        OBSERVATION_SCHEMA_VERSION,
    )?;
    require_json_string(document, "/executor/output_path", OUTPUT_PATH)?;
    require_json_bool(
        document,
        "/executor/required_clean_committed_worktree",
        true,
    )?;
    require_json_string(document, "/reference_interval_utc/start", REFERENCE_START)?;
    require_json_string(document, "/reference_interval_utc/end", REFERENCE_END)?;
    require_json_string(document, "/request_headers/user_agent", USER_AGENT)?;
    require_json_string(document, "/request_headers/accept", ACCEPT)?;
    require_json_string(
        document,
        "/request_headers/accept_encoding",
        ACCEPT_ENCODING,
    )?;
    require_json_string(document, "/request_headers/connection", "close")?;
    for pointer in [
        "/request_headers/authorization",
        "/request_headers/proxy_authorization",
        "/request_headers/cookies",
        "/request_headers/credentials",
        "/transport_contract/plaintext_fallback",
        "/transport_contract/proxy_environment_used",
        "/transport_contract/connection_pooling",
        "/transport_contract/connection_reuse",
        "/transport_contract/automatic_decompression",
        "/retention/raw_http_response_persisted",
        "/retention/certificate_bytes_persisted",
        "/retention/waveform_requested",
        "/retention/waveform_persisted",
        "/retention/public_redistribution_authorized",
    ] {
        require_json_bool(document, pointer, false)?;
    }
    require_json_u64(document, "/limits/requests", 2)?;
    require_json_bool(document, "/limits/serial_execution", true)?;
    require_json_u64(document, "/limits/maximum_dns_operations_per_request", 1)?;
    require_json_u64(document, "/limits/maximum_address_attempts_per_request", 1)?;
    require_json_u64(document, "/limits/maximum_connections_per_request", 1)?;
    require_json_u64(document, "/limits/redirects", 0)?;
    require_json_u64(document, "/limits/retries", 0)?;
    require_json_u64(
        document,
        "/limits/maximum_response_header_bytes",
        u64::try_from(MAXIMUM_HEADER_BYTES)
            .map_err(|_| TaskError::Audit("header limit conversion failed".to_owned()))?,
    )?;
    require_json_u64(
        document,
        "/limits/maximum_response_header_fields",
        u64::try_from(MAXIMUM_HEADER_FIELDS)
            .map_err(|_| TaskError::Audit("header field limit conversion failed".to_owned()))?,
    )?;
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
        "/limits/connect_timeout_seconds",
        CONNECT_TIMEOUT_NS / 1_000_000_000,
    )?;
    require_json_u64(
        document,
        "/limits/read_write_stall_timeout_seconds",
        READ_WRITE_TIMEOUT_NS / 1_000_000_000,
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
    require_json_bool(
        document,
        "/official_source_review/recheck_required_immediately_before_execution",
        true,
    )?;
    let requests = document
        .pointer("/requests")
        .and_then(Value::as_array)
        .ok_or_else(|| TaskError::Audit("version-2 requests must be an array".to_owned()))?;
    if requests.len() != EXPECTED_CANDIDATES.len() {
        return Err(TaskError::Audit(
            "version-2 registration must contain exactly two requests".to_owned(),
        ));
    }
    for (request, expected) in requests.iter().zip(EXPECTED_CANDIDATES.iter()) {
        require_value(request, "candidate_id", expected.candidate_id)?;
        require_value(request, "provider", expected.provider)?;
        require_value(request, "host", expected.host)?;
        require_value(request, "url", expected.url)?;
        require_value(request, "canonical_request_sha256", expected.request_sha256)?;
        require_value(request, "network", expected.network)?;
        if request.get("port").and_then(Value::as_u64) != Some(443) {
            return Err(TaskError::Audit(format!(
                "registered port for `{}` must be 443",
                expected.candidate_id
            )));
        }
        let canonical = format!("GET\n{}\n", expected.url);
        if sha256_hex(canonical.as_bytes()) != expected.request_sha256 {
            return Err(TaskError::Audit(format!(
                "compiled request hash for `{}` is inconsistent",
                expected.candidate_id
            )));
        }
    }
    Ok(())
}

fn require_value(document: &Value, field: &str, expected: &str) -> Result<(), TaskError> {
    if document.get(field).and_then(Value::as_str) != Some(expected) {
        return Err(TaskError::Audit(format!(
            "version-2 request field `{field}` must equal `{expected}`"
        )));
    }
    Ok(())
}

fn parse_utc_pointer(document: &Value, pointer: &str) -> Result<OffsetDateTime, TaskError> {
    let value = document
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| {
            TaskError::Audit(format!("registration field `{pointer}` must be UTC text"))
        })?;
    OffsetDateTime::parse(value, &Rfc3339).map_err(|source| {
        TaskError::Audit(format!("parse registration field `{pointer}`: {source}"))
    })
}

fn validate_exact_output(root: &Path, output: &Path) -> Result<(), TaskError> {
    if output != root.join(OUTPUT_PATH) {
        return Err(TaskError::Audit(format!(
            "version-2 live output must be exactly `{OUTPUT_PATH}`"
        )));
    }
    validate_new_output(root, output)
}

#[derive(Debug)]
struct SourceReviewEvidence {
    path: String,
    sha256: String,
    retrieved_at_utc: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceReviewDocument {
    schema_version: String,
    registration_id: String,
    registration_sha256: String,
    retrieved_at_utc: String,
    network_access: bool,
    documents: Vec<SourceReviewEntry>,
    material_change_detected: bool,
    review_verdict: String,
    claim_boundary: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceReviewEntry {
    url: String,
    final_url: String,
    redirect_count: u8,
    http_status: u16,
    bytes: u64,
    media_type: String,
    sha256: String,
    registered_sha256: String,
    changed_from_registration: bool,
    material_change_detected: bool,
    review: String,
}

fn load_source_review(root: &Path, now: OffsetDateTime) -> Result<SourceReviewEvidence, TaskError> {
    let path = root.join(SOURCE_REVIEW_PATH);
    let metadata = fs::symlink_metadata(&path)
        .map_err(|source| TaskError::Io("inspect provider source recheck", source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "provider source recheck must be a regular non-symlink file before DNS".to_owned(),
        ));
    }
    if metadata.len() > MAXIMUM_SOURCE_REVIEW_BYTES {
        return Err(TaskError::Audit(
            "provider source recheck exceeds its byte limit".to_owned(),
        ));
    }
    let bytes = read_bounded_file(&path, MAXIMUM_SOURCE_REVIEW_BYTES)
        .map_err(|source| TaskError::Io("read provider source recheck", source))?;
    let document: SourceReviewDocument = serde_json::from_slice(&bytes)
        .map_err(|source| TaskError::Audit(format!("parse provider source recheck: {source}")))?;
    validate_source_review_document(&document)?;
    let retrieved = OffsetDateTime::parse(&document.retrieved_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse source-review UTC: {source}")))?;
    if retrieved > now || now - retrieved > time::Duration::hours(24) {
        return Err(TaskError::Audit(
            "provider source recheck is future-dated or older than 24 hours".to_owned(),
        ));
    }
    Ok(SourceReviewEvidence {
        path: SOURCE_REVIEW_PATH.to_owned(),
        sha256: sha256_hex(&bytes),
        retrieved_at_utc: format_utc(retrieved).map_err(TaskError::from)?,
    })
}

fn validate_source_review_document(document: &SourceReviewDocument) -> Result<(), TaskError> {
    if document.schema_version != SOURCE_REVIEW_SCHEMA_VERSION
        || document.registration_id != REGISTRATION_ID
        || document.registration_sha256 != REGISTRATION_SHA256
        || !document.network_access
        || document.material_change_detected
        || document.review_verdict != "pass_for_registered_metadata_execution"
        || document.claim_boundary != SOURCE_REVIEW_CLAIM_BOUNDARY
    {
        return Err(TaskError::Audit(
            "provider source recheck identity, verdict, or claim boundary differs from the frozen contract"
                .to_owned(),
        ));
    }
    if document.documents.len() != EXPECTED_SOURCE_DOCUMENTS.len() {
        return Err(TaskError::Audit(
            "provider source recheck must record all eight registered sources in order".to_owned(),
        ));
    }
    for (entry, expected) in document
        .documents
        .iter()
        .zip(EXPECTED_SOURCE_DOCUMENTS.iter())
    {
        if entry.url != expected.url
            || entry.registered_sha256 != expected.registered_sha256
            || entry.http_status != 200
            || entry.bytes == 0
            || entry.bytes > MAXIMUM_REMOTE_SOURCE_BYTES
            || entry.redirect_count > 3
            || entry.material_change_detected
            || entry.review.is_empty()
            || entry.review.len() > 1_000
        {
            return Err(TaskError::Audit(format!(
                "provider source recheck entry for `{}` violates its identity, status, size, redirect, or review contract",
                expected.url
            )));
        }
        if !entry.final_url.starts_with("https://")
            || !entry.final_url.is_ascii()
            || entry.final_url.len() > 2_048
            || entry.final_url.contains(['\r', '\n', '@'])
        {
            return Err(TaskError::Audit(format!(
                "provider source recheck entry for `{}` has an unsafe effective URL",
                expected.url
            )));
        }
        if !entry
            .media_type
            .to_ascii_lowercase()
            .starts_with("text/html")
        {
            return Err(TaskError::Audit(format!(
                "provider source recheck entry for `{}` is not HTML documentation",
                expected.url
            )));
        }
        super::validate_sha256(&entry.sha256, "provider source sha256").map_err(TaskError::from)?;
        super::validate_sha256(
            &entry.registered_sha256,
            "registered provider source sha256",
        )
        .map_err(TaskError::from)?;
        if entry.changed_from_registration != (entry.sha256 != entry.registered_sha256) {
            return Err(TaskError::Audit(format!(
                "provider source recheck change flag for `{}` is inconsistent",
                expected.url
            )));
        }
    }
    Ok(())
}

trait LiveClock: Send + Sync {
    fn monotonic_ns(&self) -> u64;
    fn utc_now(&self) -> OffsetDateTime;
}

#[derive(Debug)]
struct SystemLiveClock {
    origin: Instant,
}

impl SystemLiveClock {
    fn new() -> Self {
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

#[derive(Debug, Clone)]
struct ClockReading {
    utc: String,
    monotonic_ns: u64,
}

#[derive(Debug, Clone)]
struct CandidateTiming {
    started: ClockReading,
    completed: ClockReading,
    duration_monotonic_ns: u64,
}

#[derive(Debug, Clone, Copy)]
struct CandidateFailure<'a> {
    stage: &'a str,
    category: &'a str,
    detail: &'a str,
}

fn read_clock(clock: &dyn LiveClock) -> Result<ClockReading, TaskError> {
    Ok(ClockReading {
        utc: format_utc(clock.utc_now()).map_err(TaskError::from)?,
        monotonic_ns: clock.monotonic_ns(),
    })
}

trait InventoryTransportV2 {
    fn get(&mut self, request: &LiveRequest<'_>) -> https::TransportAttempt;
}

impl<R, C> InventoryTransportV2 for https::HttpsTransport<R, C>
where
    R: https::Resolver,
    C: https::Connector,
{
    fn get(&mut self, request: &LiveRequest<'_>) -> https::TransportAttempt {
        self.execute(request)
    }
}

struct LiveRequest<'a> {
    candidate: &'a ExpectedCandidate,
    request_target: &'a str,
    user_agent: &'static str,
    accept: &'static str,
    accept_encoding: &'static str,
    maximum_header_bytes: usize,
    maximum_header_fields: usize,
    maximum_response_bytes: usize,
    connect_timeout_ns: u64,
    read_write_timeout_ns: u64,
    candidate_deadline_ns: u64,
    total_deadline_ns: u64,
}

fn request_target(candidate: &ExpectedCandidate) -> Result<&str, TaskError> {
    let prefix = format!("https://{}", candidate.host);
    candidate.url.strip_prefix(&prefix).ok_or_else(|| {
        TaskError::Audit(format!(
            "compiled URL for `{}` is not an exact HTTPS URL for its registered host",
            candidate.candidate_id
        ))
    })
}

fn execute_comparison(
    registration: &LiveRegistration,
    source_review: &SourceReviewEvidence,
    git: &GitState,
    clock: &dyn LiveClock,
    transport: &mut impl InventoryTransportV2,
) -> Result<LiveObservation, TaskError> {
    let total_started = read_clock(clock)?;
    let total_deadline_ns = total_started
        .monotonic_ns
        .checked_add(TOTAL_DEADLINE_NS)
        .ok_or_else(|| TaskError::Audit("total monotonic deadline overflow".to_owned()))?;
    let mut candidates = Vec::with_capacity(EXPECTED_CANDIDATES.len());
    let mut failures = Vec::new();
    let mut total_response_bytes = 0_u64;

    for expected in &EXPECTED_CANDIDATES {
        let started = read_clock(clock)?;
        let candidate_deadline_ns = started
            .monotonic_ns
            .checked_add(CANDIDATE_DEADLINE_NS)
            .ok_or_else(|| TaskError::Audit("candidate monotonic deadline overflow".to_owned()))?;
        let target = request_target(expected)?;
        let request = LiveRequest {
            candidate: expected,
            request_target: target,
            user_agent: USER_AGENT,
            accept: ACCEPT,
            accept_encoding: ACCEPT_ENCODING,
            maximum_header_bytes: MAXIMUM_HEADER_BYTES,
            maximum_header_fields: MAXIMUM_HEADER_FIELDS,
            maximum_response_bytes: MAXIMUM_RESPONSE_BYTES,
            connect_timeout_ns: CONNECT_TIMEOUT_NS,
            read_write_timeout_ns: READ_WRITE_TIMEOUT_NS,
            candidate_deadline_ns,
            total_deadline_ns,
        };
        let attempt = transport.get(&request);
        let completed = read_clock(clock)?;
        let duration = completed
            .monotonic_ns
            .checked_sub(started.monotonic_ns)
            .ok_or_else(|| TaskError::Audit("candidate monotonic clock regressed".to_owned()))?;
        let timing = CandidateTiming {
            started,
            completed,
            duration_monotonic_ns: duration,
        };
        let candidate = observe_attempt(
            expected,
            registration,
            timing,
            attempt,
            &mut total_response_bytes,
        )?;
        if let Some(failure) = candidate.failure.clone() {
            failures.push(failure);
        }
        let failed = candidate.outcome == "failed";
        candidates.push(candidate);
        if failed {
            break;
        }
    }

    let total_completed = read_clock(clock)?;
    let total_duration = total_completed
        .monotonic_ns
        .checked_sub(total_started.monotonic_ns)
        .ok_or_else(|| TaskError::Audit("total monotonic clock regressed".to_owned()))?;
    if total_duration > TOTAL_DEADLINE_NS && failures.is_empty() {
        let failure = Failure {
            candidate_id: candidates.last().map_or_else(
                || "unattributed".to_owned(),
                |candidate| candidate.candidate_id.clone(),
            ),
            stage: "deadline".to_owned(),
            category: "total_deadline_exceeded".to_owned(),
            detail: "comparison exceeded its frozen total monotonic deadline".to_owned(),
            retryable: false,
        };
        if let Some(candidate) = candidates.last_mut() {
            candidate.outcome = "failed".to_owned();
            candidate.failure = Some(failure.clone());
        }
        failures.push(failure);
    }
    let executor_verdict = if failures.is_empty() && candidates.len() == EXPECTED_CANDIDATES.len() {
        "pass"
    } else {
        "fail"
    };
    let observation = LiveObservation {
        schema_version: OBSERVATION_SCHEMA_VERSION.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        registration_id: REGISTRATION_ID.to_owned(),
        registration_sha256: registration.sha256.clone(),
        source_review: SourceReviewRecord {
            path: source_review.path.clone(),
            sha256: source_review.sha256.clone(),
            retrieved_at_utc: source_review.retrieved_at_utc.clone(),
        },
        implementation_commit: git.implementation_commit.clone(),
        worktree_clean_before_output: git.worktree_clean_before_output,
        execution_mode: EXECUTION_MODE.to_owned(),
        evidence_class: EVIDENCE_CLASS.to_owned(),
        network_access: candidates
            .iter()
            .any(|candidate| candidate.transport.network_attempted()),
        provider_bytes_received: candidates
            .iter()
            .any(|candidate| candidate.transport.provider_bytes_received()),
        execution_host: ExecutionHost {
            operating_system: env::consts::OS.to_owned(),
            architecture: env::consts::ARCH.to_owned(),
        },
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
        total_response_bytes,
        candidates,
        failure_count: failures.len(),
        failures,
        executor_verdict: executor_verdict.to_owned(),
        comparison_verdict: COMPARISON_VERDICT.to_owned(),
        retention: Retention::frozen(),
        qualification: Qualification::all_false(),
    };
    validate_observation(&observation).map_err(TaskError::from)?;
    Ok(observation)
}

fn observe_attempt(
    expected: &ExpectedCandidate,
    registration: &LiveRegistration,
    timing: CandidateTiming,
    attempt: https::TransportAttempt,
    total_response_bytes: &mut u64,
) -> Result<LiveCandidate, TaskError> {
    match attempt.result {
        Ok(response) => observe_response(
            expected,
            registration,
            timing,
            attempt.evidence,
            response,
            total_response_bytes,
        ),
        Err(failure) => Ok(failed_candidate(
            expected,
            timing,
            attempt.evidence,
            None,
            CandidateFailure {
                stage: failure.stage,
                category: failure.category,
                detail: &failure.detail,
            },
        )),
    }
}

fn observe_response(
    expected: &ExpectedCandidate,
    registration: &LiveRegistration,
    timing: CandidateTiming,
    transport: https::TransportEvidence,
    response: ParsedResponse,
    total_response_bytes: &mut u64,
) -> Result<LiveCandidate, TaskError> {
    let response_bytes = u64::try_from(response.body.len())
        .map_err(|_| TaskError::Audit("response size does not fit result schema".to_owned()))?;
    *total_response_bytes = total_response_bytes
        .checked_add(response_bytes)
        .ok_or_else(|| TaskError::Audit("total response byte count overflow".to_owned()))?;
    let http = HttpEvidence {
        version: response.http_version.to_owned(),
        status: response.status,
        framing: response.framing.name().to_owned(),
        header_bytes: response.header_bytes,
        header_fields: response.header_fields,
        media_type: response.media_type.clone(),
        content_encoding: response.content_encoding.clone(),
        location_header_present: response.location_header_present,
        authentication_challenge_present: response.authentication_challenge_present,
        set_cookie_present: response.set_cookie_present,
        upgrade_present: response.upgrade_present,
        declared_content_length: response.declared_content_length,
        response_bytes,
        response_sha256: sha256_hex(&response.body),
    };
    let validation = validate_response(
        expected,
        registration,
        &transport,
        &response,
        *total_response_bytes,
    );
    match validation {
        Ok(rows) => successful_candidate(expected, timing, transport, http, rows, response.status),
        Err(error) => Ok(failed_candidate(
            expected,
            timing,
            transport,
            Some(http),
            CandidateFailure {
                stage: "validation",
                category: error.category(),
                detail: &error.to_string(),
            },
        )),
    }
}

fn validate_response(
    expected: &ExpectedCandidate,
    registration: &LiveRegistration,
    transport: &https::TransportEvidence,
    response: &ParsedResponse,
    total_response_bytes: u64,
) -> Result<Vec<InventoryRow>, super::CompareError> {
    if transport.redirects_followed() != 0
        || response.location_header_present
        || (300..400).contains(&response.status)
    {
        return Err(super::CompareError::new(
            "redirect",
            "redirect status or Location header is forbidden",
        ));
    }
    if transport.retries() != 0 {
        return Err(super::CompareError::new(
            "retry",
            "automatic retry is forbidden",
        ));
    }
    if response.authentication_challenge_present {
        return Err(super::CompareError::new(
            "authentication_challenge",
            "authentication challenge is forbidden",
        ));
    }
    if response.set_cookie_present {
        return Err(super::CompareError::new(
            "cookie",
            "Set-Cookie is forbidden",
        ));
    }
    if response.upgrade_present {
        return Err(super::CompareError::new(
            "protocol_upgrade",
            "HTTP protocol upgrade is forbidden",
        ));
    }
    if response.body.len() > MAXIMUM_RESPONSE_BYTES {
        return Err(super::CompareError::new(
            "response_too_large",
            "response exceeds the per-candidate bound",
        ));
    }
    if total_response_bytes > u64::try_from(MAXIMUM_TOTAL_RESPONSE_BYTES).unwrap_or(u64::MAX) {
        return Err(super::CompareError::new(
            "total_response_too_large",
            "responses exceed the total bound",
        ));
    }
    if response
        .content_encoding
        .as_deref()
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case(ACCEPT_ENCODING))
    {
        return Err(super::CompareError::new(
            "unexpected_content_encoding",
            "response encoding is not identity",
        ));
    }
    match response.status {
        200 => {
            if !response
                .media_type
                .as_deref()
                .is_some_and(super::is_plain_text_media_type)
            {
                return Err(super::CompareError::new(
                    "unexpected_media_type",
                    "HTTP 200 is not text/plain",
                ));
            }
            parse_channel_text(
                &response.body,
                ParseLimits {
                    expected_network: expected.network,
                    channel_families: &REGISTERED_CHANNEL_FAMILIES,
                    reference_start: registration.reference_start,
                    reference_end: registration.reference_end,
                    maximum_response_bytes: MAXIMUM_RESPONSE_BYTES,
                    maximum_line_bytes: MAXIMUM_LINE_BYTES,
                    maximum_rows: MAXIMUM_ROWS,
                },
            )
            .map_err(|error| super::CompareError::new(error.category(), error.to_string()))
        }
        204 if response.body.is_empty() => Ok(Vec::new()),
        204 => Err(super::CompareError::new(
            "body_on_no_content",
            "HTTP 204 carried a body",
        )),
        _ => Err(super::CompareError::new(
            "unexpected_http_status",
            format!("HTTP status {} is not registered", response.status),
        )),
    }
}

fn successful_candidate(
    expected: &ExpectedCandidate,
    timing: CandidateTiming,
    transport: https::TransportEvidence,
    http: HttpEvidence,
    rows: Vec<InventoryRow>,
    status: u16,
) -> Result<LiveCandidate, TaskError> {
    let (station_count, family_summaries, missing_families) = summarize_rows(&rows);
    let row_hash = normalized_rows_sha256(&rows).map_err(TaskError::from)?;
    let outcome = if status == 204 {
        "no_content_204"
    } else if rows.is_empty() {
        "empty_inventory_200"
    } else {
        "inventory_rows"
    };
    Ok(LiveCandidate {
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
        transport,
        http: Some(http),
        row_count: rows.len(),
        station_count,
        family_summaries: family_summaries
            .into_iter()
            .map(|summary| FamilySummary {
                family: summary.family,
                row_count: summary.row_count,
                station_count: summary.station_count,
            })
            .collect(),
        missing_families,
        normalized_rows_sha256: row_hash,
        rows,
        failure: None,
    })
}

fn failed_candidate(
    expected: &ExpectedCandidate,
    timing: CandidateTiming,
    transport: https::TransportEvidence,
    http: Option<HttpEvidence>,
    failure: CandidateFailure<'_>,
) -> LiveCandidate {
    LiveCandidate {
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
        row_count: 0,
        station_count: 0,
        family_summaries: REGISTERED_CHANNEL_FAMILIES
            .iter()
            .map(|family| FamilySummary {
                family: (*family).to_owned(),
                row_count: 0,
                station_count: 0,
            })
            .collect(),
        missing_families: REGISTERED_CHANNEL_FAMILIES
            .iter()
            .map(|family| (*family).to_owned())
            .collect(),
        normalized_rows_sha256: sha256_hex(b"[]"),
        rows: Vec::new(),
        failure: Some(Failure {
            candidate_id: expected.candidate_id.to_owned(),
            stage: failure.stage.to_owned(),
            category: failure.category.to_owned(),
            detail: failure.detail.to_owned(),
            retryable: false,
        }),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveObservation {
    schema_version: String,
    protocol_version: String,
    registration_id: String,
    registration_sha256: String,
    source_review: SourceReviewRecord,
    implementation_commit: String,
    worktree_clean_before_output: bool,
    execution_mode: String,
    evidence_class: String,
    network_access: bool,
    provider_bytes_received: bool,
    execution_host: ExecutionHost,
    started_at_utc: String,
    completed_at_utc: String,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    duration_monotonic_ns: u64,
    registered_request_order: Vec<String>,
    requests_attempted: usize,
    total_response_bytes: u64,
    candidates: Vec<LiveCandidate>,
    failure_count: usize,
    failures: Vec<Failure>,
    executor_verdict: String,
    comparison_verdict: String,
    retention: Retention,
    qualification: Qualification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceReviewRecord {
    path: String,
    sha256: String,
    retrieved_at_utc: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionHost {
    operating_system: String,
    architecture: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveCandidate {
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
    transport: https::TransportEvidence,
    http: Option<HttpEvidence>,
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
struct HttpEvidence {
    version: String,
    status: u16,
    framing: String,
    header_bytes: usize,
    header_fields: usize,
    media_type: Option<String>,
    content_encoding: Option<String>,
    location_header_present: bool,
    authentication_challenge_present: bool,
    set_cookie_present: bool,
    upgrade_present: bool,
    declared_content_length: Option<u64>,
    response_bytes: u64,
    response_sha256: String,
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
struct Retention {
    raw_http_response_persisted: bool,
    raw_http_response_sha256_persisted: bool,
    normalized_station_channel_metadata_persisted: bool,
    dns_tls_http_phase_evidence_persisted: bool,
    certificate_bytes_persisted: bool,
    waveform_requested: bool,
    waveform_persisted: bool,
    credentials_persisted: bool,
    public_redistribution_authorized: bool,
}

impl Retention {
    fn frozen() -> Self {
        Self {
            raw_http_response_persisted: false,
            raw_http_response_sha256_persisted: true,
            normalized_station_channel_metadata_persisted: true,
            dns_tls_http_phase_evidence_persisted: true,
            certificate_bytes_persisted: false,
            waveform_requested: false,
            waveform_persisted: false,
            credentials_persisted: false,
            public_redistribution_authorized: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Qualification {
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

impl Qualification {
    fn all_false() -> Self {
        Self {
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

fn validate_observation(observation: &LiveObservation) -> Result<(), super::CompareError> {
    super::require_equal(
        "schema_version",
        &observation.schema_version,
        OBSERVATION_SCHEMA_VERSION,
    )?;
    super::require_equal(
        "protocol_version",
        &observation.protocol_version,
        PROTOCOL_VERSION,
    )?;
    super::require_equal(
        "registration_id",
        &observation.registration_id,
        REGISTRATION_ID,
    )?;
    super::require_equal(
        "registration_sha256",
        &observation.registration_sha256,
        REGISTRATION_SHA256,
    )?;
    super::require_equal(
        "execution_mode",
        &observation.execution_mode,
        EXECUTION_MODE,
    )?;
    super::require_equal(
        "evidence_class",
        &observation.evidence_class,
        EVIDENCE_CLASS,
    )?;
    validate_commit_identifier(&observation.implementation_commit)
        .map_err(|detail| super::CompareError::new("implementation_commit", detail))?;
    if !observation.worktree_clean_before_output {
        return Err(super::CompareError::new(
            "execution_precondition",
            "live observation requires a clean worktree",
        ));
    }
    super::validate_sha256(&observation.source_review.sha256, "source review sha256")?;
    if observation.source_review.path != SOURCE_REVIEW_PATH {
        return Err(super::CompareError::new(
            "source_review",
            "source review path differs from the contract",
        ));
    }
    let _source_review_utc = validate_canonical_utc(
        &observation.source_review.retrieved_at_utc,
        "source_review.retrieved_at_utc",
    )?;
    validate_host_label(
        &observation.execution_host.operating_system,
        "execution_host.operating_system",
    )?;
    validate_host_label(
        &observation.execution_host.architecture,
        "execution_host.architecture",
    )?;
    let _started_utc = validate_canonical_utc(&observation.started_at_utc, "started_at_utc")?;
    let _completed_utc = validate_canonical_utc(&observation.completed_at_utc, "completed_at_utc")?;
    let duration = observation
        .completed_monotonic_ns
        .checked_sub(observation.started_monotonic_ns)
        .ok_or_else(|| {
            super::CompareError::new("monotonic_order", "observation clock regressed")
        })?;
    if duration != observation.duration_monotonic_ns {
        return Err(super::CompareError::new(
            "duration_mismatch",
            "observation duration is inconsistent",
        ));
    }
    let expected_order = EXPECTED_CANDIDATES
        .iter()
        .map(|candidate| candidate.candidate_id.to_owned())
        .collect::<Vec<_>>();
    if observation.registered_request_order != expected_order
        || observation.requests_attempted != observation.candidates.len()
        || observation.requests_attempted == 0
        || observation.requests_attempted > EXPECTED_CANDIDATES.len()
    {
        return Err(super::CompareError::new(
            "request_count",
            "live request count/order is inconsistent",
        ));
    }
    let mut total = 0_u64;
    let mut nested_failures = Vec::new();
    let mut prior_completed = observation.started_monotonic_ns;
    for (index, (candidate, expected)) in observation
        .candidates
        .iter()
        .zip(EXPECTED_CANDIDATES.iter())
        .enumerate()
    {
        if candidate.candidate_id != expected.candidate_id
            || candidate.provider != expected.provider
            || candidate.network != expected.network
            || candidate.url != expected.url
            || candidate.canonical_request_sha256 != expected.request_sha256
        {
            return Err(super::CompareError::new(
                "candidate_identity",
                "candidate differs from the registration",
            ));
        }
        if candidate.started_monotonic_ns < prior_completed
            || candidate.completed_monotonic_ns < candidate.started_monotonic_ns
            || candidate.completed_monotonic_ns > observation.completed_monotonic_ns
        {
            return Err(super::CompareError::new(
                "serial_timing",
                "candidate spans overlap or escape the observation",
            ));
        }
        let _candidate_started_utc =
            validate_canonical_utc(&candidate.started_at_utc, "candidate.started_at_utc")?;
        let _candidate_completed_utc =
            validate_canonical_utc(&candidate.completed_at_utc, "candidate.completed_at_utc")?;
        let candidate_duration = candidate
            .completed_monotonic_ns
            .checked_sub(candidate.started_monotonic_ns)
            .ok_or_else(|| {
                super::CompareError::new("serial_timing", "candidate monotonic clock regressed")
            })?;
        if candidate_duration != candidate.duration_monotonic_ns {
            return Err(super::CompareError::new(
                "candidate_duration",
                "candidate duration is inconsistent",
            ));
        }
        prior_completed = candidate.completed_monotonic_ns;
        https::validate_evidence(&candidate.transport, expected)?;
        https::validate_phase_bounds(
            &candidate.transport,
            candidate.started_monotonic_ns,
            candidate.completed_monotonic_ns,
        )?;
        if candidate.http.is_some() && !candidate.transport.authenticated_https() {
            return Err(super::CompareError::new(
                "transport_authentication",
                "HTTP evidence exists without an authenticated one-shot HTTPS connection",
            ));
        }
        if candidate.row_count != candidate.rows.len()
            || candidate.normalized_rows_sha256 != normalized_rows_sha256(&candidate.rows)?
        {
            return Err(super::CompareError::new(
                "candidate_rows",
                "candidate row evidence is inconsistent",
            ));
        }
        validate_candidate_rows(candidate, expected)?;
        if let Some(http) = &candidate.http {
            validate_http_evidence(http, &candidate.transport)?;
            total = total.checked_add(http.response_bytes).ok_or_else(|| {
                super::CompareError::new("response_size_overflow", "response byte sum overflow")
            })?;
        }
        if let Some(failure) = &candidate.failure {
            if failure.candidate_id != candidate.candidate_id
                || failure.stage.is_empty()
                || failure.category.is_empty()
                || failure.detail.is_empty()
                || failure.retryable
                || candidate.outcome != "failed"
                || !candidate.rows.is_empty()
                || index + 1 != observation.candidates.len()
            {
                return Err(super::CompareError::new(
                    "candidate_failure",
                    "failure evidence is malformed, retryable, or not terminal",
                ));
            }
            nested_failures.push(failure.clone());
        } else {
            validate_success_outcome(candidate)?;
        }
    }
    if total != observation.total_response_bytes
        || observation.failure_count != observation.failures.len()
        || observation.failures != nested_failures
    {
        return Err(super::CompareError::new(
            "observation_summary",
            "live result summary is inconsistent",
        ));
    }
    if observation.candidates.len() < EXPECTED_CANDIDATES.len()
        && observation
            .candidates
            .last()
            .is_none_or(|candidate| candidate.failure.is_none())
    {
        return Err(super::CompareError::new(
            "incomplete_execution",
            "a short candidate prefix must end in explicit failure evidence",
        ));
    }
    let network_attempted = observation
        .candidates
        .iter()
        .any(|candidate| candidate.transport.network_attempted());
    if observation.network_access != network_attempted {
        return Err(super::CompareError::new(
            "network_access",
            "network-access summary differs from transport-attempt evidence",
        ));
    }
    let provider_bytes_received = observation
        .candidates
        .iter()
        .any(|candidate| candidate.transport.provider_bytes_received());
    if observation.provider_bytes_received != provider_bytes_received {
        return Err(super::CompareError::new(
            "provider_bytes_received",
            "provider-byte summary differs from the counted HTTP read evidence",
        ));
    }
    let success = observation.failures.is_empty()
        && observation.candidates.len() == EXPECTED_CANDIDATES.len()
        && observation
            .candidates
            .iter()
            .all(|candidate| candidate.failure.is_none());
    super::require_equal(
        "executor_verdict",
        &observation.executor_verdict,
        if success { "pass" } else { "fail" },
    )?;
    super::require_equal(
        "comparison_verdict",
        &observation.comparison_verdict,
        COMPARISON_VERDICT,
    )?;
    if observation.retention != Retention::frozen()
        || observation.qualification != Qualification::all_false()
    {
        return Err(super::CompareError::new(
            "claim_boundary",
            "retention or qualification exceeds the registration",
        ));
    }
    Ok(())
}

fn validate_canonical_utc(
    value: &str,
    field: &'static str,
) -> Result<OffsetDateTime, super::CompareError> {
    let parsed = OffsetDateTime::parse(value, &Rfc3339).map_err(|source| {
        super::CompareError::new(field, format!("parse UTC timestamp: {source}"))
    })?;
    let canonical =
        format_utc(parsed).map_err(|source| super::CompareError::new(field, source.to_string()))?;
    if canonical != value {
        return Err(super::CompareError::new(
            field,
            "UTC timestamp is not in the canonical output form",
        ));
    }
    Ok(parsed)
}

fn validate_host_label(value: &str, field: &'static str) -> Result<(), super::CompareError> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(super::CompareError::new(
            field,
            "execution-host label is not bounded safe ASCII",
        ));
    }
    Ok(())
}

fn validate_candidate_rows(
    candidate: &LiveCandidate,
    expected: &ExpectedCandidate,
) -> Result<(), super::CompareError> {
    if candidate.rows.len() > MAXIMUM_ROWS
        || candidate.rows.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(super::CompareError::new(
            "candidate_rows",
            "normalized rows exceed their bound or are not strictly sorted and unique",
        ));
    }
    let reference_start = OffsetDateTime::parse(REFERENCE_START, &Rfc3339).map_err(|source| {
        super::CompareError::new(
            "compiled_reference_time",
            format!("parse compiled reference start: {source}"),
        )
    })?;
    let reference_end = OffsetDateTime::parse(REFERENCE_END, &Rfc3339).map_err(|source| {
        super::CompareError::new(
            "compiled_reference_time",
            format!("parse compiled reference end: {source}"),
        )
    })?;
    let limits = ParseLimits {
        expected_network: expected.network,
        channel_families: &REGISTERED_CHANNEL_FAMILIES,
        reference_start,
        reference_end,
        maximum_response_bytes: MAXIMUM_RESPONSE_BYTES,
        maximum_line_bytes: MAXIMUM_LINE_BYTES,
        maximum_rows: MAXIMUM_ROWS,
    };
    for row in &candidate.rows {
        super::parser::validate_inventory_row(row, limits).map_err(|source| {
            super::CompareError::new(
                source.category(),
                format!("validate retained row: {source}"),
            )
        })?;
    }
    let (station_count, summaries, missing_families) = summarize_rows(&candidate.rows);
    let summaries = summaries
        .into_iter()
        .map(|summary| FamilySummary {
            family: summary.family,
            row_count: summary.row_count,
            station_count: summary.station_count,
        })
        .collect::<Vec<_>>();
    if candidate.station_count != station_count
        || candidate.family_summaries != summaries
        || candidate.missing_families != missing_families
    {
        return Err(super::CompareError::new(
            "candidate_summary",
            "station or channel-family summaries differ from retained rows",
        ));
    }
    Ok(())
}

fn validate_http_evidence(
    http: &HttpEvidence,
    transport: &https::TransportEvidence,
) -> Result<(), super::CompareError> {
    super::validate_sha256(&http.response_sha256, "response sha256")?;
    if http.version != "HTTP/1.1"
        || http.header_bytes == 0
        || http.header_bytes > MAXIMUM_HEADER_BYTES
        || http.header_fields > MAXIMUM_HEADER_FIELDS
        || http.response_bytes > u64::try_from(MAXIMUM_RESPONSE_BYTES).unwrap_or(u64::MAX)
        || !transport.provider_bytes_received()
        || transport.http_bytes_received()
            < u64::try_from(http.header_bytes)
                .unwrap_or(u64::MAX)
                .saturating_add(http.response_bytes)
    {
        return Err(super::CompareError::new(
            "http_evidence",
            "HTTP evidence exceeds bounds or disagrees with counted input bytes",
        ));
    }
    match http.framing.as_str() {
        "content_length" if http.declared_content_length == Some(http.response_bytes) => {}
        "chunked" | "connection_close" if http.declared_content_length.is_none() => {}
        _ => {
            return Err(super::CompareError::new(
                "http_framing",
                "HTTP framing and declared length are inconsistent",
            ));
        }
    }
    Ok(())
}

fn validate_success_outcome(candidate: &LiveCandidate) -> Result<(), super::CompareError> {
    let http = candidate.http.as_ref().ok_or_else(|| {
        super::CompareError::new(
            "successful_http",
            "successful candidate omitted retained HTTP evidence",
        )
    })?;
    if http.location_header_present
        || http.authentication_challenge_present
        || http.set_cookie_present
        || http.upgrade_present
        || http
            .content_encoding
            .as_deref()
            .is_some_and(|encoding| !encoding.eq_ignore_ascii_case(ACCEPT_ENCODING))
    {
        return Err(super::CompareError::new(
            "successful_http",
            "successful candidate retains a forbidden HTTP policy outcome",
        ));
    }
    let expected_outcome = match http.status {
        200 if http
            .media_type
            .as_deref()
            .is_some_and(super::is_plain_text_media_type) =>
        {
            if candidate.rows.is_empty() {
                "empty_inventory_200"
            } else {
                "inventory_rows"
            }
        }
        204 if http.response_bytes == 0 && candidate.rows.is_empty() => "no_content_204",
        _ => {
            return Err(super::CompareError::new(
                "successful_http",
                "successful candidate has an unregistered status, media type, or body",
            ));
        }
    };
    if candidate.outcome != expected_outcome {
        return Err(super::CompareError::new(
            "candidate_outcome",
            "candidate outcome differs from its retained HTTP and row evidence",
        ));
    }
    Ok(())
}

fn validate_observation_bytes(bytes: &[u8]) -> Result<LiveObservation, super::CompareError> {
    if bytes.len() > MAXIMUM_OBSERVATION_BYTES {
        return Err(super::CompareError::new(
            "observation_too_large",
            "live observation exceeds its byte limit",
        ));
    }
    let observation: LiveObservation = serde_json::from_slice(bytes).map_err(|source| {
        super::CompareError::new(
            "observation_json",
            format!("parse strict live observation JSON: {source}"),
        )
    })?;
    validate_observation(&observation)?;
    Ok(observation)
}

fn write_observation(path: &Path, observation: &LiveObservation) -> Result<(), TaskError> {
    let mut bytes = serde_json::to_vec_pretty(observation)
        .map_err(|source| TaskError::Audit(format!("serialize live observation: {source}")))?;
    bytes.push(b'\n');
    let _validated = validate_observation_bytes(&bytes).map_err(TaskError::from)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|source| TaskError::Io("create live inventory-comparison evidence", source))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|source| TaskError::Io("write live inventory-comparison evidence", source))
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::atomic::{AtomicU64, Ordering},
    };

    use time::{OffsetDateTime, format_description::well_known::Rfc3339};

    use super::{
        EXECUTION_MODE, EXPECTED_SOURCE_DOCUMENTS, InventoryTransportV2, LiveClock,
        LiveRegistration, LiveRequest, REGISTRATION_ID, REGISTRATION_SHA256,
        SOURCE_REVIEW_CLAIM_BOUNDARY, SOURCE_REVIEW_PATH, SOURCE_REVIEW_SCHEMA_VERSION,
        SourceReviewDocument, SourceReviewEntry, SourceReviewEvidence, execute_comparison, https,
        sha256_hex, validate_observation, validate_source_review_document,
    };
    use crate::provider_audit::inventory_compare::{EXPECTED_CANDIDATES, GitState};

    #[derive(Debug)]
    struct ManualClock {
        next_monotonic_ns: AtomicU64,
    }

    impl ManualClock {
        fn new() -> Self {
            Self {
                next_monotonic_ns: AtomicU64::new(0),
            }
        }
    }

    impl LiveClock for ManualClock {
        fn monotonic_ns(&self) -> u64 {
            self.next_monotonic_ns.fetch_add(1_000, Ordering::SeqCst)
        }

        fn utc_now(&self) -> OffsetDateTime {
            OffsetDateTime::parse("2026-08-13T01:00:00Z", &Rfc3339)
                .expect("fixed test UTC must parse")
        }
    }

    #[derive(Debug)]
    struct ScriptedTransport {
        attempts: VecDeque<https::TransportAttempt>,
        requested_candidates: Vec<String>,
    }

    impl ScriptedTransport {
        fn new(attempts: Vec<https::TransportAttempt>) -> Self {
            Self {
                attempts: attempts.into(),
                requested_candidates: Vec::new(),
            }
        }
    }

    impl InventoryTransportV2 for ScriptedTransport {
        fn get(&mut self, request: &LiveRequest<'_>) -> https::TransportAttempt {
            self.requested_candidates
                .push(request.candidate.candidate_id.to_owned());
            self.attempts
                .pop_front()
                .expect("scripted transport must contain every expected attempt")
        }
    }

    fn registration() -> LiveRegistration {
        LiveRegistration {
            sha256: REGISTRATION_SHA256.to_owned(),
            execution_authorized: true,
            registered_at: OffsetDateTime::parse("2026-08-13T00:30:14.180Z", &Rfc3339)
                .expect("registration start must parse"),
            expires_at: OffsetDateTime::parse("2026-08-20T23:59:59Z", &Rfc3339)
                .expect("registration expiry must parse"),
            reference_start: OffsetDateTime::parse("2026-08-12T00:00:00Z", &Rfc3339)
                .expect("reference start must parse"),
            reference_end: OffsetDateTime::parse("2026-08-13T00:00:00Z", &Rfc3339)
                .expect("reference end must parse"),
        }
    }

    fn source_review() -> SourceReviewEvidence {
        SourceReviewEvidence {
            path: SOURCE_REVIEW_PATH.to_owned(),
            sha256: sha256_hex(b"scripted source review"),
            retrieved_at_utc: "2026-08-13T00:45:00Z".to_owned(),
        }
    }

    fn source_review_document() -> SourceReviewDocument {
        SourceReviewDocument {
            schema_version: SOURCE_REVIEW_SCHEMA_VERSION.to_owned(),
            registration_id: REGISTRATION_ID.to_owned(),
            registration_sha256: REGISTRATION_SHA256.to_owned(),
            retrieved_at_utc: "2026-08-13T00:45:00Z".to_owned(),
            network_access: true,
            documents: EXPECTED_SOURCE_DOCUMENTS
                .iter()
                .map(|expected| SourceReviewEntry {
                    url: expected.url.to_owned(),
                    final_url: expected.url.to_owned(),
                    redirect_count: 0,
                    http_status: 200,
                    bytes: 1,
                    media_type: "text/html; charset=utf-8".to_owned(),
                    sha256: expected.registered_sha256.to_owned(),
                    registered_sha256: expected.registered_sha256.to_owned(),
                    changed_from_registration: false,
                    material_change_detected: false,
                    review: "No material endpoint, access, terms, rights, selector, limit, or retention change was identified."
                        .to_owned(),
                })
                .collect(),
            material_change_detected: false,
            review_verdict: "pass_for_registered_metadata_execution".to_owned(),
            claim_boundary: SOURCE_REVIEW_CLAIM_BOUNDARY.to_owned(),
        }
    }

    fn git_state() -> GitState {
        GitState {
            implementation_commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            worktree_clean_before_output: true,
        }
    }

    fn http_response(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
        let mut response = format!("HTTP/1.1 {status}\r\n").into_bytes();
        for header in headers {
            response.extend_from_slice(header.as_bytes());
            response.extend_from_slice(b"\r\n");
        }
        response.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        response.extend_from_slice(body);
        response
    }

    fn fixture_attempts() -> Vec<https::TransportAttempt> {
        let root = super::super::super::super::workspace_root()
            .expect("workspace root must resolve in tests");
        EXPECTED_CANDIDATES
            .iter()
            .enumerate()
            .map(|(index, expected)| {
                let body = std::fs::read(root.join(expected.fixture_path))
                    .expect("registered inventory fixture must be readable");
                let response = http_response(
                    "200 OK",
                    &["Content-Type: text/plain", "Connection: close"],
                    &body,
                );
                let phase_base = 1_000 + u64::try_from(index).expect("index must fit") * 2_000;
                https::scripted_authenticated_attempt(expected, &response, phase_base)
            })
            .collect()
    }

    #[test]
    fn registration_hash_is_canonical_and_frozen() {
        let root = super::super::super::super::workspace_root()
            .expect("workspace root must resolve in tests");
        let bytes = std::fs::read(root.join(super::REGISTRATION_PATH))
            .expect("version-2 registration must be readable");
        assert_eq!(sha256_hex(&bytes), REGISTRATION_SHA256);
    }

    #[test]
    fn source_review_requires_exact_order_and_consistent_change_flags() {
        let valid = source_review_document();
        validate_source_review_document(&valid).expect("exact source review must validate");

        let mut mismatched_change = source_review_document();
        mismatched_change.documents[0].changed_from_registration = true;
        assert!(validate_source_review_document(&mismatched_change).is_err());

        let mut wrong_order = source_review_document();
        wrong_order.documents.swap(0, 1);
        assert!(validate_source_review_document(&wrong_order).is_err());

        let mut material_change = source_review_document();
        material_change.documents[0].material_change_detected = true;
        assert!(validate_source_review_document(&material_change).is_err());
    }

    #[test]
    fn scripted_live_fixture_path_is_serial_and_deterministic() {
        let run_once = || {
            let clock = ManualClock::new();
            let mut transport = ScriptedTransport::new(fixture_attempts());
            let observation = execute_comparison(
                &registration(),
                &source_review(),
                &git_state(),
                &clock,
                &mut transport,
            )
            .expect("scripted authenticated comparison must pass");
            (observation, transport.requested_candidates)
        };
        let (first, first_order) = run_once();
        let (second, second_order) = run_once();
        assert_eq!(first.executor_verdict, "pass");
        assert_eq!(first.execution_mode, EXECUTION_MODE);
        assert_eq!(first.requests_attempted, 2);
        assert!(
            first
                .candidates
                .iter()
                .all(|candidate| candidate.row_count > 0)
        );
        let expected_order = EXPECTED_CANDIDATES
            .iter()
            .map(|candidate| candidate.candidate_id.to_owned())
            .collect::<Vec<_>>();
        assert_eq!(first_order, expected_order);
        assert_eq!(second_order, expected_order);
        assert_eq!(
            serde_json::to_value(first).expect("first result must serialize"),
            serde_json::to_value(second).expect("second result must serialize")
        );
    }

    #[test]
    fn first_transport_failure_stops_the_second_candidate() {
        let clock = ManualClock::new();
        let mut transport = ScriptedTransport::new(vec![https::scripted_dns_failure(
            &EXPECTED_CANDIDATES[0],
            1_000,
        )]);
        let observation = execute_comparison(
            &registration(),
            &source_review(),
            &git_state(),
            &clock,
            &mut transport,
        )
        .expect("failure evidence must still form a valid observation");
        assert_eq!(observation.executor_verdict, "fail");
        assert_eq!(observation.requests_attempted, 1);
        assert_eq!(observation.failure_count, 1);
        assert_eq!(observation.failures[0].category, "dns_resolution_failed");
        assert!(!observation.provider_bytes_received);
        assert_eq!(
            transport.requested_candidates,
            vec![EXPECTED_CANDIDATES[0].candidate_id]
        );
    }

    #[test]
    fn forbidden_http_outcomes_fail_without_a_second_request() {
        let cases = [
            (
                http_response(
                    "302 Found",
                    &["Location: https://example.invalid/elsewhere"],
                    b"",
                ),
                "redirect",
            ),
            (
                http_response("401 Unauthorized", &["WWW-Authenticate: Basic"], b""),
                "authentication_challenge",
            ),
            (
                http_response(
                    "200 OK",
                    &["Content-Type: text/plain", "Set-Cookie: audit=no"],
                    b"",
                ),
                "cookie",
            ),
            (
                http_response(
                    "200 OK",
                    &["Content-Type: text/plain", "Content-Encoding: gzip"],
                    b"",
                ),
                "unexpected_content_encoding",
            ),
            (
                http_response("200 OK", &["Content-Type: application/json"], b"{}"),
                "unexpected_media_type",
            ),
            (
                http_response("500 Server Error", &["Content-Type: text/plain"], b"failed"),
                "unexpected_http_status",
            ),
        ];
        for (response, category) in cases {
            let clock = ManualClock::new();
            let attempt =
                https::scripted_authenticated_attempt(&EXPECTED_CANDIDATES[0], &response, 1_000);
            let mut transport = ScriptedTransport::new(vec![attempt]);
            let observation = execute_comparison(
                &registration(),
                &source_review(),
                &git_state(),
                &clock,
                &mut transport,
            )
            .expect("forbidden HTTP evidence must serialize as a failure");
            assert_eq!(observation.failures[0].category, category);
            assert_eq!(observation.requests_attempted, 1);
            assert!(observation.provider_bytes_received);
        }
    }

    #[test]
    fn truncated_http_failure_preserves_and_validates_received_byte_evidence() {
        let clock = ManualClock::new();
        let response =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 4\r\n\r\nxy";
        let attempt =
            https::scripted_authenticated_attempt(&EXPECTED_CANDIDATES[0], response, 1_000);
        let mut transport = ScriptedTransport::new(vec![attempt]);
        let mut observation = execute_comparison(
            &registration(),
            &source_review(),
            &git_state(),
            &clock,
            &mut transport,
        )
        .expect("truncated response must produce bounded failure evidence");

        assert_eq!(observation.failures[0].category, "truncated_response_body");
        assert!(observation.provider_bytes_received);

        observation.provider_bytes_received = false;
        assert!(validate_observation(&observation).is_err());
    }
}
