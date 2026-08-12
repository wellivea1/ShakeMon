use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::TaskError;

const SOURCE_SCHEMA: &str = "eew.gate-registry-source/1";
const OUTPUT_SCHEMA: &str = "eew.gate-registry/1";
const REGISTRATION_SCHEMA: &str = "eew.gate-registration/1";
const RESULT_SCHEMA: &str = "eew.gate-result/1";
const ACCESS_EVENT_SCHEMA: &str = "eew.gate-access-event/1";
const REGISTRY_ID: &str = "iteration-0-provisional-gates-v1";
const FREEZE_STATE: &str = "provisional_unfrozen";
const INPUT_DIRECTORY: &str = "internal/gates";
const REPORT_DIRECTORY: &str = "internal/evidence/reports";
const CANONICAL_SOURCE_PATH: &str = "internal/planning/02-evaluation-goals.md";
const REGISTRATION_SCHEMA_PATH: &str = "internal/gates/schemas/gate-registration-v1.schema.json";
const RESULT_SCHEMA_PATH: &str = "internal/gates/schemas/gate-result-v1.schema.json";
const ACCESS_EVENT_SCHEMA_PATH: &str = "internal/gates/schemas/gate-access-event-v1.schema.json";
const REGISTRATION_SCHEMA_ID: &str = "urn:eew:schema:gate-registration:1";
const RESULT_SCHEMA_ID: &str = "urn:eew:schema:gate-result:1";
const ACCESS_EVENT_SCHEMA_ID: &str = "urn:eew:schema:gate-access-event:1";
const JSON_SCHEMA_DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";
const EXPECTED_GATE_COUNT: usize = 73;
const EXPECTED_GROUPS: [(&str, u16); 7] = [
    ("DP", 16),
    ("PK", 8),
    ("AS", 11),
    ("LO", 10),
    ("MG", 11),
    ("GM", 10),
    ("WT", 7),
];
const ENGINEERING_ONLY: &[GateClass] = &[GateClass::Engineering];
const RESEARCH_ONLY: &[GateClass] = &[GateClass::Research];
const CANDIDATE_ONLY: &[GateClass] = &[GateClass::Candidate];
const SENTINEL_ONLY: &[GateClass] = &[GateClass::Sentinel];
const ENGINEERING_RESEARCH: &[GateClass] = &[GateClass::Engineering, GateClass::Research];
const SENTINEL_RESEARCH: &[GateClass] = &[GateClass::Sentinel, GateClass::Research];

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

    let input_path = validate_scoped_path(
        root,
        &input_argument,
        INPUT_DIRECTORY,
        "gate-registry input",
        "toml",
        true,
    )?;
    let output_path = validate_scoped_path(
        root,
        &output_argument,
        REPORT_DIRECTORY,
        "gate-registry output",
        "json",
        false,
    )?;
    let input_bytes = read_file(&input_path, "gate-registry input")?;
    let input_text = std::str::from_utf8(&input_bytes)
        .map_err(|source| gates_error(format!("gate-registry input is not UTF-8: {source}")))?;
    let source: RegistrySource = toml::from_str(input_text).map_err(|source| {
        gates_error(format!(
            "could not parse gate-registry input {}: {source}",
            input_path.display()
        ))
    })?;
    let report = build_report(
        root,
        source,
        slash_path(&input_argument),
        canonical_lf_sha256(&input_bytes),
    )?;
    let mut encoded = serde_json::to_vec_pretty(&report)
        .map_err(|source| gates_error(format!("could not serialize gate registry: {source}")))?;
    encoded.push(b'\n');
    write_new_atomically(&output_path, &encoded)?;
    writeln!(
        std::io::stdout().lock(),
        "wrote {} provisional gate entries to {}",
        report.summary.total_gate_count,
        output_path.display()
    )
    .map_err(|source| gates_error(format!("could not write diagnostic: {source}")))?;
    Ok(())
}

fn usage() -> TaskError {
    gates_error(
        "usage: cargo xtask gates --input internal/gates/<file>.toml --output internal/evidence/reports/<file>.json",
    )
}

