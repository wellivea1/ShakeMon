use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use eew_capture::{
    CAPTURE_ENVELOPE_PREFIX_BYTES, MAX_CAPTURE_HEADER_BYTES, MAX_CAPTURE_MANIFEST_BYTES,
    MAX_CAPTURE_PAYLOAD_BYTES,
};
use eew_core::{
    GROUNDWORK_ASYNC_WORKER_THREADS, MAX_CHANNEL_CAPACITY, MAX_QUEUED_PAYLOAD_BYTES,
    RELEASE_STAGE_ID,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::TaskError;

const INPUT_SCHEMA: &str = "eew.workload-profile-input/1";
const OUTPUT_SCHEMA: &str = "eew.workload-estimates/1";
const DEPLOYMENT_PROFILE: &str = "r0_local_single_host";
const INPUT_DIRECTORY: &str = "internal/workloads";
const REPORT_DIRECTORY: &str = "internal/evidence/reports";
const MAX_SCENARIOS: usize = 64;
const MAX_RECORDS_PER_SECOND: u64 = 100_000;
const MAX_DURATION_SECONDS: u64 = 7 * 24 * 60 * 60;

pub(crate) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let input_argument;
    let output_argument;
    match (
        arguments.next(),
        arguments.next(),
        arguments.next(),
        arguments.next(),
        arguments.next(),
    ) {
        (Some(input_flag), Some(input), Some(output_flag), Some(output), None)
            if input_flag == OsStr::new("--input") && output_flag == OsStr::new("--output") =>
        {
            input_argument = PathBuf::from(input);
            output_argument = PathBuf::from(output);
        }
        _ => return Err(usage()),
    }

    let input_path = validate_input_path(root, &input_argument)?;
    let output_path = validate_output_path(root, &output_argument)?;
    let input_bytes = fs::read(&input_path).map_err(|source| {
        TaskError::Workload(format!(
            "could not read workload input {}: {source}",
            input_path.display()
        ))
    })?;
    let input_text = std::str::from_utf8(&input_bytes)
        .map_err(|source| TaskError::Workload(format!("workload input is not UTF-8: {source}")))?;
    let input: WorkloadInput = toml::from_str(input_text).map_err(|source| {
        TaskError::Workload(format!(
            "could not parse workload input {}: {source}",
            input_path.display()
        ))
    })?;
    let report = build_report(
        &input,
        slash_path(&input_argument),
        canonical_lf_sha256(&input_bytes),
    )?;
    let mut encoded = serde_json::to_vec_pretty(&report).map_err(|source| {
        TaskError::Workload(format!("could not serialize workload report: {source}"))
    })?;
    encoded.push(b'\n');
    write_new_atomically(&output_path, &encoded)?;
    writeln!(
        std::io::stdout().lock(),
        "wrote {} synthetic workload estimates to {}",
        report.scenarios.len(),
        output_path.display()
    )
    .map_err(|source| TaskError::Workload(format!("could not write diagnostic: {source}")))?;
    Ok(())
}

fn usage() -> TaskError {
    TaskError::Workload(
        "usage: cargo xtask workload --input internal/workloads/<file>.toml --output internal/evidence/reports/<file>.json"
            .to_owned(),
    )
}

