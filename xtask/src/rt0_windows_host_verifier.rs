//! Read-only Windows policy and platform verifier for ADR-0072.
//!
//! Protected paths, SIDs, ACL rules, sync/backup inventories, change records,
//! and structured clock samples enter and leave only through private artifacts
//! outside every repository. The public result is the strict path-free core
//! contract and can authorize only a fresh reference-host probe.

use std::{
    collections::BTreeSet,
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use eew_core::{
    RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_SCHEMA, RT0_WINDOWS_HOST_VERIFICATION_RESULT_SCHEMA,
    Rt0ClaimLimits, Rt0ClockMonitorStatus, Rt0ReferenceClockObservation, Rt0ReferenceStorageRoot,
    Rt0WindowsHostVerificationDisposition, Rt0WindowsHostVerificationObservation,
    Rt0WindowsHostVerificationProbeFailure, Rt0WindowsHostVerificationRegistration,
    Rt0WindowsHostVerificationResult, Rt0WindowsHostVerificationVerdict,
    ValidatedRt0WindowsHostVerificationRegistration, assess_rt0_windows_host_verification,
    prepare_rt0_windows_host_verification_observation,
    prepare_rt0_windows_host_verification_result, verify_rt0_reference_host_probe_result_bytes,
    verify_rt0_windows_host_verification_registration_bytes,
    verify_rt0_windows_host_verification_result_bytes,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    TaskError,
    rt0_reference_host_probe::{
        BoundedProcessOutput, OutputScope, canonical_json, hash_file, path_comparison_key,
        paths_overlap, probe_error, probe_task_error, read_source_lineage,
        repository_markers_absent, run_bounded_process, sha256_hex, utc_now_nanos, validate_hex,
        validate_output_path, write_create_new_read_back,
    },
};

const PRIVATE_INPUT_SCHEMA: &str = "eew.rt0-windows-host-verifier-private-input/1";
const PRIVATE_REMEDIATION_PLAN_SCHEMA: &str = "eew.rt0-windows-host-remediation-plan-private/1";
const PRIVATE_ROLLBACK_PLAN_SCHEMA: &str = "eew.rt0-windows-host-rollback-plan-private/1";
const PRIVATE_SYNC_POLICY_SCHEMA: &str = "eew.rt0-windows-sync-policy-private/1";
const PRIVATE_BACKUP_POLICY_SCHEMA: &str = "eew.rt0-windows-backup-policy-private/1";
const PRIVATE_ACL_POLICY_SCHEMA: &str = "eew.rt0-windows-acl-policy-private/1";
const PRIVATE_CLOCK_POLICY_SCHEMA: &str = "eew.rt0-windows-clock-monitor-policy-private/1";
const PRIVATE_CLOCK_SAMPLE_SCHEMA: &str = "eew.rt0-windows-clock-monitor-sample-private/1";
const PRIVATE_CHANGE_RECORD_SCHEMA: &str = "eew.rt0-windows-host-change-record-private/1";
const PRIVATE_EVIDENCE_SCHEMA: &str = "eew.rt0-windows-host-verification-evidence-private/1";
const PRIVATE_PLATFORM_SNAPSHOT_SCHEMA: &str =
    "eew.rt0-windows-host-verification-platform-snapshot-private/1";
const SAFE_SUMMARY_SCHEMA: &str = "eew.rt0-windows-host-verification-summary/1";

const MAX_PRIVATE_INPUT_BYTES: usize = 1024 * 1024;
const MAX_PRIVATE_EVIDENCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_INPUT_ARTIFACT_BYTES: usize = 1024 * 1024;
const MAX_EXECUTABLE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_IDENTIFIER_BYTES: usize = 96;
const MAX_PRIVATE_TEXT_BYTES: usize = 4096;
const MAX_POLICY_ROOTS: usize = 128;
const MAX_ACL_RULES_PER_ROOT: usize = 256;
const MAX_PRINCIPALS_PER_ROOT: usize = 64;
const MAX_SUBPROCESS_OUTPUT_BYTES: usize = 1024 * 1024;
const PLATFORM_COLLECTOR_TIMEOUT: Duration = Duration::from_secs(20);
const FILE_ATTRIBUTE_NOT_CONTENT_INDEXED: u32 = 0x0000_2000;
const FILESYSTEM_READ_RIGHTS_MASK: u32 = 0x0000_0089;
const FILESYSTEM_WRITE_RIGHTS_MASK: u32 = 0x000d_0156;
const FILESYSTEM_REQUIRED_READ_RIGHTS_MASK: u32 = 0x0000_0089;
const FILESYSTEM_REQUIRED_WRITE_RIGHTS_MASK: u32 = 0x0001_0156;

const ROOTS: [Rt0ReferenceStorageRoot; 4] = [
    Rt0ReferenceStorageRoot::Raw,
    Rt0ReferenceStorageRoot::Ledger,
    Rt0ReferenceStorageRoot::Output,
    Rt0ReferenceStorageRoot::Retention,
];
const REQUIRED_CHANGE_KINDS: [PrivateChangeKind; 5] = [
    PrivateChangeKind::SyncExclusion,
    PrivateChangeKind::BackupExclusion,
    PrivateChangeKind::IndexingExclusion,
    PrivateChangeKind::AclHardening,
    PrivateChangeKind::StructuredClockMonitor,
];

const PLATFORM_SCRIPT: &str = include_str!("rt0_windows_host_verifier_windows.ps1");

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum PrivateChangeKind {
    SyncExclusion,
    BackupExclusion,
    IndexingExclusion,
    AclHardening,
    StructuredClockMonitor,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PrivateChangeDisposition {
    Applied,
    AlreadySatisfied,
    Failed,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PrivateCollectorStatus {
    Complete,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RootCollectorFailure {
    ProcessUnavailable,
    ProcessFailed,
    ScriptSetup,
    ScriptInputDecode,
    ScriptInputCount,
    ScriptIdentity,
    ScriptAcl,
    ScriptRules,
    ScriptAttributes,
    ScriptSecurityDescriptor,
    ScriptSerialization,
    InvalidJson,
    InvalidShape,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateRootBinding {
    root: Rt0ReferenceStorageRoot,
    path: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateRemediationStep {
    change_id: String,
    kind: PrivateChangeKind,
    roots: Vec<Rt0ReferenceStorageRoot>,
    before_state_sha256: String,
    intended_state_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateRemediationPlan {
    schema_version: String,
    plan_id: String,
    baseline_probe_result_sha256: String,
    target_source_commit: String,
    target_source_tree: String,
    frozen_utc_unix_nanos: i64,
    steps: Vec<PrivateRemediationStep>,
    automatic_execution_authorized: bool,
    network_contact_authorized: bool,
    provider_contact_authorized: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateRollbackStep {
    change_id: String,
    kind: PrivateChangeKind,
    roots: Vec<Rt0ReferenceStorageRoot>,
    restore_state_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateRollbackPlan {
    schema_version: String,
    rollback_id: String,
    remediation_plan_sha256: String,
    frozen_utc_unix_nanos: i64,
    steps: Vec<PrivateRollbackStep>,
    automatic_execution_authorized: bool,
    network_contact_authorized: bool,
    provider_contact_authorized: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateSyncPolicy {
    schema_version: String,
    policy_id: String,
    frozen_utc_unix_nanos: i64,
    roots: Vec<PrivateRootBinding>,
    cloud_files_inventory_required: bool,
    non_cloud_inventory_complete: bool,
    declared_non_cloud_sync_roots: Vec<String>,
    automatic_mutation_authorized: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateBackupPolicy {
    schema_version: String,
    policy_id: String,
    frozen_utc_unix_nanos: i64,
    roots: Vec<PrivateRootBinding>,
    owned_inventory_complete: bool,
    owned_backup_roots: Vec<String>,
    automatic_mutation_authorized: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateAclRule {
    sid: String,
    rights: i64,
    access_control_type: String,
    inherited: bool,
    inheritance_flags: String,
    propagation_flags: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateAclRootPolicy {
    root: Rt0ReferenceStorageRoot,
    path: String,
    owner_sid: String,
    authorized_reader_sids: Vec<String>,
    authorized_writer_sids: Vec<String>,
    expected_rules: Vec<PrivateAclRule>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateAclPolicy {
    schema_version: String,
    policy_id: String,
    frozen_utc_unix_nanos: i64,
    runtime_sid: String,
    roots: Vec<PrivateAclRootPolicy>,
    automatic_mutation_authorized: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateClockMonitorPolicy {
    schema_version: String,
    policy_id: String,
    frozen_utc_unix_nanos: i64,
    backend_id: String,
    monitor_implementation_sha256: String,
    output_schema: String,
    maximum_sample_age_millis: u64,
    preexisting_local_output_only: bool,
    network_queries_authorized: bool,
    automatic_mutation_authorized: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateClockSample {
    schema_version: String,
    sample_id: String,
    backend_id: String,
    monitor_implementation_sha256: String,
    observed_utc_unix_nanos: i64,
    clock: Rt0ReferenceClockObservation,
    monitor_mutation_performed: bool,
    network_contacted: bool,
    provider_contacted: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateChangeOutcome {
    change_id: String,
    kind: PrivateChangeKind,
    disposition: PrivateChangeDisposition,
    before_state_sha256: String,
    after_state_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateChangeRecord {
    schema_version: String,
    change_record_id: String,
    remediation_plan_sha256: String,
    rollback_plan_sha256: String,
    baseline_probe_result_sha256: String,
    started_utc_unix_nanos: i64,
    ended_utc_unix_nanos: i64,
    outcomes: Vec<PrivateChangeOutcome>,
    rollback_available: bool,
    automatic_execution_performed: bool,
    network_contacted: bool,
    provider_contacted: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateVerifierInput {
    schema_version: String,
    input_id: String,
    remediation_plan: PrivateRemediationPlan,
    rollback_plan: PrivateRollbackPlan,
    sync_policy: PrivateSyncPolicy,
    backup_policy: PrivateBackupPolicy,
    acl_policy: PrivateAclPolicy,
    clock_monitor_policy: PrivateClockMonitorPolicy,
    change_record: PrivateChangeRecord,
    clock_samples: Vec<PrivateClockSample>,
}

#[derive(Clone, Debug)]
struct ValidatedPrivateInput {
    record: PrivateVerifierInput,
    canonical_sha256: String,
    remediation_plan_sha256: String,
    rollback_plan_sha256: String,
    sync_policy_sha256: String,
    backup_policy_sha256: String,
    acl_policy_sha256: String,
    clock_policy_sha256: String,
    change_record_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PowerShellRootRequest<'a> {
    root: Rt0ReferenceStorageRoot,
    path: &'a str,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PowerShellSnapshot {
    schema_version: String,
    runtime_sid: String,
    roots: Vec<PowerShellRootFacts>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PowerShellRootFacts {
    root: Rt0ReferenceStorageRoot,
    path: String,
    directory_flush_supported: bool,
    attributes: u32,
    acl_sddl: String,
    acl_owner_sid: String,
    acl_inheritance_protected: bool,
    acl_rules: Vec<PrivateAclRule>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivatePlatformObservation {
    sequence: u64,
    observed_utc_unix_nanos: i64,
    observed_monotonic_nanos: u64,
    root_collector_status: PrivateCollectorStatus,
    runtime_sid: Option<String>,
    root_facts: Vec<PowerShellRootFacts>,
    cloud_files_inventory_status: PrivateCollectorStatus,
    registered_cloud_sync_roots: Vec<String>,
    declared_non_cloud_sync_roots: Vec<String>,
    owned_backup_roots: Vec<String>,
    clock_sample: PrivateClockSample,
    change_record_acceptable: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivateVerificationEvidence {
    schema_version: String,
    verification_id: String,
    registration_sha256: String,
    source_commit: String,
    source_tree: String,
    verifier_implementation_sha256: String,
    platform_script_sha256: String,
    private_input_sha256: String,
    change_record_sha256: String,
    started_utc_unix_nanos: i64,
    ended_utc_unix_nanos: i64,
    observations: Vec<PrivatePlatformObservation>,
    verifier_mutation_performed: bool,
    network_contacted: bool,
    provider_contacted: bool,
}

#[derive(Serialize)]
struct SafeVerificationSummary<'a> {
    schema_version: &'a str,
    disposition: Rt0WindowsHostVerificationDisposition,
    result_sha256: String,
    private_evidence_sha256: String,
    ready_for_reprobe: bool,
    verifier_mutation_performed: bool,
    network_contacted: bool,
    provider_contacted: bool,
    reference_host_qualified: bool,
}

#[derive(Serialize)]
struct VerifierIdentity<'a> {
    schema_version: &'a str,
    source_commit: String,
    source_tree: String,
    verifier_implementation_sha256: String,
    platform_script_sha256: String,
    host_mutation_authorized: bool,
    network_contact_authorized: bool,
    provider_contact_authorized: bool,
    reference_host_qualification_claimable: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct VerifyArguments {
    baseline_result: PathBuf,
    registration: PathBuf,
    private_input: PathBuf,
    private_output: PathBuf,
    redacted_output: PathBuf,
}

pub(super) fn run_identity(
    workspace_root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    if arguments.next().is_some() {
        return Err(TaskError::Usage);
    }
    let lineage = read_source_lineage(workspace_root)?;
    let executable = env::current_exe()
        .map_err(|_| verifier_task_error("verifier executable is unavailable"))?;
    let identity = VerifierIdentity {
        schema_version: "eew.rt0-windows-host-verifier-identity/1",
        source_commit: lineage.source_commit,
        source_tree: lineage.source_tree,
        verifier_implementation_sha256: hash_file(&executable, MAX_EXECUTABLE_BYTES)?,
        platform_script_sha256: sha256_hex(PLATFORM_SCRIPT.as_bytes()),
        host_mutation_authorized: false,
        network_contact_authorized: false,
        provider_contact_authorized: false,
        reference_host_qualification_claimable: false,
    };
    write_stdout_json(&identity, "verifier identity")
}

pub(super) fn run_verify(
    workspace_root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    if !cfg!(windows) {
        return verifier_error("the ADR-0072 platform verifier supports Windows only");
    }
    let arguments = VerifyArguments::parse(workspace_root, arguments)?;
    arguments.validate(workspace_root)?;
    let lineage = read_source_lineage(workspace_root)?;
    let executable = env::current_exe()
        .map_err(|_| verifier_task_error("verifier executable is unavailable"))?;
    let verifier_implementation_sha256 = hash_file(&executable, MAX_EXECUTABLE_BYTES)?;

    let baseline_bytes = read_bounded_file(
        &arguments.baseline_result,
        MAX_INPUT_ARTIFACT_BYTES,
        "baseline probe result",
    )?;
    let baseline = verify_rt0_reference_host_probe_result_bytes(&baseline_bytes)
        .map_err(|_| verifier_task_error("baseline probe result failed strict verification"))?;
    let registration_bytes = read_bounded_file(
        &arguments.registration,
        MAX_INPUT_ARTIFACT_BYTES,
        "verification registration",
    )?;
    let registration =
        verify_rt0_windows_host_verification_registration_bytes(&registration_bytes, &baseline)
            .map_err(|_| {
                verifier_task_error("verification registration failed strict verification")
            })?;
    validate_runtime_identity(
        registration.record(),
        &lineage.source_commit,
        &lineage.source_tree,
        &verifier_implementation_sha256,
    )?;

    let private_input_bytes = read_bounded_file(
        &arguments.private_input,
        MAX_PRIVATE_INPUT_BYTES,
        "protected verifier input",
    )?;
    let private_input = verify_private_input_bytes(&private_input_bytes, &registration)?;
    validate_platform_paths(workspace_root, &arguments, &private_input)?;

    let started_utc_unix_nanos = utc_now_nanos()?;
    let monotonic_start = Instant::now();
    let mut private_observations = Vec::with_capacity(2);
    let mut observations = Vec::with_capacity(2);
    for (index, clock_sample) in private_input.record.clock_samples.iter().enumerate() {
        let sequence = u64::try_from(index + 1)
            .map_err(|_| verifier_task_error("verification sequence exceeded u64"))?;
        let private_observation = collect_private_observation(
            &private_input,
            clock_sample,
            sequence,
            started_utc_unix_nanos,
            monotonic_start,
        )?;
        let observation = build_redacted_observation(
            &registration,
            &private_input,
            &private_observation,
            &verifier_implementation_sha256,
        )?;
        observations.push(observation);
        private_observations.push(private_observation);
    }
    let ended_utc_unix_nanos = utc_now_nanos()?;

    let private_evidence = PrivateVerificationEvidence {
        schema_version: PRIVATE_EVIDENCE_SCHEMA.to_owned(),
        verification_id: private_input.record.input_id.clone(),
        registration_sha256: registration.canonical_sha256().to_hex(),
        source_commit: lineage.source_commit.clone(),
        source_tree: lineage.source_tree.clone(),
        verifier_implementation_sha256: verifier_implementation_sha256.clone(),
        platform_script_sha256: sha256_hex(PLATFORM_SCRIPT.as_bytes()),
        private_input_sha256: private_input.canonical_sha256.clone(),
        change_record_sha256: private_input.change_record_sha256.clone(),
        started_utc_unix_nanos,
        ended_utc_unix_nanos,
        observations: private_observations,
        verifier_mutation_performed: false,
        network_contacted: false,
        provider_contacted: false,
    };
    validate_private_evidence(&private_evidence, &registration)?;
    let private_evidence_bytes =
        canonical_json(&private_evidence, "private verification evidence")?;
    if private_evidence_bytes.len() > MAX_PRIVATE_EVIDENCE_BYTES {
        return verifier_error("private verification evidence exceeded its byte bound");
    }
    let private_evidence_sha256 = sha256_hex(&private_evidence_bytes);

    let validated_observations = observations
        .into_iter()
        .map(|observation| {
            prepare_rt0_windows_host_verification_observation(observation, &registration)
                .map_err(|_| verifier_task_error("redacted observation failed core validation"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let assessment =
        assess_rt0_windows_host_verification(&registration, &validated_observations)
            .map_err(|_| verifier_task_error("verification assessment failed core validation"))?;
    let ready_for_reprobe =
        assessment.verdict == Rt0WindowsHostVerificationVerdict::ReadyForReprobe;
    let result = Rt0WindowsHostVerificationResult {
        schema_version: RT0_WINDOWS_HOST_VERIFICATION_RESULT_SCHEMA.to_owned(),
        verification_id: private_evidence.verification_id.clone(),
        registration_sha256: registration.canonical_sha256().to_hex(),
        source_commit: lineage.source_commit,
        source_tree: lineage.source_tree,
        verifier_implementation_sha256,
        started_utc_unix_nanos,
        ended_utc_unix_nanos,
        private_evidence_sha256: private_evidence_sha256.clone(),
        private_evidence_bytes: u64::try_from(private_evidence_bytes.len())
            .map_err(|_| verifier_task_error("private evidence length exceeded u64"))?,
        private_evidence_retained_outside_repository: true,
        change_record_sha256: private_input.change_record_sha256,
        observation_sha256: validated_observations
            .iter()
            .map(|observation| observation.canonical_sha256().to_hex())
            .collect(),
        observations: validated_observations
            .iter()
            .map(|observation| observation.record().clone())
            .collect(),
        assessment,
        disposition: if ready_for_reprobe {
            Rt0WindowsHostVerificationDisposition::CompleteReadyForReprobe
        } else {
            Rt0WindowsHostVerificationDisposition::CompleteNoGo
        },
        immutable_no_go_baseline_retained: true,
        ready_for_reprobe,
        reference_host_boundary_prepared: false,
        verifier_mutation_performed: false,
        network_contacted: false,
        provider_contacted: false,
        actual_reference_host_qualified: false,
        claims: Rt0ClaimLimits::conservative(),
    };
    let result = prepare_rt0_windows_host_verification_result(result, &registration)
        .map_err(|_| verifier_task_error("redacted result failed core validation"))?;
    let _strict =
        verify_rt0_windows_host_verification_result_bytes(result.canonical_bytes(), &registration)
            .map_err(|_| verifier_task_error("redacted result failed strict read-back"))?;

    write_create_new_read_back(
        &arguments.private_output,
        &private_evidence_bytes,
        "private verification evidence",
    )?;
    write_create_new_read_back(
        &arguments.redacted_output,
        result.canonical_bytes(),
        "redacted verification result",
    )?;
    let summary = SafeVerificationSummary {
        schema_version: SAFE_SUMMARY_SCHEMA,
        disposition: result.record().disposition,
        result_sha256: result.canonical_sha256().to_hex(),
        private_evidence_sha256,
        ready_for_reprobe,
        verifier_mutation_performed: false,
        network_contacted: false,
        provider_contacted: false,
        reference_host_qualified: false,
    };
    write_stdout_json(&summary, "safe verifier summary")
}

impl VerifyArguments {
    fn parse(
        workspace_root: &Path,
        mut arguments: impl Iterator<Item = OsString>,
    ) -> Result<Self, TaskError> {
        let mut baseline_result = None;
        let mut registration = None;
        let mut private_input = None;
        let mut private_output = None;
        let mut redacted_output = None;
        while let Some(flag) = arguments.next() {
            let value = arguments.next().ok_or(TaskError::Usage)?;
            match flag.to_string_lossy().as_ref() {
                "--baseline-result" if baseline_result.is_none() => {
                    baseline_result = Some(resolve_input_path(workspace_root, Path::new(&value))?);
                }
                "--registration" if registration.is_none() => {
                    registration = Some(resolve_input_path(workspace_root, Path::new(&value))?);
                }
                "--private-input" if private_input.is_none() => {
                    private_input = Some(resolve_input_path(workspace_root, Path::new(&value))?);
                }
                "--private-output" if private_output.is_none() => {
                    private_output = Some(PathBuf::from(value));
                }
                "--redacted-output" if redacted_output.is_none() => {
                    let requested = PathBuf::from(value);
                    redacted_output = Some(if requested.is_absolute() {
                        requested
                    } else {
                        workspace_root.join(requested)
                    });
                }
                _ => return Err(TaskError::Usage),
            }
        }
        Ok(Self {
            baseline_result: baseline_result.ok_or(TaskError::Usage)?,
            registration: registration.ok_or(TaskError::Usage)?,
            private_input: private_input.ok_or(TaskError::Usage)?,
            private_output: private_output.ok_or(TaskError::Usage)?,
            redacted_output: redacted_output.ok_or(TaskError::Usage)?,
        })
    }

    fn validate(&self, workspace_root: &Path) -> Result<(), TaskError> {
        let canonical_workspace = fs::canonicalize(workspace_root)
            .map_err(|_| verifier_task_error("workspace identity is unavailable"))?;
        for (path, artifact) in [
            (&self.baseline_result, "baseline result"),
            (&self.registration, "verification registration"),
            (&self.private_input, "protected verifier input"),
        ] {
            let metadata = fs::symlink_metadata(path)
                .map_err(|_| verifier_task_error("a verifier input is unavailable"))?;
            if !metadata.is_file() || path.extension() != Some(OsStr::new("json")) {
                return verifier_error(match artifact {
                    "protected verifier input" => {
                        "protected verifier input must be one regular JSON file"
                    }
                    _ => "path-free verifier inputs must be regular JSON files",
                });
            }
        }
        let private_parent = self
            .private_input
            .parent()
            .ok_or_else(|| verifier_task_error("protected input parent is absent"))?;
        if !repository_markers_absent(private_parent)?
            || paths_overlap(&canonical_workspace, private_parent)
        {
            return verifier_error("protected verifier input must remain outside every repository");
        }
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
        if self.private_output == self.redacted_output
            || self.private_output == self.private_input
            || self.redacted_output == self.private_input
        {
            return verifier_error("verifier input and output paths must be distinct");
        }
        Ok(())
    }
}

fn verify_private_input_bytes(
    bytes: &[u8],
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
) -> Result<ValidatedPrivateInput, TaskError> {
    let input = decode_private_input(bytes)?;
    validate_private_input_binding(&input, registration)?;
    Ok(input)
}

fn decode_private_input(bytes: &[u8]) -> Result<ValidatedPrivateInput, TaskError> {
    if bytes.is_empty() || bytes.len() > MAX_PRIVATE_INPUT_BYTES {
        return verifier_error("protected verifier input is empty or overbound");
    }
    let record: PrivateVerifierInput = decode_json(bytes, "protected verifier input")?;
    let canonical_bytes = canonical_json(&record, "protected verifier input")?;
    if canonical_bytes != bytes {
        return verifier_error("protected verifier input is not canonical JSON");
    }
    validate_private_input_shape(&record)?;
    let remediation_plan_sha256 = hash_nested(&record.remediation_plan)?;
    let rollback_plan_sha256 = hash_nested(&record.rollback_plan)?;
    let sync_policy_sha256 = hash_nested(&record.sync_policy)?;
    let backup_policy_sha256 = hash_nested(&record.backup_policy)?;
    let acl_policy_sha256 = hash_nested(&record.acl_policy)?;
    let clock_policy_sha256 = hash_nested(&record.clock_monitor_policy)?;
    let change_record_sha256 = hash_nested(&record.change_record)?;
    Ok(ValidatedPrivateInput {
        record,
        canonical_sha256: sha256_hex(&canonical_bytes),
        remediation_plan_sha256,
        rollback_plan_sha256,
        sync_policy_sha256,
        backup_policy_sha256,
        acl_policy_sha256,
        clock_policy_sha256,
        change_record_sha256,
    })
}

fn validate_private_input_shape(value: &PrivateVerifierInput) -> Result<(), TaskError> {
    require_exact(
        PRIVATE_INPUT_SCHEMA,
        &value.schema_version,
        "private input schema",
    )?;
    validate_identifier(&value.input_id)?;
    validate_remediation_plan(&value.remediation_plan)?;
    let remediation_hash = hash_nested(&value.remediation_plan)?;
    validate_rollback_plan(
        &value.rollback_plan,
        &value.remediation_plan,
        &remediation_hash,
    )?;
    validate_sync_policy(&value.sync_policy)?;
    validate_backup_policy(&value.backup_policy, &value.sync_policy.roots)?;
    validate_acl_policy(&value.acl_policy, &value.sync_policy.roots)?;
    validate_clock_policy(&value.clock_monitor_policy)?;
    let rollback_hash = hash_nested(&value.rollback_plan)?;
    validate_change_record(
        &value.change_record,
        &value.remediation_plan,
        &remediation_hash,
        &rollback_hash,
    )?;
    validate_clock_samples(&value.clock_samples, &value.clock_monitor_policy)?;
    Ok(())
}

fn validate_remediation_plan(value: &PrivateRemediationPlan) -> Result<(), TaskError> {
    require_exact(
        PRIVATE_REMEDIATION_PLAN_SCHEMA,
        &value.schema_version,
        "remediation plan schema",
    )?;
    validate_identifier(&value.plan_id)?;
    validate_hex(&value.baseline_probe_result_sha256, 64)?;
    validate_hex(&value.target_source_commit, 40)?;
    validate_hex(&value.target_source_tree, 40)?;
    validate_positive_utc(value.frozen_utc_unix_nanos)?;
    if value.automatic_execution_authorized
        || value.network_contact_authorized
        || value.provider_contact_authorized
    {
        return verifier_error("remediation plan cannot grant automatic execution or contact");
    }
    if value.steps.len() != REQUIRED_CHANGE_KINDS.len() {
        return verifier_error("remediation plan must contain every required change family once");
    }
    let mut identifiers = BTreeSet::new();
    for (step, required_kind) in value.steps.iter().zip(REQUIRED_CHANGE_KINDS) {
        validate_identifier(&step.change_id)?;
        if !identifiers.insert(step.change_id.as_str()) || step.kind != required_kind {
            return verifier_error(
                "remediation steps must have unique IDs in canonical kind order",
            );
        }
        validate_hex(&step.before_state_sha256, 64)?;
        validate_hex(&step.intended_state_sha256, 64)?;
        let expected_roots: &[Rt0ReferenceStorageRoot] =
            if step.kind == PrivateChangeKind::StructuredClockMonitor {
                &[]
            } else {
                &ROOTS
            };
        if step.roots != expected_roots {
            return verifier_error("remediation step roots do not match the fixed change family");
        }
    }
    Ok(())
}

fn validate_rollback_plan(
    value: &PrivateRollbackPlan,
    remediation: &PrivateRemediationPlan,
    remediation_hash: &str,
) -> Result<(), TaskError> {
    require_exact(
        PRIVATE_ROLLBACK_PLAN_SCHEMA,
        &value.schema_version,
        "rollback plan schema",
    )?;
    validate_identifier(&value.rollback_id)?;
    if value.remediation_plan_sha256 != remediation_hash
        || value.frozen_utc_unix_nanos < remediation.frozen_utc_unix_nanos
        || value.steps.len() != remediation.steps.len()
    {
        return verifier_error("rollback plan does not bind the exact remediation plan");
    }
    validate_positive_utc(value.frozen_utc_unix_nanos)?;
    if value.automatic_execution_authorized
        || value.network_contact_authorized
        || value.provider_contact_authorized
    {
        return verifier_error("rollback plan cannot grant automatic execution or contact");
    }
    for (rollback, planned) in value.steps.iter().zip(&remediation.steps) {
        if rollback.change_id != planned.change_id
            || rollback.kind != planned.kind
            || rollback.roots != planned.roots
            || rollback.restore_state_sha256 != planned.before_state_sha256
        {
            return verifier_error("rollback steps must exactly restore each planned before-state");
        }
        validate_hex(&rollback.restore_state_sha256, 64)?;
    }
    Ok(())
}

fn validate_sync_policy(value: &PrivateSyncPolicy) -> Result<(), TaskError> {
    require_exact(
        PRIVATE_SYNC_POLICY_SCHEMA,
        &value.schema_version,
        "sync policy schema",
    )?;
    validate_identifier(&value.policy_id)?;
    validate_positive_utc(value.frozen_utc_unix_nanos)?;
    validate_root_bindings(&value.roots)?;
    if !value.cloud_files_inventory_required || value.automatic_mutation_authorized {
        return verifier_error("sync policy must require Cloud Files and forbid mutation");
    }
    validate_path_list(&value.declared_non_cloud_sync_roots)?;
    Ok(())
}

fn validate_backup_policy(
    value: &PrivateBackupPolicy,
    roots: &[PrivateRootBinding],
) -> Result<(), TaskError> {
    require_exact(
        PRIVATE_BACKUP_POLICY_SCHEMA,
        &value.schema_version,
        "backup policy schema",
    )?;
    validate_identifier(&value.policy_id)?;
    validate_positive_utc(value.frozen_utc_unix_nanos)?;
    validate_root_bindings(&value.roots)?;
    if value.roots != roots || value.automatic_mutation_authorized {
        return verifier_error("backup policy roots must match and mutation must remain forbidden");
    }
    validate_path_list(&value.owned_backup_roots)?;
    Ok(())
}

fn validate_acl_policy(
    value: &PrivateAclPolicy,
    roots: &[PrivateRootBinding],
) -> Result<(), TaskError> {
    require_exact(
        PRIVATE_ACL_POLICY_SCHEMA,
        &value.schema_version,
        "ACL policy schema",
    )?;
    validate_identifier(&value.policy_id)?;
    validate_positive_utc(value.frozen_utc_unix_nanos)?;
    validate_sid(&value.runtime_sid)?;
    if value.automatic_mutation_authorized || value.roots.len() != ROOTS.len() {
        return verifier_error("ACL policy must cover four roots and forbid mutation");
    }
    for ((policy, binding), expected_root) in value.roots.iter().zip(roots).zip(ROOTS) {
        if policy.root != expected_root
            || binding.root != expected_root
            || policy.path != binding.path
        {
            return verifier_error("ACL policy roots must exactly match canonical root bindings");
        }
        validate_private_path(&policy.path)?;
        validate_sid(&policy.owner_sid)?;
        validate_sid_list(&policy.authorized_reader_sids)?;
        validate_sid_list(&policy.authorized_writer_sids)?;
        if policy.authorized_reader_sids.len() > MAX_PRINCIPALS_PER_ROOT
            || policy.authorized_writer_sids.len() > MAX_PRINCIPALS_PER_ROOT
            || policy.expected_rules.is_empty()
            || policy.expected_rules.len() > MAX_ACL_RULES_PER_ROOT
            || !policy
                .authorized_writer_sids
                .iter()
                .all(|sid| policy.authorized_reader_sids.contains(sid))
            || !policy.authorized_writer_sids.contains(&value.runtime_sid)
            || !policy.authorized_reader_sids.contains(&value.runtime_sid)
        {
            return verifier_error("ACL policy principal sets are incomplete or overbound");
        }
        if !is_strictly_sorted(&policy.expected_rules) {
            return verifier_error("expected ACL rules must be unique and canonically sorted");
        }
        for rule in &policy.expected_rules {
            validate_acl_rule(rule)?;
            if rule.inherited || rule.access_control_type != "allow" {
                return verifier_error("protected ACL policy can expect only explicit allow rules");
            }
        }
        if !principal_has_required_access(&policy.expected_rules, &value.runtime_sid)? {
            return verifier_error("ACL policy does not grant the runtime's fixed required access");
        }
    }
    Ok(())
}

fn validate_clock_policy(value: &PrivateClockMonitorPolicy) -> Result<(), TaskError> {
    require_exact(
        PRIVATE_CLOCK_POLICY_SCHEMA,
        &value.schema_version,
        "clock policy schema",
    )?;
    validate_identifier(&value.policy_id)?;
    validate_identifier(&value.backend_id)?;
    validate_hex(&value.monitor_implementation_sha256, 64)?;
    validate_private_text(&value.output_schema)?;
    validate_positive_utc(value.frozen_utc_unix_nanos)?;
    if value.maximum_sample_age_millis == 0
        || value.maximum_sample_age_millis > 24 * 60 * 60 * 1_000
        || !value.preexisting_local_output_only
        || value.network_queries_authorized
        || value.automatic_mutation_authorized
    {
        return verifier_error("clock policy is overbound or permits active query/mutation");
    }
    Ok(())
}

fn validate_change_record(
    value: &PrivateChangeRecord,
    remediation: &PrivateRemediationPlan,
    remediation_hash: &str,
    rollback_hash: &str,
) -> Result<(), TaskError> {
    require_exact(
        PRIVATE_CHANGE_RECORD_SCHEMA,
        &value.schema_version,
        "change record schema",
    )?;
    validate_identifier(&value.change_record_id)?;
    validate_hex(&value.baseline_probe_result_sha256, 64)?;
    validate_positive_utc(value.started_utc_unix_nanos)?;
    validate_positive_utc(value.ended_utc_unix_nanos)?;
    if value.remediation_plan_sha256 != remediation_hash
        || value.rollback_plan_sha256 != rollback_hash
        || value.baseline_probe_result_sha256 != remediation.baseline_probe_result_sha256
        || value.started_utc_unix_nanos < remediation.frozen_utc_unix_nanos
        || value.ended_utc_unix_nanos < value.started_utc_unix_nanos
        || value.outcomes.len() != remediation.steps.len()
        || !value.rollback_available
        || value.automatic_execution_performed
        || value.network_contacted
        || value.provider_contacted
    {
        return verifier_error("change record linkage, order, rollback, or authority is invalid");
    }
    for (outcome, planned) in value.outcomes.iter().zip(&remediation.steps) {
        if outcome.change_id != planned.change_id
            || outcome.kind != planned.kind
            || outcome.before_state_sha256 != planned.before_state_sha256
        {
            return verifier_error("change outcomes must exactly follow the remediation plan");
        }
        validate_hex(&outcome.before_state_sha256, 64)?;
        validate_hex(&outcome.after_state_sha256, 64)?;
        if outcome.disposition != PrivateChangeDisposition::Failed
            && outcome.after_state_sha256 != planned.intended_state_sha256
        {
            return verifier_error("successful change outcomes must bind intended after-state");
        }
    }
    Ok(())
}

fn validate_clock_samples(
    samples: &[PrivateClockSample],
    policy: &PrivateClockMonitorPolicy,
) -> Result<(), TaskError> {
    if samples.len() != 2 {
        return verifier_error("protected verifier input requires exactly two clock samples");
    }
    let mut identifiers = BTreeSet::new();
    let mut previous_utc = None;
    for sample in samples {
        require_exact(
            PRIVATE_CLOCK_SAMPLE_SCHEMA,
            &sample.schema_version,
            "clock sample schema",
        )?;
        validate_identifier(&sample.sample_id)?;
        if !identifiers.insert(sample.sample_id.as_str())
            || sample.backend_id != policy.backend_id
            || sample.monitor_implementation_sha256 != policy.monitor_implementation_sha256
            || sample.monitor_mutation_performed
            || sample.network_contacted
            || sample.provider_contacted
        {
            return verifier_error("clock sample identity, backend, or authority is invalid");
        }
        validate_positive_utc(sample.observed_utc_unix_nanos)?;
        if previous_utc.is_some_and(|previous| sample.observed_utc_unix_nanos <= previous) {
            return verifier_error("clock samples must have strictly increasing UTC points");
        }
        previous_utc = Some(sample.observed_utc_unix_nanos);
        validate_private_clock(&sample.clock)?;
    }
    Ok(())
}

fn validate_private_input_binding(
    input: &ValidatedPrivateInput,
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
) -> Result<(), TaskError> {
    let value = &input.record;
    let registered = registration.record();
    for (expected, observed) in [
        (
            registered.remediation_plan_sha256.as_str(),
            input.remediation_plan_sha256.as_str(),
        ),
        (
            registered.rollback_plan_sha256.as_str(),
            input.rollback_plan_sha256.as_str(),
        ),
        (
            registered.sync_policy_sha256.as_str(),
            input.sync_policy_sha256.as_str(),
        ),
        (
            registered.backup_policy_sha256.as_str(),
            input.backup_policy_sha256.as_str(),
        ),
        (
            registered.acl_policy_sha256.as_str(),
            input.acl_policy_sha256.as_str(),
        ),
        (
            registered.clock_monitor_policy_sha256.as_str(),
            input.clock_policy_sha256.as_str(),
        ),
    ] {
        if expected != observed {
            return verifier_error("protected plan or policy hash does not match registration");
        }
    }
    let plan = &value.remediation_plan;
    if plan.baseline_probe_result_sha256 != registered.baseline_probe_result_sha256
        || plan.target_source_commit != registered.target_source_commit
        || plan.target_source_tree != registered.target_source_tree
        || value.change_record.baseline_probe_result_sha256
            != registered.baseline_probe_result_sha256
        || plan.frozen_utc_unix_nanos > registered.frozen_utc_unix_nanos
        || value.rollback_plan.frozen_utc_unix_nanos > registered.frozen_utc_unix_nanos
        || value.sync_policy.frozen_utc_unix_nanos > registered.frozen_utc_unix_nanos
        || value.backup_policy.frozen_utc_unix_nanos > registered.frozen_utc_unix_nanos
        || value.acl_policy.frozen_utc_unix_nanos > registered.frozen_utc_unix_nanos
        || value.clock_monitor_policy.frozen_utc_unix_nanos > registered.frozen_utc_unix_nanos
        || value.change_record.started_utc_unix_nanos < registered.frozen_utc_unix_nanos
        || value.clock_monitor_policy.backend_id != registered.clock_monitor_backend_id
        || value.clock_monitor_policy.output_schema != PRIVATE_CLOCK_SAMPLE_SCHEMA
        || value.clock_monitor_policy.maximum_sample_age_millis > registered.holdover_max_millis
    {
        return verifier_error("protected input lineage, freeze order, or clock policy is invalid");
    }
    if value.clock_samples.iter().any(|sample| {
        sample.observed_utc_unix_nanos < value.change_record.ended_utc_unix_nanos
            || sample.clock.utc_source != registered.utc_source
            || sample.clock.monotonic_source != registered.monotonic_source
    }) {
        return verifier_error("clock samples do not follow the exact change record and sources");
    }
    Ok(())
}

fn validate_runtime_identity(
    registration: &Rt0WindowsHostVerificationRegistration,
    source_commit: &str,
    source_tree: &str,
    verifier_sha256: &str,
) -> Result<(), TaskError> {
    if registration.schema_version != RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_SCHEMA
        || registration.target_source_commit != source_commit
        || registration.target_source_tree != source_tree
        || registration.verifier_implementation_sha256 != verifier_sha256
    {
        return verifier_error("registration does not bind this exact source and verifier");
    }
    Ok(())
}

fn validate_root_bindings(roots: &[PrivateRootBinding]) -> Result<(), TaskError> {
    if roots.len() != ROOTS.len() {
        return verifier_error("protected root binding must contain exactly four roots");
    }
    let mut keys = BTreeSet::new();
    for (binding, expected) in roots.iter().zip(ROOTS) {
        if binding.root != expected {
            return verifier_error("protected roots are not in canonical role order");
        }
        validate_private_path(&binding.path)?;
        let key = path_comparison_key(Path::new(&binding.path));
        if !keys.insert(key) {
            return verifier_error("protected root paths must be identity-distinct");
        }
    }
    for left in 0..roots.len() {
        for right in (left + 1)..roots.len() {
            if paths_overlap(Path::new(&roots[left].path), Path::new(&roots[right].path)) {
                return verifier_error("protected roots must not contain one another");
            }
        }
    }
    Ok(())
}

fn validate_path_list(paths: &[String]) -> Result<(), TaskError> {
    if paths.len() > MAX_POLICY_ROOTS {
        return verifier_error("protected path inventory exceeded its entry bound");
    }
    let mut previous = None;
    for path in paths {
        validate_private_path(path)?;
        let key = path_comparison_key(Path::new(path));
        if previous
            .as_ref()
            .is_some_and(|value: &String| value >= &key)
        {
            return verifier_error("protected path inventories must be unique and sorted");
        }
        previous = Some(key);
    }
    Ok(())
}

fn validate_private_path(value: &str) -> Result<(), TaskError> {
    validate_private_text(value)?;
    let path = Path::new(value);
    if !path.is_absolute() {
        return verifier_error("a protected path must be absolute");
    }
    Ok(())
}

fn validate_sid_list(values: &[String]) -> Result<(), TaskError> {
    if values.is_empty() || values.len() > MAX_PRINCIPALS_PER_ROOT || !is_strictly_sorted(values) {
        return verifier_error("protected SID lists must be bounded, unique, and sorted");
    }
    for value in values {
        validate_sid(value)?;
    }
    Ok(())
}

fn validate_sid(value: &str) -> Result<(), TaskError> {
    if value.len() < 7
        || value.len() > 184
        || !value.starts_with("S-1-")
        || value.ends_with('-')
        || value.contains("--")
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'S' || byte == b'-')
    {
        return verifier_error("a protected Windows SID is not canonical");
    }
    Ok(())
}

fn validate_acl_rule(value: &PrivateAclRule) -> Result<(), TaskError> {
    validate_sid(&value.sid)?;
    if value.rights == 0
        || !matches!(value.access_control_type.as_str(), "allow" | "deny")
        || value.inheritance_flags.len() > 64
        || value.propagation_flags.len() > 64
    {
        return verifier_error("a protected ACL rule is invalid or overbound");
    }
    validate_private_text(&value.inheritance_flags)?;
    validate_private_text(&value.propagation_flags)
}

fn validate_private_clock(value: &Rt0ReferenceClockObservation) -> Result<(), TaskError> {
    validate_private_text(&value.utc_source)?;
    validate_private_text(&value.monotonic_source)?;
    match value.status {
        Rt0ClockMonitorStatus::Synchronized => {
            if value.offset_micros.is_none()
                || value.offset_micros == Some(i64::MIN)
                || value.uncertainty_micros.is_none()
                || value.last_success_age_millis.is_none()
            {
                return verifier_error("synchronized clock sample lacks bounded timing facts");
            }
        }
        Rt0ClockMonitorStatus::Unsynchronized | Rt0ClockMonitorStatus::Unavailable => {
            if value.offset_micros.is_some()
                || value.uncertainty_micros.is_some()
                || value.last_success_age_millis.is_some()
            {
                return verifier_error("untrusted clock state cannot retain numeric timing facts");
            }
        }
    }
    Ok(())
}

fn validate_identifier(value: &str) -> Result<(), TaskError> {
    if !(3..=MAX_IDENTIFIER_BYTES).contains(&value.len())
        || value.starts_with('-')
        || value.ends_with('-')
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return verifier_error("a protected identifier is invalid or overbound");
    }
    Ok(())
}

fn validate_private_text(value: &str) -> Result<(), TaskError> {
    if value.is_empty()
        || value.len() > MAX_PRIVATE_TEXT_BYTES
        || value.chars().any(char::is_control)
    {
        return verifier_error("protected text is empty, overbound, or contains control data");
    }
    Ok(())
}

fn validate_positive_utc(value: i64) -> Result<(), TaskError> {
    if value <= 0 {
        return verifier_error("protected UTC nanoseconds must be positive");
    }
    Ok(())
}

fn require_exact(expected: &str, observed: &str, _field: &'static str) -> Result<(), TaskError> {
    if expected != observed {
        return verifier_error("a protected artifact has an unsupported schema or identity");
    }
    Ok(())
}

fn is_strictly_sorted<T: Ord>(values: &[T]) -> bool {
    values.windows(2).all(|pair| pair[0] < pair[1])
}

fn hash_nested(value: &impl Serialize) -> Result<String, TaskError> {
    Ok(sha256_hex(&canonical_json(
        value,
        "protected nested artifact",
    )?))
}

fn decode_json<T: DeserializeOwned>(bytes: &[u8], _artifact: &'static str) -> Result<T, TaskError> {
    serde_json::from_slice(bytes)
        .map_err(|_| verifier_task_error("a protected JSON artifact is invalid"))
}

fn read_bounded_file(
    path: &Path,
    maximum: usize,
    _artifact: &'static str,
) -> Result<Vec<u8>, TaskError> {
    let metadata = fs::metadata(path)
        .map_err(|_| verifier_task_error("a verifier input file is unavailable"))?;
    let maximum_u64 = u64::try_from(maximum)
        .map_err(|_| verifier_task_error("verifier input bound exceeded u64"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > maximum_u64 {
        return verifier_error("a verifier input file is empty, nonregular, or overbound");
    }
    let file = File::open(path)
        .map_err(|_| verifier_task_error("a verifier input file could not be opened"))?;
    let mut bytes = Vec::with_capacity(
        usize::try_from(metadata.len())
            .map_err(|_| verifier_task_error("verifier input length exceeded usize"))?,
    );
    let read_limit = maximum_u64
        .checked_add(1)
        .ok_or_else(|| verifier_task_error("verifier input read bound overflowed"))?;
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|_| verifier_task_error("a verifier input file could not be read"))?;
    if bytes.len() > maximum {
        return verifier_error("a verifier input changed or exceeded its byte bound while reading");
    }
    Ok(bytes)
}

fn resolve_input_path(workspace_root: &Path, path: &Path) -> Result<PathBuf, TaskError> {
    let requested = if path.is_absolute() {
        path.to_owned()
    } else {
        workspace_root.join(path)
    };
    fs::canonicalize(requested)
        .map_err(|_| verifier_task_error("a verifier input path is unavailable"))
}

fn write_stdout_json(value: &impl Serialize, _artifact: &'static str) -> Result<(), TaskError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| verifier_task_error("path-free verifier output could not be serialized"))?;
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(&bytes)
        .and_then(|()| stdout.write_all(b"\n"))
        .map_err(|_| verifier_task_error("path-free verifier output could not be written"))
}

fn validate_platform_paths(
    workspace_root: &Path,
    arguments: &VerifyArguments,
    input: &ValidatedPrivateInput,
) -> Result<(), TaskError> {
    let canonical_workspace = fs::canonicalize(workspace_root)
        .map_err(|_| verifier_task_error("workspace identity is unavailable"))?;
    let private_output_parent = arguments
        .private_output
        .parent()
        .ok_or_else(|| verifier_task_error("private output parent is absent"))?;
    let private_output_parent = fs::canonicalize(private_output_parent)
        .map_err(|_| verifier_task_error("private output parent is unavailable"))?;
    let private_input_parent = arguments
        .private_input
        .parent()
        .ok_or_else(|| verifier_task_error("protected input parent is absent"))?;
    for binding in &input.record.sync_policy.roots {
        let requested = Path::new(&binding.path);
        if paths_overlap(&canonical_workspace, requested)
            || !repository_markers_absent(requested)?
            || paths_overlap(&private_output_parent, requested)
            || paths_overlap(private_input_parent, requested)
        {
            return verifier_error("a protected candidate root violates the verifier boundary");
        }
        let metadata = fs::metadata(requested);
        let canonical = fs::canonicalize(requested);
        let (Ok(metadata), Ok(canonical)) = (metadata, canonical) else {
            continue;
        };
        if !metadata.is_dir() || path_comparison_key(&canonical) != path_comparison_key(requested) {
            return verifier_error("a protected candidate root violates the verifier boundary");
        }
    }
    Ok(())
}

fn collect_private_observation(
    input: &ValidatedPrivateInput,
    clock_sample: &PrivateClockSample,
    sequence: u64,
    started_utc_unix_nanos: i64,
    monotonic_start: Instant,
) -> Result<PrivatePlatformObservation, TaskError> {
    let (root_collector_status, snapshot) =
        collect_windows_root_facts(&input.record.sync_policy.roots);
    let (cloud_files_inventory_status, registered_cloud_sync_roots) =
        collect_registered_sync_roots();
    let observed_utc_unix_nanos = utc_now_nanos()?;
    if observed_utc_unix_nanos < started_utc_unix_nanos {
        return verifier_error("verifier UTC regressed before an observation was recorded");
    }
    let observed_monotonic_nanos = u64::try_from(monotonic_start.elapsed().as_nanos())
        .map_err(|_| verifier_task_error("verifier monotonic duration exceeded u64"))?
        .max(sequence);
    Ok(PrivatePlatformObservation {
        sequence,
        observed_utc_unix_nanos,
        observed_monotonic_nanos,
        root_collector_status,
        runtime_sid: snapshot.as_ref().map(|value| value.runtime_sid.clone()),
        root_facts: snapshot.map_or_else(Vec::new, |value| value.roots),
        cloud_files_inventory_status,
        registered_cloud_sync_roots,
        declared_non_cloud_sync_roots: input
            .record
            .sync_policy
            .declared_non_cloud_sync_roots
            .clone(),
        owned_backup_roots: input.record.backup_policy.owned_backup_roots.clone(),
        clock_sample: clock_sample.clone(),
        change_record_acceptable: change_record_acceptable(
            &input.record.change_record,
            observed_utc_unix_nanos,
        ),
    })
}

fn collect_windows_root_facts(
    roots: &[PrivateRootBinding],
) -> (PrivateCollectorStatus, Option<PowerShellSnapshot>) {
    match collect_windows_root_facts_detailed(roots) {
        Ok(snapshot) => (PrivateCollectorStatus::Complete, Some(snapshot)),
        Err(_) => (PrivateCollectorStatus::Unavailable, None),
    }
}

fn collect_windows_root_facts_detailed(
    roots: &[PrivateRootBinding],
) -> Result<PowerShellSnapshot, RootCollectorFailure> {
    let requests: Vec<_> = roots
        .iter()
        .map(|root| PowerShellRootRequest {
            root: root.root,
            path: &root.path,
        })
        .collect();
    let Ok(request_json) = serde_json::to_string(&requests) else {
        return Err(RootCollectorFailure::InvalidJson);
    };
    let Some(system_root) = env::var_os("SystemRoot") else {
        return Err(RootCollectorFailure::ProcessUnavailable);
    };
    let executable =
        PathBuf::from(system_root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = Command::new(executable);
    command
        .arg("-NoLogo")
        .arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-Command")
        .arg(PLATFORM_SCRIPT)
        .env("EEW_RT0_VERIFY_ROOTS_JSON", request_json)
        .stdin(Stdio::null());
    let Ok(output) = run_bounded_process(command, PLATFORM_COLLECTOR_TIMEOUT) else {
        return Err(RootCollectorFailure::ProcessUnavailable);
    };
    decode_platform_output(output, roots)
}

fn decode_platform_output(
    output: BoundedProcessOutput,
    roots: &[PrivateRootBinding],
) -> Result<PowerShellSnapshot, RootCollectorFailure> {
    if !output.status.success() {
        return Err(match output.status.code() {
            Some(10) => RootCollectorFailure::ScriptSetup,
            Some(20) => RootCollectorFailure::ScriptInputDecode,
            Some(21) => RootCollectorFailure::ScriptInputCount,
            Some(30) => RootCollectorFailure::ScriptIdentity,
            Some(40) => RootCollectorFailure::ScriptAcl,
            Some(41) => RootCollectorFailure::ScriptRules,
            Some(42) => RootCollectorFailure::ScriptAttributes,
            Some(43) => RootCollectorFailure::ScriptSecurityDescriptor,
            Some(50) => RootCollectorFailure::ScriptSerialization,
            _ => RootCollectorFailure::ProcessFailed,
        });
    }
    if output.stdout.is_empty()
        || output.stdout.len() > MAX_SUBPROCESS_OUTPUT_BYTES
        || output.stderr.len() > MAX_SUBPROCESS_OUTPUT_BYTES
    {
        return Err(RootCollectorFailure::ProcessFailed);
    }
    let Ok(snapshot) = serde_json::from_slice::<PowerShellSnapshot>(&output.stdout) else {
        return Err(RootCollectorFailure::InvalidJson);
    };
    if validate_powershell_snapshot(&snapshot, roots).is_err() {
        return Err(RootCollectorFailure::InvalidShape);
    }
    Ok(snapshot)
}

fn validate_powershell_snapshot(
    snapshot: &PowerShellSnapshot,
    roots: &[PrivateRootBinding],
) -> Result<(), TaskError> {
    require_exact(
        PRIVATE_PLATFORM_SNAPSHOT_SCHEMA,
        &snapshot.schema_version,
        "platform snapshot schema",
    )?;
    validate_sid(&snapshot.runtime_sid)?;
    if snapshot.roots.len() != ROOTS.len() || snapshot.roots.len() != roots.len() {
        return verifier_error("platform collector returned an invalid root count");
    }
    for ((facts, expected), root) in snapshot.roots.iter().zip(roots).zip(ROOTS) {
        if facts.root != root
            || expected.root != root
            || path_comparison_key(Path::new(&facts.path))
                != path_comparison_key(Path::new(&expected.path))
            || facts.acl_rules.is_empty()
            || facts.acl_rules.len() > MAX_ACL_RULES_PER_ROOT
            || !is_strictly_sorted(&facts.acl_rules)
        {
            return verifier_error("platform collector returned inconsistent root facts");
        }
        validate_private_path(&facts.path)?;
        validate_private_text(&facts.acl_sddl)?;
        validate_sid(&facts.acl_owner_sid)?;
        for rule in &facts.acl_rules {
            validate_acl_rule(rule)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn collect_registered_sync_roots() -> (PrivateCollectorStatus, Vec<String>) {
    use windows::Storage::Provider::StorageProviderSyncRootManager;

    let Ok(roots) = StorageProviderSyncRootManager::GetCurrentSyncRoots() else {
        return (PrivateCollectorStatus::Unavailable, Vec::new());
    };
    let Ok(size) = roots.Size() else {
        return (PrivateCollectorStatus::Unavailable, Vec::new());
    };
    if usize::try_from(size).map_or(true, |value| value > MAX_POLICY_ROOTS) {
        return (PrivateCollectorStatus::Unavailable, Vec::new());
    }
    let mut values = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    for index in 0..size {
        let value = roots
            .GetAt(index)
            .and_then(|info| info.Path())
            .and_then(|folder| folder.Path());
        let Ok(value) = value else {
            return (PrivateCollectorStatus::Unavailable, Vec::new());
        };
        let path = value.to_string_lossy();
        if validate_private_path(&path).is_err() {
            return (PrivateCollectorStatus::Unavailable, Vec::new());
        }
        values.push(path);
    }
    values.sort_by_key(|path| path_comparison_key(Path::new(path)));
    if values.windows(2).any(|pair| {
        path_comparison_key(Path::new(&pair[0])) == path_comparison_key(Path::new(&pair[1]))
    }) {
        return (PrivateCollectorStatus::Unavailable, Vec::new());
    }
    (PrivateCollectorStatus::Complete, values)
}

#[cfg(not(windows))]
fn collect_registered_sync_roots() -> (PrivateCollectorStatus, Vec<String>) {
    (PrivateCollectorStatus::Unavailable, Vec::new())
}

fn build_redacted_observation(
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
    input: &ValidatedPrivateInput,
    private: &PrivatePlatformObservation,
    verifier_implementation_sha256: &str,
) -> Result<Rt0WindowsHostVerificationObservation, TaskError> {
    validate_private_observation_binding(input, private)?;
    let registered = registration.record();
    let protected_bytes = canonical_json(private, "protected platform observation")?;
    let root_complete = private.root_collector_status == PrivateCollectorStatus::Complete
        && private.root_facts.len() == ROOTS.len();
    let sync_complete = private.cloud_files_inventory_status == PrivateCollectorStatus::Complete
        && input.record.sync_policy.non_cloud_inventory_complete;
    let roots_outside_sync = sync_complete
        && roots_outside_inventories(
            &input.record.sync_policy.roots,
            &private.registered_cloud_sync_roots,
        )
        && roots_outside_inventories(
            &input.record.sync_policy.roots,
            &private.declared_non_cloud_sync_roots,
        );
    let backup_complete = input.record.backup_policy.owned_inventory_complete;
    let roots_outside_backup = backup_complete
        && roots_outside_inventories(
            &input.record.backup_policy.roots,
            &private.owned_backup_roots,
        );
    let indexing_disabled = root_complete
        && private
            .root_facts
            .iter()
            .all(|root| root.attributes & FILE_ATTRIBUTE_NOT_CONTENT_INDEXED != 0);
    let acl = assess_acl(input, private)?;
    let (clock, clock_sample_usable) = verified_clock_sample(input, private)?;
    let change_record_acceptable = private.change_record_acceptable;
    let probe_failure = if !change_record_acceptable || !root_complete {
        Some(Rt0WindowsHostVerificationProbeFailure::FilesystemFactsUnavailable)
    } else if private.cloud_files_inventory_status != PrivateCollectorStatus::Complete {
        Some(Rt0WindowsHostVerificationProbeFailure::SyncInventoryUnavailable)
    } else if !acl.facts_available {
        Some(Rt0WindowsHostVerificationProbeFailure::AclFactsUnavailable)
    } else if !clock_sample_usable {
        Some(Rt0WindowsHostVerificationProbeFailure::ClockFactsUnavailable)
    } else {
        None
    };
    Ok(Rt0WindowsHostVerificationObservation {
        schema_version: eew_core::RT0_WINDOWS_HOST_VERIFICATION_OBSERVATION_SCHEMA.to_owned(),
        observation_id: format!("{}-observation-{}", input.record.input_id, private.sequence),
        registration_sha256: registration.canonical_sha256().to_hex(),
        verifier_implementation_sha256: verifier_implementation_sha256.to_owned(),
        protected_observation_sha256: sha256_hex(&protected_bytes),
        change_record_sha256: input.change_record_sha256.clone(),
        sequence: private.sequence,
        observed_utc_unix_nanos: private.observed_utc_unix_nanos,
        observed_monotonic_nanos: private.observed_monotonic_nanos,
        directory_flush_supported: change_record_acceptable
            && root_complete
            && private
                .root_facts
                .iter()
                .all(|root| root.directory_flush_supported),
        sync_policy_sha256: input.sync_policy_sha256.clone(),
        sync_inventory_complete: change_record_acceptable && sync_complete,
        roots_outside_sync_roots: change_record_acceptable && roots_outside_sync,
        backup_policy_sha256: input.backup_policy_sha256.clone(),
        backup_inventory_complete: change_record_acceptable && backup_complete,
        roots_excluded_from_owned_backup_sets: change_record_acceptable && roots_outside_backup,
        indexing_disabled: change_record_acceptable && indexing_disabled,
        acl_policy_sha256: input.acl_policy_sha256.clone(),
        acl_inheritance_protected: change_record_acceptable && acl.inheritance_protected,
        acl_required_access_verified: change_record_acceptable && acl.required_access_verified,
        acl_least_privilege_verified: change_record_acceptable && acl.least_privilege_verified,
        acl_authorized_readers_verified: change_record_acceptable
            && acl.authorized_readers_verified,
        unexpected_read_principal_count: acl.unexpected_read_principal_count,
        unexpected_write_principal_count: acl.unexpected_write_principal_count,
        clock_monitor_policy_sha256: input.clock_policy_sha256.clone(),
        clock_monitor_backend_id: registered.clock_monitor_backend_id.clone(),
        clock,
        probe_failure,
        verifier_mutation_performed: false,
        network_contacted: false,
        provider_contacted: false,
        claims: Rt0ClaimLimits::conservative(),
    })
}

fn validate_private_observation_binding(
    input: &ValidatedPrivateInput,
    private: &PrivatePlatformObservation,
) -> Result<(), TaskError> {
    let sample_index = usize::try_from(private.sequence)
        .ok()
        .and_then(|sequence| sequence.checked_sub(1));
    if sample_index.and_then(|index| input.record.clock_samples.get(index))
        != Some(&private.clock_sample)
        || private.declared_non_cloud_sync_roots
            != input.record.sync_policy.declared_non_cloud_sync_roots
        || private.owned_backup_roots != input.record.backup_policy.owned_backup_roots
        || private.change_record_acceptable
            != change_record_acceptable(
                &input.record.change_record,
                private.observed_utc_unix_nanos,
            )
    {
        return verifier_error("private observation does not bind the exact protected input");
    }
    match private.root_collector_status {
        PrivateCollectorStatus::Complete => {
            if private.runtime_sid.is_none()
                || private.root_facts.len() != ROOTS.len()
                || private
                    .root_facts
                    .iter()
                    .zip(&input.record.sync_policy.roots)
                    .zip(ROOTS)
                    .any(|((facts, expected), root)| {
                        facts.root != root
                            || expected.root != root
                            || path_comparison_key(Path::new(&facts.path))
                                != path_comparison_key(Path::new(&expected.path))
                    })
            {
                return verifier_error("private root facts do not bind the exact protected roots");
            }
        }
        PrivateCollectorStatus::Unavailable => {
            if private.runtime_sid.is_some() || !private.root_facts.is_empty() {
                return verifier_error("unavailable root collection cannot retain trusted facts");
            }
        }
    }
    match private.cloud_files_inventory_status {
        PrivateCollectorStatus::Complete => {
            validate_path_list(&private.registered_cloud_sync_roots)?;
        }
        PrivateCollectorStatus::Unavailable => {
            if !private.registered_cloud_sync_roots.is_empty() {
                return verifier_error(
                    "unavailable Cloud Files inventory cannot retain trusted roots",
                );
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AclAssessment {
    facts_available: bool,
    inheritance_protected: bool,
    required_access_verified: bool,
    least_privilege_verified: bool,
    authorized_readers_verified: bool,
    unexpected_read_principal_count: u64,
    unexpected_write_principal_count: u64,
}

fn assess_acl(
    input: &ValidatedPrivateInput,
    private: &PrivatePlatformObservation,
) -> Result<AclAssessment, TaskError> {
    let Some(runtime_sid) = &private.runtime_sid else {
        return Ok(unavailable_acl());
    };
    if private.root_collector_status != PrivateCollectorStatus::Complete
        || private.root_facts.len() != ROOTS.len()
        || runtime_sid != &input.record.acl_policy.runtime_sid
    {
        return Ok(unavailable_acl());
    }
    let mut inheritance_protected = true;
    let mut required_access_verified = true;
    let mut least_privilege_verified = true;
    let mut authorized_readers_verified = true;
    let mut unexpected_read_principal_count = 0_u64;
    let mut unexpected_write_principal_count = 0_u64;
    for ((facts, policy), root) in private
        .root_facts
        .iter()
        .zip(&input.record.acl_policy.roots)
        .zip(ROOTS)
    {
        if facts.root != root || policy.root != root {
            return Ok(unavailable_acl());
        }
        let Ok((readers, writers)) = acl_principal_sets(&facts.acl_rules) else {
            return Ok(unavailable_acl());
        };
        let expected_readers: BTreeSet<_> = policy.authorized_reader_sids.iter().cloned().collect();
        let expected_writers: BTreeSet<_> = policy.authorized_writer_sids.iter().cloned().collect();
        let unexpected_read = readers.difference(&expected_readers).count();
        let unexpected_write = writers.difference(&expected_writers).count();
        unexpected_read_principal_count = unexpected_read_principal_count
            .checked_add(
                u64::try_from(unexpected_read)
                    .map_err(|_| verifier_task_error("unexpected ACL reader count exceeded u64"))?,
            )
            .ok_or_else(|| verifier_task_error("unexpected ACL reader total overflowed"))?;
        unexpected_write_principal_count = unexpected_write_principal_count
            .checked_add(
                u64::try_from(unexpected_write)
                    .map_err(|_| verifier_task_error("unexpected ACL writer count exceeded u64"))?,
            )
            .ok_or_else(|| verifier_task_error("unexpected ACL writer total overflowed"))?;
        let readers_match = readers == expected_readers;
        let writers_match = writers == expected_writers;
        let Ok(runtime_access) = principal_has_required_access(&facts.acl_rules, runtime_sid)
        else {
            return Ok(unavailable_acl());
        };
        let exact_rules = facts.acl_rules == policy.expected_rules;
        let exact_owner = facts.acl_owner_sid == policy.owner_sid;
        inheritance_protected &= facts.acl_inheritance_protected;
        required_access_verified &= runtime_access;
        authorized_readers_verified &= readers_match && writers_match;
        least_privilege_verified &= facts.acl_inheritance_protected
            && runtime_access
            && readers_match
            && writers_match
            && exact_rules
            && exact_owner;
    }
    Ok(AclAssessment {
        facts_available: true,
        inheritance_protected,
        required_access_verified,
        least_privilege_verified,
        authorized_readers_verified,
        unexpected_read_principal_count,
        unexpected_write_principal_count,
    })
}

fn unavailable_acl() -> AclAssessment {
    AclAssessment {
        facts_available: false,
        inheritance_protected: false,
        required_access_verified: false,
        least_privilege_verified: false,
        authorized_readers_verified: false,
        unexpected_read_principal_count: 0,
        unexpected_write_principal_count: 0,
    }
}

fn acl_principal_sets(
    rules: &[PrivateAclRule],
) -> Result<(BTreeSet<String>, BTreeSet<String>), TaskError> {
    let mut readers = BTreeSet::new();
    let mut writers = BTreeSet::new();
    for rule in rules {
        if rule.access_control_type != "allow" {
            continue;
        }
        let rights = u32::try_from(rule.rights)
            .map_err(|_| verifier_task_error("ACL rights did not fit the fixed u32 mask"))?;
        if rights & FILESYSTEM_READ_RIGHTS_MASK != 0 {
            readers.insert(rule.sid.clone());
        }
        if rights & FILESYSTEM_WRITE_RIGHTS_MASK != 0 {
            writers.insert(rule.sid.clone());
        }
    }
    Ok((readers, writers))
}

fn principal_has_required_access(
    rules: &[PrivateAclRule],
    principal: &str,
) -> Result<bool, TaskError> {
    let mut allowed = 0_u32;
    let mut denied = 0_u32;
    for rule in rules.iter().filter(|rule| rule.sid == principal) {
        let rights = u32::try_from(rule.rights)
            .map_err(|_| verifier_task_error("ACL rights did not fit the fixed u32 mask"))?;
        if rule.access_control_type == "allow" {
            allowed |= rights;
        } else {
            denied |= rights;
        }
    }
    let required = FILESYSTEM_REQUIRED_READ_RIGHTS_MASK | FILESYSTEM_REQUIRED_WRITE_RIGHTS_MASK;
    Ok(allowed & required == required && denied & required == 0)
}

fn verified_clock_sample(
    input: &ValidatedPrivateInput,
    private: &PrivatePlatformObservation,
) -> Result<(Rt0ReferenceClockObservation, bool), TaskError> {
    let sample = &private.clock_sample;
    let maximum_age_nanos = input
        .record
        .clock_monitor_policy
        .maximum_sample_age_millis
        .checked_mul(1_000_000)
        .ok_or_else(|| verifier_task_error("clock sample age bound overflowed"))?;
    let usable = sample.observed_utc_unix_nanos <= private.observed_utc_unix_nanos
        && u64::try_from(private.observed_utc_unix_nanos - sample.observed_utc_unix_nanos)
            .is_ok_and(|age| age <= maximum_age_nanos);
    if usable {
        Ok((sample.clock.clone(), true))
    } else {
        Ok((
            Rt0ReferenceClockObservation {
                status: Rt0ClockMonitorStatus::Unavailable,
                utc_source: input.record.clock_samples[0].clock.utc_source.clone(),
                monotonic_source: input.record.clock_samples[0].clock.monotonic_source.clone(),
                offset_micros: None,
                uncertainty_micros: None,
                last_success_age_millis: None,
                sleep_resume_generation: sample.clock.sleep_resume_generation,
                sleep_resume_observed: sample.clock.sleep_resume_observed,
            },
            false,
        ))
    }
}

fn roots_outside_inventories(roots: &[PrivateRootBinding], inventory: &[String]) -> bool {
    roots.iter().all(|root| {
        inventory
            .iter()
            .all(|candidate| !paths_overlap(Path::new(&root.path), Path::new(candidate)))
    })
}

fn change_record_acceptable(value: &PrivateChangeRecord, observed_utc_unix_nanos: i64) -> bool {
    value.rollback_available
        && value.ended_utc_unix_nanos <= observed_utc_unix_nanos
        && value
            .outcomes
            .iter()
            .all(|outcome| outcome.disposition != PrivateChangeDisposition::Failed)
}

fn validate_private_evidence(
    value: &PrivateVerificationEvidence,
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
) -> Result<(), TaskError> {
    if value.schema_version != PRIVATE_EVIDENCE_SCHEMA
        || value.registration_sha256 != registration.canonical_sha256().to_hex()
        || value.verifier_implementation_sha256
            != registration.record().verifier_implementation_sha256
        || value.started_utc_unix_nanos <= registration.record().frozen_utc_unix_nanos
        || value.ended_utc_unix_nanos < value.started_utc_unix_nanos
        || value.observations.len() != 2
        || value.verifier_mutation_performed
        || value.network_contacted
        || value.provider_contacted
    {
        return verifier_error("private verification evidence failed its invariant check");
    }
    validate_identifier(&value.verification_id)?;
    validate_hex(&value.source_commit, 40)?;
    validate_hex(&value.source_tree, 40)?;
    for hash in [
        &value.verifier_implementation_sha256,
        &value.platform_script_sha256,
        &value.private_input_sha256,
        &value.change_record_sha256,
    ] {
        validate_hex(hash, 64)?;
    }
    for (observation, sequence) in value.observations.iter().zip(1_u64..=2) {
        if observation.sequence != sequence
            || observation.observed_utc_unix_nanos < value.started_utc_unix_nanos
            || observation.observed_utc_unix_nanos > value.ended_utc_unix_nanos
            || observation.observed_monotonic_nanos == 0
        {
            return verifier_error("a private platform observation failed its invariant check");
        }
    }
    Ok(())
}

fn verifier_task_error(message: &'static str) -> TaskError {
    probe_task_error(message)
}

fn verifier_error<T>(message: &'static str) -> Result<T, TaskError> {
    probe_error(message)
}

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let data = data.strip_suffix(b"\n").unwrap_or(data);
    if let Some(mutations) = data.strip_prefix(b"fixture") {
        if let Ok(fixture) = private_input_fixture(1_800_000_000_000_000_000)
            && let Ok(mut bytes) = canonical_json(&fixture, "protected verifier fuzz fixture")
        {
            for mutation in mutations.chunks_exact(3).take(32) {
                let position = usize::from(u16::from_le_bytes([mutation[0], mutation[1]]));
                if !bytes.is_empty() {
                    let index = position % bytes.len();
                    bytes[index] = mutation[2];
                }
            }
            let _result = decode_private_input(&bytes);
        }
    } else {
        let _result = decode_private_input(data);
    }
}

fn private_input_fixture(base_utc_unix_nanos: i64) -> Result<PrivateVerifierInput, TaskError> {
    let roots: Vec<_> = ROOTS
        .iter()
        .enumerate()
        .map(|(index, root)| PrivateRootBinding {
            root: *root,
            // Authored facts are decoded on every CI host; no root is opened.
            // Keep the production host-native absolute-path validation intact.
            path: if cfg!(windows) {
                format!(r"C:\eew-rt0-private-root-{index}")
            } else {
                format!("/eew-rt0-private-root-{index}")
            },
        })
        .collect();
    let steps: Vec<_> = REQUIRED_CHANGE_KINDS
        .iter()
        .enumerate()
        .map(|(index, kind)| PrivateRemediationStep {
            change_id: match kind {
                PrivateChangeKind::SyncExclusion => "sync-exclusion",
                PrivateChangeKind::BackupExclusion => "backup-exclusion",
                PrivateChangeKind::IndexingExclusion => "indexing-exclusion",
                PrivateChangeKind::AclHardening => "acl-hardening",
                PrivateChangeKind::StructuredClockMonitor => "structured-clock-monitor",
            }
            .to_owned(),
            kind: *kind,
            roots: if *kind == PrivateChangeKind::StructuredClockMonitor {
                Vec::new()
            } else {
                ROOTS.to_vec()
            },
            before_state_sha256: repeated_hash(char::from(b'1' + u8::try_from(index).unwrap_or(0))),
            intended_state_sha256: repeated_hash(char::from(
                b'a' + u8::try_from(index).unwrap_or(0),
            )),
        })
        .collect();
    let remediation_plan = PrivateRemediationPlan {
        schema_version: PRIVATE_REMEDIATION_PLAN_SCHEMA.to_owned(),
        plan_id: "rt0-windows-remediation-fixture".to_owned(),
        baseline_probe_result_sha256: repeated_hash('a'),
        target_source_commit: "3".repeat(40),
        target_source_tree: "4".repeat(40),
        frozen_utc_unix_nanos: base_utc_unix_nanos,
        steps,
        automatic_execution_authorized: false,
        network_contact_authorized: false,
        provider_contact_authorized: false,
    };
    let remediation_plan_sha256 = hash_nested(&remediation_plan)?;
    let rollback_plan = PrivateRollbackPlan {
        schema_version: PRIVATE_ROLLBACK_PLAN_SCHEMA.to_owned(),
        rollback_id: "rt0-windows-rollback-fixture".to_owned(),
        remediation_plan_sha256,
        frozen_utc_unix_nanos: base_utc_unix_nanos,
        steps: remediation_plan
            .steps
            .iter()
            .map(|step| PrivateRollbackStep {
                change_id: step.change_id.clone(),
                kind: step.kind,
                roots: step.roots.clone(),
                restore_state_sha256: step.before_state_sha256.clone(),
            })
            .collect(),
        automatic_execution_authorized: false,
        network_contact_authorized: false,
        provider_contact_authorized: false,
    };
    let rollback_plan_sha256 = hash_nested(&rollback_plan)?;
    let runtime_sid = "S-1-5-21-1000".to_owned();
    let expected_rule = PrivateAclRule {
        sid: runtime_sid.clone(),
        rights: 2_032_127,
        access_control_type: "allow".to_owned(),
        inherited: false,
        inheritance_flags: "ContainerInherit, ObjectInherit".to_owned(),
        propagation_flags: "None".to_owned(),
    };
    let sync_policy = PrivateSyncPolicy {
        schema_version: PRIVATE_SYNC_POLICY_SCHEMA.to_owned(),
        policy_id: "rt0-windows-sync-fixture".to_owned(),
        frozen_utc_unix_nanos: base_utc_unix_nanos,
        roots: roots.clone(),
        cloud_files_inventory_required: true,
        non_cloud_inventory_complete: true,
        declared_non_cloud_sync_roots: Vec::new(),
        automatic_mutation_authorized: false,
    };
    let backup_policy = PrivateBackupPolicy {
        schema_version: PRIVATE_BACKUP_POLICY_SCHEMA.to_owned(),
        policy_id: "rt0-windows-backup-fixture".to_owned(),
        frozen_utc_unix_nanos: base_utc_unix_nanos,
        roots: roots.clone(),
        owned_inventory_complete: true,
        owned_backup_roots: Vec::new(),
        automatic_mutation_authorized: false,
    };
    let acl_policy = PrivateAclPolicy {
        schema_version: PRIVATE_ACL_POLICY_SCHEMA.to_owned(),
        policy_id: "rt0-windows-acl-fixture".to_owned(),
        frozen_utc_unix_nanos: base_utc_unix_nanos,
        runtime_sid: runtime_sid.clone(),
        roots: roots
            .iter()
            .map(|binding| PrivateAclRootPolicy {
                root: binding.root,
                path: binding.path.clone(),
                owner_sid: runtime_sid.clone(),
                authorized_reader_sids: vec![runtime_sid.clone()],
                authorized_writer_sids: vec![runtime_sid.clone()],
                expected_rules: vec![expected_rule.clone()],
            })
            .collect(),
        automatic_mutation_authorized: false,
    };
    let clock_monitor_policy = PrivateClockMonitorPolicy {
        schema_version: PRIVATE_CLOCK_POLICY_SCHEMA.to_owned(),
        policy_id: "rt0-windows-clock-fixture".to_owned(),
        frozen_utc_unix_nanos: base_utc_unix_nanos,
        backend_id: "eew-windows-structured-clock-monitor-1".to_owned(),
        monitor_implementation_sha256: repeated_hash('e'),
        output_schema: PRIVATE_CLOCK_SAMPLE_SCHEMA.to_owned(),
        maximum_sample_age_millis: 10_000,
        preexisting_local_output_only: true,
        network_queries_authorized: false,
        automatic_mutation_authorized: false,
    };
    let change_record = PrivateChangeRecord {
        schema_version: PRIVATE_CHANGE_RECORD_SCHEMA.to_owned(),
        change_record_id: "rt0-windows-change-fixture".to_owned(),
        remediation_plan_sha256: hash_nested(&remediation_plan)?,
        rollback_plan_sha256,
        baseline_probe_result_sha256: remediation_plan.baseline_probe_result_sha256.clone(),
        started_utc_unix_nanos: base_utc_unix_nanos + 10,
        ended_utc_unix_nanos: base_utc_unix_nanos + 20,
        outcomes: remediation_plan
            .steps
            .iter()
            .map(|step| PrivateChangeOutcome {
                change_id: step.change_id.clone(),
                kind: step.kind,
                disposition: PrivateChangeDisposition::AlreadySatisfied,
                before_state_sha256: step.before_state_sha256.clone(),
                after_state_sha256: step.intended_state_sha256.clone(),
            })
            .collect(),
        rollback_available: true,
        automatic_execution_performed: false,
        network_contacted: false,
        provider_contacted: false,
    };
    let clock_samples = [30_i64, 40_i64]
        .into_iter()
        .enumerate()
        .map(|(index, offset)| PrivateClockSample {
            schema_version: PRIVATE_CLOCK_SAMPLE_SCHEMA.to_owned(),
            sample_id: format!("rt0-windows-clock-sample-{}", index + 1),
            backend_id: clock_monitor_policy.backend_id.clone(),
            monitor_implementation_sha256: clock_monitor_policy
                .monitor_implementation_sha256
                .clone(),
            observed_utc_unix_nanos: base_utc_unix_nanos + offset,
            clock: Rt0ReferenceClockObservation {
                status: Rt0ClockMonitorStatus::Synchronized,
                utc_source: "windows-system-time".to_owned(),
                monotonic_source: "rust-std-instant".to_owned(),
                offset_micros: Some(1),
                uncertainty_micros: Some(1),
                last_success_age_millis: Some(1),
                sleep_resume_generation: 0,
                sleep_resume_observed: false,
            },
            monitor_mutation_performed: false,
            network_contacted: false,
            provider_contacted: false,
        })
        .collect();
    Ok(PrivateVerifierInput {
        schema_version: PRIVATE_INPUT_SCHEMA.to_owned(),
        input_id: "rt0-windows-verifier-fixture".to_owned(),
        remediation_plan,
        rollback_plan,
        sync_policy,
        backup_policy,
        acl_policy,
        clock_monitor_policy,
        change_record,
        clock_samples,
    })
}

fn repeated_hash(value: char) -> String {
    std::iter::repeat_n(value, 64).collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use eew_core::{
        Rt0WindowsAclVerificationBackend, Rt0WindowsBackupInventoryBackend,
        Rt0WindowsClockMonitorBackend, Rt0WindowsDirectoryFlushBackend,
        Rt0WindowsHostVerificationNoGoReason, Rt0WindowsIndexingBackend,
        Rt0WindowsSyncInventoryBackend, ValidatedRt0ReferenceHostProbeResult,
        prepare_rt0_windows_host_verification_registration,
    };
    #[cfg(windows)]
    use tempfile::tempdir;

    use crate::rt0_control_fuzz::windows_host_baseline_fixture;

    use super::*;

    fn fixture_and_registration(
        mutate: impl FnOnce(&mut PrivateVerifierInput),
    ) -> (
        ValidatedPrivateInput,
        ValidatedRt0WindowsHostVerificationRegistration,
    ) {
        let baseline = windows_host_baseline_fixture().expect("baseline fixture must exist");
        let frozen = baseline
            .record()
            .ended_utc_unix_nanos
            .checked_add(100)
            .expect("fixture UTC must fit");
        let mut input = private_input_fixture(frozen - 10).expect("private fixture must build");
        input.remediation_plan.baseline_probe_result_sha256 = baseline.canonical_sha256().to_hex();
        input.change_record.baseline_probe_result_sha256 = baseline.canonical_sha256().to_hex();
        input.clock_samples.iter_mut().for_each(|sample| {
            sample.clock.utc_source = baseline.record().clock_profile.utc_source.clone();
            sample.clock.monotonic_source =
                baseline.record().clock_profile.monotonic_source.clone();
        });
        mutate(&mut input);
        input.rollback_plan.remediation_plan_sha256 =
            hash_nested(&input.remediation_plan).expect("plan hash must build");
        input.change_record.remediation_plan_sha256 =
            input.rollback_plan.remediation_plan_sha256.clone();
        input.change_record.rollback_plan_sha256 =
            hash_nested(&input.rollback_plan).expect("rollback hash must build");
        let registration = registration(&baseline, &input, frozen);
        let bytes = canonical_json(&input, "private fixture").expect("fixture must serialize");
        let input = verify_private_input_bytes(&bytes, &registration)
            .expect("private fixture must strictly verify");
        (input, registration)
    }

    fn registration(
        baseline: &ValidatedRt0ReferenceHostProbeResult,
        input: &PrivateVerifierInput,
        frozen: i64,
    ) -> ValidatedRt0WindowsHostVerificationRegistration {
        prepare_rt0_windows_host_verification_registration(
            Rt0WindowsHostVerificationRegistration {
                schema_version: RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_SCHEMA.to_owned(),
                registration_id: "rt0-windows-verifier-registration-fixture".to_owned(),
                frozen_utc_unix_nanos: frozen,
                baseline_probe_result_sha256: baseline.canonical_sha256().to_hex(),
                baseline_run_id: baseline.record().run_id.clone(),
                baseline_source_commit: baseline.record().source_commit.clone(),
                baseline_source_tree: baseline.record().source_tree.clone(),
                baseline_private_evidence_sha256: baseline.record().private_evidence_sha256.clone(),
                baseline_host_profile_sha256: baseline.record().host_profile_sha256.clone(),
                baseline_clock_profile_sha256: baseline.record().clock_profile_sha256.clone(),
                baseline_observation_chain_sha256: baseline
                    .record()
                    .assessment
                    .observation_chain_sha256
                    .clone(),
                baseline_reasons: baseline.record().assessment.reasons.clone(),
                target_source_commit: input.remediation_plan.target_source_commit.clone(),
                target_source_tree: input.remediation_plan.target_source_tree.clone(),
                verifier_implementation_sha256: repeated_hash('9'),
                remediation_plan_sha256: hash_nested(&input.remediation_plan)
                    .expect("plan hash must build"),
                rollback_plan_sha256: hash_nested(&input.rollback_plan)
                    .expect("rollback hash must build"),
                directory_flush_backend:
                    Rt0WindowsDirectoryFlushBackend::Win32GenericWriteFlushFileBuffersV1,
                sync_inventory_backend:
                    Rt0WindowsSyncInventoryBackend::CloudFilesAndProtectedPolicyV1,
                sync_policy_sha256: hash_nested(&input.sync_policy)
                    .expect("sync policy hash must build"),
                backup_inventory_backend:
                    Rt0WindowsBackupInventoryBackend::ProtectedOwnedBackupInventoryV1,
                backup_policy_sha256: hash_nested(&input.backup_policy)
                    .expect("backup policy hash must build"),
                indexing_backend: Rt0WindowsIndexingBackend::NotContentIndexedAttributeV1,
                acl_verification_backend:
                    Rt0WindowsAclVerificationBackend::ProtectedExplicitAllowlistV1,
                acl_policy_sha256: hash_nested(&input.acl_policy)
                    .expect("ACL policy hash must build"),
                clock_monitor_backend: Rt0WindowsClockMonitorBackend::StructuredExternalMonitorV1,
                clock_monitor_backend_id: input.clock_monitor_policy.backend_id.clone(),
                clock_monitor_policy_sha256: hash_nested(&input.clock_monitor_policy)
                    .expect("clock policy hash must build"),
                utc_source: baseline.record().clock_profile.utc_source.clone(),
                monotonic_source: baseline.record().clock_profile.monotonic_source.clone(),
                valid_offset_max_micros: baseline.record().clock_profile.valid_offset_max_micros,
                uncertainty_max_micros: baseline.record().clock_profile.uncertainty_max_micros,
                holdover_max_millis: baseline.record().clock_profile.holdover_max_millis,
                maximum_observation_gap_millis: baseline
                    .record()
                    .clock_profile
                    .maximum_observation_gap_millis,
                maximum_cross_domain_delta_micros: baseline
                    .record()
                    .clock_profile
                    .maximum_cross_domain_delta_micros,
                required_observations: 2,
                automatic_mutation_authorized: false,
                network_contact_authorized: false,
                provider_contact_authorized: false,
                claims: Rt0ClaimLimits::conservative(),
            },
            baseline,
        )
        .expect("registration fixture must validate")
    }

    fn private_observation(
        input: &ValidatedPrivateInput,
        sequence: usize,
    ) -> PrivatePlatformObservation {
        let clock_sample = input.record.clock_samples[sequence - 1].clone();
        PrivatePlatformObservation {
            sequence: u64::try_from(sequence).unwrap(),
            observed_utc_unix_nanos: clock_sample.observed_utc_unix_nanos + 1,
            observed_monotonic_nanos: u64::try_from(sequence).unwrap(),
            root_collector_status: PrivateCollectorStatus::Complete,
            runtime_sid: Some(input.record.acl_policy.runtime_sid.clone()),
            root_facts: input
                .record
                .acl_policy
                .roots
                .iter()
                .map(|policy| PowerShellRootFacts {
                    root: policy.root,
                    path: policy.path.clone(),
                    directory_flush_supported: true,
                    attributes: FILE_ATTRIBUTE_NOT_CONTENT_INDEXED,
                    acl_sddl: "O:SYD:PAI(A;OICI;FA;;;SY)".to_owned(),
                    acl_owner_sid: policy.owner_sid.clone(),
                    acl_inheritance_protected: true,
                    acl_rules: policy.expected_rules.clone(),
                })
                .collect(),
            cloud_files_inventory_status: PrivateCollectorStatus::Complete,
            registered_cloud_sync_roots: Vec::new(),
            declared_non_cloud_sync_roots: Vec::new(),
            owned_backup_roots: Vec::new(),
            clock_sample,
            change_record_acceptable: true,
        }
    }

    #[test]
    fn protected_input_is_canonical_hash_bound_and_authority_free() {
        let (input, registration) = fixture_and_registration(|_| {});
        assert_eq!(
            input.remediation_plan_sha256,
            registration.record().remediation_plan_sha256
        );
        assert_eq!(
            input.clock_policy_sha256,
            registration.record().clock_monitor_policy_sha256
        );
        let bytes = canonical_json(&input.record, "private fixture").unwrap();
        assert!(verify_private_input_bytes(&bytes, &registration).is_ok());

        let mut noncanonical = bytes.clone();
        noncanonical.push(b'\n');
        assert!(verify_private_input_bytes(&noncanonical, &registration).is_err());

        let mut unknown: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        unknown
            .as_object_mut()
            .unwrap()
            .insert("unknown".to_owned(), serde_json::Value::Bool(true));
        assert!(
            verify_private_input_bytes(&serde_json::to_vec(&unknown).unwrap(), &registration)
                .is_err()
        );

        let mut authority = input.record.clone();
        authority.clock_monitor_policy.network_queries_authorized = true;
        assert!(
            decode_private_input(&canonical_json(&authority, "authority fixture").unwrap())
                .is_err()
        );
    }

    #[test]
    fn exact_synthetic_platform_facts_yield_only_ready_for_reprobe() {
        let (input, registration) = fixture_and_registration(|_| {});
        let observations = [1_usize, 2]
            .into_iter()
            .map(|sequence| {
                let private = private_observation(&input, sequence);
                let redacted = build_redacted_observation(
                    &registration,
                    &input,
                    &private,
                    &registration.record().verifier_implementation_sha256,
                )
                .unwrap();
                prepare_rt0_windows_host_verification_observation(redacted, &registration).unwrap()
            })
            .collect::<Vec<_>>();
        let assessment =
            assess_rt0_windows_host_verification(&registration, &observations).unwrap();
        assert_eq!(
            assessment.verdict,
            Rt0WindowsHostVerificationVerdict::ReadyForReprobe
        );
        assert!(assessment.reasons.is_empty());
        let bytes = canonical_json(observations[0].record(), "redacted observation").unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("C:\\"));
        assert!(!String::from_utf8_lossy(&bytes).contains("S-1-"));
    }

    #[test]
    fn failed_change_and_missing_facts_remain_typed_no_go() {
        let (failed_input, failed_registration) = fixture_and_registration(|input| {
            input.change_record.outcomes[0].disposition = PrivateChangeDisposition::Failed;
            input.change_record.outcomes[0].after_state_sha256 = repeated_hash('f');
        });
        let mut failed_private = private_observation(&failed_input, 1);
        failed_private.change_record_acceptable = false;
        let failed = build_redacted_observation(
            &failed_registration,
            &failed_input,
            &failed_private,
            &failed_registration.record().verifier_implementation_sha256,
        )
        .unwrap();
        assert_eq!(
            failed.probe_failure,
            Some(Rt0WindowsHostVerificationProbeFailure::FilesystemFactsUnavailable)
        );
        assert!(!failed.sync_inventory_complete);
        assert!(!failed.acl_least_privilege_verified);

        let (backup_input, backup_registration) = fixture_and_registration(|input| {
            input.backup_policy.owned_inventory_complete = false;
        });
        let backup_private = private_observation(&backup_input, 1);
        let backup = build_redacted_observation(
            &backup_registration,
            &backup_input,
            &backup_private,
            &backup_registration.record().verifier_implementation_sha256,
        )
        .unwrap();
        assert!(!backup.backup_inventory_complete);
        assert!(!backup.roots_excluded_from_owned_backup_sets);

        let (input, registration) = fixture_and_registration(|_| {});
        let observations = [1_usize, 2]
            .into_iter()
            .map(|sequence| {
                let mut private = private_observation(&input, sequence);
                private.observed_utc_unix_nanos = private.clock_sample.observed_utc_unix_nanos - 1;
                private.root_facts[0].directory_flush_supported = false;
                private.root_facts[0].attributes = 0;
                private.root_facts[0].acl_inheritance_protected = false;
                let mut unexpected = private.root_facts[0].acl_rules[0].clone();
                unexpected.sid = "S-1-5-21-2000".to_owned();
                private.root_facts[0].acl_rules.push(unexpected);
                private.root_facts[0].acl_rules.sort();
                if sequence == 1 {
                    private.cloud_files_inventory_status = PrivateCollectorStatus::Unavailable;
                } else {
                    private.registered_cloud_sync_roots =
                        vec![input.record.sync_policy.roots[0].path.clone()];
                }
                let redacted = build_redacted_observation(
                    &registration,
                    &input,
                    &private,
                    &registration.record().verifier_implementation_sha256,
                )
                .unwrap();
                prepare_rt0_windows_host_verification_observation(redacted, &registration).unwrap()
            })
            .collect::<Vec<_>>();
        let assessment =
            assess_rt0_windows_host_verification(&registration, &observations).unwrap();
        assert_eq!(assessment.verdict, Rt0WindowsHostVerificationVerdict::NoGo);
        assert!(
            assessment
                .reasons
                .contains(&Rt0WindowsHostVerificationNoGoReason::ProbeFailure)
        );
        assert!(
            assessment
                .reasons
                .contains(&Rt0WindowsHostVerificationNoGoReason::SyncInventoryUnavailable)
        );
        assert!(
            assessment
                .reasons
                .contains(&Rt0WindowsHostVerificationNoGoReason::ClockMonitorUnavailable)
        );
        for reason in [
            Rt0WindowsHostVerificationNoGoReason::DirectoryFlushUnavailable,
            Rt0WindowsHostVerificationNoGoReason::RootInsideSyncRoot,
            Rt0WindowsHostVerificationNoGoReason::IndexingEnabled,
            Rt0WindowsHostVerificationNoGoReason::UnsafeAclInheritance,
            Rt0WindowsHostVerificationNoGoReason::AclLeastPrivilegeUnverified,
            Rt0WindowsHostVerificationNoGoReason::AclAuthorizedReadersUnverified,
        ] {
            assert!(assessment.reasons.contains(&reason));
        }
    }

    #[test]
    fn deterministic_private_fuzz_fixture_reaches_success_path() {
        let fixture = private_input_fixture(1_800_000_000_000_000_000).unwrap();
        assert!(
            fixture
                .sync_policy
                .roots
                .iter()
                .all(|root| Path::new(&root.path).is_absolute())
        );
        let bytes = canonical_json(&fixture, "private fuzz fixture").unwrap();
        assert!(decode_private_input(&bytes).is_ok());
        exercise_fuzz_input(b"fixture");
        exercise_fuzz_input(b"fixture\0\0x");
        exercise_fuzz_input(b"{");
    }

    #[test]
    fn synthetic_fixture_does_not_admit_relative_protected_paths() {
        let mut fixture = private_input_fixture(1_800_000_000_000_000_000).unwrap();
        fixture.sync_policy.roots[0].path = "relative-private-root".to_owned();
        let bytes = canonical_json(&fixture, "relative-path fixture").unwrap();
        let error = decode_private_input(&bytes).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("a protected path must be absolute")
        );
    }

    #[cfg(windows)]
    #[test]
    fn real_windows_read_only_collector_flushes_disposable_roots() {
        let directory = tempdir().unwrap();
        let roots: Vec<_> = ROOTS
            .iter()
            .enumerate()
            .map(|(index, root)| {
                let path = directory.path().join(format!("root-{index}"));
                fs::create_dir(&path).unwrap();
                let canonical = fs::canonicalize(path).unwrap();
                PrivateRootBinding {
                    root: *root,
                    path: crate::rt0_reference_host_probe::windows_shell_path(&canonical).unwrap(),
                }
            })
            .collect();
        let snapshot = collect_windows_root_facts_detailed(&roots)
            .expect("collector must return a valid protected snapshot");
        assert_eq!(snapshot.roots.len(), ROOTS.len());
        assert!(
            snapshot
                .roots
                .iter()
                .all(|root| root.directory_flush_supported && !root.acl_rules.is_empty())
        );

        let (sync_status, sync_roots) = collect_registered_sync_roots();
        assert_eq!(sync_status, PrivateCollectorStatus::Complete);
        assert!(sync_roots.len() <= MAX_POLICY_ROOTS);
        assert!(sync_roots.iter().all(|root| Path::new(root).is_absolute()));
    }
}