fn build_report(
    root: &Path,
    source: RegistrySource,
    input_path: String,
    input_sha256: String,
) -> Result<GateRegistry, TaskError> {
    if source.schema_version != SOURCE_SCHEMA {
        return Err(gates_error(format!(
            "unsupported gate-registry source schema `{}`; expected `{SOURCE_SCHEMA}`",
            source.schema_version
        )));
    }
    if source.registry_id != REGISTRY_ID {
        return Err(gates_error(format!(
            "unsupported registry_id `{}`; expected `{REGISTRY_ID}`",
            source.registry_id
        )));
    }
    if source.release_stage != eew_core::RELEASE_STAGE_ID {
        return Err(gates_error(format!(
            "registry release_stage `{}` does not match `{}`",
            source.release_stage,
            eew_core::RELEASE_STAGE_ID
        )));
    }
    if source.freeze_state != FREEZE_STATE {
        return Err(gates_error(format!(
            "registry freeze_state must remain `{FREEZE_STATE}` in this inventory"
        )));
    }
    if source.expected_gate_count != EXPECTED_GATE_COUNT {
        return Err(gates_error(format!(
            "expected_gate_count must be {EXPECTED_GATE_COUNT}, not {}",
            source.expected_gate_count
        )));
    }
    validate_exact_path(
        "canonical_source_path",
        &source.canonical_source_path,
        CANONICAL_SOURCE_PATH,
    )?;
    validate_exact_path(
        "registration_schema_path",
        &source.registration_schema_path,
        REGISTRATION_SCHEMA_PATH,
    )?;
    validate_exact_path(
        "result_schema_path",
        &source.result_schema_path,
        RESULT_SCHEMA_PATH,
    )?;
    validate_exact_path(
        "access_event_schema_path",
        &source.access_event_schema_path,
        ACCESS_EVENT_SCHEMA_PATH,
    )?;
    validate_gate_entries(&source.gates)?;

    let canonical_source =
        read_evidence_file(root, CANONICAL_SOURCE_PATH, "canonical evaluation source")?;
    if source.canonical_source_sha256 != canonical_source.canonical_lf_sha256 {
        return Err(gates_error(format!(
            "canonical source hash drift: input records {}, observed {}",
            source.canonical_source_sha256, canonical_source.canonical_lf_sha256
        )));
    }
    let schemas = SchemaEvidenceSet {
        registration: read_schema(
            root,
            REGISTRATION_SCHEMA_PATH,
            REGISTRATION_SCHEMA_ID,
            REGISTRATION_SCHEMA,
        )?,
        result: read_schema(root, RESULT_SCHEMA_PATH, RESULT_SCHEMA_ID, RESULT_SCHEMA)?,
        access_event: read_schema(
            root,
            ACCESS_EVENT_SCHEMA_PATH,
            ACCESS_EVENT_SCHEMA_ID,
            ACCESS_EVENT_SCHEMA,
        )?,
    };

    let summary = summarize(&source.gates);
    let gates = source.gates.into_iter().map(expand_gate).collect();
    Ok(GateRegistry {
        schema_version: OUTPUT_SCHEMA,
        registry_id: REGISTRY_ID,
        release_stage: eew_core::RELEASE_STAGE_ID,
        registry_status: FREEZE_STATE,
        qualification: "complete provisional inventory only; no gate is frozen, executed, passed, or scientifically or operationally qualified",
        warning_capability: false,
        generator: "cargo xtask gates",
        source_evidence: SourceEvidence {
            registry_input: FileEvidence {
                path: input_path,
                canonical_lf_sha256: input_sha256,
            },
            canonical_evaluation_plan: canonical_source,
            schemas,
        },
        summary,
        freeze_policy: freeze_policy(),
        verdict_policies: verdict_policies(),
        gates,
    })
}

fn validate_gate_entries(gates: &[GateInput]) -> Result<(), TaskError> {
    if gates.len() != EXPECTED_GATE_COUNT {
        return Err(gates_error(format!(
            "gate inventory contains {} entries; expected {EXPECTED_GATE_COUNT}",
            gates.len()
        )));
    }
    let expected = expected_gate_ids();
    let mut observed = BTreeSet::new();
    for (position, (gate, expected_id)) in gates.iter().zip(expected.iter()).enumerate() {
        if !observed.insert(gate.gate_id.as_str()) {
            return Err(gates_error(format!("duplicate gate id `{}`", gate.gate_id)));
        }
        if gate.gate_id.as_str() != expected_id {
            return Err(gates_error(format!(
                "gate position {} is `{}`; expected `{expected_id}`",
                position + 1,
                gate.gate_id
            )));
        }
        validate_gate(gate)?;
    }
    Ok(())
}