fn build_report(
    input: &WorkloadInput,
    input_path: String,
    input_sha256: String,
) -> Result<WorkloadReport, TaskError> {
    if input.schema_version != INPUT_SCHEMA {
        return Err(workload_error(format!(
            "unsupported workload input schema `{}`; expected `{INPUT_SCHEMA}`",
            input.schema_version
        )));
    }
    if input.release_stage != RELEASE_STAGE_ID {
        return Err(workload_error(format!(
            "workload release_stage `{}` does not match implemented stage `{RELEASE_STAGE_ID}`",
            input.release_stage
        )));
    }
    if input.deployment_profile != DEPLOYMENT_PROFILE {
        return Err(workload_error(format!(
            "unsupported deployment_profile `{}`; expected `{DEPLOYMENT_PROFILE}`",
            input.deployment_profile
        )));
    }
    if input.scenarios.is_empty() || input.scenarios.len() > MAX_SCENARIOS {
        return Err(workload_error(format!(
            "scenarios must contain between 1 and {MAX_SCENARIOS} entries"
        )));
    }

    let limits = implementation_limits()?;
    let mut identifiers = BTreeSet::new();
    let mut scenarios = Vec::with_capacity(input.scenarios.len());
    for scenario in &input.scenarios {
        validate_scenario(scenario, &limits)?;
        if !identifiers.insert(scenario.id.clone()) {
            return Err(workload_error(format!(
                "duplicate scenario id `{}`",
                scenario.id
            )));
        }
        scenarios.push(estimate_scenario(scenario, &limits)?);
    }

    Ok(WorkloadReport {
        schema_version: OUTPUT_SCHEMA,
        release_stage: RELEASE_STAGE_ID,
        deployment_profile: DEPLOYMENT_PROFILE,
        evidence_class: "synthetic_fault_injection",
        qualification: "integer sizing arithmetic for implemented R0 mechanics only; not a benchmark, provider workload, scientific result, operational capacity, or warning qualification",
        warning_capability: false,
        generator: "cargo xtask workload",
        input: InputEvidence {
            path: input_path,
            canonical_lf_sha256: input_sha256,
            schema_version: INPUT_SCHEMA,
        },
        deployment: DeploymentEstimate {
            topology: "single-host modular monolith",
            application_processes: 1,
            async_worker_threads: GROUNDWORK_ASYNC_WORKER_THREADS,
            serial_capture_consumers: 1,
            maximum_concurrent_capture_blocking_jobs: 1,
            provider_connections: 0,
            scientific_workers: 0,
            gpu_workers: 0,
            broker_nodes: 0,
            database_nodes: 0,
            user_interfaces: 0,
            queue_overflow_behavior: "try_send returns explicit backpressure; no record is silently dropped or accepted",
            queue_shutdown_behavior: "accepted capture work is drained before explicit shutdown acknowledgement",
            retention_policy: "none; fixtures are finite and operator-controlled; continuous capture is unauthorized",
            total_rss_bound: "unknown and not represented by capture-owned buffer arithmetic",
            cpu_capacity: "unknown; no throughput or utilization benchmark has been run",
        },
        implementation_limits: limits,
        scenarios,
        deferred_profiles: deferred_profiles(),
    })
}

fn validate_scenario(
    scenario: &ScenarioInput,
    limits: &ImplementationLimits,
) -> Result<(), TaskError> {
    validate_identifier(&scenario.id)?;
    validate_text(&scenario.id, "purpose", &scenario.purpose)?;
    if scenario.unknowns.is_empty() {
        return Err(scenario_error(
            &scenario.id,
            "unknowns must contain at least one explicit limitation",
        ));
    }
    for unknown in &scenario.unknowns {
        validate_text(&scenario.id, "unknowns", unknown)?;
    }
    if !(1..=MAX_RECORDS_PER_SECOND).contains(&scenario.records_per_second) {
        return Err(scenario_error(
            &scenario.id,
            format!("records_per_second must be between 1 and {MAX_RECORDS_PER_SECOND}"),
        ));
    }
    if !(1..=MAX_DURATION_SECONDS).contains(&scenario.duration_seconds) {
        return Err(scenario_error(
            &scenario.id,
            format!("duration_seconds must be between 1 and {MAX_DURATION_SECONDS}"),
        ));
    }
    if !(1..=limits.maximum_payload_bytes).contains(&scenario.payload_bytes) {
        return Err(scenario_error(
            &scenario.id,
            format!(
                "payload_bytes must be between 1 and {}",
                limits.maximum_payload_bytes
            ),
        ));
    }
    if !(1..=limits.maximum_channel_capacity).contains(&scenario.channel_capacity) {
        return Err(scenario_error(
            &scenario.id,
            format!(
                "channel_capacity must be between 1 and {}",
                limits.maximum_channel_capacity
            ),
        ));
    }
    let queued_payload_bytes = checked_mul(
        &scenario.id,
        "channel_capacity * payload_bytes",
        scenario.channel_capacity,
        scenario.payload_bytes,
    )?;
    if queued_payload_bytes > limits.maximum_queued_payload_bytes {
        return Err(scenario_error(
            &scenario.id,
            format!(
                "queue payload product is {queued_payload_bytes} bytes; maximum is {} bytes",
                limits.maximum_queued_payload_bytes
            ),
        ));
    }
    Ok(())
}

