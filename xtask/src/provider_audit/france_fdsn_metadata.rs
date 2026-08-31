use std::{
    collections::{BTreeSet, VecDeque},
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    http1::{self, ParsedResponse, ResponseLimits},
    https::{
        self, EvidenceContract, HttpsRequest, LiveClock, RedactedTransportEvidence, SystemLiveClock,
    },
    inventory_compare::parser::{
        FdsnErrorDiagnostic, InventoryRow, ParseLimits, normalize_fdsn_error, parse_channel_text,
        validate_inventory_row,
    },
};
use crate::{
    TaskError,
    parser_caller_limits::{
        SELECTED_HTTP_MAXIMUM_HEADER_BYTES as MAXIMUM_HEADER_BYTES,
        SELECTED_HTTP_MAXIMUM_HEADER_FIELDS as MAXIMUM_HEADER_FIELDS,
        SELECTED_INVENTORY_MAXIMUM_LINE_BYTES as MAXIMUM_LINE_BYTES,
        SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS as MAXIMUM_ROWS_PER_RESPONSE,
        SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES as MAXIMUM_BODY_BYTES_PER_RESPONSE,
    },
};

const ATTEMPT_SCHEMA_VERSION: &str = "eew.france-fdsn-station-metadata-attempt/1";
const RESULT_SCHEMA_VERSION: &str = "eew.france-fdsn-station-metadata-observation/1";
const PROTOCOL_VERSION: &str = "eew.france-fdsn-station-metadata-protocol/1";
const REGISTRATION_SCHEMA_VERSION: &str = "eew.france-fdsn-station-metadata-registration/1";
const HOST: &str = "seisdata.epos-france.fr";
const USER_AGENT: &str = "eew-iteration0-france-fdsn-metadata/0.1";
const ACCEPT: &str = "text/plain";
const ACCEPT_ENCODING: &str = "identity";
const REFERENCE_START: &str = "2026-08-12T00:00:00Z";
const REFERENCE_END: &str = "2026-08-13T00:00:00Z";

// These values intentionally remain empty until a later, separately reviewed,
// expiring one-use registration binds exact implementation and evidence commits.
const LIVE_REGISTRATION_ID: &str = "";
const LIVE_REGISTRATION_PATH: &str = "";
const LIVE_REGISTRATION_SHA256: &str = "";
const IMPLEMENTATION_CHECKPOINT_COMMIT: &str = "";
const EVIDENCE_CHECKPOINT_COMMIT: &str = "";
const IMPLEMENTATION_MACHINE_EVIDENCE_PATH: &str = "";
const IMPLEMENTATION_MACHINE_EVIDENCE_SHA256: &str = "";
const IMPLEMENTATION_HUMAN_EVIDENCE_PATH: &str = "";
const IMPLEMENTATION_HUMAN_EVIDENCE_SHA256: &str = "";

const DECISION_COMMIT: &str = "0ecd83d22a3d939f6cba365cca5821136d226563";
const DECISION_PATH: &str = "internal/decisions/0025-france-fdsn-station-metadata-preflight.md";
const DECISION_BYTES: u64 = 20_037;
const DECISION_SHA256: &str = "dcf1382836c58ff5e0ceb378401cd11110045441b1642ee4461fb8fde1348491";
const SOURCE_REVIEW_PATH: &str =
    "internal/evidence/reports/2026-08-13-france-fdsn-station-metadata-source-review.json";
const SOURCE_REVIEW_BYTES: u64 = 20_435;
const SOURCE_REVIEW_SHA256: &str =
    "48edcb71bfebb83cc84ebb16a5d5ad94132ea291126328b6735eecf54936d9c7";

const CONNECT_TIMEOUT_NS: u64 = 10_000_000_000;
const READ_WRITE_TIMEOUT_NS: u64 = 15_000_000_000;
const CANDIDATE_AND_TOTAL_DEADLINE_NS: u64 = 45_000_000_000;
const MAXIMUM_TOTAL_BODY_BYTES: u64 = 8_388_608;
const MAXIMUM_TOTAL_ROWS: usize = 50_000;
const MAXIMUM_ERROR_INPUT_BYTES: usize = 16_384;
const MAXIMUM_ERROR_REASON_BYTES: usize = 160;
const MAXIMUM_REGISTRATION_BYTES: usize = 65_536;
const MAXIMUM_ATTEMPT_BYTES: usize = 67_108_864;
const MAXIMUM_RESULT_BYTES: usize = 67_108_864;
const ATTEMPT_FILE_NAME: &str = "attempt.json";
const PARTIAL_ATTEMPT_FILE_NAME: &str = "attempt.json.partial";

const FR_BH_FIXTURE: &[u8] =
    include_bytes!("../../../tests/fixtures/france-fdsn-metadata/v1/fr-bh.txt");
const FR_HH_FIXTURE: &[u8] =
    include_bytes!("../../../tests/fixtures/france-fdsn-metadata/v1/fr-hh.txt");
const RA_HN_FIXTURE: &[u8] =
    include_bytes!("../../../tests/fixtures/france-fdsn-metadata/v1/ra-hn.txt");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FixtureResponse {
    Text {
        path: &'static str,
        body: &'static [u8],
    },
    NoContent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RequestSpec {
    ordinal: u8,
    request_id: &'static str,
    network: &'static str,
    channel_family: &'static str,
    url: &'static str,
    request_target: &'static str,
    canonical_request_sha256: &'static str,
    rendered_http_request_sha256: &'static str,
    fixture: FixtureResponse,
}

const REQUESTS: [RequestSpec; 4] = [
    RequestSpec {
        ordinal: 1,
        request_id: "fr_bh",
        network: "FR",
        channel_family: "BH?",
        url: "https://seisdata.epos-france.fr/fdsnws/station/1/query?network=FR&channel=BH%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
        request_target: "/fdsnws/station/1/query?network=FR&channel=BH%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
        canonical_request_sha256: "42ab105c14ac21cbc9cf434dc745dc4d72cc5a145236ac1140c5d5462577fd17",
        rendered_http_request_sha256: "bf3de0fb720d32eaf3ac4f466ac9ac52fcd116633d81c120eaaa6e44a3640ac2",
        fixture: FixtureResponse::Text {
            path: "tests/fixtures/france-fdsn-metadata/v1/fr-bh.txt",
            body: FR_BH_FIXTURE,
        },
    },
    RequestSpec {
        ordinal: 2,
        request_id: "fr_hh",
        network: "FR",
        channel_family: "HH?",
        url: "https://seisdata.epos-france.fr/fdsnws/station/1/query?network=FR&channel=HH%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
        request_target: "/fdsnws/station/1/query?network=FR&channel=HH%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
        canonical_request_sha256: "80f5948793d91105fac89bb58b74c5aa108ae6bc9b9d6c4945b445f443c63136",
        rendered_http_request_sha256: "32b7dc7427c115c98633769db0d59f65737c42d99733ad4e30d2f054b74fed70",
        fixture: FixtureResponse::Text {
            path: "tests/fixtures/france-fdsn-metadata/v1/fr-hh.txt",
            body: FR_HH_FIXTURE,
        },
    },
    RequestSpec {
        ordinal: 3,
        request_id: "fr_hn",
        network: "FR",
        channel_family: "HN?",
        url: "https://seisdata.epos-france.fr/fdsnws/station/1/query?network=FR&channel=HN%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
        request_target: "/fdsnws/station/1/query?network=FR&channel=HN%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
        canonical_request_sha256: "d6141081e8c792a01ae19a2fa79adb1548f56baa4a4fff981115d8b413a2cc3f",
        rendered_http_request_sha256: "85bcd8c13dd96389ed69f98a00f982747809de52d753864e217c0456538b0ca4",
        fixture: FixtureResponse::NoContent,
    },
    RequestSpec {
        ordinal: 4,
        request_id: "ra_hn",
        network: "RA",
        channel_family: "HN?",
        url: "https://seisdata.epos-france.fr/fdsnws/station/1/query?network=RA&channel=HN%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
        request_target: "/fdsnws/station/1/query?network=RA&channel=HN%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
        canonical_request_sha256: "d170e261b335e94cfb15c24212df5c20ee84a01fdc32b62a033597cfca880443",
        rendered_http_request_sha256: "a491da89d1c774a16a7ec42e0f1ff3a6a5dc32ebcbe10b7961eec9b2fde8f58e",
        fixture: FixtureResponse::Text {
            path: "tests/fixtures/france-fdsn-metadata/v1/ra-hn.txt",
            body: RA_HN_FIXTURE,
        },
    },
];

pub(crate) fn run_fixture(
    root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let arguments = parse_fixture_arguments(root, arguments)?;
    let mut reserved = reserve_outputs(
        root,
        &arguments.temporary_output,
        &arguments.result_output,
        OutputScope::Fixture,
    )?;
    let clock: Arc<dyn LiveClock> = Arc::new(ManualClock::fixture()?);
    let mut transport = FixtureTransport::new()?;
    let context = ExecutionContext::fixture();
    let mut store = FileAttemptStore;
    let observation = execute_and_write(
        &reserved.temporary_output,
        &context,
        clock.as_ref(),
        &mut transport,
        &mut store,
    )?;
    transport.require_consumed()?;
    promote_output(&mut reserved, clock.as_ref())?;
    return_execution_outcome(&observation)
}

pub(crate) fn run_live(
    root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let arguments = parse_live_arguments(root, arguments)?;
    if live_binding_is_incomplete() {
        return Err(TaskError::Audit(
            "France FDSN station metadata v1 has no compiled live registration and implementation evidence; no output, resolver, or socket was constructed"
                .to_owned(),
        ));
    }

    let registration = load_live_registration(root, &arguments.registration)?;
    let registered_temporary =
        resolve_workspace_path(root, Path::new(&registration.temporary_directory))?;
    if arguments.temporary_output != registered_temporary {
        return Err(TaskError::Audit(
            "temporary output differs from the exact France FDSN registration".to_owned(),
        ));
    }
    if !worktree_is_clean(root)? {
        return Err(TaskError::Audit(
            "France FDSN station metadata v1 requires a clean committed worktree before output or resolver construction"
                .to_owned(),
        ));
    }
    let result_output = resolve_workspace_path(root, Path::new(&registration.result_output))?;
    let mut reserved = reserve_outputs(
        root,
        &arguments.temporary_output,
        &result_output,
        OutputScope::Live,
    )?;
    let clock: Arc<dyn LiveClock> = Arc::new(SystemLiveClock::new());
    let inner = https::HttpsTransport::production(Arc::clone(&clock))?;
    let mut transport = LiveTransport { inner };
    let context = ExecutionContext::live(&registration);
    let mut store = FileAttemptStore;
    let observation = execute_and_write(
        &reserved.temporary_output,
        &context,
        clock.as_ref(),
        &mut transport,
        &mut store,
    )?;
    promote_output(&mut reserved, clock.as_ref())?;
    return_execution_outcome(&observation)
}

fn live_binding_is_incomplete() -> bool {
    [
        LIVE_REGISTRATION_ID,
        LIVE_REGISTRATION_PATH,
        LIVE_REGISTRATION_SHA256,
        IMPLEMENTATION_CHECKPOINT_COMMIT,
        EVIDENCE_CHECKPOINT_COMMIT,
        IMPLEMENTATION_MACHINE_EVIDENCE_PATH,
        IMPLEMENTATION_MACHINE_EVIDENCE_SHA256,
        IMPLEMENTATION_HUMAN_EVIDENCE_PATH,
        IMPLEMENTATION_HUMAN_EVIDENCE_SHA256,
    ]
    .iter()
    .any(|value| value.is_empty())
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputScope {
    Fixture,
    Live,
}

struct ReservedOutputs {
    temporary_output: PathBuf,
    result_output: PathBuf,
    result_partial: PathBuf,
    result_file: Option<File>,
}

fn reserve_outputs(
    root: &Path,
    temporary_output: &Path,
    result_output: &Path,
    scope: OutputScope,
) -> Result<ReservedOutputs, TaskError> {
    validate_temporary_output(root, temporary_output)?;
    validate_result_output(root, result_output, scope)?;
    if result_output.starts_with(temporary_output) {
        return Err(TaskError::Audit(
            "France FDSN result output must be outside the temporary directory".to_owned(),
        ));
    }
    let result_partial = partial_result_path(result_output)?;
    if result_partial.exists() {
        return Err(TaskError::Audit(format!(
            "refusing to replace incomplete France FDSN result `{}`",
            result_partial.display()
        )));
    }
    fs::create_dir(temporary_output)
        .map_err(|source| TaskError::Io("reserve France FDSN temporary directory", source))?;
    let result_file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&result_partial)
    {
        Ok(file) => file,
        Err(source) => {
            fs::remove_dir(temporary_output).map_err(|cleanup| {
                TaskError::Audit(format!(
                    "reserve France FDSN final output: {source}; remove unused temporary reservation: {cleanup}"
                ))
            })?;
            return Err(TaskError::Io("reserve France FDSN final output", source));
        }
    };
    Ok(ReservedOutputs {
        temporary_output: temporary_output.to_path_buf(),
        result_output: result_output.to_path_buf(),
        result_partial,
        result_file: Some(result_file),
    })
}

fn validate_temporary_output(root: &Path, output: &Path) -> Result<(), TaskError> {
    validate_new_descendant(root, &root.join("target"), output, "temporary output")?;
    if output.extension().is_some() {
        return Err(TaskError::Audit(
            "France FDSN temporary output must be an extension-free directory path".to_owned(),
        ));
    }
    Ok(())
}

fn validate_result_output(root: &Path, output: &Path, scope: OutputScope) -> Result<(), TaskError> {
    let base = match scope {
        OutputScope::Fixture => root.join("target"),
        OutputScope::Live => root.join("internal/evidence/reports"),
    };
    validate_new_descendant(root, &base, output, "result output")?;
    if output.extension() != Some(OsStr::new("json")) {
        return Err(TaskError::Audit(
            "France FDSN result output must have a .json extension".to_owned(),
        ));
    }
    Ok(())
}

fn validate_new_descendant(
    root: &Path,
    base: &Path,
    output: &Path,
    label: &str,
) -> Result<(), TaskError> {
    let _root_relative = output.strip_prefix(root).map_err(|_| {
        TaskError::Audit(format!("France FDSN {label} must be inside the workspace"))
    })?;
    let relative = output.strip_prefix(base).map_err(|_| {
        TaskError::Audit(format!(
            "France FDSN {label} is outside its allowed directory"
        ))
    })?;
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(TaskError::Audit(format!(
            "France FDSN {label} must be a normalized descendant"
        )));
    }
    if output.exists() {
        return Err(TaskError::Audit(format!(
            "refusing to replace existing France FDSN {label} `{}`",
            output.display()
        )));
    }
    let parent = output
        .parent()
        .ok_or_else(|| TaskError::Audit(format!("France FDSN {label} lacks a parent")))?;
    let metadata = fs::symlink_metadata(parent)
        .map_err(|source| TaskError::Io("inspect France FDSN output parent", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(format!(
            "France FDSN {label} parent must be a non-symlink directory"
        )));
    }
    let canonical_base = fs::canonicalize(base)
        .map_err(|source| TaskError::Io("resolve France FDSN output base", source))?;
    let canonical_parent = fs::canonicalize(parent)
        .map_err(|source| TaskError::Io("resolve France FDSN output parent", source))?;
    if !canonical_parent.starts_with(&canonical_base) {
        return Err(TaskError::Audit(format!(
            "France FDSN {label} parent resolves outside its allowed directory"
        )));
    }
    Ok(())
}