fn validate_gate(gate: &GateInput) -> Result<(), TaskError> {
    validate_text(&gate.gate_id, "metric", &gate.metric)?;
    validate_text(
        &gate.gate_id,
        "provisional_target",
        &gate.provisional_target,
    )?;
    validate_text(&gate.gate_id, "source_section", &gate.source_section)?;
    let expected_classes = expected_classes(&gate.gate_id)?;
    if gate.classes.as_slice() != expected_classes {
        return Err(gate_error(
            &gate.gate_id,
            format!(
                "classes {:?} do not match canonical assignment {:?}",
                gate.classes, expected_classes
            ),
        ));
    }
    match (gate.classes.len(), gate.classification_issue.as_deref()) {
        (1, None) => Ok(()),
        (1, Some(_)) => Err(gate_error(
            &gate.gate_id,
            "single-class gate must not claim a classification issue",
        )),
        (2, Some(issue)) => validate_text(&gate.gate_id, "classification_issue", issue),
        (2, None) => Err(gate_error(
            &gate.gate_id,
            "mixed-class gate requires classification_issue",
        )),
        _ => Err(gate_error(
            &gate.gate_id,
            "gate must contain one class, or exactly two canonical unresolved classes",
        )),
    }
}

fn expected_gate_ids() -> Vec<String> {
    let mut ids = Vec::with_capacity(EXPECTED_GATE_COUNT);
    for (prefix, maximum) in EXPECTED_GROUPS {
        for number in 1..=maximum {
            ids.push(format!("{prefix}-{number}"));
        }
    }
    ids
}

fn expected_classes(gate_id: &str) -> Result<&'static [GateClass], TaskError> {
    let (prefix, number) = parse_gate_id(gate_id)?;
    match (prefix, number) {
        ("DP", 1..=15) | ("MG", 9) | ("WT", 5) => Ok(ENGINEERING_ONLY),
        ("DP", 16) => Ok(CANDIDATE_ONLY),
        ("PK", 1..=7)
        | ("AS", 1 | 2 | 4 | 5 | 6 | 8 | 9)
        | ("LO", 1..=8)
        | ("MG", 1..=4 | 7 | 8)
        | ("GM", 1..=8)
        | ("WT", 1..=4) => Ok(RESEARCH_ONLY),
        ("PK", 8)
        | ("AS", 3 | 10 | 11)
        | ("LO", 9 | 10)
        | ("MG", 10 | 11)
        | ("GM", 9 | 10)
        | ("WT", 6 | 7) => Ok(SENTINEL_ONLY),
        ("AS", 7) => Ok(ENGINEERING_RESEARCH),
        ("MG", 5 | 6) => Ok(SENTINEL_RESEARCH),
        _ => Err(gate_error(gate_id, "id is outside the canonical gate set")),
    }
}

fn parse_gate_id(gate_id: &str) -> Result<(&str, u16), TaskError> {
    let (prefix, number) = gate_id
        .split_once('-')
        .ok_or_else(|| gate_error(gate_id, "id has no prefix separator"))?;
    let number = number
        .parse::<u16>()
        .map_err(|source| gate_error(gate_id, format!("invalid numeric suffix: {source}")))?;
    Ok((prefix, number))
}

fn validate_text(gate_id: &str, field: &str, value: &str) -> Result<(), TaskError> {
    if value.is_empty() || value.trim() != value || value.len() > 1_024 {
        return Err(gate_error(
            gate_id,
            format!("{field} must be 1-1024 characters without surrounding whitespace"),
        ));
    }
    Ok(())
}

fn validate_exact_path(field: &str, observed: &str, expected: &str) -> Result<(), TaskError> {
    if observed == expected {
        Ok(())
    } else {
        Err(gates_error(format!(
            "{field} must be `{expected}`, not `{observed}`"
        )))
    }
}

fn read_evidence_file(root: &Path, relative: &str, kind: &str) -> Result<FileEvidence, TaskError> {
    let path = root.join(relative);
    let bytes = read_file(&path, kind)?;
    Ok(FileEvidence {
        path: relative.to_owned(),
        canonical_lf_sha256: canonical_lf_sha256(&bytes),
    })
}