fn estimate_scenario(
    scenario: &ScenarioInput,
    limits: &ImplementationLimits,
) -> Result<ScenarioEstimate, TaskError> {
    let record_count = checked_mul(
        &scenario.id,
        "records_per_second * duration_seconds",
        scenario.records_per_second,
        scenario.duration_seconds,
    )?;
    let payload_volume_bytes = checked_mul(
        &scenario.id,
        "record_count * payload_bytes",
        record_count,
        scenario.payload_bytes,
    )?;
    let queue_payload_capacity_bytes = checked_mul(
        &scenario.id,
        "channel_capacity * payload_bytes",
        scenario.channel_capacity,
        scenario.payload_bytes,
    )?;
    let queue_plus_worker_and_envelope = checked_add(
        &scenario.id,
        "channel_capacity + two capture-owned payloads",
        scenario.channel_capacity,
        2,
    )?;
    let capture_payload_buffers = checked_mul(
        &scenario.id,
        "capture-owned payload copies",
        queue_plus_worker_and_envelope,
        scenario.payload_bytes,
    )?;
    let double_header = checked_mul(
        &scenario.id,
        "two maximum headers",
        limits.maximum_header_bytes,
        2,
    )?;
    let header_and_manifest = checked_add(
        &scenario.id,
        "maximum header plus manifest",
        limits.maximum_header_bytes,
        limits.maximum_manifest_bytes,
    )?;
    let serialization_workspace = double_header.max(header_and_manifest);
    let capture_owned_buffer_upper_bytes = checked_add(
        &scenario.id,
        "capture-owned payload and serialization buffers",
        checked_add(
            &scenario.id,
            "capture payload buffers plus prefix",
            capture_payload_buffers,
            limits.envelope_prefix_bytes,
        )?,
        serialization_workspace,
    )?;
    let final_storage_per_record_upper_bytes = checked_add(
        &scenario.id,
        "payload plus format-1 final overhead",
        scenario.payload_bytes,
        limits.final_storage_overhead_per_record_bytes,
    )?;
    let final_storage_upper_bytes = checked_mul(
        &scenario.id,
        "record_count * final bytes per record",
        record_count,
        final_storage_per_record_upper_bytes,
    )?;
    let final_file_count = checked_mul(
        &scenario.id,
        "record_count * two final files",
        record_count,
        limits.final_files_per_record,
    )?;

    Ok(ScenarioEstimate {
        id: scenario.id.clone(),
        purpose: scenario.purpose.clone(),
        status: "synthetic_arithmetic_only",
        inputs: ScenarioValues {
            records_per_second: scenario.records_per_second,
            duration_seconds: scenario.duration_seconds,
            payload_bytes: scenario.payload_bytes,
            channel_capacity: scenario.channel_capacity,
        },
        estimates: ScenarioValuesDerived {
            record_count,
            payload_volume_bytes,
            queue_payload_capacity_bytes,
            capture_owned_buffer_upper_bytes,
            final_storage_per_record_upper_bytes,
            final_storage_upper_bytes,
            final_file_count,
        },
        unknowns: scenario.unknowns.clone(),
    })
}

fn implementation_limits() -> Result<ImplementationLimits, TaskError> {
    let envelope_prefix_bytes = usize_to_u64(
        "CAPTURE_ENVELOPE_PREFIX_BYTES",
        CAPTURE_ENVELOPE_PREFIX_BYTES,
    )?;
    let maximum_header_bytes = usize_to_u64("MAX_CAPTURE_HEADER_BYTES", MAX_CAPTURE_HEADER_BYTES)?;
    let maximum_manifest_bytes =
        usize_to_u64("MAX_CAPTURE_MANIFEST_BYTES", MAX_CAPTURE_MANIFEST_BYTES)?;
    let final_storage_overhead_per_record_bytes = envelope_prefix_bytes
        .checked_add(maximum_header_bytes)
        .and_then(|value| value.checked_add(maximum_manifest_bytes))
        .ok_or_else(|| workload_error("format-1 storage overhead overflow"))?;
    Ok(ImplementationLimits {
        maximum_channel_capacity: usize_to_u64("MAX_CHANNEL_CAPACITY", MAX_CHANNEL_CAPACITY)?,
        maximum_payload_bytes: usize_to_u64(
            "MAX_CAPTURE_PAYLOAD_BYTES",
            MAX_CAPTURE_PAYLOAD_BYTES,
        )?,
        maximum_queued_payload_bytes: usize_to_u64(
            "MAX_QUEUED_PAYLOAD_BYTES",
            MAX_QUEUED_PAYLOAD_BYTES,
        )?,
        envelope_prefix_bytes,
        maximum_header_bytes,
        maximum_manifest_bytes,
        final_storage_overhead_per_record_bytes,
        final_files_per_record: 2,
    })
}

