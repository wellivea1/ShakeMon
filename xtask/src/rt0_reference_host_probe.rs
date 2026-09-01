use std::{
    collections::BTreeSet,
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use eew_capture::{CaptureStorage, FilesystemCaptureStorage};
use eew_core::{
    RT0_REFERENCE_CLOCK_PROFILE_SCHEMA, RT0_REFERENCE_HOST_OBSERVATION_SCHEMA,
    RT0_REFERENCE_HOST_PROBE_RESULT_SCHEMA, RT0_REFERENCE_HOST_PROFILE_SCHEMA,
    RT0_REFERENCE_HOST_ROLE_IDS, Rt0ClaimLimits, Rt0ClockMonitorStatus,
    Rt0ReferenceClockObservation, Rt0ReferenceClockProfile, Rt0ReferenceHostObservation,
    Rt0ReferenceHostProbeDisposition, Rt0ReferenceHostProbeFailure, Rt0ReferenceHostProbeResult,
    Rt0ReferenceHostProfile, Rt0ReferenceHostVerdict, Rt0ReferenceRootObservation,
    Rt0ReferenceRootProfile, Rt0ReferenceStorageRoot, assess_rt0_reference_host,
    prepare_rt0_reference_clock_profile, prepare_rt0_reference_host_boundary,
    prepare_rt0_reference_host_observation, prepare_rt0_reference_host_probe_result,
    prepare_rt0_reference_host_profile, verify_rt0_reference_host_probe_result_bytes,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::TaskError;

const PRIVATE_EVIDENCE_SCHEMA: &str = "eew.rt0-windows-private-probe-evidence/1";
const PRIVATE_SNAPSHOT_SCHEMA: &str = "eew.rt0-windows-private-probe-snapshot/1";
const SAFE_SUMMARY_SCHEMA: &str = "eew.rt0-reference-host-probe-summary/1";
const PROBE_SCRIPT: &str = include_str!("rt0_reference_host_probe_windows.ps1");
const MAX_PRIVATE_EVIDENCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SUBPROCESS_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_TEXT_BYTES: usize = 4 * 1024;
const MAX_CLOCK_OUTPUT_LINES: usize = 512;
const MAX_ACL_RULES_PER_ROOT: usize = 256;
#[cfg(windows)]
const POWERSHELL_TIMEOUT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const PROBE_FILE_BYTES: &[u8] = b"eew-rt0-reference-host-probe-v1\n";
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const FILE_ATTRIBUTE_NOT_CONTENT_INDEXED: u32 = 0x0000_2000;
const FILESYSTEM_WRITE_RIGHTS_MASK: i64 = 0x001f_01f6;

const MAXIMUM_FINALIZED_BYTES: u64 = 100_663_296;
const MAXIMUM_STAGING_BYTES: u64 = 33_554_432;
const RESERVED_OPERATOR_BYTES: u64 = 67_108_864;
const WARNING_FREE_BYTES: u64 = 201_326_592;
const STOP_FREE_BYTES: u64 = 100_663_296;
const REQUIRED_AVAILABLE_BYTES: u64 = 201_326_592;

const VALID_OFFSET_MAX_MICROS: u64 = 1_000;
const DEGRADED_OFFSET_MAX_MICROS: u64 = 10_000;
const STOP_OFFSET_MICROS: u64 = 100_000;
const UNCERTAINTY_MAX_MICROS: u64 = 1_000;
const MONITOR_INTERVAL_MILLIS: u64 = 1_000;
const HOLDOVER_MAX_MILLIS: u64 = 10_000;
const MAXIMUM_OBSERVATION_GAP_MILLIS: u64 = 2_000;
const MAXIMUM_CROSS_DOMAIN_DELTA_MICROS: u64 = 1_000_000;

const ROOT_ROLES: [(&str, Rt0ReferenceStorageRoot); 4] = [
    ("raw", Rt0ReferenceStorageRoot::Raw),
    ("ledger", Rt0ReferenceStorageRoot::Ledger),
    ("output", Rt0ReferenceStorageRoot::Output),
    ("retention", Rt0ReferenceStorageRoot::Retention),
];

pub(super) fn run(
    workspace_root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let subcommand = arguments.next().ok_or(TaskError::Usage)?;
    if subcommand == OsStr::new("verifier-identity") {
        return super::rt0_windows_host_verifier::run_identity(workspace_root, arguments);
    }
    if subcommand == OsStr::new("verify") {
        return super::rt0_windows_host_verifier::run_verify(workspace_root, arguments);
    }
    if subcommand != OsStr::new("probe") {
        return Err(TaskError::Usage);
    }
    let arguments = ProbeArguments::parse(arguments)?;
    run_probe(workspace_root, &arguments)
}

fn run_probe(workspace_root: &Path, arguments: &ProbeArguments) -> Result<(), TaskError> {
    if !cfg!(windows) {
        return probe_error("the RT0 reference-host probe supports Windows only");
    }
    arguments.validate(workspace_root)?;
    let lineage = read_source_lineage(workspace_root)?;
    let executable_sha256 = hash_file(
        &env::current_exe().map_err(|_| probe_task_error("probe executable is unavailable"))?,
        128 * 1024 * 1024,
    )?;
    let script_sha256 = sha256_hex(PROBE_SCRIPT.as_bytes());
    let started_utc_unix_nanos = utc_now_nanos()?;
    let monotonic_start = Instant::now();
    let roots = resolve_roots(workspace_root, arguments)?;

    let first = collect_private_snapshot(
        arguments,
        &roots,
        1,
        started_utc_unix_nanos,
        monotonic_start,
    )?;
    let second = collect_private_snapshot(
        arguments,
        &roots,
        2,
        started_utc_unix_nanos,
        monotonic_start,
    )?;
    let ended_utc_unix_nanos = utc_now_nanos()?;

    let private_evidence = PrivateProbeEvidence {
        schema_version: PRIVATE_EVIDENCE_SCHEMA.to_owned(),
        run_id: arguments.run_id.clone(),
        source_commit: lineage.source_commit.clone(),
        source_tree: lineage.source_tree.clone(),
        executable_sha256: executable_sha256.clone(),
        script_sha256: script_sha256.clone(),
        started_utc_unix_nanos,
        ended_utc_unix_nanos,
        snapshots: vec![first, second],
        provider_contacted: false,
    };
    validate_private_evidence(&private_evidence)?;
    let private_bytes = canonical_json(&private_evidence, "private probe evidence")?;
    if private_bytes.len() > MAX_PRIVATE_EVIDENCE_BYTES {
        return probe_error("private probe evidence exceeded its byte bound");
    }
    let private_evidence_sha256 = sha256_hex(&private_bytes);

    let result = build_probe_result(
        arguments,
        lineage,
        executable_sha256,
        script_sha256,
        private_evidence_sha256.clone(),
        u64::try_from(private_bytes.len())
            .map_err(|_| probe_task_error("private evidence length does not fit u64"))?,
        &private_evidence,
    )?;
    let prepared_result = prepare_rt0_reference_host_probe_result(result)
        .map_err(|_| probe_task_error("redacted probe result failed core validation"))?;
    let result_bytes = prepared_result.canonical_bytes();
    let _verified = verify_rt0_reference_host_probe_result_bytes(result_bytes)
        .map_err(|_| probe_task_error("redacted probe result failed strict read-back"))?;

    write_create_new_read_back(
        &arguments.private_output,
        &private_bytes,
        "private evidence",
    )?;
    write_create_new_read_back(
        &arguments.redacted_output,
        result_bytes,
        "redacted probe result",
    )?;

    let summary = SafeProbeSummary {
        schema_version: SAFE_SUMMARY_SCHEMA,
        disposition: prepared_result.record().disposition,
        result_sha256: sha256_hex(result_bytes),
        private_evidence_sha256,
        provider_contacted: false,
        reference_host_qualified: false,
    };
    let summary_bytes = serde_json::to_vec(&summary)
        .map_err(|_| probe_task_error("safe probe summary could not be serialized"))?;
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(&summary_bytes)
        .and_then(|()| stdout.write_all(b"\n"))
        .map_err(|_| probe_task_error("safe probe summary could not be written"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ProbeArguments {
    run_id: String,
    roots: [PathBuf; 4],
    private_output: PathBuf,
    redacted_output: PathBuf,
}

impl ProbeArguments {
    fn parse(mut arguments: impl Iterator<Item = OsString>) -> Result<Self, TaskError> {
        let mut run_id = None;
        let mut roots: [Option<PathBuf>; 4] = [None, None, None, None];
        let mut private_output = None;
        let mut redacted_output = None;
        while let Some(flag) = arguments.next() {
            let value = arguments.next().ok_or(TaskError::Usage)?;
            match flag.to_string_lossy().as_ref() {
                "--run-id" if run_id.is_none() => run_id = Some(value.to_string_lossy().into()),
                "--raw-root" if roots[0].is_none() => roots[0] = Some(PathBuf::from(value)),
                "--ledger-root" if roots[1].is_none() => roots[1] = Some(PathBuf::from(value)),
                "--output-root" if roots[2].is_none() => roots[2] = Some(PathBuf::from(value)),
                "--retention-root" if roots[3].is_none() => roots[3] = Some(PathBuf::from(value)),
                "--private-output" if private_output.is_none() => {
                    private_output = Some(PathBuf::from(value));
                }
                "--redacted-output" if redacted_output.is_none() => {
                    redacted_output = Some(PathBuf::from(value));
                }
                _ => return Err(TaskError::Usage),
            }
        }
        let [raw, ledger, output, retention] = roots;
        Ok(Self {
            run_id: run_id.ok_or(TaskError::Usage)?,
            roots: [
                raw.ok_or(TaskError::Usage)?,
                ledger.ok_or(TaskError::Usage)?,
                output.ok_or(TaskError::Usage)?,
                retention.ok_or(TaskError::Usage)?,
            ],
            private_output: private_output.ok_or(TaskError::Usage)?,
            redacted_output: redacted_output.ok_or(TaskError::Usage)?,
        })
    }

    fn validate(&self, workspace_root: &Path) -> Result<(), TaskError> {
        validate_identifier("run ID", &self.run_id)?;
        let canonical_workspace = fs::canonicalize(workspace_root)
            .map_err(|_| probe_task_error("workspace identity is unavailable"))?;
        validate_output_path(
            &canonical_workspace,
            &self.private_output,
            OutputScope::PrivateOutsideWorkspace,
        )?;
        validate_output_path(
            &canonical_workspace,
            &self.redacted_output,
            OutputScope::InternalRedacted,
        )?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum OutputScope {
    PrivateOutsideWorkspace,
    InternalRedacted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SourceLineage {
    pub(super) source_commit: String,
    pub(super) source_tree: String,
}

#[derive(Serialize)]
struct SafeProbeSummary<'a> {
    schema_version: &'a str,
    disposition: Rt0ReferenceHostProbeDisposition,
    result_sha256: String,
    private_evidence_sha256: String,
    provider_contacted: bool,
    reference_host_qualified: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateProbeEvidence {
    schema_version: String,
    run_id: String,
    source_commit: String,
    source_tree: String,
    executable_sha256: String,
    script_sha256: String,
    started_utc_unix_nanos: i64,
    ended_utc_unix_nanos: i64,
    snapshots: Vec<PrivateProbeSnapshot>,
    provider_contacted: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateProbeSnapshot {
    sequence: u64,
    observed_utc_unix_nanos: i64,
    observed_monotonic_nanos: u64,
    roots: Vec<PrivateProbeFileEvidence>,
    powershell: PowerShellSnapshot,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateProbeFileEvidence {
    role: String,
    canonical_path: String,
    probe_file_path: String,
    probe_file_sha256: String,
    create_new_supported: bool,
    exact_read_back: bool,
    file_sync_supported: bool,
    exact_removal_observed: bool,
    reparse_points_absent: bool,
    repository_markers_absent: bool,
    root_identity_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PowerShellSnapshot {
    schema_version: String,
    os_description: String,
    architecture: String,
    logical_cpu_count: u64,
    ram_bytes: u64,
    runtime_sid: String,
    roots: Vec<PowerShellRootFacts>,
    clock: PowerShellClockFacts,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PowerShellRootFacts {
    role: String,
    path: String,
    probe_file_path: String,
    filesystem: String,
    drive_type: String,
    volume_total_bytes: u64,
    volume_available_bytes: u64,
    allocation_unit_bytes: u64,
    volume_serial: u32,
    volume_flags: u32,
    directory_flush_supported: bool,
    probe_file_link_count: u32,
    attributes: u32,
    acl_sddl: String,
    acl_owner_sid: String,
    acl_inheritance_protected: bool,
    acl_rules: Vec<PowerShellAclRule>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PowerShellAclRule {
    sid: String,
    rights: i64,
    access_control_type: String,
    inherited: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PowerShellClockFacts {
    executable_present: bool,
    exit_code: i32,
    service_present: bool,
    service_status: Option<String>,
    output_lines: Vec<String>,
}

#[derive(Serialize)]
struct PowerShellRootRequest<'a> {
    role: &'a str,
    path: &'a str,
    probe_file_path: &'a str,
}

#[derive(Clone, Debug)]
struct ResolvedRoot {
    role: &'static str,
    canonical_path: PathBuf,
    powershell_path: String,
    storage_identity_sha256: String,
    reparse_points_absent: bool,
    repository_markers_absent: bool,
}

#[derive(Clone, Debug)]
struct PreparedProbeFile {
    role: &'static str,
    canonical_path: String,
    probe_path: PathBuf,
    probe_path_text: String,
    sha256: String,
    create_new_supported: bool,
    exact_read_back: bool,
    file_sync_supported: bool,
}

#[derive(Debug)]
pub(super) struct BoundedProcessOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

fn resolve_roots(
    workspace_root: &Path,
    arguments: &ProbeArguments,
) -> Result<Vec<ResolvedRoot>, TaskError> {
    let canonical_workspace = fs::canonicalize(workspace_root)
        .map_err(|_| probe_task_error("workspace identity is unavailable"))?;
    let workspace_key = path_comparison_key(&canonical_workspace);
    let mut resolved = Vec::with_capacity(ROOT_ROLES.len());
    let mut identities = BTreeSet::new();
    for ((role, _kind), requested) in ROOT_ROLES.iter().zip(&arguments.roots) {
        if !requested.is_absolute() {
            return probe_error("all candidate roots must be absolute");
        }
        let metadata = fs::symlink_metadata(requested)
            .map_err(|_| probe_task_error("a candidate root is unavailable"))?;
        if !metadata.is_dir() {
            return probe_error("every candidate root must be an existing directory");
        }
        let reparse_points_absent = reparse_points_absent(requested)?;
        let repository_markers_absent = repository_markers_absent(requested)?;
        if !repository_markers_absent {
            return probe_error("candidate roots must not be inside a source repository");
        }
        let canonical_path = fs::canonicalize(requested)
            .map_err(|_| probe_task_error("a candidate root identity is unavailable"))?;
        let key = path_comparison_key(&canonical_path);
        if key == workspace_key || key.starts_with(&format!("{workspace_key}\\")) {
            return probe_error("candidate roots must be outside the source workspace");
        }
        let storage = FilesystemCaptureStorage::open_existing(&canonical_path)
            .map_err(|_| probe_task_error("a candidate storage identity is unavailable"))?;
        let identity = storage
            .storage_identity()
            .ok_or_else(|| probe_task_error("a candidate storage identity is absent"))?;
        let identity_sha256 = identity.registration_sha256().to_hex();
        if !identities.insert(identity_sha256.clone()) {
            return probe_error("candidate roots must have distinct identities");
        }
        resolved.push(ResolvedRoot {
            role,
            powershell_path: windows_shell_path(&canonical_path)?,
            canonical_path,
            storage_identity_sha256: identity_sha256,
            reparse_points_absent,
            repository_markers_absent,
        });
    }
    for left in 0..resolved.len() {
        for right in (left + 1)..resolved.len() {
            let left_key = path_comparison_key(&resolved[left].canonical_path);
            let right_key = path_comparison_key(&resolved[right].canonical_path);
            if left_key.starts_with(&format!("{right_key}\\"))
                || right_key.starts_with(&format!("{left_key}\\"))
            {
                return probe_error("candidate roots must not contain one another");
            }
        }
    }
    let private_parent = arguments
        .private_output
        .parent()
        .ok_or_else(|| probe_task_error("private evidence parent is absent"))?;
    let private_parent = fs::canonicalize(private_parent)
        .map_err(|_| probe_task_error("private evidence parent is unavailable"))?;
    if resolved
        .iter()
        .any(|root| paths_overlap(&root.canonical_path, &private_parent))
    {
        return probe_error("private evidence and candidate roots must not contain one another");
    }
    Ok(resolved)
}

pub(super) fn validate_output_path(
    canonical_workspace: &Path,
    output: &Path,
    scope: OutputScope,
) -> Result<(), TaskError> {
    if !output.is_absolute() || output.extension() != Some(OsStr::new("json")) || output.exists() {
        return probe_error("probe output must be a new absolute JSON file");
    }
    let parent = output
        .parent()
        .ok_or_else(|| probe_task_error("probe output parent is absent"))?;
    let canonical_parent = fs::canonicalize(parent)
        .map_err(|_| probe_task_error("probe output parent is unavailable"))?;
    let workspace_key = path_comparison_key(canonical_workspace);
    let parent_key = path_comparison_key(&canonical_parent);
    let inside_workspace =
        parent_key == workspace_key || parent_key.starts_with(&format!("{workspace_key}\\"));
    match scope {
        OutputScope::PrivateOutsideWorkspace => {
            if inside_workspace || !repository_markers_absent(&canonical_parent)? {
                return probe_error(
                    "private evidence output must remain outside every source repository",
                );
            }
            Ok(())
        }
        OutputScope::InternalRedacted => {
            let expected = canonical_workspace.join("internal/evidence/reports");
            let expected = fs::canonicalize(expected)
                .map_err(|_| probe_task_error("internal evidence directory is unavailable"))?;
            if path_comparison_key(&expected) != parent_key {
                return probe_error(
                    "redacted output must be a new file in internal/evidence/reports",
                );
            }
            Ok(())
        }
    }
}

fn collect_private_snapshot(
    arguments: &ProbeArguments,
    roots: &[ResolvedRoot],
    sequence: u64,
    started_utc_unix_nanos: i64,
    monotonic_start: Instant,
) -> Result<PrivateProbeSnapshot, TaskError> {
    let prepared = prepare_probe_files(arguments, roots, sequence)?;
    let requests: Vec<PowerShellRootRequest<'_>> = prepared
        .iter()
        .map(|value| PowerShellRootRequest {
            role: value.role,
            path: &value.canonical_path,
            probe_file_path: &value.probe_path_text,
        })
        .collect();
    let request_bytes = serde_json::to_vec(&requests)
        .map_err(|_| probe_task_error("PowerShell probe request could not be serialized"))?;
    let request_json = String::from_utf8(request_bytes)
        .map_err(|_| probe_task_error("PowerShell probe request was not UTF-8"))?;

    let powershell_result = run_windows_powershell(&request_json);
    let removal_results = remove_probe_files(&prepared);
    let powershell = powershell_result?;
    validate_powershell_snapshot(&powershell, roots, &prepared)?;
    let mut private_roots = Vec::with_capacity(prepared.len());
    for ((file, removed), resolved) in prepared.iter().zip(removal_results).zip(roots) {
        private_roots.push(PrivateProbeFileEvidence {
            role: file.role.to_owned(),
            canonical_path: file.canonical_path.clone(),
            probe_file_path: file.probe_path_text.clone(),
            probe_file_sha256: file.sha256.clone(),
            create_new_supported: file.create_new_supported,
            exact_read_back: file.exact_read_back,
            file_sync_supported: file.file_sync_supported,
            exact_removal_observed: removed,
            reparse_points_absent: resolved.reparse_points_absent,
            repository_markers_absent: resolved.repository_markers_absent,
            root_identity_sha256: resolved.storage_identity_sha256.clone(),
        });
    }
    let observed_utc_unix_nanos = utc_now_nanos()?;
    if observed_utc_unix_nanos < started_utc_unix_nanos {
        return probe_error("probe UTC regressed before an observation was recorded");
    }
    let observed_monotonic_nanos = u64::try_from(monotonic_start.elapsed().as_nanos())
        .map_err(|_| probe_task_error("probe monotonic duration exceeded u64"))?
        .max(sequence);
    Ok(PrivateProbeSnapshot {
        sequence,
        observed_utc_unix_nanos,
        observed_monotonic_nanos,
        roots: private_roots,
        powershell,
    })
}

fn prepare_probe_files(
    arguments: &ProbeArguments,
    roots: &[ResolvedRoot],
    sequence: u64,
) -> Result<Vec<PreparedProbeFile>, TaskError> {
    let name_hash = sha256_hex(format!("{}:{sequence}", arguments.run_id).as_bytes());
    let file_name = format!(".eew-rt0-reference-host-probe-{}.tmp", &name_hash[..16]);
    let mut prepared = Vec::with_capacity(roots.len());
    let mut created_paths = Vec::with_capacity(roots.len());
    for root in roots {
        let probe_path = root.canonical_path.join(&file_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe_path)
        {
            Ok(file) => file,
            Err(_) => {
                cleanup_probe_paths(&created_paths);
                return probe_error("candidate-root create-new probe failed");
            }
        };
        created_paths.push(probe_path.clone());
        let write_result = file
            .write_all(PROBE_FILE_BYTES)
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all());
        if write_result.is_err() {
            drop(file);
            cleanup_probe_paths(&created_paths);
            return probe_error("candidate-root write or file-sync probe failed");
        }
        drop(file);
        let observed = match fs::read(&probe_path) {
            Ok(observed) => observed,
            Err(_) => {
                cleanup_probe_paths(&created_paths);
                return probe_error("candidate-root read-back probe failed");
            }
        };
        let exact_read_back = observed == PROBE_FILE_BYTES;
        if !exact_read_back {
            cleanup_probe_paths(&created_paths);
            return probe_error("candidate-root read-back differed from written bytes");
        }
        let no_clobber = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe_path)
        {
            Ok(unexpected) => {
                drop(unexpected);
                false
            }
            Err(error) => error.kind() == std::io::ErrorKind::AlreadyExists,
        };
        if !no_clobber {
            cleanup_probe_paths(&created_paths);
            return probe_error("candidate-root create-new did not fail closed");
        }
        let probe_path_text = match windows_shell_path(&probe_path) {
            Ok(path) => path,
            Err(error) => {
                cleanup_probe_paths(&created_paths);
                return Err(error);
            }
        };
        prepared.push(PreparedProbeFile {
            role: root.role,
            canonical_path: root.powershell_path.clone(),
            probe_path_text,
            probe_path,
            sha256: sha256_hex(PROBE_FILE_BYTES),
            create_new_supported: no_clobber,
            exact_read_back,
            file_sync_supported: true,
        });
    }
    Ok(prepared)
}

fn cleanup_probe_paths(paths: &[PathBuf]) {
    for path in paths.iter().rev() {
        let _remove_result = fs::remove_file(path);
    }
}

fn remove_probe_files(prepared: &[PreparedProbeFile]) -> Vec<bool> {
    prepared
        .iter()
        .map(|value| {
            fs::remove_file(&value.probe_path).is_ok()
                && !value.probe_path.try_exists().unwrap_or(true)
        })
        .collect()
}

fn run_windows_powershell(request_json: &str) -> Result<PowerShellSnapshot, TaskError> {
    #[cfg(not(windows))]
    {
        let _request_json = request_json;
        probe_error("the Windows PowerShell probe is unavailable on this platform")
    }
    #[cfg(windows)]
    {
        let system_root = env::var_os("SystemRoot")
            .ok_or_else(|| probe_task_error("Windows system root is unavailable"))?;
        let executable =
            PathBuf::from(system_root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let mut command = Command::new(executable);
        command
            .arg("-NoLogo")
            .arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-Command")
            .arg(PROBE_SCRIPT)
            .env("EEW_RT0_PROBE_ROOTS_JSON", request_json);
        let output = run_bounded_process(command, POWERSHELL_TIMEOUT)?;
        if !output.status.success() {
            return Err(TaskError::ReferenceHostProbe(format!(
                "the bounded Windows fact collector failed with code {} and stderr SHA-256 {}",
                output.status.code().unwrap_or(-1),
                sha256_hex(&output.stderr)
            )));
        }
        let snapshot: PowerShellSnapshot = serde_json::from_slice(&output.stdout)
            .map_err(|_| probe_task_error("Windows fact collector returned invalid JSON"))?;
        Ok(snapshot)
    }
}

pub(super) fn run_bounded_process(
    mut command: Command,
    timeout: Duration,
) -> Result<BoundedProcessOutput, TaskError> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|_| probe_task_error("the bounded platform collector could not start"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| probe_task_error("platform collector stdout is unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| probe_task_error("platform collector stderr is unavailable"))?;
    let stdout_reader = thread::spawn(move || read_bounded(stdout, MAX_SUBPROCESS_OUTPUT_BYTES));
    let stderr_reader = thread::spawn(move || read_bounded(stderr, MAX_SUBPROCESS_OUTPUT_BYTES));
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| probe_task_error("platform collector deadline overflowed"))?;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|_| probe_task_error("platform collector status is unavailable"))?
        {
            break status;
        }
        if Instant::now() >= deadline {
            let _kill_result = child.kill();
            let _wait_result = child.wait();
            let _stdout_result = stdout_reader.join();
            let _stderr_result = stderr_reader.join();
            return probe_error("the bounded platform collector exceeded its deadline");
        }
        thread::sleep(POLL_INTERVAL);
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| probe_task_error("platform collector stdout reader failed"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| probe_task_error("platform collector stderr reader failed"))??;
    Ok(BoundedProcessOutput {
        status,
        stdout,
        stderr,
    })
}

fn read_bounded(mut reader: impl Read, maximum: usize) -> Result<Vec<u8>, TaskError> {
    let limit = u64::try_from(maximum)
        .map_err(|_| probe_task_error("platform output bound does not fit u64"))?
        .checked_add(1)
        .ok_or_else(|| probe_task_error("platform output bound overflowed"))?;
    let mut bytes = Vec::with_capacity(maximum.min(64 * 1024));
    reader
        .by_ref()
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(|_| probe_task_error("platform collector output could not be read"))?;
    if bytes.len() > maximum {
        return probe_error("platform collector output exceeded its byte bound");
    }
    Ok(bytes)
}

fn validate_powershell_snapshot(
    snapshot: &PowerShellSnapshot,
    roots: &[ResolvedRoot],
    probe_files: &[PreparedProbeFile],
) -> Result<(), TaskError> {
    if snapshot.schema_version != PRIVATE_SNAPSHOT_SCHEMA
        || snapshot.logical_cpu_count == 0
        || snapshot.ram_bytes == 0
        || snapshot.roots.len() != ROOT_ROLES.len()
    {
        return probe_error("Windows fact collector returned an invalid snapshot shape");
    }
    validate_private_text("operating system", &snapshot.os_description)?;
    validate_private_text("architecture", &snapshot.architecture)?;
    validate_private_text("runtime identity", &snapshot.runtime_sid)?;
    if snapshot.clock.output_lines.len() > MAX_CLOCK_OUTPUT_LINES {
        return probe_error("clock evidence exceeded its line bound");
    }
    if snapshot
        .clock
        .output_lines
        .iter()
        .any(|line| line.len() > MAX_TEXT_BYTES)
    {
        return probe_error("a clock evidence line exceeded its byte bound");
    }
    if let Some(status) = &snapshot.clock.service_status {
        validate_private_text("clock service status", status)?;
    }

    for (((observed, expected), probe_file), (role, _kind)) in snapshot
        .roots
        .iter()
        .zip(roots)
        .zip(probe_files)
        .zip(ROOT_ROLES)
    {
        if observed.role != role
            || observed.role != expected.role
            || path_comparison_key(Path::new(&observed.path))
                != path_comparison_key(Path::new(&expected.powershell_path))
            || path_comparison_key(Path::new(&observed.probe_file_path))
                != path_comparison_key(Path::new(&probe_file.probe_path_text))
            || observed.volume_total_bytes == 0
            || observed.volume_available_bytes > observed.volume_total_bytes
            || observed.allocation_unit_bytes == 0
            || !observed.allocation_unit_bytes.is_power_of_two()
            || observed.probe_file_link_count == 0
            || observed.acl_rules.len() > MAX_ACL_RULES_PER_ROOT
        {
            return probe_error("Windows fact collector returned inconsistent root facts");
        }
        for text in [
            &observed.filesystem,
            &observed.drive_type,
            &observed.acl_sddl,
            &observed.acl_owner_sid,
        ] {
            validate_private_text("root fact", text)?;
        }
        for rule in &observed.acl_rules {
            validate_private_text("ACL principal", &rule.sid)?;
            validate_private_text("ACL control type", &rule.access_control_type)?;
        }
    }
    Ok(())
}

fn validate_private_evidence(evidence: &PrivateProbeEvidence) -> Result<(), TaskError> {
    if evidence.schema_version != PRIVATE_EVIDENCE_SCHEMA
        || evidence.provider_contacted
        || evidence.snapshots.len() != 2
        || evidence.started_utc_unix_nanos <= 0
        || evidence.ended_utc_unix_nanos < evidence.started_utc_unix_nanos
        || evidence.snapshots[0].sequence != 1
        || evidence.snapshots[1].sequence != 2
    {
        return probe_error("private probe evidence failed its invariant check");
    }
    validate_hex(&evidence.executable_sha256, 64)?;
    validate_hex(&evidence.script_sha256, 64)?;
    validate_hex(&evidence.source_commit, 40)?;
    validate_hex(&evidence.source_tree, 40)?;
    for observation in &evidence.snapshots {
        if observation.roots.len() != ROOT_ROLES.len()
            || observation.observed_utc_unix_nanos < evidence.started_utc_unix_nanos
            || observation.observed_utc_unix_nanos > evidence.ended_utc_unix_nanos
            || observation.observed_monotonic_nanos == 0
        {
            return probe_error("a private probe snapshot failed its invariant check");
        }
    }
    Ok(())
}

fn build_probe_result(
    arguments: &ProbeArguments,
    lineage: SourceLineage,
    executable_sha256: String,
    script_sha256: String,
    private_evidence_sha256: String,
    private_evidence_bytes: u64,
    private_evidence: &PrivateProbeEvidence,
) -> Result<Rt0ReferenceHostProbeResult, TaskError> {
    let first = &private_evidence.snapshots[0];
    let claims = Rt0ClaimLimits::conservative();
    let host_profile = host_profile_from_snapshot(arguments, first, &executable_sha256, claims)?;
    let validated_host = prepare_rt0_reference_host_profile(host_profile.clone())
        .map_err(|_| probe_task_error("redacted host profile failed core validation"))?;
    let clock_profile = Rt0ReferenceClockProfile {
        schema_version: RT0_REFERENCE_CLOCK_PROFILE_SCHEMA.to_owned(),
        profile_id: format!("{}-clock", arguments.run_id),
        frozen_utc_unix_nanos: private_evidence.started_utc_unix_nanos,
        probe_implementation_sha256: executable_sha256.clone(),
        utc_source: "windows-system-time".to_owned(),
        monotonic_source: "rust-std-instant".to_owned(),
        monitor_backend: "windows-w32tm-unqualified-v1".to_owned(),
        valid_offset_max_micros: VALID_OFFSET_MAX_MICROS,
        degraded_offset_max_micros: DEGRADED_OFFSET_MAX_MICROS,
        stop_offset_micros: STOP_OFFSET_MICROS,
        uncertainty_max_micros: UNCERTAINTY_MAX_MICROS,
        monitor_interval_millis: MONITOR_INTERVAL_MILLIS,
        holdover_max_millis: HOLDOVER_MAX_MILLIS,
        maximum_observation_gap_millis: MAXIMUM_OBSERVATION_GAP_MILLIS,
        maximum_cross_domain_delta_micros: MAXIMUM_CROSS_DOMAIN_DELTA_MICROS,
        stop_on_monitor_loss: true,
        stop_on_sleep_resume: true,
        claims,
    };
    let validated_clock = prepare_rt0_reference_clock_profile(clock_profile.clone())
        .map_err(|_| probe_task_error("redacted clock profile failed core validation"))?;

    let mut observations = Vec::with_capacity(private_evidence.snapshots.len());
    let mut validated_observations = Vec::with_capacity(private_evidence.snapshots.len());
    for snapshot in &private_evidence.snapshots {
        let observation = observation_from_snapshot(
            arguments,
            snapshot,
            &executable_sha256,
            validated_host.canonical_sha256().to_hex(),
            validated_clock.canonical_sha256().to_hex(),
            claims,
        )?;
        let validated = prepare_rt0_reference_host_observation(
            observation.clone(),
            &validated_host,
            &validated_clock,
        )
        .map_err(|_| probe_task_error("redacted host observation failed core validation"))?;
        observations.push(observation);
        validated_observations.push(validated);
    }
    let assessment =
        assess_rt0_reference_host(&validated_host, &validated_clock, &validated_observations)
            .map_err(|_| probe_task_error("reference-host assessment could not be derived"))?;
    let boundary_prepared = prepare_rt0_reference_host_boundary(
        validated_host.clone(),
        validated_clock.clone(),
        validated_observations.clone(),
    )
    .is_ok();
    let disposition = match assessment.verdict {
        Rt0ReferenceHostVerdict::Ready => Rt0ReferenceHostProbeDisposition::CompleteReady,
        Rt0ReferenceHostVerdict::NoGo => Rt0ReferenceHostProbeDisposition::CompleteNoGo,
    };
    if boundary_prepared != (assessment.verdict == Rt0ReferenceHostVerdict::Ready) {
        return probe_error("ready-token construction disagreed with the assessment");
    }

    Ok(Rt0ReferenceHostProbeResult {
        schema_version: RT0_REFERENCE_HOST_PROBE_RESULT_SCHEMA.to_owned(),
        run_id: arguments.run_id.clone(),
        source_commit: lineage.source_commit,
        source_tree: lineage.source_tree,
        executable_sha256,
        script_sha256,
        started_utc_unix_nanos: private_evidence.started_utc_unix_nanos,
        ended_utc_unix_nanos: private_evidence.ended_utc_unix_nanos,
        private_evidence_sha256,
        private_evidence_bytes,
        private_evidence_retained_outside_repository: true,
        host_profile_sha256: validated_host.canonical_sha256().to_hex(),
        clock_profile_sha256: validated_clock.canonical_sha256().to_hex(),
        observation_sha256: validated_observations
            .iter()
            .map(|value| value.canonical_sha256().to_hex())
            .collect(),
        host_profile,
        clock_profile,
        observations,
        assessment,
        disposition,
        reference_host_boundary_prepared: boundary_prepared,
        provider_contacted: false,
        actual_reference_host_qualified: false,
        claims,
    })
}

fn host_profile_from_snapshot(
    arguments: &ProbeArguments,
    snapshot: &PrivateProbeSnapshot,
    executable_sha256: &str,
    claims: Rt0ClaimLimits,
) -> Result<Rt0ReferenceHostProfile, TaskError> {
    let powershell = &snapshot.powershell;
    let filesystem = one_exact_text(
        powershell.roots.iter().map(|root| root.filesystem.as_str()),
        "candidate roots do not share one filesystem",
    )?;
    let allocation_unit_bytes = one_exact_u64(
        powershell
            .roots
            .iter()
            .map(|root| root.allocation_unit_bytes),
        "candidate roots do not share one allocation unit",
    )?;
    let volume_total_bytes = powershell
        .roots
        .iter()
        .map(|root| root.volume_total_bytes)
        .min()
        .ok_or_else(|| probe_task_error("candidate volume facts are absent"))?;
    let mount_options_sha256 = hash_mount_facts(&powershell.roots)?;
    let storage_device_identity_sha256 = hash_device_facts(&powershell.roots)?;
    let roots = root_profiles(snapshot)?;
    let all_files = &snapshot.roots;
    Ok(Rt0ReferenceHostProfile {
        schema_version: RT0_REFERENCE_HOST_PROFILE_SCHEMA.to_owned(),
        profile_id: format!("{}-host", arguments.run_id),
        frozen_utc_unix_nanos: snapshot.observed_utc_unix_nanos,
        probe_implementation_sha256: executable_sha256.to_owned(),
        operating_system: normalize_os(&powershell.os_description),
        architecture: env::consts::ARCH.to_owned(),
        filesystem,
        mount_options_sha256,
        storage_device_identity_sha256,
        runtime_role_id: RT0_REFERENCE_HOST_ROLE_IDS[0].to_owned(),
        runtime_identity_sha256: sha256_hex(powershell.runtime_sid.as_bytes()),
        logical_cpu_count: powershell.logical_cpu_count,
        ram_bytes: powershell.ram_bytes,
        volume_total_bytes,
        allocation_unit_bytes,
        roots,
        authorized_reader_role_ids: RT0_REFERENCE_HOST_ROLE_IDS
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
        maximum_finalized_bytes: MAXIMUM_FINALIZED_BYTES,
        maximum_staging_bytes: MAXIMUM_STAGING_BYTES,
        reserved_operator_bytes: RESERVED_OPERATOR_BYTES,
        warning_free_bytes: WARNING_FREE_BYTES,
        stop_free_bytes: STOP_FREE_BYTES,
        required_available_bytes: REQUIRED_AVAILABLE_BYTES,
        local_fixed_storage: powershell
            .roots
            .iter()
            .all(|root| root.drive_type.eq_ignore_ascii_case("fixed")),
        root_paths_are_non_repository: all_files.iter().all(|root| root.repository_markers_absent),
        root_paths_are_non_sync: false,
        root_paths_are_pairwise_distinct: true,
        reparse_points_absent: all_files.iter().all(|root| root.reparse_points_absent),
        directory_sync_supported: powershell
            .roots
            .iter()
            .all(|root| root.directory_flush_supported),
        hard_link_count_supported: powershell
            .roots
            .iter()
            .all(|root| root.probe_file_link_count == 1),
        no_clobber_supported: all_files.iter().all(|root| root.create_new_supported),
        backup_disabled: false,
        indexing_disabled: powershell
            .roots
            .iter()
            .all(|root| root.attributes & FILE_ATTRIBUTE_NOT_CONTENT_INDEXED != 0),
        claims,
    })
}

fn observation_from_snapshot(
    arguments: &ProbeArguments,
    snapshot: &PrivateProbeSnapshot,
    executable_sha256: &str,
    host_profile_sha256: String,
    clock_profile_sha256: String,
    claims: Rt0ClaimLimits,
) -> Result<Rt0ReferenceHostObservation, TaskError> {
    let powershell = &snapshot.powershell;
    let filesystem = one_exact_text(
        powershell.roots.iter().map(|root| root.filesystem.as_str()),
        "candidate roots do not share one filesystem",
    )?;
    let allocation_unit_bytes = one_exact_u64(
        powershell
            .roots
            .iter()
            .map(|root| root.allocation_unit_bytes),
        "candidate roots do not share one allocation unit",
    )?;
    let volume_total_bytes = powershell
        .roots
        .iter()
        .map(|root| root.volume_total_bytes)
        .min()
        .ok_or_else(|| probe_task_error("candidate volume facts are absent"))?;
    let available_bytes = powershell
        .roots
        .iter()
        .map(|root| root.volume_available_bytes)
        .min()
        .ok_or_else(|| probe_task_error("candidate capacity facts are absent"))?;
    let snapshot_bytes = canonical_json(snapshot, "private point observation")?;
    Ok(Rt0ReferenceHostObservation {
        schema_version: RT0_REFERENCE_HOST_OBSERVATION_SCHEMA.to_owned(),
        observation_id: format!("{}-observation-{}", arguments.run_id, snapshot.sequence),
        host_profile_sha256,
        clock_profile_sha256,
        probe_implementation_sha256: executable_sha256.to_owned(),
        probe_evidence_sha256: sha256_hex(&snapshot_bytes),
        sequence: snapshot.sequence,
        observed_utc_unix_nanos: snapshot.observed_utc_unix_nanos,
        observed_monotonic_nanos: snapshot.observed_monotonic_nanos,
        operating_system: normalize_os(&powershell.os_description),
        architecture: env::consts::ARCH.to_owned(),
        filesystem,
        mount_options_sha256: hash_mount_facts(&powershell.roots)?,
        storage_device_identity_sha256: hash_device_facts(&powershell.roots)?,
        runtime_identity_sha256: sha256_hex(powershell.runtime_sid.as_bytes()),
        logical_cpu_count: powershell.logical_cpu_count,
        ram_bytes: powershell.ram_bytes,
        volume_total_bytes,
        allocation_unit_bytes,
        available_bytes,
        roots: root_observations(snapshot)?,
        local_fixed_storage: powershell
            .roots
            .iter()
            .all(|root| root.drive_type.eq_ignore_ascii_case("fixed")),
        root_paths_are_non_repository: snapshot
            .roots
            .iter()
            .all(|root| root.repository_markers_absent),
        root_paths_are_non_sync: false,
        root_paths_are_pairwise_distinct: true,
        reparse_points_absent: snapshot.roots.iter().all(|root| root.reparse_points_absent),
        directory_sync_supported: powershell
            .roots
            .iter()
            .all(|root| root.directory_flush_supported),
        hard_link_count_supported: powershell
            .roots
            .iter()
            .all(|root| root.probe_file_link_count == 1),
        no_clobber_supported: snapshot.roots.iter().all(|root| root.create_new_supported),
        backup_disabled: false,
        indexing_disabled: powershell
            .roots
            .iter()
            .all(|root| root.attributes & FILE_ATTRIBUTE_NOT_CONTENT_INDEXED != 0),
        filesystem_quiescent: snapshot
            .roots
            .iter()
            .all(|root| root.exact_read_back && root.exact_removal_observed),
        probe_failure: Some(Rt0ReferenceHostProbeFailure::ClockFactsUnavailable),
        clock: Rt0ReferenceClockObservation {
            status: Rt0ClockMonitorStatus::Unavailable,
            utc_source: "windows-system-time".to_owned(),
            monotonic_source: "rust-std-instant".to_owned(),
            offset_micros: None,
            uncertainty_micros: None,
            last_success_age_millis: None,
            sleep_resume_generation: 0,
            sleep_resume_observed: false,
        },
        claims,
    })
}

fn root_profiles(
    snapshot: &PrivateProbeSnapshot,
) -> Result<Vec<Rt0ReferenceRootProfile>, TaskError> {
    snapshot
        .powershell
        .roots
        .iter()
        .zip(&snapshot.roots)
        .zip(ROOT_ROLES)
        .map(|((facts, private), (role, kind))| {
            if facts.role != role || private.role != role {
                return probe_error("root facts are not in canonical role order");
            }
            let (unexpected_read, unexpected_write) = unexpected_acl_counts(&facts.acl_rules)?;
            Ok(Rt0ReferenceRootProfile {
                root: kind,
                root_identity_sha256: private.root_identity_sha256.clone(),
                acl_descriptor_sha256: sha256_hex(facts.acl_sddl.as_bytes()),
                acl_owner_identity_sha256: sha256_hex(facts.acl_owner_sid.as_bytes()),
                inheritance_protected: facts.acl_inheritance_protected,
                least_privilege_verified: false,
                required_access_verified: private.create_new_supported
                    && private.exact_read_back
                    && private.file_sync_supported
                    && private.exact_removal_observed,
                authorized_readers_verified: false,
                unexpected_read_principal_count: unexpected_read,
                unexpected_write_principal_count: unexpected_write,
            })
        })
        .collect()
}

fn root_observations(
    snapshot: &PrivateProbeSnapshot,
) -> Result<Vec<Rt0ReferenceRootObservation>, TaskError> {
    snapshot
        .powershell
        .roots
        .iter()
        .zip(&snapshot.roots)
        .zip(ROOT_ROLES)
        .map(|((facts, private), (role, kind))| {
            if facts.role != role || private.role != role {
                return probe_error("root facts are not in canonical role order");
            }
            let (unexpected_read, unexpected_write) = unexpected_acl_counts(&facts.acl_rules)?;
            Ok(Rt0ReferenceRootObservation {
                root: kind,
                root_identity_sha256: private.root_identity_sha256.clone(),
                acl_descriptor_sha256: sha256_hex(facts.acl_sddl.as_bytes()),
                acl_owner_identity_sha256: sha256_hex(facts.acl_owner_sid.as_bytes()),
                inheritance_protected: facts.acl_inheritance_protected,
                least_privilege_verified: false,
                required_access_verified: private.create_new_supported
                    && private.exact_read_back
                    && private.file_sync_supported
                    && private.exact_removal_observed,
                authorized_readers_verified: false,
                unexpected_read_principal_count: unexpected_read,
                unexpected_write_principal_count: unexpected_write,
            })
        })
        .collect()
}

fn unexpected_acl_counts(rules: &[PowerShellAclRule]) -> Result<(u64, u64), TaskError> {
    let mut readers = BTreeSet::new();
    let mut writers = BTreeSet::new();
    for rule in rules {
        if !rule.access_control_type.eq_ignore_ascii_case("allow") {
            continue;
        }
        let principal = sha256_hex(rule.sid.as_bytes());
        readers.insert(principal.clone());
        if rule.rights & FILESYSTEM_WRITE_RIGHTS_MASK != 0 {
            writers.insert(principal);
        }
    }
    Ok((
        u64::try_from(readers.len())
            .map_err(|_| probe_task_error("ACL reader count does not fit u64"))?,
        u64::try_from(writers.len())
            .map_err(|_| probe_task_error("ACL writer count does not fit u64"))?,
    ))
}

#[derive(Serialize)]
struct MountFact<'a> {
    role: &'a str,
    filesystem: &'a str,
    drive_type: &'a str,
    allocation_unit_bytes: u64,
    volume_flags: u32,
}

fn hash_mount_facts(roots: &[PowerShellRootFacts]) -> Result<String, TaskError> {
    let facts: Vec<MountFact<'_>> = roots
        .iter()
        .map(|root| MountFact {
            role: &root.role,
            filesystem: &root.filesystem,
            drive_type: &root.drive_type,
            allocation_unit_bytes: root.allocation_unit_bytes,
            volume_flags: root.volume_flags,
        })
        .collect();
    Ok(sha256_hex(&canonical_json(&facts, "mount facts")?))
}

#[derive(Serialize)]
struct DeviceFact<'a> {
    role: &'a str,
    filesystem: &'a str,
    volume_serial: u32,
    volume_total_bytes: u64,
}

fn hash_device_facts(roots: &[PowerShellRootFacts]) -> Result<String, TaskError> {
    let facts: Vec<DeviceFact<'_>> = roots
        .iter()
        .map(|root| DeviceFact {
            role: &root.role,
            filesystem: &root.filesystem,
            volume_serial: root.volume_serial,
            volume_total_bytes: root.volume_total_bytes,
        })
        .collect();
    Ok(sha256_hex(&canonical_json(&facts, "storage-device facts")?))
}

pub(super) fn read_source_lineage(workspace_root: &Path) -> Result<SourceLineage, TaskError> {
    let status = git_stdout(
        workspace_root,
        ["status", "--porcelain=v1", "--untracked-files=all"],
    )?;
    if !status.is_empty() {
        return probe_error("the source worktree must be exactly clean before a host probe");
    }
    let source_commit = git_stdout(workspace_root, ["rev-parse", "HEAD"])?;
    let source_tree = git_stdout(workspace_root, ["show", "-s", "--format=%T", "HEAD"])?;
    validate_hex(&source_commit, 40)?;
    validate_hex(&source_tree, 40)?;
    Ok(SourceLineage {
        source_commit,
        source_tree,
    })
}

fn git_stdout<const N: usize>(
    workspace_root: &Path,
    arguments: [&str; N],
) -> Result<String, TaskError> {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(workspace_root)
        .output()
        .map_err(|_| probe_task_error("source-lineage command could not start"))?;
    if !output.status.success() || output.stdout.len() > 64 * 1024 {
        return probe_error("source-lineage command failed or exceeded its bound");
    }
    let value = String::from_utf8(output.stdout)
        .map_err(|_| probe_task_error("source-lineage output was not UTF-8"))?;
    Ok(value.trim().to_owned())
}

pub(super) fn write_create_new_read_back(
    path: &Path,
    bytes: &[u8],
    artifact: &'static str,
) -> Result<(), TaskError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| probe_task_error("probe evidence create-new write failed"))?;
    file.write_all(bytes)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_all())
        .map_err(|_| probe_task_error("probe evidence durable write failed"))?;
    drop(file);
    let observed =
        fs::read(path).map_err(|_| probe_task_error("probe evidence read-back failed"))?;
    if observed != bytes {
        return probe_error(match artifact {
            "private evidence" => "private evidence read-back differed from written bytes",
            _ => "redacted result read-back differed from written bytes",
        });
    }
    Ok(())
}

pub(super) fn hash_file(path: &Path, maximum_bytes: u64) -> Result<String, TaskError> {
    let metadata = fs::metadata(path)
        .map_err(|_| probe_task_error("probe implementation metadata is unavailable"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > maximum_bytes {
        return probe_error("probe implementation file is empty, nonregular, or overbound");
    }
    let mut file = File::open(path)
        .map_err(|_| probe_task_error("probe implementation file could not be opened"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| probe_task_error("probe implementation file could not be read"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(super) fn canonical_json<T: Serialize>(
    value: &T,
    artifact: &'static str,
) -> Result<Vec<u8>, TaskError> {
    serde_json::to_vec(value).map_err(|_| {
        probe_task_error(match artifact {
            "private probe evidence" => "private probe evidence could not be serialized",
            "redacted probe result" => "redacted probe result could not be serialized",
            _ => "probe sub-artifact could not be serialized",
        })
    })
}

pub(super) fn utc_now_nanos() -> Result<i64, TaskError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| probe_task_error("system UTC precedes the Unix epoch"))?;
    i64::try_from(duration.as_nanos())
        .map_err(|_| probe_task_error("system UTC nanoseconds exceed i64"))
}

fn normalize_os(value: &str) -> String {
    value.trim().replace(['\r', '\n', '\t'], " ")
}

fn one_exact_text<'a>(
    values: impl Iterator<Item = &'a str>,
    error: &'static str,
) -> Result<String, TaskError> {
    let mut values = values;
    let first = values
        .next()
        .ok_or_else(|| probe_task_error("candidate root facts are absent"))?;
    if values.any(|value| value != first) {
        return probe_error(error);
    }
    Ok(first.to_owned())
}

fn one_exact_u64(values: impl Iterator<Item = u64>, error: &'static str) -> Result<u64, TaskError> {
    let mut values = values;
    let first = values
        .next()
        .ok_or_else(|| probe_task_error("candidate root facts are absent"))?;
    if values.any(|value| value != first) {
        return probe_error(error);
    }
    Ok(first)
}

fn validate_identifier(field: &'static str, value: &str) -> Result<(), TaskError> {
    if !(3..=96).contains(&value.len())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        || value.starts_with('-')
        || value.ends_with('-')
    {
        return probe_error(match field {
            "run ID" => "run ID must be bounded lowercase ASCII with hyphen separators",
            _ => "probe identifier is invalid",
        });
    }
    Ok(())
}

fn validate_private_text(_field: &'static str, value: &str) -> Result<(), TaskError> {
    if value.is_empty() || value.len() > MAX_TEXT_BYTES || value.chars().any(char::is_control) {
        return probe_error("a private platform fact was empty, overbound, or unsafe text");
    }
    Ok(())
}

pub(super) fn validate_hex(value: &str, length: usize) -> Result<(), TaskError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return probe_error("a probe hash or source identity is not canonical lowercase hex");
    }
    Ok(())
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) fn path_comparison_key(path: &Path) -> String {
    path.as_os_str()
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

pub(super) fn paths_overlap(left: &Path, right: &Path) -> bool {
    let left = path_comparison_key(left);
    let right = path_comparison_key(right);
    left == right
        || left.starts_with(&format!("{right}\\"))
        || right.starts_with(&format!("{left}\\"))
}

pub(super) fn repository_markers_absent(path: &Path) -> Result<bool, TaskError> {
    for ancestor in path.ancestors() {
        if optional_metadata(&ancestor.join(".git"))?.is_some() {
            return Ok(false);
        }
        let bare_head =
            optional_metadata(&ancestor.join("HEAD"))?.is_some_and(|metadata| metadata.is_file());
        let bare_objects =
            optional_metadata(&ancestor.join("objects"))?.is_some_and(|metadata| metadata.is_dir());
        let bare_refs =
            optional_metadata(&ancestor.join("refs"))?.is_some_and(|metadata| metadata.is_dir());
        if bare_head && bare_objects && bare_refs {
            return Ok(false);
        }
    }
    Ok(true)
}

fn optional_metadata(path: &Path) -> Result<Option<fs::Metadata>, TaskError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => probe_error("candidate repository-marker metadata is unavailable"),
    }
}

pub(super) fn windows_shell_path(path: &Path) -> Result<String, TaskError> {
    let value = path
        .as_os_str()
        .to_str()
        .ok_or_else(|| probe_task_error("a candidate path is not Unicode"))?;
    let normalized = if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = value.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        value.to_owned()
    };
    if normalized.len() > MAX_TEXT_BYTES || normalized.chars().any(char::is_control) {
        return probe_error("a candidate path is overbound or unsafe text");
    }
    Ok(normalized)
}

#[cfg(windows)]
fn reparse_points_absent(path: &Path) -> Result<bool, TaskError> {
    use std::os::windows::fs::MetadataExt;

    let mut current = Some(path);
    while let Some(candidate) = current {
        let metadata = fs::symlink_metadata(candidate)
            .map_err(|_| probe_task_error("candidate topology metadata is unavailable"))?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(false);
        }
        current = candidate.parent();
    }
    Ok(true)
}

#[cfg(not(windows))]
fn reparse_points_absent(_path: &Path) -> Result<bool, TaskError> {
    Ok(false)
}

pub(super) fn probe_task_error(message: &'static str) -> TaskError {
    TaskError::ReferenceHostProbe(message.to_owned())
}

pub(super) fn probe_error<T>(message: &'static str) -> Result<T, TaskError> {
    Err(probe_task_error(message))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::{ffi::OsString, fs};

    use eew_core::Rt0ReferenceHostNoGoReason;
    use tempfile::tempdir;

    use super::*;

    fn repeated_hash(byte: u8) -> String {
        std::iter::repeat_n(char::from(byte), 64).collect()
    }

    fn arguments() -> ProbeArguments {
        ProbeArguments {
            run_id: "rt0-windows-probe-fixture-01".to_owned(),
            roots: std::array::from_fn(|index| PathBuf::from(format!(r"C:\fixture-{index}"))),
            private_output: PathBuf::from(r"C:\private.json"),
            redacted_output: PathBuf::from(r"C:\redacted.json"),
        }
    }

    fn root_facts(index: usize) -> PowerShellRootFacts {
        PowerShellRootFacts {
            role: ROOT_ROLES[index].0.to_owned(),
            path: format!(r"C:\fixture-{index}"),
            probe_file_path: format!(r"C:\fixture-{index}\.eew-probe.tmp"),
            filesystem: "NTFS".to_owned(),
            drive_type: "Fixed".to_owned(),
            volume_total_bytes: 1_073_741_824,
            volume_available_bytes: 536_870_912,
            allocation_unit_bytes: 4_096,
            volume_serial: 42,
            volume_flags: 7,
            directory_flush_supported: true,
            probe_file_link_count: 1,
            attributes: FILE_ATTRIBUTE_NOT_CONTENT_INDEXED,
            acl_sddl: format!("O:S-1-5-21-1D:PAI(A;;FA;;;S-1-5-21-{index})"),
            acl_owner_sid: "S-1-5-21-1".to_owned(),
            acl_inheritance_protected: true,
            acl_rules: vec![PowerShellAclRule {
                sid: format!("S-1-5-21-{index}"),
                rights: FILESYSTEM_WRITE_RIGHTS_MASK,
                access_control_type: "Allow".to_owned(),
                inherited: false,
            }],
        }
    }

    fn snapshot(sequence: u64, utc: i64, monotonic: u64) -> PrivateProbeSnapshot {
        PrivateProbeSnapshot {
            sequence,
            observed_utc_unix_nanos: utc,
            observed_monotonic_nanos: monotonic,
            roots: (0..4)
                .map(|index| PrivateProbeFileEvidence {
                    role: ROOT_ROLES[index].0.to_owned(),
                    canonical_path: format!(r"C:\fixture-{index}"),
                    probe_file_path: format!(r"C:\fixture-{index}\.eew-probe.tmp"),
                    probe_file_sha256: sha256_hex(PROBE_FILE_BYTES),
                    create_new_supported: true,
                    exact_read_back: true,
                    file_sync_supported: true,
                    exact_removal_observed: true,
                    reparse_points_absent: true,
                    repository_markers_absent: true,
                    root_identity_sha256: repeated_hash(b'a' + u8::try_from(index).unwrap()),
                })
                .collect(),
            powershell: PowerShellSnapshot {
                schema_version: PRIVATE_SNAPSHOT_SCHEMA.to_owned(),
                os_description: "Microsoft Windows 11".to_owned(),
                architecture: "X64".to_owned(),
                logical_cpu_count: 8,
                ram_bytes: 17_179_869_184,
                runtime_sid: "S-1-5-21-1".to_owned(),
                roots: (0..4).map(root_facts).collect(),
                clock: PowerShellClockFacts {
                    executable_present: true,
                    exit_code: 0,
                    service_present: true,
                    service_status: Some("Running".to_owned()),
                    output_lines: vec!["private clock output".to_owned()],
                },
            },
        }
    }

    fn private_evidence() -> PrivateProbeEvidence {
        PrivateProbeEvidence {
            schema_version: PRIVATE_EVIDENCE_SCHEMA.to_owned(),
            run_id: "rt0-windows-probe-fixture-01".to_owned(),
            source_commit: "1".repeat(40),
            source_tree: "2".repeat(40),
            executable_sha256: repeated_hash(b'3'),
            script_sha256: repeated_hash(b'4'),
            started_utc_unix_nanos: 1_800_000_000_000_000_000,
            ended_utc_unix_nanos: 1_800_000_000_010_000_000,
            snapshots: vec![
                snapshot(1, 1_800_000_000_001_000_000, 1_000_000),
                snapshot(2, 1_800_000_000_002_000_000, 2_000_000),
            ],
            provider_contacted: false,
        }
    }

    fn result() -> Rt0ReferenceHostProbeResult {
        let evidence = private_evidence();
        let private_bytes = canonical_json(&evidence, "private probe evidence").unwrap();
        build_probe_result(
            &arguments(),
            SourceLineage {
                source_commit: "1".repeat(40),
                source_tree: "2".repeat(40),
            },
            repeated_hash(b'3'),
            repeated_hash(b'4'),
            sha256_hex(&private_bytes),
            u64::try_from(private_bytes.len()).unwrap(),
            &evidence,
        )
        .unwrap()
    }

    #[test]
    fn synthetic_negative_first_result_round_trips_and_cannot_prepare_a_boundary() {
        let result = result();
        assert_eq!(
            result.disposition,
            Rt0ReferenceHostProbeDisposition::CompleteNoGo
        );
        assert!(!result.reference_host_boundary_prepared);
        assert!(!result.provider_contacted);
        assert!(!result.actual_reference_host_qualified);
        assert!(
            result
                .assessment
                .reasons
                .contains(&Rt0ReferenceHostNoGoReason::ProbeFailure)
        );
        assert!(
            result
                .assessment
                .reasons
                .contains(&Rt0ReferenceHostNoGoReason::UnsafeFilesystem)
        );
        assert!(
            result
                .assessment
                .reasons
                .contains(&Rt0ReferenceHostNoGoReason::UnsafeAcl)
        );
        let bytes = canonical_json(&result, "redacted probe result").unwrap();
        assert_eq!(
            verify_rt0_reference_host_probe_result_bytes(&bytes)
                .unwrap()
                .record(),
            &result
        );
        assert!(!String::from_utf8(bytes).unwrap().contains(r"C:\fixture"));
    }

    #[test]
    fn strict_result_reader_rejects_unknown_noncanonical_and_overbound_input() {
        let result = result();
        let mut value = serde_json::to_value(&result).unwrap();
        value["unexpected"] = serde_json::json!(true);
        assert!(
            verify_rt0_reference_host_probe_result_bytes(&serde_json::to_vec(&value).unwrap())
                .is_err()
        );

        let mut bytes = canonical_json(&result, "redacted probe result").unwrap();
        bytes.push(b'\n');
        assert!(verify_rt0_reference_host_probe_result_bytes(&bytes).is_err());
        assert!(
            verify_rt0_reference_host_probe_result_bytes(&vec![
                b' ';
                eew_core::MAX_RT0_REFERENCE_HOST_PROBE_RESULT_BYTES
                    + 1
            ])
            .is_err()
        );
    }

    #[test]
    fn second_snapshot_storage_drift_is_preserved_as_no_go() {
        let mut evidence = private_evidence();
        evidence.snapshots[1].powershell.roots[0].volume_serial = 99;
        let private_bytes = canonical_json(&evidence, "private probe evidence").unwrap();
        let result = build_probe_result(
            &arguments(),
            SourceLineage {
                source_commit: "1".repeat(40),
                source_tree: "2".repeat(40),
            },
            repeated_hash(b'3'),
            repeated_hash(b'4'),
            sha256_hex(&private_bytes),
            u64::try_from(private_bytes.len()).unwrap(),
            &evidence,
        )
        .unwrap();
        assert!(
            result
                .assessment
                .reasons
                .contains(&Rt0ReferenceHostNoGoReason::StorageIdentityDrift)
        );
    }

    #[test]
    fn arguments_require_each_exact_option_once() {
        let parsed = ProbeArguments::parse(
            [
                "--run-id",
                "rt0-probe-01",
                "--raw-root",
                r"C:\raw",
                "--ledger-root",
                r"C:\ledger",
                "--output-root",
                r"C:\output",
                "--retention-root",
                r"C:\retention",
                "--private-output",
                r"C:\private.json",
                "--redacted-output",
                r"C:\redacted.json",
            ]
            .into_iter()
            .map(OsString::from),
        )
        .unwrap();
        assert_eq!(parsed.run_id, "rt0-probe-01");
        assert!(
            ProbeArguments::parse(
                ["--run-id", "one", "--run-id", "two"]
                    .into_iter()
                    .map(OsString::from)
            )
            .is_err()
        );
    }

    #[test]
    fn output_writer_is_create_new_and_exact_read_back() {
        let directory = tempdir().unwrap();
        let output = directory.path().join("result.json");
        write_create_new_read_back(&output, b"{}", "redacted probe result").unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"{}");
        assert!(write_create_new_read_back(&output, b"[]", "redacted probe result").is_err());
    }

    #[test]
    fn bounded_reader_refuses_one_byte_over_limit() {
        let bytes = vec![b'x'; 33];
        assert_eq!(read_bounded(bytes.as_slice(), 33).unwrap(), bytes);
        assert!(read_bounded(bytes.as_slice(), 32).is_err());
    }

    #[test]
    fn repository_marker_check_detects_worktree_and_bare_shapes() {
        let parent = tempdir().unwrap();
        let ordinary = parent.path().join("ordinary");
        fs::create_dir(&ordinary).unwrap();
        assert!(repository_markers_absent(&ordinary).unwrap());

        let worktree = parent.path().join("worktree");
        let worktree_child = worktree.join("candidate");
        fs::create_dir_all(worktree.join(".git")).unwrap();
        fs::create_dir(&worktree_child).unwrap();
        assert!(!repository_markers_absent(&worktree_child).unwrap());

        let bare = parent.path().join("bare");
        fs::create_dir_all(bare.join("objects")).unwrap();
        fs::create_dir(bare.join("refs")).unwrap();
        fs::write(bare.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        assert!(!repository_markers_absent(&bare).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn windows_collector_returns_bounded_private_facts_and_removes_probe_files() {
        let parent = tempdir().unwrap();
        let workspace = parent.path().join("workspace");
        let evidence = parent.path().join("evidence");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&evidence).unwrap();
        let roots: [PathBuf; 4] = std::array::from_fn(|index| {
            let path = parent.path().join(format!("root-{index}"));
            fs::create_dir(&path).unwrap();
            path
        });
        let arguments = ProbeArguments {
            run_id: "rt0-windows-script-smoke-01".to_owned(),
            roots,
            private_output: evidence.join("private.json"),
            redacted_output: evidence.join("redacted.json"),
        };
        let resolved = resolve_roots(&workspace, &arguments).unwrap();
        let started = utc_now_nanos().unwrap();
        let snapshot =
            collect_private_snapshot(&arguments, &resolved, 1, started, Instant::now()).unwrap();
        assert_eq!(snapshot.powershell.schema_version, PRIVATE_SNAPSHOT_SCHEMA);
        assert_eq!(snapshot.powershell.roots.len(), 4);
        assert!(
            snapshot
                .powershell
                .roots
                .iter()
                .all(|facts| facts.directory_flush_supported),
            "the Windows directory-flush probe must use a write-capable handle"
        );
        for evidence in snapshot.roots {
            assert!(evidence.exact_removal_observed);
            assert!(!Path::new(&evidence.probe_file_path).exists());
        }
    }
}