fn read_schema(
    root: &Path,
    relative: &str,
    expected_id: &str,
    schema_version: &'static str,
) -> Result<SchemaEvidence, TaskError> {
    let path = root.join(relative);
    let bytes = read_file(&path, "gate JSON Schema")?;
    let probe: SchemaProbe = serde_json::from_slice(&bytes).map_err(|source| {
        gates_error(format!("could not parse JSON Schema {relative}: {source}"))
    })?;
    if probe.dialect != JSON_SCHEMA_DIALECT
        || probe.id != expected_id
        || probe.root_type != "object"
        || probe.additional_properties
    {
        return Err(gates_error(format!(
            "JSON Schema {relative} has an unexpected dialect, id, root type, or additionalProperties policy"
        )));
    }
    Ok(SchemaEvidence {
        schema_version,
        schema_id: expected_id.to_owned(),
        path: relative.to_owned(),
        canonical_lf_sha256: canonical_lf_sha256(&bytes),
    })
}

fn read_file(path: &Path, kind: &str) -> Result<Vec<u8>, TaskError> {
    fs::read(path).map_err(|source| {
        gates_error(format!(
            "could not read {kind} {}: {source}",
            path.display()
        ))
    })
}

fn summarize(gates: &[GateInput]) -> GateSummary {
    let mut summary = GateSummary {
        total_gate_count: gates.len(),
        single_engineering_count: 0,
        single_research_count: 0,
        single_candidate_count: 0,
        single_sentinel_count: 0,
        mixed_class_unresolved_count: 0,
        engineering_membership_count: 0,
        research_membership_count: 0,
        candidate_membership_count: 0,
        sentinel_membership_count: 0,
        frozen_gate_count: 0,
        executed_gate_count: 0,
        result_count: 0,
    };
    for gate in gates {
        if gate.classes.len() == 1 {
            match gate.classes[0] {
                GateClass::Engineering => summary.single_engineering_count += 1,
                GateClass::Research => summary.single_research_count += 1,
                GateClass::Candidate => summary.single_candidate_count += 1,
                GateClass::Sentinel => summary.single_sentinel_count += 1,
            }
        } else {
            summary.mixed_class_unresolved_count += 1;
        }
        for class in &gate.classes {
            match class {
                GateClass::Engineering => summary.engineering_membership_count += 1,
                GateClass::Research => summary.research_membership_count += 1,
                GateClass::Candidate => summary.candidate_membership_count += 1,
                GateClass::Sentinel => summary.sentinel_membership_count += 1,
            }
        }
    }
    summary
}

fn expand_gate(gate: GateInput) -> GateEntry {
    let mixed = gate.classes.len() != 1;
    let first_class = gate.classes.first().copied();
    let mut freeze_blockers = vec![
        "owner_unassigned",
        "corpus_and_version_unregistered",
        "slices_and_exclusions_unregistered",
        "evidence_class_unregistered",
        "workflow_unregistered",
        "hardware_profile_unregistered",
        "artifact_hashes_unregistered",
        "statistical_plan_unregistered",
        "gate_specific_verdict_logic_unfrozen",
        "human_report_path_unassigned",
        "protected_access_plan_unregistered",
    ];
    if mixed {
        freeze_blockers.push("classification_unresolved");
    }
    GateEntry {
        gate_id: gate.gate_id,
        classes: gate.classes,
        classification_status: if mixed {
            "classification_unresolved"
        } else {
            "single_class_provisional"
        },
        classification_issue: gate.classification_issue,
        metric_definition: gate.metric,
        provisional_target: gate.provisional_target,
        source_section: gate.source_section,
        freeze_state: FREEZE_STATE,
        freeze_eligible: false,
        owner: "unassigned",
        registration_schema: REGISTRATION_SCHEMA,
        result_schema: RESULT_SCHEMA,
        access_event_schema: ACCESS_EVENT_SCHEMA,
        verdict_policy_id: verdict_policy_id(mixed, first_class),
        execution_status: "not_run",
        verdict: None,
        registration_path: None,
        latest_result_path: None,
        freeze_blockers,
    }
}

const fn verdict_policy_id(mixed: bool, class: Option<GateClass>) -> &'static str {
    if mixed {
        return "classification_unresolved";
    }
    match class {
        Some(GateClass::Engineering) => "engineering_v1",
        Some(GateClass::Research) => "research_v1",
        Some(GateClass::Candidate) => "public_candidate_v1",
        Some(GateClass::Sentinel) => "sentinel_v1",
        None => "classification_unresolved",
    }
}