fn deferred_profiles() -> Vec<DeferredProfile> {
    vec![
        DeferredProfile {
            id: "future_regional_baseline",
            verdict: "insufficient_evidence",
            registered_definition: "1,000 stations; up to three components; mixed 50/100/200 sample/s; realistic miniSEED record lengths and compression; at least three providers; health plus one event",
            unknowns: vec![
                "region and providers are unselected",
                "recordization, compression, reconnect behavior, and byte rate are unmeasured",
                "reference hardware, CPU, RSS, disk, and retention rights are unselected",
            ],
        },
        DeferredProfile {
            id: "future_stress_profile",
            verdict: "insufficient_evidence",
            registered_definition: "5,000 three-component stations at 100 sample/s equivalent; provider reconnects; ten future hypotheses; UI/archive deprioritization; GPU failure",
            unknowns: vec![
                "no provider workload or scientific pipeline exists",
                "record rate, byte rate, compression, CPU, RSS, disk, and recovery behavior are unmeasured",
                "GPU, event-hypothesis, UI, and archive workers are not implemented in R0",
            ],
        },
    ]
}

fn validate_identifier(identifier: &str) -> Result<(), TaskError> {
    let mut characters = identifier.chars();
    let first = characters
        .next()
        .ok_or_else(|| workload_error("scenario id must not be empty"))?;
    if identifier.len() > 64
        || !first.is_ascii_lowercase()
        || !characters.all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '-' | '_')
        })
    {
        return Err(workload_error(format!(
            "invalid scenario id `{identifier}`; use 1-64 lowercase ASCII letters, digits, hyphens, or underscores, beginning with a letter"
        )));
    }
    Ok(())
}

fn validate_text(identifier: &str, field: &str, value: &str) -> Result<(), TaskError> {
    if value.is_empty() || value.trim() != value || value.len() > 1_024 {
        return Err(scenario_error(
            identifier,
            format!("{field} must be 1-1024 characters without surrounding whitespace"),
        ));
    }
    Ok(())
}

fn checked_add(identifier: &str, field: &str, left: u64, right: u64) -> Result<u64, TaskError> {
    left.checked_add(right).ok_or_else(|| {
        scenario_error(
            identifier,
            format!("arithmetic overflow while calculating {field}"),
        )
    })
}

fn checked_mul(identifier: &str, field: &str, left: u64, right: u64) -> Result<u64, TaskError> {
    left.checked_mul(right).ok_or_else(|| {
        scenario_error(
            identifier,
            format!("arithmetic overflow while calculating {field}"),
        )
    })
}

fn usize_to_u64(name: &str, value: usize) -> Result<u64, TaskError> {
    u64::try_from(value)
        .map_err(|_| workload_error(format!("implementation constant {name} does not fit u64")))
}

fn validate_input_path(root: &Path, requested: &Path) -> Result<PathBuf, TaskError> {
    validate_scoped_path(
        root,
        requested,
        INPUT_DIRECTORY,
        "workload input",
        "toml",
        true,
    )
}

fn validate_output_path(root: &Path, requested: &Path) -> Result<PathBuf, TaskError> {
    validate_scoped_path(
        root,
        requested,
        REPORT_DIRECTORY,
        "workload output",
        "json",
        false,
    )
}