fn partial_result_path(result: &Path) -> Result<PathBuf, TaskError> {
    let file_name = result
        .file_name()
        .ok_or_else(|| TaskError::Audit("France FDSN result must name a file".to_owned()))?;
    let mut partial_name = file_name.to_os_string();
    partial_name.push(".partial");
    Ok(result.with_file_name(partial_name))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveRegistration {
    schema_version: String,
    registration_id: String,
    valid_from_utc: String,
    expires_at_utc: String,
    decision_commit: String,
    implementation_commit: String,
    evidence_commit: String,
    decision: RegisteredArtifact,
    source_review: RegisteredArtifact,
    source_recheck: RegisteredArtifact,
    implementation_machine_evidence: RegisteredArtifact,
    implementation_human_evidence: RegisteredArtifact,
    temporary_directory: String,
    result_output: String,
    request_headers: RegisteredHeaders,
    requests: Vec<RegisteredRequest>,
    limits: RegisteredLimits,
    authority: RegisteredAuthority,
    qualification: Qualification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredArtifact {
    path: String,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredHeaders {
    host: String,
    user_agent: String,
    accept: String,
    accept_encoding: String,
    connection: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredRequest {
    ordinal: u8,
    request_id: String,
    network: String,
    channel_family: String,
    url: String,
    request_target: String,
    canonical_request_bytes: usize,
    canonical_request_sha256: String,
    rendered_http_request_bytes: usize,
    rendered_http_request_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredLimits {
    maximum_requests: u8,
    maximum_connections: u8,
    retries: u8,
    connect_timeout_ns: u64,
    read_write_timeout_ns: u64,
    candidate_and_total_deadline_ns: u64,
    maximum_header_bytes: usize,
    maximum_header_fields: usize,
    maximum_body_bytes_per_response: usize,
    maximum_total_body_bytes: u64,
    maximum_line_bytes: usize,
    maximum_rows_per_response: usize,
    maximum_total_rows: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredAuthority {
    one_use: bool,
    provider_contact_authorized: bool,
    fixture_only: bool,
    redirects: u8,
    retries: u8,
    fallback_addresses: u8,
    credentials: bool,
    cookies: bool,
    queryauth: bool,
    waveform_requests: bool,
    seedlink_requests: bool,
    capture_authorized: bool,
}

fn load_live_registration(root: &Path, path: &Path) -> Result<LiveRegistration, TaskError> {
    if path != root.join(LIVE_REGISTRATION_PATH) {
        return Err(TaskError::Audit(
            "France FDSN registration path differs from the compiled path".to_owned(),
        ));
    }
    let bytes = read_bounded_regular_file(path, MAXIMUM_REGISTRATION_BYTES)?;
    if sha256_hex(&bytes) != LIVE_REGISTRATION_SHA256 {
        return Err(TaskError::Audit(
            "France FDSN registration hash differs from the compiled hash".to_owned(),
        ));
    }
    let registration: LiveRegistration = serde_json::from_slice(&bytes)
        .map_err(|source| TaskError::Audit(format!("parse France FDSN registration: {source}")))?;
    validate_live_registration(root, &registration, OffsetDateTime::now_utc())?;
    Ok(registration)
}

fn validate_live_registration(
    root: &Path,
    registration: &LiveRegistration,
    now: OffsetDateTime,
) -> Result<(), TaskError> {
    if registration.schema_version != REGISTRATION_SCHEMA_VERSION
        || registration.registration_id != LIVE_REGISTRATION_ID
        || registration.decision_commit != DECISION_COMMIT
        || registration.implementation_commit != IMPLEMENTATION_CHECKPOINT_COMMIT
        || registration.evidence_commit != EVIDENCE_CHECKPOINT_COMMIT
    {
        return Err(TaskError::Audit(
            "France FDSN registration lineage differs from compiled constants".to_owned(),
        ));
    }
    validate_commit_identifier(&registration.decision_commit)?;
    validate_commit_identifier(&registration.implementation_commit)?;
    validate_commit_identifier(&registration.evidence_commit)?;
    for commit in [
        &registration.decision_commit,
        &registration.implementation_commit,
        &registration.evidence_commit,
    ] {
        require_git_commit(root, commit)?;
    }
    validate_registered_artifact(
        root,
        &registration.decision,
        DECISION_PATH,
        DECISION_BYTES,
        DECISION_SHA256,
    )?;
    validate_registered_artifact(
        root,
        &registration.source_review,
        SOURCE_REVIEW_PATH,
        SOURCE_REVIEW_BYTES,
        SOURCE_REVIEW_SHA256,
    )?;
    validate_registered_artifact(
        root,
        &registration.implementation_machine_evidence,
        IMPLEMENTATION_MACHINE_EVIDENCE_PATH,
        registration.implementation_machine_evidence.bytes,
        IMPLEMENTATION_MACHINE_EVIDENCE_SHA256,
    )?;
    validate_registered_artifact(
        root,
        &registration.implementation_human_evidence,
        IMPLEMENTATION_HUMAN_EVIDENCE_PATH,
        registration.implementation_human_evidence.bytes,
        IMPLEMENTATION_HUMAN_EVIDENCE_SHA256,
    )?;
    validate_fresh_source_recheck(root, &registration.source_recheck)?;
    validate_registration_window(registration, now)?;
    validate_registered_headers(&registration.request_headers)?;
    validate_registered_requests(&registration.requests)?;
    validate_registered_limits(&registration.limits)?;
    validate_registered_authority(&registration.authority)?;
    validate_qualification(&registration.qualification)?;
    let _temporary = resolve_workspace_path(root, Path::new(&registration.temporary_directory))?;
    let _result = resolve_workspace_path(root, Path::new(&registration.result_output))?;
    Ok(())
}

fn validate_registration_window(
    registration: &LiveRegistration,
    now: OffsetDateTime,
) -> Result<(), TaskError> {
    let valid_from =
        OffsetDateTime::parse(&registration.valid_from_utc, &Rfc3339).map_err(|source| {
            TaskError::Audit(format!("parse France FDSN valid_from_utc: {source}"))
        })?;
    let expires =
        OffsetDateTime::parse(&registration.expires_at_utc, &Rfc3339).map_err(|source| {
            TaskError::Audit(format!("parse France FDSN expires_at_utc: {source}"))
        })?;
    let duration = expires - valid_from;
    if expires <= valid_from || duration.whole_seconds() > 86_400 {
        return Err(TaskError::Audit(
            "France FDSN registration window must be positive and at most 24 hours".to_owned(),
        ));
    }
    if now < valid_from || now > expires {
        return Err(TaskError::Audit(
            "France FDSN registration is not active".to_owned(),
        ));
    }
    Ok(())
}

fn validate_registered_headers(headers: &RegisteredHeaders) -> Result<(), TaskError> {
    if headers.host != HOST
        || headers.user_agent != USER_AGENT
        || headers.accept != ACCEPT
        || headers.accept_encoding != ACCEPT_ENCODING
        || headers.connection != "close"
    {
        return Err(TaskError::Audit(
            "France FDSN registration headers differ from the frozen request".to_owned(),
        ));
    }
    Ok(())
}

fn validate_registered_requests(requests: &[RegisteredRequest]) -> Result<(), TaskError> {
    if requests.len() != REQUESTS.len() {
        return Err(TaskError::Audit(
            "France FDSN registration must contain exactly four requests".to_owned(),
        ));
    }
    for (registered, expected) in requests.iter().zip(REQUESTS) {
        if registered.ordinal != expected.ordinal
            || registered.request_id != expected.request_id
            || registered.network != expected.network
            || registered.channel_family != expected.channel_family
            || registered.url != expected.url
            || registered.request_target != expected.request_target
            || registered.canonical_request_bytes != 211
            || registered.canonical_request_sha256 != expected.canonical_request_sha256
            || registered.rendered_http_request_bytes != 342
            || registered.rendered_http_request_sha256 != expected.rendered_http_request_sha256
        {
            return Err(TaskError::Audit(format!(
                "France FDSN registered request `{}` differs from the frozen contract",
                expected.request_id
            )));
        }
        validate_request_hashes(expected)?;
    }
    Ok(())
}

fn validate_registered_limits(limits: &RegisteredLimits) -> Result<(), TaskError> {
    if limits.maximum_requests != 4
        || limits.maximum_connections != 4
        || limits.retries != 0
        || limits.connect_timeout_ns != CONNECT_TIMEOUT_NS
        || limits.read_write_timeout_ns != READ_WRITE_TIMEOUT_NS
        || limits.candidate_and_total_deadline_ns != CANDIDATE_AND_TOTAL_DEADLINE_NS
        || limits.maximum_header_bytes != MAXIMUM_HEADER_BYTES
        || limits.maximum_header_fields != MAXIMUM_HEADER_FIELDS
        || limits.maximum_body_bytes_per_response != MAXIMUM_BODY_BYTES_PER_RESPONSE
        || limits.maximum_total_body_bytes != MAXIMUM_TOTAL_BODY_BYTES
        || limits.maximum_line_bytes != MAXIMUM_LINE_BYTES
        || limits.maximum_rows_per_response != MAXIMUM_ROWS_PER_RESPONSE
        || limits.maximum_total_rows != MAXIMUM_TOTAL_ROWS
    {
        return Err(TaskError::Audit(
            "France FDSN registration limits differ from the compiled contract".to_owned(),
        ));
    }
    Ok(())
}

fn validate_registered_authority(authority: &RegisteredAuthority) -> Result<(), TaskError> {
    if !authority.one_use
        || !authority.provider_contact_authorized
        || authority.fixture_only
        || authority.redirects != 0
        || authority.retries != 0
        || authority.fallback_addresses != 0
        || authority.credentials
        || authority.cookies
        || authority.queryauth
        || authority.waveform_requests
        || authority.seedlink_requests
        || authority.capture_authorized
    {
        return Err(TaskError::Audit(
            "France FDSN registration authority exceeds the metadata-only one-use boundary"
                .to_owned(),
        ));
    }
    Ok(())
}

fn validate_registered_artifact(
    root: &Path,
    artifact: &RegisteredArtifact,
    expected_path: &str,
    expected_bytes: u64,
    expected_sha256: &str,
) -> Result<(), TaskError> {
    if artifact.path != expected_path
        || artifact.bytes != expected_bytes
        || artifact.sha256 != expected_sha256
        || !is_lowercase_sha256(&artifact.sha256)
    {
        return Err(TaskError::Audit(format!(
            "France FDSN registered artifact `{expected_path}` differs from its compiled identity"
        )));
    }
    let bytes = read_bounded_regular_file(
        &root.join(expected_path),
        usize::try_from(expected_bytes)
            .map_err(|_| TaskError::Audit("registered artifact length exceeds usize".to_owned()))?,
    )?;
    if bytes.len() != usize::try_from(expected_bytes).unwrap_or(usize::MAX)
        || sha256_hex(&bytes) != expected_sha256
    {
        return Err(TaskError::Audit(format!(
            "France FDSN registered artifact `{expected_path}` changed"
        )));
    }
    Ok(())
}

fn validate_fresh_source_recheck(
    root: &Path,
    artifact: &RegisteredArtifact,
) -> Result<(), TaskError> {
    if artifact.bytes == 0
        || artifact.bytes > 1_048_576
        || !artifact.path.starts_with("internal/evidence/reports/")
        || !artifact.path.ends_with(".json")
        || !is_lowercase_sha256(&artifact.sha256)
    {
        return Err(TaskError::Audit(
            "France FDSN source recheck artifact is missing or outside its bound".to_owned(),
        ));
    }
    let maximum = usize::try_from(artifact.bytes)
        .map_err(|_| TaskError::Audit("source recheck length exceeds usize".to_owned()))?;
    let bytes = read_bounded_regular_file(&root.join(&artifact.path), maximum)?;
    if bytes.len() != maximum || sha256_hex(&bytes) != artifact.sha256 {
        return Err(TaskError::Audit(
            "France FDSN source recheck artifact differs from its registration".to_owned(),
        ));
    }
    Ok(())
}

fn validate_commit_identifier(value: &str) -> Result<(), TaskError> {
    if value.len() != 40 || !is_lowercase_hex(value) {
        return Err(TaskError::Audit(
            "France FDSN registration contains an invalid commit identifier".to_owned(),
        ));
    }
    Ok(())
}

fn require_git_commit(root: &Path, commit: &str) -> Result<(), TaskError> {
    let object = format!("{commit}^{{commit}}");
    let output = Command::new("git")
        .args(["-c", "safe.directory=*"])
        .args(["cat-file", "-e", &object])
        .current_dir(root)
        .output()
        .map_err(|source| TaskError::Io("inspect France FDSN commit", source))?;
    if !output.status.success() {
        return Err(TaskError::Audit(
            "France FDSN registration references a missing commit".to_owned(),
        ));
    }
    Ok(())
}

fn worktree_is_clean(root: &Path) -> Result<bool, TaskError> {
    let output = Command::new("git")
        .args(["-c", "safe.directory=*"])
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .current_dir(root)
        .output()
        .map_err(|source| TaskError::Io("inspect France FDSN worktree", source))?;
    if !output.status.success() {
        return Err(TaskError::Audit(
            "could not inspect France FDSN worktree state".to_owned(),
        ));
    }
    Ok(output.stdout.is_empty())
}

#[derive(Debug, Clone, Copy)]
struct ExecutionContext<'a> {
    mode: &'static str,
    evidence_class: &'static str,
    registration_id: Option<&'a str>,
    registration_sha256: Option<&'a str>,
    authority_consumed: bool,
    network_access: bool,
}

impl ExecutionContext<'_> {
    fn fixture() -> Self {
        Self {
            mode: "synthetic_fixture",
            evidence_class: "registered_synthetic",
            registration_id: None,
            registration_sha256: None,
            authority_consumed: false,
            network_access: false,
        }
    }

    fn live(registration: &LiveRegistration) -> ExecutionContext<'_> {
        ExecutionContext {
            mode: "live_provider_metadata_audit",
            evidence_class: "component_only",
            registration_id: Some(&registration.registration_id),
            registration_sha256: Some(LIVE_REGISTRATION_SHA256),
            authority_consumed: true,
            network_access: true,
        }
    }
}

#[derive(Debug)]
struct MetadataAttempt {
    transport: Option<https::TransportEvidence>,
    result: Result<ParsedResponse, AttemptFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttemptFailure {
    stage: &'static str,
    category: &'static str,
}

trait MetadataTransport {
    fn get(&mut self, request: &HttpsRequest<'_>) -> MetadataAttempt;
}

struct LiveTransport {
    inner: https::HttpsTransport<https::SystemResolver, https::SystemConnector>,
}

impl MetadataTransport for LiveTransport {
    fn get(&mut self, request: &HttpsRequest<'_>) -> MetadataAttempt {
        let attempt = self.inner.execute(request);
        MetadataAttempt {
            transport: Some(attempt.evidence),
            result: attempt.result.map_err(|failure| AttemptFailure {
                stage: failure.stage,
                category: failure.category,
            }),
        }
    }
}

#[derive(Debug)]
struct FixtureTransport {
    responses: VecDeque<ParsedResponse>,
    calls: usize,
}

impl FixtureTransport {
    fn new() -> Result<Self, TaskError> {
        let mut responses = VecDeque::with_capacity(REQUESTS.len());
        for spec in REQUESTS {
            let response = match spec.fixture {
                FixtureResponse::Text { body, .. } => {
                    http_response("200 OK", &["Content-Type: text/plain; charset=utf-8"], body)
                }
                FixtureResponse::NoContent => http_response("204 No Content", &[], &[]),
            };
            let parsed = http1::parse_response_bytes(
                &response,
                ResponseLimits {
                    maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                    maximum_header_fields: MAXIMUM_HEADER_FIELDS,
                    maximum_body_bytes: MAXIMUM_BODY_BYTES_PER_RESPONSE,
                },
            )
            .map_err(|source| {
                TaskError::Audit(format!("parse France FDSN fixture HTTP response: {source}"))
            })?;
            responses.push_back(parsed);
        }
        Ok(Self {
            responses,
            calls: 0,
        })
    }

    fn require_consumed(&self) -> Result<(), TaskError> {
        if self.calls != REQUESTS.len() || !self.responses.is_empty() {
            return Err(TaskError::Audit(
                "France FDSN fixture did not consume exactly four responses".to_owned(),
            ));
        }
        Ok(())
    }
}

impl MetadataTransport for FixtureTransport {
    fn get(&mut self, _request: &HttpsRequest<'_>) -> MetadataAttempt {
        self.calls = self.calls.saturating_add(1);
        let result = self.responses.pop_front().ok_or(AttemptFailure {
            stage: "fixture",
            category: "missing_fixture_response",
        });
        MetadataAttempt {
            transport: None,
            result,
        }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttemptObservation {
    schema_version: String,
    protocol_version: String,
    execution_mode: String,
    evidence_class: String,
    registration_id: Option<String>,
    registration_sha256: Option<String>,
    authority_consumed: bool,
    network_access: bool,
    lineage: LineageRecord,
    contract: ContractRecord,
    started_at_utc: String,
    completed_at_utc: String,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    duration_monotonic_ns: u64,
    candidate_and_total_deadline_ns: u64,
    requests: Vec<RequestObservation>,
    aggregate: AggregateRecord,
    outcome: String,
    failure: Option<FailureRecord>,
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
    source_review_path: String,
    source_review_bytes: u64,
    source_review_sha256: String,
    implementation_checkpoint_commit: Option<String>,
    evidence_checkpoint_commit: Option<String>,
}

impl LineageRecord {
    fn current(context: &ExecutionContext<'_>) -> Self {
        Self {
            decision_commit: DECISION_COMMIT.to_owned(),
            decision_path: DECISION_PATH.to_owned(),
            decision_bytes: DECISION_BYTES,
            decision_sha256: DECISION_SHA256.to_owned(),
            source_review_path: SOURCE_REVIEW_PATH.to_owned(),
            source_review_bytes: SOURCE_REVIEW_BYTES,
            source_review_sha256: SOURCE_REVIEW_SHA256.to_owned(),
            implementation_checkpoint_commit: context
                .network_access
                .then(|| IMPLEMENTATION_CHECKPOINT_COMMIT.to_owned()),
            evidence_checkpoint_commit: context
                .network_access
                .then(|| EVIDENCE_CHECKPOINT_COMMIT.to_owned()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractRecord {
    host: String,
    user_agent: String,
    accept: String,
    accept_encoding: String,
    connection: String,
    reference_start_utc: String,
    reference_end_utc: String,
    maximum_requests: u8,
    maximum_connections: u8,
    retries: u8,
    connect_timeout_ns: u64,
    read_write_timeout_ns: u64,
    maximum_header_bytes: usize,
    maximum_header_fields: usize,
    maximum_body_bytes_per_response: usize,
    maximum_total_body_bytes: u64,
    maximum_line_bytes: usize,
    maximum_rows_per_response: usize,
    maximum_total_rows: usize,
}

impl ContractRecord {
    fn frozen() -> Self {
        Self {
            host: HOST.to_owned(),
            user_agent: USER_AGENT.to_owned(),
            accept: ACCEPT.to_owned(),
            accept_encoding: ACCEPT_ENCODING.to_owned(),
            connection: "close".to_owned(),
            reference_start_utc: REFERENCE_START.to_owned(),
            reference_end_utc: REFERENCE_END.to_owned(),
            maximum_requests: 4,
            maximum_connections: 4,
            retries: 0,
            connect_timeout_ns: CONNECT_TIMEOUT_NS,
            read_write_timeout_ns: READ_WRITE_TIMEOUT_NS,
            maximum_header_bytes: MAXIMUM_HEADER_BYTES,
            maximum_header_fields: MAXIMUM_HEADER_FIELDS,
            maximum_body_bytes_per_response: MAXIMUM_BODY_BYTES_PER_RESPONSE,
            maximum_total_body_bytes: MAXIMUM_TOTAL_BODY_BYTES,
            maximum_line_bytes: MAXIMUM_LINE_BYTES,
            maximum_rows_per_response: MAXIMUM_ROWS_PER_RESPONSE,
            maximum_total_rows: MAXIMUM_TOTAL_ROWS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestObservation {
    ordinal: u8,
    request_id: String,
    network: String,
    channel_family: String,
    url: String,
    request_target: String,
    canonical_request_sha256: String,
    rendered_http_request_sha256: String,
    started_at_utc: String,
    completed_at_utc: String,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    duration_monotonic_ns: u64,
    outcome: String,
    transport: Option<RedactedTransportEvidence>,
    http: Option<HttpRecord>,
    error_diagnostic: Option<FdsnErrorDiagnostic>,
    normalized_rows_sha256: String,
    rows: Vec<InventoryRow>,
    failure: Option<FailureRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HttpRecord {
    version: String,
    status: u16,
    framing: String,
    media_type: Option<String>,
    content_encoding: Option<String>,
    declared_content_length: Option<u64>,
    header_bytes: usize,
    header_fields: usize,
    body_bytes: usize,
    body_sha256: String,
    location_header_present: bool,
    authentication_challenge_present: bool,
    set_cookie_present: bool,
    upgrade_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AggregateRecord {
    requests_completed: usize,
    requests_not_attempted: usize,
    response_body_bytes: u64,
    normalized_row_count: usize,
    normalized_rows_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FailureRecord {
    request_id: String,
    stage: String,
    category: String,
    detail: String,
}

impl FailureRecord {
    fn new(spec: RequestSpec, stage: &str, category: &str, detail: &str) -> Self {
        Self {
            request_id: spec.request_id.to_owned(),
            stage: stage.to_owned(),
            category: category.to_owned(),
            detail: detail.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetentionRecord {
    raw_http_headers_retained: bool,
    raw_http_bodies_retained: bool,
    raw_error_bodies_retained: bool,
    certificate_bytes_retained: bool,
    address_values_retained: bool,
    cookie_values_retained: bool,
    credentials_retained: bool,
    waveform_bytes_retained: bool,
    normalized_public_metadata_retained: bool,
    attribution_provenance_retained: bool,
}

impl RetentionRecord {
    fn frozen() -> Self {
        Self {
            raw_http_headers_retained: false,
            raw_http_bodies_retained: false,
            raw_error_bodies_retained: false,
            certificate_bytes_retained: false,
            address_values_retained: false,
            cookie_values_retained: false,
            credentials_retained: false,
            waveform_bytes_retained: false,
            normalized_public_metadata_retained: true,
            attribution_provenance_retained: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Qualification {
    region_selected: bool,
    provider_qualified: bool,
    inventory_accepted: bool,
    live_broadcast_membership_established: bool,
    capture_authorized: bool,
    raw_waveform_rights_established: bool,
    earthquake_detector_exists: bool,
    warning_capability: bool,
    scientific_gate_satisfied: bool,
    public_candidate_gate_satisfied: bool,
    operationally_qualified: bool,
}

impl Qualification {
    fn none() -> Self {
        Self {
            region_selected: false,
            provider_qualified: false,
            inventory_accepted: false,
            live_broadcast_membership_established: false,
            capture_authorized: false,
            raw_waveform_rights_established: false,
            earthquake_detector_exists: false,
            warning_capability: false,
            scientific_gate_satisfied: false,
            public_candidate_gate_satisfied: false,
            operationally_qualified: false,
        }
    }
}

#[derive(Debug, Clone)]
struct ClockReading {
    utc: String,
    monotonic_ns: u64,
}

fn read_clock(clock: &dyn LiveClock) -> Result<ClockReading, TaskError> {
    let utc = clock
        .utc_now()
        .format(&Rfc3339)
        .map_err(|source| TaskError::Audit(format!("format France FDSN UTC: {source}")))?;
    Ok(ClockReading {
        utc,
        monotonic_ns: clock.monotonic_ns(),
    })
}

#[derive(Debug)]
struct ManualClock {
    utc: OffsetDateTime,
    next_monotonic_ns: AtomicU64,
}

impl ManualClock {
    fn fixture() -> Result<Self, TaskError> {
        let utc = OffsetDateTime::parse("2026-08-13T04:30:00Z", &Rfc3339).map_err(|source| {
            TaskError::Audit(format!("parse France FDSN fixture UTC: {source}"))
        })?;
        Ok(Self {
            utc,
            next_monotonic_ns: AtomicU64::new(1_000_000),
        })
    }
}

impl LiveClock for ManualClock {
    fn monotonic_ns(&self) -> u64 {
        self.next_monotonic_ns
            .fetch_add(1_000_000, Ordering::SeqCst)
    }

    fn utc_now(&self) -> OffsetDateTime {
        self.utc
    }
}

fn execute(
    context: &ExecutionContext<'_>,
    clock: &dyn LiveClock,
    transport: &mut impl MetadataTransport,
) -> Result<AttemptObservation, TaskError> {
    for spec in REQUESTS {
        validate_request_hashes(spec)?;
    }
    let reference_start = OffsetDateTime::parse(REFERENCE_START, &Rfc3339).map_err(|source| {
        TaskError::Audit(format!("parse France FDSN reference start: {source}"))
    })?;
    let reference_end = OffsetDateTime::parse(REFERENCE_END, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse France FDSN reference end: {source}")))?;
    let started = read_clock(clock)?;
    let deadline = started
        .monotonic_ns
        .checked_add(CANDIDATE_AND_TOTAL_DEADLINE_NS)
        .ok_or_else(|| TaskError::Audit("France FDSN deadline overflow".to_owned()))?;
    let mut requests = Vec::with_capacity(REQUESTS.len());
    let mut identities = BTreeSet::new();
    let mut total_body_bytes = 0_u64;
    let mut total_rows = 0_usize;
    let mut top_failure = None;
    let mut completed = started.clone();

    for spec in REQUESTS {
        let request_started = read_clock(clock)?;
        if request_started.monotonic_ns >= deadline {
            let failure = FailureRecord::new(
                spec,
                "deadline",
                "candidate_deadline_exceeded",
                "the shared monotonic budget expired before this request",
            );
            let request_completed = read_clock(clock)?;
            requests.push(failed_request_without_response(
                spec,
                &request_started,
                &request_completed,
                failure.clone(),
            )?);
            top_failure = Some(failure);
            completed = request_completed;
            break;
        }
        let request = https_request(spec, deadline);
        let attempt = transport.get(&request);
        let request_completed = read_clock(clock)?;
        let mut observation = process_attempt(
            context,
            spec,
            &request_started,
            &request_completed,
            attempt,
            reference_start,
            reference_end,
        )?;
        completed = request_completed;

        if completed.monotonic_ns > deadline && observation.failure.is_none() {
            fail_request(
                &mut observation,
                FailureRecord::new(
                    spec,
                    "deadline",
                    "candidate_deadline_exceeded",
                    "the shared monotonic budget expired during this request",
                ),
            )?;
        }

        let body_bytes = observation.http.as_ref().map_or(0_u64, |http| {
            u64::try_from(http.body_bytes).unwrap_or(u64::MAX)
        });
        total_body_bytes = total_body_bytes
            .checked_add(body_bytes)
            .ok_or_else(|| TaskError::Audit("France FDSN body counter overflow".to_owned()))?;
        if total_body_bytes > MAXIMUM_TOTAL_BODY_BYTES && observation.failure.is_none() {
            fail_request(
                &mut observation,
                FailureRecord::new(
                    spec,
                    "bounds",
                    "total_body_bytes_exceeded",
                    "response bodies exceed the frozen aggregate byte bound",
                ),
            )?;
        }

        if observation.failure.is_none() {
            let mut duplicate = false;
            let mut request_identities = Vec::with_capacity(observation.rows.len());
            for row in &observation.rows {
                let identity = row_identity(row);
                if !identities.insert(identity.clone()) {
                    duplicate = true;
                    break;
                }
                request_identities.push(identity);
            }
            if duplicate {
                for identity in request_identities {
                    identities.remove(&identity);
                }
                fail_request(
                    &mut observation,
                    FailureRecord::new(
                        spec,
                        "aggregation",
                        "duplicate_identity_epoch_across_responses",
                        "responses contain a duplicate identity and metadata epoch",
                    ),
                )?;
            }
        }

        if observation.failure.is_none() {
            total_rows = total_rows
                .checked_add(observation.rows.len())
                .ok_or_else(|| TaskError::Audit("France FDSN row counter overflow".to_owned()))?;
            if total_rows > MAXIMUM_TOTAL_ROWS {
                fail_request(
                    &mut observation,
                    FailureRecord::new(
                        spec,
                        "bounds",
                        "total_rows_exceeded",
                        "normalized rows exceed the frozen aggregate row bound",
                    ),
                )?;
            }
        }

        if let Some(failure) = &observation.failure {
            top_failure = Some(failure.clone());
        }
        requests.push(observation);
        if top_failure.is_some() {
            break;
        }
    }

    let mut aggregate_rows = requests
        .iter()
        .flat_map(|request| request.rows.iter().cloned())
        .collect::<Vec<_>>();
    aggregate_rows.sort();
    let aggregate = AggregateRecord {
        requests_completed: requests.len(),
        requests_not_attempted: REQUESTS.len().saturating_sub(requests.len()),
        response_body_bytes: total_body_bytes,
        normalized_row_count: aggregate_rows.len(),
        normalized_rows_sha256: normalized_rows_sha256(&aggregate_rows)?,
    };
    let duration_monotonic_ns = completed
        .monotonic_ns
        .checked_sub(started.monotonic_ns)
        .ok_or_else(|| TaskError::Audit("France FDSN monotonic clock regressed".to_owned()))?;
    let outcome = if top_failure.is_none() && requests.len() == REQUESTS.len() {
        "complete"
    } else {
        "failed"
    };
    let observation = AttemptObservation {
        schema_version: ATTEMPT_SCHEMA_VERSION.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        execution_mode: context.mode.to_owned(),
        evidence_class: context.evidence_class.to_owned(),
        registration_id: context.registration_id.map(str::to_owned),
        registration_sha256: context.registration_sha256.map(str::to_owned),
        authority_consumed: context.authority_consumed,
        network_access: context.network_access,
        lineage: LineageRecord::current(context),
        contract: ContractRecord::frozen(),
        started_at_utc: started.utc,
        completed_at_utc: completed.utc,
        started_monotonic_ns: started.monotonic_ns,
        completed_monotonic_ns: completed.monotonic_ns,
        duration_monotonic_ns,
        candidate_and_total_deadline_ns: deadline,
        requests,
        aggregate,
        outcome: outcome.to_owned(),
        failure: top_failure,
        retention: RetentionRecord::frozen(),
        qualification: Qualification::none(),
    };
    validate_attempt(&observation)?;
    Ok(observation)
}

fn https_request(spec: RequestSpec, deadline: u64) -> HttpsRequest<'static> {
    HttpsRequest {
        host: HOST,
        url: spec.url,
        request_target: spec.request_target,
        user_agent: USER_AGENT,
        accept: ACCEPT,
        accept_encoding: ACCEPT_ENCODING,
        maximum_header_bytes: MAXIMUM_HEADER_BYTES,
        maximum_header_fields: MAXIMUM_HEADER_FIELDS,
        maximum_response_bytes: MAXIMUM_BODY_BYTES_PER_RESPONSE,
        connect_timeout_ns: CONNECT_TIMEOUT_NS,
        read_write_timeout_ns: READ_WRITE_TIMEOUT_NS,
        candidate_deadline_ns: deadline,
        total_deadline_ns: deadline,
    }
}

fn validate_request_hashes(spec: RequestSpec) -> Result<(), TaskError> {
    let canonical = format!("GET\n{}\n", spec.url);
    if canonical.len() != 211 || sha256_hex(canonical.as_bytes()) != spec.canonical_request_sha256 {
        return Err(TaskError::Audit(format!(
            "France FDSN canonical request `{}` drifted",
            spec.request_id
        )));
    }
    let rendered = https::render_request(&https_request(spec, CANDIDATE_AND_TOTAL_DEADLINE_NS))
        .map_err(|failure| {
            TaskError::Audit(format!(
                "render France FDSN request `{}`: {}",
                spec.request_id, failure.category
            ))
        })?;
    if rendered.len() != 342 || sha256_hex(rendered.as_bytes()) != spec.rendered_http_request_sha256
    {
        return Err(TaskError::Audit(format!(
            "France FDSN rendered request `{}` drifted",
            spec.request_id
        )));
    }
    Ok(())
}

fn process_attempt(
    context: &ExecutionContext<'_>,
    spec: RequestSpec,
    started: &ClockReading,
    completed: &ClockReading,
    attempt: MetadataAttempt,
    reference_start: OffsetDateTime,
    reference_end: OffsetDateTime,
) -> Result<RequestObservation, TaskError> {
    let duration = completed
        .monotonic_ns
        .checked_sub(started.monotonic_ns)
        .ok_or_else(|| TaskError::Audit("France FDSN request clock regressed".to_owned()))?;
    let transport = if let Some(evidence) = attempt.transport {
        let validation = https::validate_evidence(
            &evidence,
            EvidenceContract {
                expected_host: HOST,
                expected_url: spec.url,
                maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                maximum_response_bytes: MAXIMUM_BODY_BYTES_PER_RESPONSE,
            },
        )
        .and_then(|()| {
            https::validate_phase_bounds(&evidence, started.monotonic_ns, completed.monotonic_ns)
        });
        if let Err(error) = validation {
            return Ok(failed_request(
                spec,
                started,
                completed,
                duration,
                FailedRequestParts {
                    transport: Some(evidence.redacted()),
                    http: None,
                    diagnostic: None,
                    failure: FailureRecord::new(
                        spec,
                        "transport_evidence",
                        error.category(),
                        "transport evidence violated the frozen one-shot contract",
                    ),
                },
            ));
        }
        Some(evidence.redacted())
    } else {
        if context.network_access {
            return Err(TaskError::Audit(
                "live France FDSN attempt omitted transport evidence".to_owned(),
            ));
        }
        None
    };

    let response = match attempt.result {
        Ok(response) => response,
        Err(failure) => {
            return Ok(failed_request(
                spec,
                started,
                completed,
                duration,
                FailedRequestParts {
                    transport,
                    http: None,
                    diagnostic: None,
                    failure: FailureRecord::new(
                        spec,
                        failure.stage,
                        failure.category,
                        "transport failed before a complete response was validated",
                    ),
                },
            ));
        }
    };
    let http = http_record(&response);
    if let Some((category, detail)) = response_policy_failure(&response) {
        return Ok(failed_request(
            spec,
            started,
            completed,
            duration,
            FailedRequestParts {
                transport,
                http: Some(http),
                diagnostic: None,
                failure: FailureRecord::new(spec, "http_policy", category, detail),
            },
        ));
    }

    let limits = ParseLimits {
        expected_network: spec.network,
        channel_families: &[spec.channel_family],
        reference_start,
        reference_end,
        maximum_response_bytes: MAXIMUM_BODY_BYTES_PER_RESPONSE,
        maximum_line_bytes: MAXIMUM_LINE_BYTES,
        maximum_rows: MAXIMUM_ROWS_PER_RESPONSE,
    };
    let (outcome, rows, diagnostic, failure) = match response.status {
        200 => match parse_channel_text(&response.body, limits) {
            Ok(rows) => ("inventory_rows", rows, None, None),
            Err(error) => (
                "failed",
                Vec::new(),
                None,
                Some(FailureRecord::new(
                    spec,
                    "station_text_parser",
                    error.category(),
                    "station text violated the frozen FDSN parser profile",
                )),
            ),
        },
        204 => ("no_content_204", Vec::new(), None, None),
        status => {
            let diagnostic = normalize_fdsn_error(
                &response.body,
                status,
                MAXIMUM_ERROR_INPUT_BYTES,
                MAXIMUM_ERROR_REASON_BYTES,
            );
            (
                "failed",
                Vec::new(),
                Some(diagnostic),
                Some(FailureRecord::new(
                    spec,
                    "http_status",
                    "unexpected_http_status",
                    "HTTP status is outside the registered 200/204 set",
                )),
            )
        }
    };
    let normalized_rows_sha256 = normalized_rows_sha256(&rows)?;
    Ok(RequestObservation {
        ordinal: spec.ordinal,
        request_id: spec.request_id.to_owned(),
        network: spec.network.to_owned(),
        channel_family: spec.channel_family.to_owned(),
        url: spec.url.to_owned(),
        request_target: spec.request_target.to_owned(),
        canonical_request_sha256: spec.canonical_request_sha256.to_owned(),
        rendered_http_request_sha256: spec.rendered_http_request_sha256.to_owned(),
        started_at_utc: started.utc.clone(),
        completed_at_utc: completed.utc.clone(),
        started_monotonic_ns: started.monotonic_ns,
        completed_monotonic_ns: completed.monotonic_ns,
        duration_monotonic_ns: duration,
        outcome: outcome.to_owned(),
        transport,
        http: Some(http),
        error_diagnostic: diagnostic,
        normalized_rows_sha256,
        rows,
        failure,
    })
}

fn response_policy_failure(response: &ParsedResponse) -> Option<(&'static str, &'static str)> {
    if response.http_version != "HTTP/1.1" {
        return Some(("unexpected_http_version", "response is not HTTP/1.1"));
    }
    if response.header_bytes > MAXIMUM_HEADER_BYTES
        || response.header_fields > MAXIMUM_HEADER_FIELDS
        || response.body.len() > MAXIMUM_BODY_BYTES_PER_RESPONSE
    {
        return Some((
            "response_bounds",
            "response exceeds its frozen byte or field bound",
        ));
    }
    if response.location_header_present {
        return Some((
            "location_header",
            "response contains a forbidden Location header",
        ));
    }
    if response.authentication_challenge_present {
        return Some((
            "authentication_challenge",
            "response contains a forbidden authentication challenge",
        ));
    }
    if response.set_cookie_present {
        return Some((
            "set_cookie",
            "response contains a forbidden Set-Cookie header",
        ));
    }
    if response.upgrade_present {
        return Some((
            "protocol_upgrade",
            "response contains a forbidden protocol upgrade",
        ));
    }
    if response
        .content_encoding
        .as_deref()
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case("identity"))
    {
        return Some((
            "unexpected_content_encoding",
            "response content encoding is not identity",
        ));
    }
    match response.status {
        200 if !response
            .media_type
            .as_deref()
            .is_some_and(is_plain_text_media_type) =>
        {
            Some(("unexpected_media_type", "HTTP 200 is not text/plain"))
        }
        204 if !response.body.is_empty() => {
            Some(("body_on_no_content", "HTTP 204 carried a response body"))
        }
        _ => None,
    }
}

fn is_plain_text_media_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("text/plain"))
}

fn http_record(response: &ParsedResponse) -> HttpRecord {
    HttpRecord {
        version: response.http_version.to_owned(),
        status: response.status,
        framing: response.framing.name().to_owned(),
        media_type: response.media_type.clone(),
        content_encoding: response.content_encoding.clone(),
        declared_content_length: response.declared_content_length,
        header_bytes: response.header_bytes,
        header_fields: response.header_fields,
        body_bytes: response.body.len(),
        body_sha256: sha256_hex(&response.body),
        location_header_present: response.location_header_present,
        authentication_challenge_present: response.authentication_challenge_present,
        set_cookie_present: response.set_cookie_present,
        upgrade_present: response.upgrade_present,
    }
}

struct FailedRequestParts {
    transport: Option<RedactedTransportEvidence>,
    http: Option<HttpRecord>,
    diagnostic: Option<FdsnErrorDiagnostic>,
    failure: FailureRecord,
}

fn failed_request(
    spec: RequestSpec,
    started: &ClockReading,
    completed: &ClockReading,
    duration: u64,
    parts: FailedRequestParts,
) -> RequestObservation {
    RequestObservation {
        ordinal: spec.ordinal,
        request_id: spec.request_id.to_owned(),
        network: spec.network.to_owned(),
        channel_family: spec.channel_family.to_owned(),
        url: spec.url.to_owned(),
        request_target: spec.request_target.to_owned(),
        canonical_request_sha256: spec.canonical_request_sha256.to_owned(),
        rendered_http_request_sha256: spec.rendered_http_request_sha256.to_owned(),
        started_at_utc: started.utc.clone(),
        completed_at_utc: completed.utc.clone(),
        started_monotonic_ns: started.monotonic_ns,
        completed_monotonic_ns: completed.monotonic_ns,
        duration_monotonic_ns: duration,
        outcome: "failed".to_owned(),
        transport: parts.transport,
        http: parts.http,
        error_diagnostic: parts.diagnostic,
        normalized_rows_sha256: sha256_hex(b"[]"),
        rows: Vec::new(),
        failure: Some(parts.failure),
    }
}

fn failed_request_without_response(
    spec: RequestSpec,
    started: &ClockReading,
    completed: &ClockReading,
    failure: FailureRecord,
) -> Result<RequestObservation, TaskError> {
    let duration = completed
        .monotonic_ns
        .checked_sub(started.monotonic_ns)
        .ok_or_else(|| TaskError::Audit("France FDSN request clock regressed".to_owned()))?;
    Ok(failed_request(
        spec,
        started,
        completed,
        duration,
        FailedRequestParts {
            transport: None,
            http: None,
            diagnostic: None,
            failure,
        },
    ))
}

fn fail_request(request: &mut RequestObservation, failure: FailureRecord) -> Result<(), TaskError> {
    request.outcome = "failed".to_owned();
    request.rows.clear();
    request.normalized_rows_sha256 = normalized_rows_sha256(&request.rows)?;
    request.failure = Some(failure);
    Ok(())
}

fn row_identity(row: &InventoryRow) -> (String, String, String, String, String, String) {
    (
        row.network.clone(),
        row.station.clone(),
        row.location.clone(),
        row.channel.clone(),
        row.start_time.clone(),
        row.end_time.clone(),
    )
}

fn normalized_rows_sha256(rows: &[InventoryRow]) -> Result<String, TaskError> {
    let bytes = serde_json::to_vec(rows).map_err(|source| {
        TaskError::Audit(format!("serialize France FDSN normalized rows: {source}"))
    })?;
    Ok(sha256_hex(&bytes))
}

fn return_execution_outcome(observation: &AttemptObservation) -> Result<(), TaskError> {
    if let Some(failure) = &observation.failure {
        return Err(TaskError::Audit(format!(
            "France FDSN metadata attempt failed at {} / {}",
            failure.stage, failure.category
        )));
    }
    Ok(())
}

fn validate_attempt(observation: &AttemptObservation) -> Result<(), TaskError> {
    if observation.schema_version != ATTEMPT_SCHEMA_VERSION
        || observation.protocol_version != PROTOCOL_VERSION
        || !matches!(
            observation.execution_mode.as_str(),
            "synthetic_fixture" | "live_provider_metadata_audit"
        )
        || !matches!(
            observation.evidence_class.as_str(),
            "registered_synthetic" | "component_only"
        )
        || observation.contract != ContractRecord::frozen()
        || observation.retention != RetentionRecord::frozen()
    {
        return Err(TaskError::Audit(
            "France FDSN attempt violates its schema, mode, contract, or retention boundary"
                .to_owned(),
        ));
    }
    validate_lineage(&observation.lineage, observation.network_access)?;
    validate_qualification(&observation.qualification)?;
    validate_registration_identity(observation)?;
    OffsetDateTime::parse(&observation.started_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse France FDSN start UTC: {source}")))?;
    OffsetDateTime::parse(&observation.completed_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse France FDSN end UTC: {source}")))?;
    let duration = observation
        .completed_monotonic_ns
        .checked_sub(observation.started_monotonic_ns)
        .ok_or_else(|| TaskError::Audit("France FDSN attempt clock regressed".to_owned()))?;
    let deadline = observation
        .started_monotonic_ns
        .checked_add(CANDIDATE_AND_TOTAL_DEADLINE_NS)
        .ok_or_else(|| TaskError::Audit("France FDSN attempt deadline overflow".to_owned()))?;
    if duration != observation.duration_monotonic_ns
        || observation.candidate_and_total_deadline_ns != deadline
        || observation.requests.len() > REQUESTS.len()
    {
        return Err(TaskError::Audit(
            "France FDSN attempt timing or request count is inconsistent".to_owned(),
        ));
    }

    let reference_start = OffsetDateTime::parse(REFERENCE_START, &Rfc3339).map_err(|source| {
        TaskError::Audit(format!("parse France FDSN reference start: {source}"))
    })?;
    let reference_end = OffsetDateTime::parse(REFERENCE_END, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse France FDSN reference end: {source}")))?;
    let mut prior_completed = observation.started_monotonic_ns;
    let mut aggregate_rows = Vec::new();
    let mut identities = BTreeSet::new();
    let mut body_bytes = 0_u64;
    let mut observed_failure = None;
    for (request, spec) in observation.requests.iter().zip(REQUESTS) {
        if observed_failure.is_some() {
            return Err(TaskError::Audit(
                "France FDSN attempt continued after its terminal failure".to_owned(),
            ));
        }
        validate_request_observation(
            request,
            spec,
            observation.network_access,
            reference_start,
            reference_end,
        )?;
        if request.started_monotonic_ns < prior_completed
            || request.completed_monotonic_ns > observation.completed_monotonic_ns
        {
            return Err(TaskError::Audit(
                "France FDSN request timing is outside serial attempt bounds".to_owned(),
            ));
        }
        prior_completed = request.completed_monotonic_ns;
        if let Some(http) = &request.http {
            body_bytes = body_bytes
                .checked_add(u64::try_from(http.body_bytes).unwrap_or(u64::MAX))
                .ok_or_else(|| TaskError::Audit("France FDSN body counter overflow".to_owned()))?;
        }
        for row in &request.rows {
            if !identities.insert(row_identity(row)) {
                return Err(TaskError::Audit(
                    "France FDSN attempt contains a cross-response duplicate".to_owned(),
                ));
            }
            aggregate_rows.push(row.clone());
        }
        if let Some(failure) = &request.failure {
            if observed_failure.is_some() {
                return Err(TaskError::Audit(
                    "France FDSN attempt contains more than one terminal failure".to_owned(),
                ));
            }
            observed_failure = Some(failure.clone());
        }
    }
    aggregate_rows.sort();
    let expected_aggregate = AggregateRecord {
        requests_completed: observation.requests.len(),
        requests_not_attempted: REQUESTS.len().saturating_sub(observation.requests.len()),
        response_body_bytes: body_bytes,
        normalized_row_count: aggregate_rows.len(),
        normalized_rows_sha256: normalized_rows_sha256(&aggregate_rows)?,
    };
    if observation.aggregate != expected_aggregate
        || observation.aggregate.response_body_bytes > MAXIMUM_TOTAL_BODY_BYTES
        || observation.aggregate.normalized_row_count > MAXIMUM_TOTAL_ROWS
        || observation.failure != observed_failure
    {
        return Err(TaskError::Audit(
            "France FDSN aggregate or terminal failure is inconsistent".to_owned(),
        ));
    }
    let complete = observation.requests.len() == REQUESTS.len() && observation.failure.is_none();
    if observation
        .requests
        .last()
        .is_none_or(|request| request.completed_monotonic_ns != observation.completed_monotonic_ns)
        || (complete && observation.completed_monotonic_ns > deadline)
    {
        return Err(TaskError::Audit(
            "France FDSN attempt completion time is inconsistent".to_owned(),
        ));
    }
    if (complete && observation.outcome != "complete")
        || (!complete && observation.outcome != "failed")
        || (observation.outcome == "failed" && observation.failure.is_none())
    {
        return Err(TaskError::Audit(
            "France FDSN attempt outcome is inconsistent".to_owned(),
        ));
    }
    Ok(())
}

fn validate_lineage(lineage: &LineageRecord, network_access: bool) -> Result<(), TaskError> {
    if lineage.decision_commit != DECISION_COMMIT
        || lineage.decision_path != DECISION_PATH
        || lineage.decision_bytes != DECISION_BYTES
        || lineage.decision_sha256 != DECISION_SHA256
        || lineage.source_review_path != SOURCE_REVIEW_PATH
        || lineage.source_review_bytes != SOURCE_REVIEW_BYTES
        || lineage.source_review_sha256 != SOURCE_REVIEW_SHA256
        || !is_lowercase_sha256(&lineage.decision_sha256)
        || !is_lowercase_sha256(&lineage.source_review_sha256)
    {
        return Err(TaskError::Audit(
            "France FDSN attempt lineage differs from ADR-0025 evidence".to_owned(),
        ));
    }
    if network_access {
        if lineage.implementation_checkpoint_commit.as_deref()
            != Some(IMPLEMENTATION_CHECKPOINT_COMMIT)
            || lineage.evidence_checkpoint_commit.as_deref() != Some(EVIDENCE_CHECKPOINT_COMMIT)
        {
            return Err(TaskError::Audit(
                "live France FDSN attempt omitted implementation lineage".to_owned(),
            ));
        }
    } else if lineage.implementation_checkpoint_commit.is_some()
        || lineage.evidence_checkpoint_commit.is_some()
    {
        return Err(TaskError::Audit(
            "synthetic France FDSN attempt claims live implementation lineage".to_owned(),
        ));
    }
    Ok(())
}

fn validate_registration_identity(observation: &AttemptObservation) -> Result<(), TaskError> {
    if observation.network_access {
        if observation.execution_mode != "live_provider_metadata_audit"
            || observation.evidence_class != "component_only"
            || observation.registration_id.as_deref() != Some(LIVE_REGISTRATION_ID)
            || observation.registration_sha256.as_deref() != Some(LIVE_REGISTRATION_SHA256)
            || !observation.authority_consumed
        {
            return Err(TaskError::Audit(
                "live France FDSN attempt has invalid authority evidence".to_owned(),
            ));
        }
    } else if observation.execution_mode != "synthetic_fixture"
        || observation.evidence_class != "registered_synthetic"
        || observation.registration_id.is_some()
        || observation.registration_sha256.is_some()
        || observation.authority_consumed
    {
        return Err(TaskError::Audit(
            "fixture France FDSN attempt claims live authority".to_owned(),
        ));
    }
    Ok(())
}

fn validate_request_observation(
    request: &RequestObservation,
    spec: RequestSpec,
    network_access: bool,
    reference_start: OffsetDateTime,
    reference_end: OffsetDateTime,
) -> Result<(), TaskError> {
    if request.ordinal != spec.ordinal
        || request.request_id != spec.request_id
        || request.network != spec.network
        || request.channel_family != spec.channel_family
        || request.url != spec.url
        || request.request_target != spec.request_target
        || request.canonical_request_sha256 != spec.canonical_request_sha256
        || request.rendered_http_request_sha256 != spec.rendered_http_request_sha256
    {
        return Err(TaskError::Audit(format!(
            "France FDSN request observation `{}` differs from its contract",
            spec.request_id
        )));
    }
    validate_request_hashes(spec)?;
    OffsetDateTime::parse(&request.started_at_utc, &Rfc3339).map_err(|source| {
        TaskError::Audit(format!("parse France FDSN request start UTC: {source}"))
    })?;
    OffsetDateTime::parse(&request.completed_at_utc, &Rfc3339).map_err(|source| {
        TaskError::Audit(format!("parse France FDSN request end UTC: {source}"))
    })?;
    let duration = request
        .completed_monotonic_ns
        .checked_sub(request.started_monotonic_ns)
        .ok_or_else(|| TaskError::Audit("France FDSN request clock regressed".to_owned()))?;
    if duration != request.duration_monotonic_ns {
        return Err(TaskError::Audit(
            "France FDSN request duration is inconsistent".to_owned(),
        ));
    }
    match (&request.transport, network_access) {
        (Some(transport), true) => validate_redacted_transport(
            transport,
            spec,
            request.started_monotonic_ns,
            request.completed_monotonic_ns,
        )?,
        (None, false) => {}
        (None, true)
            if request
                .failure
                .as_ref()
                .is_some_and(|failure| failure.stage == "deadline") => {}
        _ => {
            return Err(TaskError::Audit(
                "France FDSN request transport evidence conflicts with execution mode".to_owned(),
            ));
        }
    }
    if let Some(http) = &request.http {
        validate_http_record(http, request.failure.as_ref())?;
    }
    if request.rows.len() > MAXIMUM_ROWS_PER_RESPONSE
        || request.normalized_rows_sha256 != normalized_rows_sha256(&request.rows)?
        || !is_lowercase_sha256(&request.normalized_rows_sha256)
    {
        return Err(TaskError::Audit(
            "France FDSN request row count or hash is invalid".to_owned(),
        ));
    }
    let limits = ParseLimits {
        expected_network: spec.network,
        channel_families: &[spec.channel_family],
        reference_start,
        reference_end,
        maximum_response_bytes: MAXIMUM_BODY_BYTES_PER_RESPONSE,
        maximum_line_bytes: MAXIMUM_LINE_BYTES,
        maximum_rows: MAXIMUM_ROWS_PER_RESPONSE,
    };
    let mut prior = None;
    for row in &request.rows {
        validate_inventory_row(row, limits).map_err(|error| {
            TaskError::Audit(format!("validate France FDSN normalized row: {error}"))
        })?;
        if prior.is_some_and(|prior_row| prior_row >= row) {
            return Err(TaskError::Audit(
                "France FDSN normalized rows are not strictly sorted".to_owned(),
            ));
        }
        prior = Some(row);
    }
    match (&request.failure, request.outcome.as_str()) {
        (None, "inventory_rows")
            if request.http.as_ref().is_some_and(|http| http.status == 200)
                && !request.rows.is_empty()
                && request.error_diagnostic.is_none() => {}
        (None, "no_content_204")
            if request.http.as_ref().is_some_and(|http| http.status == 204)
                && request.rows.is_empty()
                && request.error_diagnostic.is_none() => {}
        (Some(failure), "failed")
            if request.rows.is_empty() && request.normalized_rows_sha256 == sha256_hex(b"[]") =>
        {
            validate_failure(failure, spec)?;
        }
        _ => {
            return Err(TaskError::Audit(
                "France FDSN request outcome, rows, or failure is inconsistent".to_owned(),
            ));
        }
    }
    validate_error_diagnostic(request)?;
    Ok(())
}

fn validate_error_diagnostic(request: &RequestObservation) -> Result<(), TaskError> {
    let expects_diagnostic = request
        .failure
        .as_ref()
        .is_some_and(|failure| failure.stage == "http_status");
    if expects_diagnostic != request.error_diagnostic.is_some() {
        return Err(TaskError::Audit(
            "France FDSN error diagnostic presence differs from its failure stage".to_owned(),
        ));
    }
    let Some(diagnostic) = &request.error_diagnostic else {
        return Ok(());
    };
    let status = request.http.as_ref().map_or(0, |http| http.status);
    if status < 300 || diagnostic.observed_status != status {
        return Err(TaskError::Audit(
            "France FDSN error diagnostic is not tied to its HTTP status".to_owned(),
        ));
    }
    match (diagnostic.kind.as_str(), diagnostic.reason.as_deref()) {
        ("unrecognized_or_unsafe", None) if !diagnostic.reason_truncated => Ok(()),
        ("fdsn_error_first_line", Some(reason))
            if !reason.is_empty()
                && reason.len() <= MAXIMUM_ERROR_REASON_BYTES
                && reason.trim() == reason
                && !reason.contains("  ")
                && reason.bytes().all(is_safe_normalized_error_byte) =>
        {
            Ok(())
        }
        _ => Err(TaskError::Audit(
            "France FDSN error diagnostic is unsafe or noncanonical".to_owned(),
        )),
    }
}

fn is_safe_normalized_error_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b' ' | b'.' | b',' | b'_' | b'-' | b'(' | b')' | b'/' | b'\''
        )
}

fn validate_redacted_transport(
    transport: &RedactedTransportEvidence,
    spec: RequestSpec,
    started_ns: u64,
    completed_ns: u64,
) -> Result<(), TaskError> {
    if transport.requested_host != HOST
        || transport.requested_url != spec.url
        || transport.dns_queries > 1
        || transport.address_attempts > 1
        || transport.connections_opened > 1
        || transport.connections_opened > transport.address_attempts
        || transport.redirects_followed != 0
        || transport.retries != 0
        || transport.proxy_used
        || transport.plaintext_fallback
        || transport.connection_reused
        || transport.http_bytes_received
            > u64::try_from(MAXIMUM_BODY_BYTES_PER_RESPONSE + (2 * MAXIMUM_HEADER_BYTES))
                .unwrap_or(u64::MAX)
    {
        return Err(TaskError::Audit(
            "France FDSN redacted transport exceeds the one-shot contract".to_owned(),
        ));
    }
    if transport.resolved_address_count == 0 {
        if transport.selected_address_is_first {
            return Err(TaskError::Audit(
                "France FDSN transport selected an absent resolver address".to_owned(),
            ));
        }
    } else if !transport.selected_address_is_first {
        return Err(TaskError::Audit(
            "France FDSN transport did not select the first resolver address".to_owned(),
        ));
    }
    if transport.connections_opened == 1 {
        if !transport.connected_peer_matches_selected {
            return Err(TaskError::Audit(
                "France FDSN transport peer differs from the selected address".to_owned(),
            ));
        }
        if let Some(protocol) = transport.tls_protocol.as_deref() {
            if !matches!(protocol, "TLSv1_2" | "TLSv1_3")
                || transport.tls_cipher_suite.is_none()
                || transport
                    .peer_certificate_sha256
                    .as_deref()
                    .is_none_or(|hash| !is_lowercase_sha256(hash))
                || transport
                    .alpn_protocol
                    .as_deref()
                    .is_some_and(|alpn| alpn != "http/1.1")
            {
                return Err(TaskError::Audit(
                    "France FDSN transport contains invalid authenticated TLS evidence".to_owned(),
                ));
            }
        } else if transport.tls_cipher_suite.is_some()
            || transport.peer_certificate_sha256.is_some()
            || transport.alpn_protocol.is_some()
        {
            return Err(TaskError::Audit(
                "France FDSN transport contains partial TLS evidence".to_owned(),
            ));
        }
    } else if transport.connected_peer_matches_selected
        || transport.tls_protocol.is_some()
        || transport.tls_cipher_suite.is_some()
        || transport.peer_certificate_sha256.is_some()
        || transport.alpn_protocol.is_some()
    {
        return Err(TaskError::Audit(
            "France FDSN transport contains TLS evidence without a connection".to_owned(),
        ));
    }
    validate_redacted_phases(transport, started_ns, completed_ns)
}

fn validate_redacted_phases(
    transport: &RedactedTransportEvidence,
    started_ns: u64,
    completed_ns: u64,
) -> Result<(), TaskError> {
    let phases = [
        transport.phases.dns.as_ref(),
        transport.phases.tcp_connect.as_ref(),
        transport.phases.tls_handshake.as_ref(),
        transport.phases.request_write.as_ref(),
        transport.phases.response_header.as_ref(),
        transport.phases.response_body.as_ref(),
    ];
    let mut prior_completed = started_ns;
    let mut gap = false;
    for phase in phases {
        let Some(phase) = phase else {
            gap = true;
            continue;
        };
        let duration = phase
            .completed_monotonic_ns
            .checked_sub(phase.started_monotonic_ns)
            .ok_or_else(|| TaskError::Audit("France FDSN phase clock regressed".to_owned()))?;
        if gap
            || duration != phase.duration_monotonic_ns
            || phase.started_monotonic_ns < prior_completed
            || phase.completed_monotonic_ns > completed_ns
        {
            return Err(TaskError::Audit(
                "France FDSN redacted phases are out of order or bounds".to_owned(),
            ));
        }
        prior_completed = phase.completed_monotonic_ns;
    }
    Ok(())
}

fn validate_http_record(
    http: &HttpRecord,
    failure: Option<&FailureRecord>,
) -> Result<(), TaskError> {
    if http.version != "HTTP/1.1"
        || !matches!(
            http.framing.as_str(),
            "content_length" | "chunked" | "connection_close"
        )
        || http.header_bytes > MAXIMUM_HEADER_BYTES
        || http.header_fields > MAXIMUM_HEADER_FIELDS
        || http.body_bytes > MAXIMUM_BODY_BYTES_PER_RESPONSE
        || !is_lowercase_sha256(&http.body_sha256)
    {
        return Err(TaskError::Audit(
            "France FDSN HTTP evidence violates framing or size bounds".to_owned(),
        ));
    }
    if http.framing == "content_length"
        && http.declared_content_length != Some(u64::try_from(http.body_bytes).unwrap_or(u64::MAX))
    {
        return Err(TaskError::Audit(
            "France FDSN HTTP content length differs from body bytes".to_owned(),
        ));
    }
    let policy_bit = http.location_header_present
        || http.authentication_challenge_present
        || http.set_cookie_present
        || http.upgrade_present
        || http
            .content_encoding
            .as_deref()
            .is_some_and(|encoding| !encoding.eq_ignore_ascii_case("identity"));
    if policy_bit && failure.is_none() {
        return Err(TaskError::Audit(
            "France FDSN HTTP policy violation is recorded as success".to_owned(),
        ));
    }
    if http.status == 200
        && !http
            .media_type
            .as_deref()
            .is_some_and(is_plain_text_media_type)
        && failure.is_none()
    {
        return Err(TaskError::Audit(
            "France FDSN HTTP 200 success is not text/plain".to_owned(),
        ));
    }
    if http.status == 204 && http.body_bytes != 0 && failure.is_none() {
        return Err(TaskError::Audit(
            "France FDSN HTTP 204 success contains a body".to_owned(),
        ));
    }
    Ok(())
}

fn validate_failure(failure: &FailureRecord, spec: RequestSpec) -> Result<(), TaskError> {
    if failure.request_id != spec.request_id
        || failure.stage.is_empty()
        || failure.category.is_empty()
        || failure.detail.is_empty()
        || failure.stage.len() > 64
        || failure.category.len() > 96
        || failure.detail.len() > 192
        || !failure
            .stage
            .bytes()
            .chain(failure.category.bytes())
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || failure.detail.chars().any(char::is_control)
        || !is_registered_failure(failure)
    {
        return Err(TaskError::Audit(
            "France FDSN failure record is invalid or content-bearing".to_owned(),
        ));
    }
    Ok(())
}

fn is_registered_failure(failure: &FailureRecord) -> bool {
    match failure.stage.as_str() {
        "deadline" => matches!(
            failure.category.as_str(),
            "candidate_deadline_exceeded"
                | "dns_timeout"
                | "tcp_connect_timeout"
                | "tls_handshake_timeout"
                | "request_write_timeout"
                | "response_read_timeout"
        ),
        "request" => matches!(
            failure.category.as_str(),
            "invalid_tls_server_name" | "invalid_request_target" | "invalid_request_header"
        ),
        "dns" => matches!(
            failure.category.as_str(),
            "dns_timeout" | "dns_resolution_failed" | "dns_no_addresses" | "dns_wrong_port"
        ),
        "tcp_connect" => matches!(
            failure.category.as_str(),
            "tcp_connect_timeout"
                | "tcp_connect_failed"
                | "connected_peer_unavailable"
                | "connected_peer_mismatch"
        ),
        "tls_handshake" => matches!(
            failure.category.as_str(),
            "tls_client_initialization_failed"
                | "tls_handshake_timeout"
                | "tls_handshake_failed"
                | "tls_handshake_incomplete"
                | "tls_protocol_missing"
                | "tls_cipher_missing"
                | "unexpected_alpn"
                | "peer_certificate_missing"
        ),
        "request_write" => matches!(
            failure.category.as_str(),
            "request_write_timeout" | "request_write_failed"
        ),
        "http_response" => is_http_response_failure(&failure.category),
        "transport_evidence" => matches!(
            failure.category.as_str(),
            "transport_identity"
                | "transport_bounds"
                | "http_byte_bound"
                | "resolved_address"
                | "selected_address"
                | "connected_peer"
                | "tls_protocol"
                | "tls_evidence"
                | "alpn_protocol"
                | "sha256"
                | "phase_order"
                | "phase_presence"
                | "phase_bounds"
        ),
        "http_policy" => matches!(
            failure.category.as_str(),
            "unexpected_http_version"
                | "response_bounds"
                | "location_header"
                | "authentication_challenge"
                | "set_cookie"
                | "protocol_upgrade"
                | "unexpected_content_encoding"
                | "unexpected_media_type"
                | "body_on_no_content"
        ),
        "station_text_parser" => is_station_text_failure(&failure.category),
        "http_status" => failure.category == "unexpected_http_status",
        "bounds" => matches!(
            failure.category.as_str(),
            "total_body_bytes_exceeded" | "total_rows_exceeded"
        ),
        "aggregation" => failure.category == "duplicate_identity_epoch_across_responses",
        "fixture" => failure.category == "missing_fixture_response",
        _ => false,
    }
}

fn is_http_response_failure(category: &str) -> bool {
    matches!(
        category,
        "invalid_limits"
            | "header_size_overflow"
            | "response_header_too_large"
            | "response_header_io"
            | "response_read_timeout"
            | "incomplete_response_header"
            | "malformed_response_header"
            | "response_header_boundary"
            | "unsupported_http_version"
            | "missing_http_status"
            | "duplicate_response_header"
            | "invalid_response_header_value"
            | "invalid_set_cookie"
            | "invalid_content_length"
            | "ambiguous_response_framing"
            | "unsupported_transfer_encoding"
            | "response_too_large"
            | "content_length_mismatch"
            | "response_body_io"
            | "truncated_response_body"
            | "response_size_overflow"
            | "invalid_chunk_size"
            | "unsupported_chunk_trailer"
            | "invalid_chunk_delimiter"
            | "bytes_after_chunked_body"
            | "truncated_chunked_body"
            | "chunk_framing_too_large"
            | "chunk_line_too_large"
            | "body_on_no_content"
    )
}

fn is_station_text_failure(category: &str) -> bool {
    matches!(
        category,
        "response_too_large"
            | "invalid_utf8"
            | "line_count_overflow"
            | "blank_line"
            | "duplicate_header"
            | "header_after_data"
            | "missing_header"
            | "row_limit_exceeded"
            | "column_count"
            | "duplicate_identity_epoch"
            | "unexpected_network"
            | "invalid_numeric"
            | "reversed_epoch"
            | "epoch_outside_reference_interval"
            | "invalid_channel_identity"
            | "unrequested_channel"
            | "invalid_parser_limits"
            | "line_too_large"
            | "invalid_line_ending"
            | "invalid_identity"
            | "invalid_text"
            | "nonfinite_numeric"
            | "numeric_out_of_range"
            | "invalid_timestamp"
    )
}

fn validate_qualification(qualification: &Qualification) -> Result<(), TaskError> {
    if qualification != &Qualification::none() {
        return Err(TaskError::Audit(
            "France FDSN evidence makes a forbidden qualification claim".to_owned(),
        ));
    }
    Ok(())
}

trait AttemptStore {
    fn write(&mut self, output: &Path, observation: &AttemptObservation) -> Result<(), TaskError>;
}

struct FileAttemptStore;

impl AttemptStore for FileAttemptStore {
    fn write(&mut self, output: &Path, observation: &AttemptObservation) -> Result<(), TaskError> {
        write_attempt(output, observation)
    }
}

fn execute_and_write(
    output: &Path,
    context: &ExecutionContext<'_>,
    clock: &dyn LiveClock,
    transport: &mut impl MetadataTransport,
    store: &mut impl AttemptStore,
) -> Result<AttemptObservation, TaskError> {
    let observation = execute(context, clock, transport)?;
    store.write(output, &observation)?;
    Ok(observation)
}

fn write_attempt(output: &Path, observation: &AttemptObservation) -> Result<(), TaskError> {
    validate_attempt(observation)?;
    let metadata = fs::symlink_metadata(output)
        .map_err(|source| TaskError::Io("inspect France FDSN reserved directory", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "France FDSN reserved output is not a non-symlink directory".to_owned(),
        ));
    }
    let bytes = canonical_json(observation, MAXIMUM_ATTEMPT_BYTES, "attempt")?;
    let partial = output.join(PARTIAL_ATTEMPT_FILE_NAME);
    let final_path = output.join(ATTEMPT_FILE_NAME);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .map_err(|source| TaskError::Io("create partial France FDSN attempt", source))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|source| TaskError::Io("write partial France FDSN attempt", source))?;
    drop(file);
    fs::rename(&partial, &final_path)
        .map_err(|source| TaskError::Io("atomically finalize France FDSN attempt", source))?;
    let _validated = read_attempt(output)?;
    Ok(())
}

fn read_attempt(output: &Path) -> Result<AttemptObservation, TaskError> {
    let bytes = read_attempt_bytes(output)?;
    let observation: AttemptObservation = serde_json::from_slice(&bytes)
        .map_err(|source| TaskError::Audit(format!("parse France FDSN attempt: {source}")))?;
    validate_attempt(&observation)?;
    Ok(observation)
}

fn read_attempt_bytes(output: &Path) -> Result<Vec<u8>, TaskError> {
    let metadata = fs::symlink_metadata(output)
        .map_err(|source| TaskError::Io("inspect France FDSN attempt directory", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(
            "France FDSN attempt path is not a non-symlink directory".to_owned(),
        ));
    }
    let mut entries = fs::read_dir(output)
        .map_err(|source| TaskError::Io("read France FDSN attempt directory", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| TaskError::Io("read France FDSN attempt entry", source))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    if entries.len() != 1 || entries[0].file_name() != OsStr::new(ATTEMPT_FILE_NAME) {
        return Err(TaskError::Audit(
            "France FDSN attempt is incomplete or contains an unexpected entry".to_owned(),
        ));
    }
    read_bounded_regular_file(&entries[0].path(), MAXIMUM_ATTEMPT_BYTES)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PromotedObservation {
    schema_version: String,
    recorded_at_utc: String,
    evidence_class: String,
    attempt_bytes: usize,
    attempt_sha256: String,
    attempt: AttemptObservation,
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

fn promote_output(reserved: &mut ReservedOutputs, clock: &dyn LiveClock) -> Result<(), TaskError> {
    let attempt_bytes = read_attempt_bytes(&reserved.temporary_output)?;
    let attempt: AttemptObservation = serde_json::from_slice(&attempt_bytes).map_err(|source| {
        TaskError::Audit(format!("parse promoted France FDSN attempt: {source}"))
    })?;
    validate_attempt(&attempt)?;
    let recorded_at_utc = clock
        .utc_now()
        .format(&Rfc3339)
        .map_err(|source| TaskError::Audit(format!("format France FDSN result UTC: {source}")))?;
    let promoted = PromotedObservation {
        schema_version: RESULT_SCHEMA_VERSION.to_owned(),
        recorded_at_utc,
        evidence_class: attempt.evidence_class.clone(),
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
    let bytes = canonical_json(&promoted, MAXIMUM_RESULT_BYTES, "promoted result")?;
    let mut file = reserved.result_file.take().ok_or_else(|| {
        TaskError::Audit("France FDSN final output reservation was already consumed".to_owned())
    })?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|source| TaskError::Io("write partial France FDSN result", source))?;
    drop(file);
    fs::remove_file(reserved.temporary_output.join(ATTEMPT_FILE_NAME))
        .map_err(|source| TaskError::Io("delete temporary France FDSN attempt", source))?;
    fs::remove_dir(&reserved.temporary_output)
        .map_err(|source| TaskError::Io("delete France FDSN temporary directory", source))?;
    if reserved.temporary_output.exists() {
        return Err(TaskError::Audit(
            "France FDSN temporary directory remained after cleanup".to_owned(),
        ));
    }
    fs::rename(&reserved.result_partial, &reserved.result_output)
        .map_err(|source| TaskError::Io("atomically finalize France FDSN result", source))?;
    let _validated = read_promoted_output(&reserved.result_output)?;
    Ok(())
}

fn validate_promoted_observation(observation: &PromotedObservation) -> Result<(), TaskError> {
    OffsetDateTime::parse(&observation.recorded_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse France FDSN result UTC: {source}")))?;
    validate_attempt(&observation.attempt)?;
    let canonical_attempt = canonical_json(&observation.attempt, MAXIMUM_ATTEMPT_BYTES, "attempt")?;
    if observation.schema_version != RESULT_SCHEMA_VERSION
        || observation.evidence_class != observation.attempt.evidence_class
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
            "France FDSN promoted result violates its attempt or cleanup boundary".to_owned(),
        ));
    }
    Ok(())
}

fn read_promoted_output(path: &Path) -> Result<PromotedObservation, TaskError> {
    let bytes = read_bounded_regular_file(path, MAXIMUM_RESULT_BYTES)?;
    let observation: PromotedObservation = serde_json::from_slice(&bytes)
        .map_err(|source| TaskError::Audit(format!("parse France FDSN result: {source}")))?;
    validate_promoted_observation(&observation)?;
    Ok(observation)
}

fn canonical_json(
    value: &impl Serialize,
    maximum_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, TaskError> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|source| TaskError::Audit(format!("serialize France FDSN {label}: {source}")))?;
    bytes.push(b'\n');
    if bytes.len() > maximum_bytes {
        return Err(TaskError::Audit(format!(
            "France FDSN {label} exceeds its {maximum_bytes}-byte bound"
        )));
    }
    Ok(bytes)
}

fn read_bounded_regular_file(path: &Path, maximum_bytes: usize) -> Result<Vec<u8>, TaskError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| TaskError::Io("inspect bounded France FDSN file", source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(format!(
            "bounded France FDSN input `{}` must be a regular non-symlink file",
            path.display()
        )));
    }
    let maximum_u64 = u64::try_from(maximum_bytes)
        .map_err(|_| TaskError::Audit("France FDSN file bound does not fit u64".to_owned()))?;
    if metadata.len() > maximum_u64 {
        return Err(TaskError::Audit(format!(
            "bounded France FDSN input `{}` exceeds {maximum_bytes} bytes",
            path.display()
        )));
    }
    let read_bound = maximum_u64
        .checked_add(1)
        .ok_or_else(|| TaskError::Audit("France FDSN read bound overflow".to_owned()))?;
    let file = File::open(path)
        .map_err(|source| TaskError::Io("open bounded France FDSN file", source))?;
    let mut bytes = Vec::new();
    file.take(read_bound)
        .read_to_end(&mut bytes)
        .map_err(|source| TaskError::Io("read bounded France FDSN file", source))?;
    if bytes.len() > maximum_bytes {
        return Err(TaskError::Audit(
            "bounded France FDSN input grew during read".to_owned(),
        ));
    }
    Ok(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn is_lowercase_sha256(value: &str) -> bool {
    value.len() == 64 && is_lowercase_hex(value)
}

fn is_lowercase_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        ffi::OsString,
        fs, io,
        sync::{
            Arc,
            atomic::{AtomicU64, AtomicUsize, Ordering},
        },
    };

    use serde_json::Value;
    use tempfile::{TempDir, tempdir};
    use time::OffsetDateTime;

    use super::{
        ATTEMPT_FILE_NAME, AttemptFailure, AttemptObservation, AttemptStore,
        CANDIDATE_AND_TOTAL_DEADLINE_NS, ExecutionContext, FR_BH_FIXTURE, FixtureResponse,
        FixtureTransport, HOST, LiveClock, MAXIMUM_BODY_BYTES_PER_RESPONSE, MAXIMUM_HEADER_BYTES,
        MAXIMUM_HEADER_FIELDS, ManualClock, MetadataAttempt, MetadataTransport,
        PARTIAL_ATTEMPT_FILE_NAME, PromotedObservation, REQUESTS, RESULT_SCHEMA_VERSION,
        ResponseLimits, TaskError, canonical_json, execute, execute_and_write, http_response,
        https, https_request, parse_channel_text, partial_result_path, promote_output,
        read_attempt, read_promoted_output, reserve_outputs, run_fixture, run_live, sha256_hex,
        validate_attempt, validate_promoted_observation, validate_request_hashes,
    };

    fn test_root() -> Result<TempDir, TaskError> {
        let root =
            tempdir().map_err(|source| TaskError::Io("create France FDSN test root", source))?;
        fs::create_dir(root.path().join("target"))
            .map_err(|source| TaskError::Io("create France FDSN test target", source))?;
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

    fn live_arguments(registration: &str, temporary: &str) -> impl Iterator<Item = OsString> {
        [
            OsString::from("--registration"),
            OsString::from(registration),
            OsString::from("--temporary-output"),
            OsString::from(temporary),
        ]
        .into_iter()
    }

    fn parsed_response(
        status: &str,
        headers: &[&str],
        body: &[u8],
    ) -> Result<super::ParsedResponse, TaskError> {
        super::http1::parse_response_bytes(
            &http_response(status, headers, body),
            ResponseLimits {
                maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                maximum_header_fields: MAXIMUM_HEADER_FIELDS,
                maximum_body_bytes: MAXIMUM_BODY_BYTES_PER_RESPONSE,
            },
        )
        .map_err(|source| TaskError::Audit(format!("parse France FDSN test response: {source}")))
    }

    #[derive(Debug)]
    struct QueueTransport {
        attempts: VecDeque<MetadataAttempt>,
        calls: Arc<AtomicUsize>,
    }

    impl QueueTransport {
        fn new(attempts: Vec<MetadataAttempt>) -> (Self, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            (
                Self {
                    attempts: attempts.into(),
                    calls: Arc::clone(&calls),
                },
                calls,
            )
        }
    }

    impl MetadataTransport for QueueTransport {
        fn get(&mut self, _request: &super::HttpsRequest<'_>) -> MetadataAttempt {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.attempts.pop_front().unwrap_or(MetadataAttempt {
                transport: None,
                result: Err(AttemptFailure {
                    stage: "fixture",
                    category: "missing_fixture_response",
                }),
            })
        }
    }

    fn response_attempt(response: super::ParsedResponse) -> MetadataAttempt {
        MetadataAttempt {
            transport: None,
            result: Ok(response),
        }
    }

    fn scripted_attempt(
        spec: super::RequestSpec,
        response: &[u8],
        phase_base_ns: u64,
    ) -> MetadataAttempt {
        let attempt =
            https::scripted_authenticated_attempt(HOST, spec.url, response, phase_base_ns);
        MetadataAttempt {
            transport: Some(attempt.evidence),
            result: attempt.result.map_err(|failure| AttemptFailure {
                stage: failure.stage,
                category: failure.category,
            }),
        }
    }

    fn live_test_context() -> ExecutionContext<'static> {
        ExecutionContext {
            mode: "live_provider_metadata_audit",
            evidence_class: "component_only",
            registration_id: Some(super::LIVE_REGISTRATION_ID),
            registration_sha256: Some(super::LIVE_REGISTRATION_SHA256),
            authority_consumed: true,
            network_access: true,
        }
    }

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    #[test]
    fn exact_requests_and_fixture_artifacts_match_the_frozen_contract() -> Result<(), TaskError> {
        for spec in REQUESTS {
            validate_request_hashes(spec)?;
            let canonical = format!("GET\n{}\n", spec.url);
            assert_eq!(canonical.len(), 211);
            assert_eq!(
                sha256_hex(canonical.as_bytes()),
                spec.canonical_request_sha256
            );
            let rendered =
                https::render_request(&https_request(spec, CANDIDATE_AND_TOTAL_DEADLINE_NS))
                    .map_err(|failure| {
                        TaskError::Audit(format!("render frozen request: {}", failure.category))
                    })?;
            assert_eq!(rendered.len(), 342);
            assert_eq!(
                sha256_hex(rendered.as_bytes()),
                spec.rendered_http_request_sha256
            );
            assert!(rendered.contains("Accept: text/plain\r\n"));
            assert!(rendered.contains("Accept-Encoding: identity\r\n"));
            assert!(rendered.contains("Connection: close\r\n"));
            assert!(!rendered.contains("Authorization:"));
            assert!(!rendered.contains("Cookie:"));
            if let FixtureResponse::Text { path, body } = spec.fixture {
                let committed = fs::read(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("..")
                        .join(path),
                )
                .map_err(|source| TaskError::Io("read France FDSN fixture", source))?;
                assert_eq!(committed, body);
            }
        }
        assert_eq!(REQUESTS.map(|spec| spec.ordinal), [1, 2, 3, 4]);
        assert_eq!(
            REQUESTS.map(|spec| spec.request_id),
            ["fr_bh", "fr_hh", "fr_hn", "ra_hn"]
        );
        Ok(())
    }

    #[test]
    fn fixture_is_byte_deterministic_and_preserves_exact_normalized_rows() -> Result<(), TaskError>
    {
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
            .map_err(|source| TaskError::Io("read first France FDSN result", source))?;
        let second = fs::read(root.path().join("target/result-two.json"))
            .map_err(|source| TaskError::Io("read second France FDSN result", source))?;
        assert_eq!(first, second);
        assert!(!root.path().join("target/attempt-one").exists());
        assert!(!root.path().join("target/attempt-two").exists());

        let result = read_promoted_output(&root.path().join("target/result-one.json"))?;
        assert_eq!(result.schema_version, RESULT_SCHEMA_VERSION);
        assert_eq!(result.attempt.outcome, "complete");
        assert!(!result.attempt.network_access);
        assert_eq!(result.attempt.requests.len(), REQUESTS.len());
        assert_eq!(result.attempt.aggregate.normalized_row_count, 6);
        assert_eq!(result.attempt.qualification, super::Qualification::none());
        assert_eq!(
            result.attempt.lineage.source_review_path,
            super::SOURCE_REVIEW_PATH
        );
        assert!(result.cleanup.temporary_directory_absent);

        let reference_start = OffsetDateTime::parse(
            super::REFERENCE_START,
            &time::format_description::well_known::Rfc3339,
        )
        .map_err(|source| TaskError::Audit(format!("parse fixture start: {source}")))?;
        let reference_end = OffsetDateTime::parse(
            super::REFERENCE_END,
            &time::format_description::well_known::Rfc3339,
        )
        .map_err(|source| TaskError::Audit(format!("parse fixture end: {source}")))?;
        for (request, spec) in result.attempt.requests.iter().zip(REQUESTS) {
            match spec.fixture {
                FixtureResponse::Text { body, .. } => {
                    let expected = parse_channel_text(
                        body,
                        super::ParseLimits {
                            expected_network: spec.network,
                            channel_families: &[spec.channel_family],
                            reference_start,
                            reference_end,
                            maximum_response_bytes: MAXIMUM_BODY_BYTES_PER_RESPONSE,
                            maximum_line_bytes: super::MAXIMUM_LINE_BYTES,
                            maximum_rows: super::MAXIMUM_ROWS_PER_RESPONSE,
                        },
                    )
                    .map_err(|source| TaskError::Audit(format!("parse fixture rows: {source}")))?;
                    assert_eq!(request.rows, expected);
                    assert_eq!(
                        request.http.as_ref().map(|http| http.body_sha256.as_str()),
                        Some(sha256_hex(body).as_str())
                    );
                }
                FixtureResponse::NoContent => {
                    assert!(request.rows.is_empty());
                    assert_eq!(request.http.as_ref().map(|http| http.status), Some(204));
                    assert_eq!(
                        request.http.as_ref().map(|http| http.body_sha256.as_str()),
                        Some(sha256_hex(b"").as_str())
                    );
                }
            }
        }
        for raw_marker in [
            b"# Project-authored synthetic".as_slice(),
            b"#Network|Station|Location|Channel".as_slice(),
            b"FR|SYN01|00|BHZ".as_slice(),
            b"RA|SYN03|10|HNZ".as_slice(),
        ] {
            assert!(!contains_bytes(&first, raw_marker));
        }
        Ok(())
    }

    #[test]
    fn live_entry_is_disabled_before_registration_output_or_network_construction()
    -> Result<(), TaskError> {
        let root = test_root()?;
        let error = run_live(
            root.path(),
            live_arguments(
                "internal/audits/absent-france-fdsn-registration.json",
                "target/live-disabled-attempt",
            ),
        )
        .err()
        .ok_or_else(|| TaskError::Audit("disabled live entry unexpectedly ran".to_owned()))?;
        assert!(error.to_string().contains("no compiled live registration"));
        assert!(!root.path().join("target/live-disabled-attempt").exists());
        assert_eq!(
            fs::read_dir(root.path().join("target"))
                .map_err(|source| TaskError::Io("inspect live-disabled target", source))?
                .count(),
            0
        );
        Ok(())
    }

    #[test]
    fn authenticated_transport_composes_four_serial_bounded_requests() -> Result<(), TaskError> {
        let mut attempts = Vec::with_capacity(REQUESTS.len());
        for (index, spec) in REQUESTS.into_iter().enumerate() {
            let response = match spec.fixture {
                FixtureResponse::Text { body, .. } => {
                    http_response("200 OK", &["Content-Type: text/plain"], body)
                }
                FixtureResponse::NoContent => http_response("204 No Content", &[], &[]),
            };
            let index = u64::try_from(index).unwrap_or(u64::MAX);
            attempts.push(scripted_attempt(
                spec,
                &response,
                2_000_000_u64.saturating_add(index.saturating_mul(2_000_000)),
            ));
        }
        let (mut transport, calls) = QueueTransport::new(attempts);
        let observation = execute(
            &live_test_context(),
            &ManualClock::fixture()?,
            &mut transport,
        )?;
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert_eq!(observation.outcome, "complete");
        assert!(observation.network_access);
        for request in observation.requests {
            let evidence = request.transport.ok_or_else(|| {
                TaskError::Audit("authenticated request omitted transport evidence".to_owned())
            })?;
            assert_eq!(evidence.dns_queries, 1);
            assert_eq!(evidence.address_attempts, 1);
            assert_eq!(evidence.connections_opened, 1);
            assert_eq!(evidence.retries, 0);
            assert_eq!(evidence.redirects_followed, 0);
            assert_eq!(evidence.tls_protocol.as_deref(), Some("TLSv1_3"));
        }
        Ok(())
    }

    #[test]
    fn dns_failure_stops_without_retry_and_keeps_only_redacted_evidence() -> Result<(), TaskError> {
        let scripted = https::scripted_dns_failure(HOST, REQUESTS[0].url, 2_000_000);
        let attempt = MetadataAttempt {
            transport: Some(scripted.evidence),
            result: scripted.result.map_err(|failure| AttemptFailure {
                stage: failure.stage,
                category: failure.category,
            }),
        };
        let (mut transport, calls) = QueueTransport::new(vec![attempt]);
        let observation = execute(
            &live_test_context(),
            &ManualClock::fixture()?,
            &mut transport,
        )?;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(observation.outcome, "failed");
        assert_eq!(observation.aggregate.requests_not_attempted, 3);
        let failure = observation.failure.as_ref().ok_or_else(|| {
            TaskError::Audit("DNS failure observation omitted failure".to_owned())
        })?;
        assert_eq!(failure.stage, "dns");
        assert_eq!(failure.category, "dns_resolution_failed");
        let evidence = observation.requests[0]
            .transport
            .as_ref()
            .ok_or_else(|| TaskError::Audit("DNS failure omitted redacted evidence".to_owned()))?;
        assert_eq!(evidence.resolved_address_count, 0);
        assert_eq!(evidence.address_attempts, 0);
        assert_eq!(evidence.connections_opened, 0);

        let mut unknown_category = observation.clone();
        let failure = unknown_category
            .failure
            .as_mut()
            .ok_or_else(|| TaskError::Audit("DNS mutation target omitted failure".to_owned()))?;
        failure.category = "invented_failure".to_owned();
        unknown_category.requests[0].failure = Some(failure.clone());
        assert!(validate_attempt(&unknown_category).is_err());

        let mut fixture = FixtureTransport::new()?;
        let complete = execute(
            &ExecutionContext::fixture(),
            &ManualClock::fixture()?,
            &mut fixture,
        )?;
        let mut continued = observation;
        continued.requests.push(complete.requests[1].clone());
        assert!(validate_attempt(&continued).is_err());
        Ok(())
    }

    #[test]
    fn forbidden_http_features_and_parser_failure_are_terminal() -> Result<(), TaskError> {
        let cases: [(&str, super::ParsedResponse, &str); 6] = [
            (
                "redirect",
                parsed_response(
                    "302 Found",
                    &["Location: https://forbidden.invalid/redirect"],
                    b"",
                )?,
                "location_header",
            ),
            (
                "authentication",
                parsed_response(
                    "401 Unauthorized",
                    &["WWW-Authenticate: Basic realm=forbidden"],
                    b"",
                )?,
                "authentication_challenge",
            ),
            (
                "cookie",
                parsed_response(
                    "200 OK",
                    &[
                        "Content-Type: text/plain",
                        "Set-Cookie: secret=never-retain",
                    ],
                    FR_BH_FIXTURE,
                )?,
                "set_cookie",
            ),
            (
                "encoding",
                parsed_response(
                    "200 OK",
                    &["Content-Type: text/plain", "Content-Encoding: gzip"],
                    FR_BH_FIXTURE,
                )?,
                "unexpected_content_encoding",
            ),
            (
                "media type",
                parsed_response("200 OK", &["Content-Type: application/json"], b"{}")?,
                "unexpected_media_type",
            ),
            (
                "parser",
                parsed_response("200 OK", &["Content-Type: text/plain"], b"\xff")?,
                "invalid_utf8",
            ),
        ];
        for (label, response, expected_category) in cases {
            let (mut transport, calls) = QueueTransport::new(vec![response_attempt(response)]);
            let observation = execute(
                &ExecutionContext::fixture(),
                &ManualClock::fixture()?,
                &mut transport,
            )?;
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{label}");
            assert_eq!(observation.aggregate.requests_not_attempted, 3, "{label}");
            assert_eq!(
                observation
                    .failure
                    .as_ref()
                    .map(|failure| failure.category.as_str()),
                Some(expected_category),
                "{label}"
            );
            let bytes = canonical_json(&observation, super::MAXIMUM_ATTEMPT_BYTES, "test")?;
            assert!(!contains_bytes(
                &bytes,
                b"https://forbidden.invalid/redirect"
            ));
            assert!(!contains_bytes(&bytes, b"realm=forbidden"));
            assert!(!contains_bytes(&bytes, b"secret=never-retain"));
        }
        Ok(())
    }

    #[test]
    fn normalized_error_is_bounded_and_raw_error_content_is_not_retained() -> Result<(), TaskError>
    {
        let body = b"Error 503: Synthetic service unavailable\nforbidden raw second line\n";
        let response = parsed_response(
            "503 Service Unavailable",
            &["Content-Type: text/plain"],
            body,
        )?;
        let (mut transport, _calls) = QueueTransport::new(vec![response_attempt(response)]);
        let observation = execute(
            &ExecutionContext::fixture(),
            &ManualClock::fixture()?,
            &mut transport,
        )?;
        let diagnostic = observation.requests[0]
            .error_diagnostic
            .as_ref()
            .ok_or_else(|| TaskError::Audit("HTTP error omitted diagnostic".to_owned()))?;
        assert_eq!(
            diagnostic.reason.as_deref(),
            Some("Synthetic service unavailable")
        );
        let bytes = canonical_json(&observation, super::MAXIMUM_ATTEMPT_BYTES, "test")?;
        assert!(!contains_bytes(&bytes, b"forbidden raw second line"));

        let mut unsafe_mutation = observation;
        let diagnostic = unsafe_mutation.requests[0]
            .error_diagnostic
            .as_mut()
            .ok_or_else(|| TaskError::Audit("mutation target omitted diagnostic".to_owned()))?;
        diagnostic.reason = Some("unsafe\ncontent".to_owned());
        assert!(validate_attempt(&unsafe_mutation).is_err());
        Ok(())
    }

    #[test]
    fn duplicate_identity_fails_without_silent_deduplication() -> Result<(), TaskError> {
        let text = std::str::from_utf8(FR_BH_FIXTURE)
            .map_err(|source| TaskError::Audit(format!("decode fixture: {source}")))?;
        let header = text
            .lines()
            .find(|line| line.starts_with("#Network|"))
            .ok_or_else(|| TaskError::Audit("fixture omitted header".to_owned()))?;
        let row = text
            .lines()
            .find(|line| line.starts_with("FR|"))
            .ok_or_else(|| TaskError::Audit("fixture omitted row".to_owned()))?;
        let duplicate = format!("{header}\n{row}\n{row}\n");
        let response = parsed_response(
            "200 OK",
            &["Content-Type: text/plain"],
            duplicate.as_bytes(),
        )?;
        let (mut transport, calls) = QueueTransport::new(vec![response_attempt(response)]);
        let observation = execute(
            &ExecutionContext::fixture(),
            &ManualClock::fixture()?,
            &mut transport,
        )?;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(observation.aggregate.normalized_row_count, 0);
        assert_eq!(
            observation
                .failure
                .as_ref()
                .map(|failure| failure.category.as_str()),
            Some("duplicate_identity_epoch")
        );
        Ok(())
    }

    #[derive(Debug)]
    struct JumpClock {
        next: AtomicU64,
        step: u64,
    }

    impl LiveClock for JumpClock {
        fn monotonic_ns(&self) -> u64 {
            self.next.fetch_add(self.step, Ordering::SeqCst)
        }

        fn utc_now(&self) -> OffsetDateTime {
            OffsetDateTime::UNIX_EPOCH
        }
    }

    #[test]
    fn shared_monotonic_deadline_stops_before_transport_without_sleep() -> Result<(), TaskError> {
        let clock = JumpClock {
            next: AtomicU64::new(0),
            step: CANDIDATE_AND_TOTAL_DEADLINE_NS,
        };
        let (mut transport, calls) = QueueTransport::new(Vec::new());
        let observation = execute(&ExecutionContext::fixture(), &clock, &mut transport)?;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(observation.aggregate.requests_not_attempted, 3);
        assert_eq!(
            observation
                .failure
                .as_ref()
                .map(|failure| failure.category.as_str()),
            Some("candidate_deadline_exceeded")
        );
        Ok(())
    }

    #[test]
    fn strict_readers_reject_incomplete_corrupt_unknown_and_unsupported_data()
    -> Result<(), TaskError> {
        let root = test_root()?;
        run_fixture(
            root.path(),
            fixture_arguments("target/strict-attempt", "target/strict-result.json"),
        )?;
        let promoted_path = root.path().join("target/strict-result.json");
        let promoted = read_promoted_output(&promoted_path)?;

        let mut unsupported = promoted.clone();
        unsupported.schema_version = "unsupported".to_owned();
        assert!(validate_promoted_observation(&unsupported).is_err());
        let unsupported_path = root.path().join("target/unsupported.json");
        fs::write(
            &unsupported_path,
            canonical_json(&unsupported, super::MAXIMUM_RESULT_BYTES, "unsupported")?,
        )
        .map_err(|source| TaskError::Io("write unsupported result", source))?;
        assert!(read_promoted_output(&unsupported_path).is_err());

        let mut mismatched_hash = promoted.clone();
        mismatched_hash.attempt_sha256 = "0".repeat(64);
        assert!(validate_promoted_observation(&mismatched_hash).is_err());
        let hash_path = root.path().join("target/hash-mismatch.json");
        fs::write(
            &hash_path,
            canonical_json(
                &mismatched_hash,
                super::MAXIMUM_RESULT_BYTES,
                "hash mismatch",
            )?,
        )
        .map_err(|source| TaskError::Io("write hash-mismatch result", source))?;
        assert!(read_promoted_output(&hash_path).is_err());

        let mut unknown: Value = serde_json::from_slice(
            &fs::read(&promoted_path)
                .map_err(|source| TaskError::Io("read promoted result", source))?,
        )
        .map_err(|source| TaskError::Audit(format!("parse result value: {source}")))?;
        unknown
            .as_object_mut()
            .ok_or_else(|| TaskError::Audit("result is not an object".to_owned()))?
            .insert("unknown".to_owned(), Value::Bool(true));
        assert!(serde_json::from_value::<PromotedObservation>(unknown).is_err());

        let corrupt_path = root.path().join("target/corrupt.json");
        fs::write(&corrupt_path, b"{]\n")
            .map_err(|source| TaskError::Io("write corrupt result", source))?;
        assert!(read_promoted_output(&corrupt_path).is_err());

        let incomplete = root.path().join("target/incomplete-attempt");
        fs::create_dir(&incomplete)
            .map_err(|source| TaskError::Io("create incomplete attempt", source))?;
        fs::write(incomplete.join(PARTIAL_ATTEMPT_FILE_NAME), b"{}\n")
            .map_err(|source| TaskError::Io("write partial attempt", source))?;
        assert!(read_attempt(&incomplete).is_err());
        assert!(!incomplete.join(ATTEMPT_FILE_NAME).exists());

        let blocked_result = root.path().join("target/blocked.json");
        let blocked_partial = partial_result_path(&blocked_result)?;
        fs::write(&blocked_partial, b"incomplete sentinel")
            .map_err(|source| TaskError::Io("write partial result sentinel", source))?;
        assert!(
            run_fixture(
                root.path(),
                fixture_arguments("target/blocked-attempt", "target/blocked.json"),
            )
            .is_err()
        );
        assert!(!root.path().join("target/blocked-attempt").exists());
        assert_eq!(
            fs::read(&blocked_partial)
                .map_err(|source| TaskError::Io("read partial result sentinel", source))?,
            b"incomplete sentinel"
        );
        Ok(())
    }

    struct FailingStore {
        calls: Arc<AtomicUsize>,
    }

    impl AttemptStore for FailingStore {
        fn write(
            &mut self,
            _output: &std::path::Path,
            _observation: &AttemptObservation,
        ) -> Result<(), TaskError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(TaskError::Io(
                "simulated France FDSN storage failure",
                io::Error::other("simulated storage failure"),
            ))
        }
    }

    #[test]
    fn storage_failure_leaves_create_only_reservations_blocking_reuse() -> Result<(), TaskError> {
        let root = test_root()?;
        let temporary = root.path().join("target/storage-failure-attempt");
        let result = root.path().join("target/storage-failure.json");
        let reserved = reserve_outputs(
            root.path(),
            &temporary,
            &result,
            super::OutputScope::Fixture,
        )?;
        let calls = Arc::new(AtomicUsize::new(0));
        let mut store = FailingStore {
            calls: Arc::clone(&calls),
        };
        let mut transport = FixtureTransport::new()?;
        let failure = execute_and_write(
            &temporary,
            &ExecutionContext::fixture(),
            &ManualClock::fixture()?,
            &mut transport,
            &mut store,
        );
        assert!(failure.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(temporary.is_dir());
        assert!(reserved.result_partial.is_file());
        assert!(!temporary.join(ATTEMPT_FILE_NAME).exists());
        assert!(
            reserve_outputs(
                root.path(),
                &temporary,
                &result,
                super::OutputScope::Fixture,
            )
            .is_err()
        );
        drop(reserved);
        Ok(())
    }

    #[test]
    fn promotion_requires_complete_attempt_and_consumes_its_reservation_once()
    -> Result<(), TaskError> {
        let root = test_root()?;
        let temporary = root.path().join("target/promote-once-attempt");
        let result = root.path().join("target/promote-once.json");
        let mut reserved = reserve_outputs(
            root.path(),
            &temporary,
            &result,
            super::OutputScope::Fixture,
        )?;
        assert!(promote_output(&mut reserved, &ManualClock::fixture()?).is_err());
        assert!(temporary.is_dir());
        assert!(reserved.result_partial.is_file());
        drop(reserved);
        Ok(())
    }
}