fn freeze_policy() -> FreezePolicy {
    FreezePolicy {
        policy_id: "metric_freeze_v1",
        registration_identity: "SHA-256 of the canonical committed eew.gate-registration/1 bytes",
        protected_slice_timing: "metric, threshold, corpus, slices, exclusions, evidence classes, workflow, hardware, artifacts, statistical plan, verdict logic, owner/reviewers, result schema, report path, and access plan must be frozen before protected outcome access",
        pre_access_change_control: "a reviewed registration may be superseded before protected outcome access; preserve both versions",
        post_access_change_control: "any material change after protected access creates a new lineage and ADR; preserve the old registration, access log, and result",
        access_clock_policy: "record UTC access boundaries; use monotonic time only for durations within one execution process",
        adverse_slice_policy: "every registered slice and regression is reported; omission invalidates the report",
        not_run_policy: "not_run is execution status, never a gate verdict",
        lifecycle: vec![
            "provisional_unfrozen",
            "registered_unfrozen",
            "frozen",
            "executed",
            "reported",
            "superseded",
        ],
    }
}

fn verdict_policies() -> Vec<VerdictPolicy> {
    vec![
        VerdictPolicy {
            policy_id: "engineering_v1",
            gate_class: Some(GateClass::Engineering),
            rule: "pass/fail once the component exists; insufficient_evidence only when the required fixture is unavailable and the blocker is recorded",
            allowed_verdicts: vec!["pass", "fail", "insufficient_evidence"],
        },
        VerdictPolicy {
            policy_id: "research_v1",
            gate_class: Some(GateClass::Research),
            rule: "pass/fail/insufficient_evidence using frozen slices, correct uncertainty, and the conservative registered bound",
            allowed_verdicts: vec!["pass", "fail", "insufficient_evidence"],
        },
        VerdictPolicy {
            policy_id: "public_candidate_v1",
            gate_class: Some(GateClass::Candidate),
            rule: "pass only with registered prospective exposure, independent scientific and operational review, and required operational evidence",
            allowed_verdicts: vec!["pass", "fail", "insufficient_evidence"],
        },
        VerdictPolicy {
            policy_id: "sentinel_v1",
            gate_class: Some(GateClass::Sentinel),
            rule: "always report; sparse or favorable evidence never becomes a pass",
            allowed_verdicts: vec!["sentinel_only"],
        },
        VerdictPolicy {
            policy_id: "classification_unresolved",
            gate_class: None,
            rule: "no freeze, execution, or verdict until a canonical decision assigns one class or creates distinct gate ids",
            allowed_verdicts: Vec::new(),
        },
    ]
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
        return Err(gates_error(format!(
            "{kind} must be a repository-relative path"
        )));
    }
    if requested.extension() != Some(OsStr::new(extension)) {
        return Err(gates_error(format!(
            "{kind} must use the .{extension} extension"
        )));
    }
    let path = root.join(requested);
    let parent = path
        .parent()
        .ok_or_else(|| gates_error(format!("{kind} has no parent directory")))?;
    let expected = fs::canonicalize(root.join(directory))
        .map_err(|source| gates_error(format!("could not resolve {directory}: {source}")))?;
    let actual = fs::canonicalize(parent).map_err(|source| {
        gates_error(format!(
            "could not resolve {kind} directory {}: {source}",
            parent.display()
        ))
    })?;
    if actual != expected {
        return Err(gates_error(format!(
            "{kind} must be directly under {directory}"
        )));
    }
    if must_exist {
        let resolved = fs::canonicalize(&path).map_err(|source| {
            gates_error(format!(
                "could not resolve {kind} {}: {source}",
                path.display()
            ))
        })?;
        if resolved.parent() != Some(expected.as_path()) {
            return Err(gates_error(format!("{kind} resolves outside {directory}")));
        }
        let metadata = fs::symlink_metadata(&path).map_err(|source| {
            gates_error(format!(
                "could not inspect {kind} {}: {source}",
                path.display()
            ))
        })?;
        if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
            return Err(gates_error(format!("{kind} must be a regular file")));
        }
    }
    Ok(path)
}