fn validate_scoped_path(
    root: &Path,
    requested: &Path,
    directory: &str,
    kind: &str,
    extension: &str,
    must_exist: bool,
) -> Result<PathBuf, TaskError> {
    if requested.is_absolute() {
        return Err(workload_error(format!(
            "{kind} must be a repository-relative path"
        )));
    }
    if requested.extension() != Some(OsStr::new(extension)) {
        return Err(workload_error(format!(
            "{kind} must use the .{extension} extension"
        )));
    }
    let path = root.join(requested);
    let parent = path
        .parent()
        .ok_or_else(|| workload_error(format!("{kind} has no parent directory")))?;
    let expected = fs::canonicalize(root.join(directory))
        .map_err(|source| workload_error(format!("could not resolve {directory}: {source}")))?;
    let actual = fs::canonicalize(parent).map_err(|source| {
        workload_error(format!(
            "could not resolve {kind} directory {}: {source}",
            parent.display()
        ))
    })?;
    if actual != expected {
        return Err(workload_error(format!(
            "{kind} must be directly under {directory}"
        )));
    }
    if must_exist {
        let resolved = fs::canonicalize(&path).map_err(|source| {
            workload_error(format!(
                "could not resolve {kind} {}: {source}",
                path.display()
            ))
        })?;
        if resolved.parent() != Some(expected.as_path()) {
            return Err(workload_error(format!(
                "{kind} resolves outside {directory}"
            )));
        }
        let metadata = fs::symlink_metadata(&path).map_err(|source| {
            workload_error(format!(
                "could not inspect {kind} {}: {source}",
                path.display()
            ))
        })?;
        if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
            return Err(workload_error(format!("{kind} must be a regular file")));
        }
    }
    Ok(path)
}

fn write_new_atomically(path: &Path, contents: &[u8]) -> Result<(), TaskError> {
    if path.exists() {
        return Err(workload_error(format!(
            "refusing to replace existing immutable workload report {}",
            path.display()
        )));
    }
    let parent = path
        .parent()
        .ok_or_else(|| workload_error("workload output has no parent directory"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|source| {
        workload_error(format!(
            "could not create temporary workload report in {}: {source}",
            parent.display()
        ))
    })?;
    temporary.write_all(contents).map_err(|source| {
        workload_error(format!(
            "could not write temporary workload report: {source}"
        ))
    })?;
    temporary.as_file().sync_all().map_err(|source| {
        workload_error(format!(
            "could not sync temporary workload report: {source}"
        ))
    })?;
    temporary.persist_noclobber(path).map_err(|error| {
        workload_error(format!(
            "could not finalize immutable workload report {}: {}",
            path.display(),
            error.error
        ))
    })?;
    Ok(())
}

fn canonical_lf_sha256(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'\r' && bytes.get(cursor + 1) == Some(&b'\n') {
            digest.update(b"\n");
            cursor += 2;
        } else {
            digest.update([bytes[cursor]]);
            cursor += 1;
        }
    }
    hex::encode(digest.finalize())
}

fn slash_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn scenario_error(identifier: &str, message: impl std::fmt::Display) -> TaskError {
    workload_error(format!("scenario `{identifier}`: {message}"))
}