fn write_new_atomically(path: &Path, contents: &[u8]) -> Result<(), TaskError> {
    if path.exists() {
        return Err(gates_error(format!(
            "refusing to replace existing immutable gate-registry report {}",
            path.display()
        )));
    }
    let parent = path
        .parent()
        .ok_or_else(|| gates_error("gate-registry output has no parent directory"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|source| {
        gates_error(format!(
            "could not create temporary gate-registry report in {}: {source}",
            parent.display()
        ))
    })?;
    temporary.write_all(contents).map_err(|source| {
        gates_error(format!(
            "could not write temporary gate-registry report: {source}"
        ))
    })?;
    temporary.as_file().sync_all().map_err(|source| {
        gates_error(format!(
            "could not sync temporary gate-registry report: {source}"
        ))
    })?;
    temporary.persist_noclobber(path).map_err(|error| {
        gates_error(format!(
            "could not finalize immutable gate-registry report {}: {}",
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

fn gate_error(gate_id: &str, message: impl std::fmt::Display) -> TaskError {
    gates_error(format!("gate `{gate_id}`: {message}"))
}

fn gates_error(message: impl Into<String>) -> TaskError {
    TaskError::Gates(message.into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistrySource {
    schema_version: String,
    registry_id: String,
    release_stage: String,
    freeze_state: String,
    canonical_source_path: String,
    canonical_source_sha256: String,
    registration_schema_path: String,
    result_schema_path: String,
    access_event_schema_path: String,
    expected_gate_count: usize,
    gates: Vec<GateInput>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GateInput {
    gate_id: String,
    classes: Vec<GateClass>,
    metric: String,
    provisional_target: String,
    source_section: String,
    classification_issue: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
enum GateClass {
    #[serde(rename = "E")]
    Engineering,
    #[serde(rename = "R")]
    Research,
    #[serde(rename = "C")]
    Candidate,
    #[serde(rename = "S")]
    Sentinel,
}

#[derive(Debug, Deserialize)]
struct SchemaProbe {
    #[serde(rename = "$schema")]
    dialect: String,
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "type")]
    root_type: String,
    #[serde(rename = "additionalProperties")]
    additional_properties: bool,
}

#[derive(Debug, Serialize)]
struct GateRegistry {
    schema_version: &'static str,
    registry_id: &'static str,
    release_stage: &'static str,
    registry_status: &'static str,
    qualification: &'static str,
    warning_capability: bool,
    generator: &'static str,
    source_evidence: SourceEvidence,
    summary: GateSummary,
    freeze_policy: FreezePolicy,
    verdict_policies: Vec<VerdictPolicy>,
    gates: Vec<GateEntry>,
}

#[derive(Debug, Serialize)]
struct SourceEvidence {
    registry_input: FileEvidence,
    canonical_evaluation_plan: FileEvidence,
    schemas: SchemaEvidenceSet,
}

#[derive(Debug, Serialize)]
struct FileEvidence {
    path: String,
    canonical_lf_sha256: String,
}

#[derive(Debug, Serialize)]
struct SchemaEvidenceSet {
    registration: SchemaEvidence,
    result: SchemaEvidence,
    access_event: SchemaEvidence,
}

#[derive(Debug, Serialize)]
struct SchemaEvidence {
    schema_version: &'static str,
    schema_id: String,
    path: String,
    canonical_lf_sha256: String,
}

#[derive(Debug, Serialize)]
struct GateSummary {
    total_gate_count: usize,
    single_engineering_count: usize,
    single_research_count: usize,
    single_candidate_count: usize,
    single_sentinel_count: usize,
    mixed_class_unresolved_count: usize,
    engineering_membership_count: usize,
    research_membership_count: usize,
    candidate_membership_count: usize,
    sentinel_membership_count: usize,
    frozen_gate_count: usize,
    executed_gate_count: usize,
    result_count: usize,
}

#[derive(Debug, Serialize)]
struct FreezePolicy {
    policy_id: &'static str,
    registration_identity: &'static str,
    protected_slice_timing: &'static str,
    pre_access_change_control: &'static str,
    post_access_change_control: &'static str,
    access_clock_policy: &'static str,
    adverse_slice_policy: &'static str,
    not_run_policy: &'static str,
    lifecycle: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
struct VerdictPolicy {
    policy_id: &'static str,
    gate_class: Option<GateClass>,
    rule: &'static str,
    allowed_verdicts: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
struct GateEntry {
    gate_id: String,
    classes: Vec<GateClass>,
    classification_status: &'static str,
    classification_issue: Option<String>,
    metric_definition: String,
    provisional_target: String,
    source_section: String,
    freeze_state: &'static str,
    freeze_eligible: bool,
    owner: &'static str,
    registration_schema: &'static str,
    result_schema: &'static str,
    access_event_schema: &'static str,
    verdict_policy_id: &'static str,
    execution_status: &'static str,
    verdict: Option<&'static str>,
    registration_path: Option<String>,
    latest_result_path: Option<String>,
    freeze_blockers: Vec<&'static str>,
}

#[cfg(test)]
mod tests {
    use crate::TaskError;

    use super::{
        ACCESS_EVENT_SCHEMA, ENGINEERING_RESEARCH, EXPECTED_GATE_COUNT, GateClass, GateInput,
        RESULT_SCHEMA, SOURCE_SCHEMA, canonical_lf_sha256, expected_classes, expected_gate_ids,
        validate_gate, validate_gate_entries, verdict_policy_id,
    };

    #[test]
    fn expected_gate_set_is_complete_and_ordered() {
        let ids = expected_gate_ids();
        assert_eq!(ids.len(), EXPECTED_GATE_COUNT);
        assert_eq!(ids.first().map(String::as_str), Some("DP-1"));
        assert_eq!(ids.last().map(String::as_str), Some("WT-7"));
        let unique: std::collections::BTreeSet<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(unique.len(), EXPECTED_GATE_COUNT);
    }

    #[test]
    fn complete_inventory_is_required() -> Result<(), TaskError> {
        let complete = complete_inputs()?;
        validate_gate_entries(&complete)?;

        let mut missing = complete.clone();
        let removed = missing.pop();
        assert!(removed.is_some());
        assert!(validate_gate_entries(&missing).is_err());

        let mut duplicate = complete;
        duplicate[1] = duplicate[0].clone();
        assert!(validate_gate_entries(&duplicate).is_err());
        Ok(())
    }

    #[test]
    fn canonical_mixed_classes_are_preserved() -> Result<(), TaskError> {
        assert_eq!(expected_classes("AS-7")?, ENGINEERING_RESEARCH);
        let gate = GateInput {
            gate_id: "AS-7".to_owned(),
            classes: vec![GateClass::Engineering, GateClass::Research],
            metric: "Newest required pick to first hypothesis".to_owned(),
            provisional_target: "P95 at the provisional threshold".to_owned(),
            source_section: "test section".to_owned(),
            classification_issue: Some("Canonical source is mixed.".to_owned()),
        };
        validate_gate(&gate)?;
        assert_eq!(
            verdict_policy_id(true, gate.classes.first().copied()),
            "classification_unresolved"
        );
        Ok(())
    }

    #[test]
    fn mixed_gate_without_explanation_is_rejected() {
        let gate = GateInput {
            gate_id: "AS-7".to_owned(),
            classes: vec![GateClass::Engineering, GateClass::Research],
            metric: "Newest required pick to first hypothesis".to_owned(),
            provisional_target: "P95 at the provisional threshold".to_owned(),
            source_section: "test section".to_owned(),
            classification_issue: None,
        };
        assert!(validate_gate(&gate).is_err());
    }

    #[test]
    fn sentinel_policy_never_allows_pass() {
        assert_eq!(
            verdict_policy_id(false, Some(GateClass::Sentinel)),
            "sentinel_v1"
        );
    }

    #[test]
    fn canonical_hash_is_checkout_line_ending_independent() {
        assert_eq!(
            canonical_lf_sha256(b"first\r\nsecond\r\n"),
            canonical_lf_sha256(b"first\nsecond\n")
        );
    }

    #[test]
    fn schema_identifiers_remain_versioned() {
        assert_eq!(SOURCE_SCHEMA, "eew.gate-registry-source/1");
        assert_eq!(RESULT_SCHEMA, "eew.gate-result/1");
        assert_eq!(ACCESS_EVENT_SCHEMA, "eew.gate-access-event/1");
    }

    fn complete_inputs() -> Result<Vec<GateInput>, TaskError> {
        expected_gate_ids()
            .into_iter()
            .map(|gate_id| {
                let classes = expected_classes(&gate_id)?.to_vec();
                let classification_issue = (classes.len() == 2)
                    .then(|| "Canonical source has an unresolved mixed class.".to_owned());
                Ok(GateInput {
                    gate_id,
                    classes,
                    metric: "Registered metric".to_owned(),
                    provisional_target: "Provisional target".to_owned(),
                    source_section: "Canonical section".to_owned(),
                    classification_issue,
                })
            })
            .collect()
    }
}