fn workload_error(message: impl Into<String>) -> TaskError {
    TaskError::Workload(message.into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkloadInput {
    schema_version: String,
    release_stage: String,
    deployment_profile: String,
    scenarios: Vec<ScenarioInput>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScenarioInput {
    id: String,
    purpose: String,
    records_per_second: u64,
    duration_seconds: u64,
    payload_bytes: u64,
    channel_capacity: u64,
    unknowns: Vec<String>,
}

#[derive(Debug, Serialize)]
struct WorkloadReport {
    schema_version: &'static str,
    release_stage: &'static str,
    deployment_profile: &'static str,
    evidence_class: &'static str,
    qualification: &'static str,
    warning_capability: bool,
    generator: &'static str,
    input: InputEvidence,
    deployment: DeploymentEstimate,
    implementation_limits: ImplementationLimits,
    scenarios: Vec<ScenarioEstimate>,
    deferred_profiles: Vec<DeferredProfile>,
}

#[derive(Debug, Serialize)]
struct InputEvidence {
    path: String,
    canonical_lf_sha256: String,
    schema_version: &'static str,
}

#[derive(Debug, Serialize)]
struct DeploymentEstimate {
    topology: &'static str,
    application_processes: u64,
    async_worker_threads: usize,
    serial_capture_consumers: u64,
    maximum_concurrent_capture_blocking_jobs: u64,
    provider_connections: u64,
    scientific_workers: u64,
    gpu_workers: u64,
    broker_nodes: u64,
    database_nodes: u64,
    user_interfaces: u64,
    queue_overflow_behavior: &'static str,
    queue_shutdown_behavior: &'static str,
    retention_policy: &'static str,
    total_rss_bound: &'static str,
    cpu_capacity: &'static str,
}

#[derive(Clone, Debug, Serialize)]
struct ImplementationLimits {
    maximum_channel_capacity: u64,
    maximum_payload_bytes: u64,
    maximum_queued_payload_bytes: u64,
    envelope_prefix_bytes: u64,
    maximum_header_bytes: u64,
    maximum_manifest_bytes: u64,
    final_storage_overhead_per_record_bytes: u64,
    final_files_per_record: u64,
}

#[derive(Debug, Serialize)]
struct ScenarioEstimate {
    id: String,
    purpose: String,
    status: &'static str,
    inputs: ScenarioValues,
    estimates: ScenarioValuesDerived,
    unknowns: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ScenarioValues {
    records_per_second: u64,
    duration_seconds: u64,
    payload_bytes: u64,
    channel_capacity: u64,
}

#[derive(Debug, Serialize)]
struct ScenarioValuesDerived {
    record_count: u64,
    payload_volume_bytes: u64,
    queue_payload_capacity_bytes: u64,
    capture_owned_buffer_upper_bytes: u64,
    final_storage_per_record_upper_bytes: u64,
    final_storage_upper_bytes: u64,
    final_file_count: u64,
}

#[derive(Debug, Serialize)]
struct DeferredProfile {
    id: &'static str,
    verdict: &'static str,
    registered_definition: &'static str,
    unknowns: Vec<&'static str>,
}

#[cfg(test)]
mod tests {
    use crate::TaskError;

    use super::{
        ImplementationLimits, ScenarioInput, checked_mul, estimate_scenario, implementation_limits,
        validate_identifier, validate_scenario,
    };

    #[test]
    fn exact_queue_admission_boundary_is_accepted() -> Result<(), TaskError> {
        let limits = implementation_limits()?;
        let scenario = ScenarioInput {
            id: "exact_boundary".to_owned(),
            purpose: "Exercise the exact admitted queue payload product.".to_owned(),
            records_per_second: 1,
            duration_seconds: 1,
            payload_bytes: 16 * 1024 * 1024,
            channel_capacity: 16,
            unknowns: vec!["This is arithmetic, not a provider rate.".to_owned()],
        };
        validate_scenario(&scenario, &limits)?;
        let estimate = estimate_scenario(&scenario, &limits)?;
        assert_eq!(
            estimate.estimates.queue_payload_capacity_bytes,
            limits.maximum_queued_payload_bytes
        );
        Ok(())
    }

    #[test]
    fn queue_product_above_admission_boundary_is_rejected() -> Result<(), TaskError> {
        let limits = implementation_limits()?;
        let scenario = ScenarioInput {
            id: "above_boundary".to_owned(),
            purpose: "Exercise rejection above the queue payload ceiling.".to_owned(),
            records_per_second: 1,
            duration_seconds: 1,
            payload_bytes: 16 * 1024 * 1024,
            channel_capacity: 17,
            unknowns: vec!["This is arithmetic, not a provider rate.".to_owned()],
        };
        assert!(validate_scenario(&scenario, &limits).is_err());
        Ok(())
    }

    #[test]
    fn arithmetic_overflow_is_explicit() {
        assert!(checked_mul("overflow", "test", u64::MAX, 2).is_err());
    }

    #[test]
    fn scenario_identifiers_are_stable_ascii() {
        assert!(validate_identifier("fixture_one").is_ok());
        assert!(validate_identifier("Fixture One").is_err());
        assert!(validate_identifier("1fixture").is_err());
    }

    #[test]
    fn storage_arithmetic_matches_format_constants() -> Result<(), TaskError> {
        let limits: ImplementationLimits = implementation_limits()?;
        assert_eq!(limits.final_storage_overhead_per_record_bytes, 131_094);
        Ok(())
    }
}
