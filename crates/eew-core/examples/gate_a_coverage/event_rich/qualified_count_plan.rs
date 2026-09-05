//! EXP-0018 header-only profile preflight and compact count-domain plan.
//!
//! This lineage reuses the qualified miniSEED header scanner and continuity
//! planner without accepting any EXP-0017 artifact. Every emitted schema,
//! identity, registration field, and hash domain is fresh. No waveform sample
//! decoder is called and no amplitude or private path enters either artifact.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use eew_core::find_repository_root;
use eew_ingest::MINISEED_PROFILE_INSPECTION_IDENTITY;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    PROVIDER_ID, load_configuration,
    observed_profile_qualified_reference::{
        PlanRecordRow, ProfileHashRow, ProfileObjectSummary as PriorProfileObjectSummary,
        ProfilePreflightCore as PriorProfilePreflightCore, QUALIFIED_PROFILES, SECONDARY_DOMAIN,
        build_plan_rows, inspect_configuration, summarize_plan_rows,
    },
    read_bounded_file, refuse_file_in_git_worktree, sha256_hex, validate_sha256,
    validate_value_free_json, verify_event_rich_receipt, write_result_to_path,
};

pub(super) const REGISTRATION_SHA256: &str =
    "ba15e7a1306cdc84acd135bdfa719c0b33eb527b2c0d1ad2086f75eb0f3df664";
pub(super) const PROFILE_PREFLIGHT_SCHEMA: &str =
    "eew.exp0018-qualified-count-domain-profile-preflight/1";
pub(super) const PROFILE_PREFLIGHT_IDENTITY: &str =
    "eew-core/exp0018-qualified-count-domain-profile-preflight/1";
pub(super) const PLAN_SCHEMA: &str = "eew.exp0018-qualified-count-domain-plan/1";
pub(super) const PLAN_IDENTITY: &str = "eew-core/exp0018-qualified-count-domain-plan/1";

const PUBLIC_QUALIFICATION_IDENTITY: &str =
    "eew-xtask/exp0016-observed-miniseed-profile-public-qualification/1";
const PUBLIC_QUALIFICATION_SHA256: &str =
    "09c566191a9a4ba1c43f86031c217f5214b6112d4de14691ca2d3acb14a29609";
const PROFILE_ROWS_HASH_DOMAIN: &[u8] = b"eew-exp0018-qualified-count-domain-profile-rows-v1\0";
const PROFILE_OBJECT_ROWS_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-profile-object-rows-v1\0";
const PROFILE_OBJECTS_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-profile-objects-v1\0";
const PROFILE_PREFLIGHT_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-profile-preflight-v1\0";
pub(super) const RECORD_ROWS_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-record-rows-v1\0";
const PLAN_OBJECT_RECORD_ROWS_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-plan-object-record-rows-v1\0";
const PLAN_OBJECTS_HASH_DOMAIN: &[u8] = b"eew-exp0018-qualified-count-domain-plan-objects-v1\0";
const PLAN_HASH_DOMAIN: &[u8] = b"eew-exp0018-qualified-count-domain-plan-v1\0";
const PROFILE_OUTPUT_ENVIRONMENT: &str = "EEW_GATE_A_EXP0018_PROFILE_PREFLIGHT_PATH";
const PLAN_OUTPUT_ENVIRONMENT: &str = "EEW_GATE_A_EXP0018_PLAN_PATH";
const EVIDENCE_CLASS: &str = "historical_scientific_replay_without_latency_claim";
const MAXIMUM_PREFLIGHT_AND_PLAN_BYTES: usize = 8 * 1_048_576;
const WARMUP_SAMPLES: u64 = 150;
const LOOKAHEAD_SAMPLES: u64 = 0;
const REQUIRED_STREAMS: [&str; 2] = ["CI.GSC.--.HNZ", "CI.PASC.00.HHZ"];

#[derive(Clone, Copy, Debug, Serialize)]
struct ClaimLimits {
    waveform_amplitudes_accessed: bool,
    full_sample_decode_used: bool,
    private_paths_emitted: bool,
    sensitivity_applied_to_values: bool,
    response_removed: bool,
    resampled: bool,
    orientation_applied: bool,
    profile_substitution_addition_merge_rewrite_or_relaxation_authorized: bool,
    predecessor_private_artifact_or_outcome_reused: bool,
    physical_amplitude_or_response_accuracy: bool,
    natural_waveform_suitability: bool,
    detector_threshold_tuning: bool,
    detector_or_picker_selection: bool,
    captured_or_modeled_latency: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

const CLAIM_LIMITS: ClaimLimits = ClaimLimits {
    waveform_amplitudes_accessed: false,
    full_sample_decode_used: false,
    private_paths_emitted: false,
    sensitivity_applied_to_values: false,
    response_removed: false,
    resampled: false,
    orientation_applied: false,
    profile_substitution_addition_merge_rewrite_or_relaxation_authorized: false,
    predecessor_private_artifact_or_outcome_reused: false,
    physical_amplitude_or_response_accuracy: false,
    natural_waveform_suitability: false,
    detector_threshold_tuning: false,
    detector_or_picker_selection: false,
    captured_or_modeled_latency: false,
    warning_capability: false,
    operational_qualification: false,
};

#[derive(Clone, Debug, Serialize)]
struct ProfileObjectSummary {
    station_id: String,
    interval_id: String,
    fdsn: String,
    object_sha256: String,
    object_bytes: usize,
    records_inspected: u64,
    qualified_records: u64,
    profile_counts: BTreeMap<&'static str, u64>,
    first_record_start_unix_nanos: Option<i64>,
    last_record_end_exclusive_unix_nanos: Option<i64>,
    profile_rows_sha256: String,
    failures: u64,
}

impl ProfileObjectSummary {
    fn hash_row(&self) -> serde_json::Value {
        serde_json::json!([
            self.station_id,
            self.interval_id,
            self.fdsn,
            self.object_sha256,
            self.object_bytes,
            self.records_inspected,
            self.qualified_records,
            self.profile_counts,
            self.first_record_start_unix_nanos,
            self.last_record_end_exclusive_unix_nanos,
            self.profile_rows_sha256,
            self.failures,
        ])
    }
}

#[derive(Debug, Serialize)]
struct ProfilePreflightCore {
    schema_version: &'static str,
    inspector_identity: &'static str,
    header_inspection_identity: &'static str,
    public_qualification_identity: &'static str,
    public_qualification_sha256: &'static str,
    evidence_class: &'static str,
    experiment_id: &'static str,
    exp0018_registration_sha256: &'static str,
    configuration_sha256: String,
    receipt_sha256: String,
    provider_id: &'static str,
    required_streams: [&'static str; 2],
    output_value_domain: &'static str,
    qualified_profiles: [super::observed_profile_qualified_reference::QualifiedProfile; 6],
    observed_secondary_domain: super::observed_profile_qualified_reference::SecondaryDomain,
    object_summaries: Vec<ProfileObjectSummary>,
    object_summaries_sha256: String,
    observed_profile_counts: BTreeMap<&'static str, u64>,
    records_inspected: u64,
    qualified_records: u64,
    profile_rows_sha256: String,
    retained_failures: Vec<super::observed_profile_qualified_reference::ProfileFailure>,
    unretained_failure_count: u64,
    verdict: &'static str,
    claim_limits: ClaimLimits,
}

#[derive(Debug, Serialize)]
struct ProfilePreflight {
    #[serde(flatten)]
    core: ProfilePreflightCore,
    deterministic_summary_sha256: String,
}

#[derive(Clone, Debug, Serialize)]
struct PlanObjectSummary {
    station_id: String,
    interval_id: String,
    fdsn: String,
    object_content_sha256: String,
    records: u64,
    segments: u32,
    profile_counts: BTreeMap<&'static str, u64>,
    first_record_start_unix_nanos: i64,
    last_record_end_exclusive_unix_nanos: i64,
    candidate_valid_samples: u64,
    record_rows_sha256: String,
}

impl PlanObjectSummary {
    fn hash_row(&self) -> serde_json::Value {
        serde_json::json!([
            self.station_id,
            self.interval_id,
            self.fdsn,
            self.object_content_sha256,
            self.records,
            self.segments,
            self.profile_counts,
            self.first_record_start_unix_nanos,
            self.last_record_end_exclusive_unix_nanos,
            self.candidate_valid_samples,
            self.record_rows_sha256,
        ])
    }
}

#[derive(Debug, Serialize)]
struct ValueFreePlanCore {
    schema_version: &'static str,
    planner_identity: &'static str,
    evidence_class: &'static str,
    experiment_id: &'static str,
    exp0018_registration_sha256: &'static str,
    configuration_sha256: String,
    receipt_sha256: String,
    required_streams: [&'static str; 2],
    record_rows_emitted: bool,
    record_rows_count: u64,
    record_rows_sha256: String,
    object_plan_summaries: Vec<PlanObjectSummary>,
    object_plan_summaries_sha256: String,
    candidate_valid_samples_by_stream: BTreeMap<String, u64>,
    declared_input_unit_by_stream: BTreeMap<String, &'static str>,
    declared_output_unit_by_stream: BTreeMap<String, &'static str>,
    output_value_domain_by_stream: BTreeMap<String, &'static str>,
    profile_preflight_sha256: String,
    profile_rows_sha256: String,
    profile_classification_before_amplitudes: bool,
    full_sample_decode_used: bool,
    waveform_amplitudes_used: bool,
    integer_values_emitted: bool,
    sensitivity_applied_to_values: bool,
    response_removed: bool,
    resampled: bool,
    orientation_applied: bool,
    coalesced_trace_identity_used: bool,
    interpolation_used: bool,
    fitted_shift_used: bool,
    timestamp_relabeling_used: bool,
    outcome_selected_exclusion_used: bool,
    warmup_samples: u64,
    lookahead_samples: u64,
    claim_limits: ClaimLimits,
}

#[derive(Debug, Serialize)]
struct ValueFreePlan {
    #[serde(flatten)]
    core: ValueFreePlanCore,
    deterministic_summary_sha256: String,
}

/// Header-only commitments that the production exporter must reproduce before
/// its sole full-record decode. No serialized EXP-0017 artifact is accepted.
pub(super) struct ProductionPlanBinding {
    pub(super) record_rows: Vec<PlanRecordRow>,
    pub(super) record_rows_sha256: String,
    pub(super) candidate_valid_samples_by_stream: BTreeMap<String, u64>,
    pub(super) profile_rows_sha256: String,
}

pub(super) struct ProductionDocumentBindings<'a> {
    pub(super) profile_preflight_path: &'a Path,
    pub(super) profile_preflight_sha256: &'a str,
    pub(super) plan_path: &'a Path,
    pub(super) plan_sha256: &'a str,
}

struct EncodedPlan {
    bytes: Vec<u8>,
    record_rows_sha256: String,
    candidate_valid_samples_by_stream: BTreeMap<String, u64>,
}

pub(super) fn export_profile_preflight(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    let output = std::env::var_os(PROFILE_OUTPUT_ENVIRONMENT)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{PROFILE_OUTPUT_ENVIRONMENT} is required"))?;
    require_fresh_output_path(&output, "EXP-0018 profile preflight")?;
    let json = build_profile_preflight(arguments)?;
    write_result_to_path(&output, &json)
}

pub(super) fn export_plan(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let output = std::env::var_os(PLAN_OUTPUT_ENVIRONMENT)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{PLAN_OUTPUT_ENVIRONMENT} is required"))?;
    let json = build_plan(arguments, &output)?;
    write_result_to_path(&output, &json)
}

fn build_profile_preflight(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 5 {
        return Err(concat!(
            "usage: gate_a_coverage event-rich-exp0018-qualified-count-profile-preflight ",
            "<private-object-root> <private-acquisition-receipt> ",
            "<run-configuration-json> <run-configuration-sha256> ",
            "<exp0018-registration-sha256>"
        )
        .into());
    }
    validate_registration(&fields[4])?;
    let root = outside_git_root(&fields[0], "EXP-0018 object root")?;
    let (configuration, configuration_sha256) =
        load_configuration(Path::new(&fields[2]), &fields[3])?;
    let receipt = verify_event_rich_receipt(Path::new(&fields[1]), &configuration)?;
    let (prior, rows) = inspect_configuration(
        &root,
        &receipt,
        &configuration,
        configuration_sha256.clone(),
        REGISTRATION_SHA256.to_owned(),
    )?;
    encode_profile_preflight(&configuration, configuration_sha256, prior, &rows)
}

fn encode_profile_preflight(
    configuration: &super::EventRichConfiguration,
    configuration_sha256: String,
    prior: PriorProfilePreflightCore,
    rows: &[ProfileHashRow],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let object_summaries = fresh_profile_object_summaries(&prior.object_summaries, rows)?;
    require_registered_streams(object_summaries.iter().map(|item| item.fdsn.as_str()))?;
    let object_summaries_sha256 = domain_hash(
        PROFILE_OBJECTS_HASH_DOMAIN,
        &object_summaries
            .iter()
            .map(ProfileObjectSummary::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let profile_rows_sha256 = domain_hash(
        PROFILE_ROWS_HASH_DOMAIN,
        &rows
            .iter()
            .map(ProfileHashRow::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let core = ProfilePreflightCore {
        schema_version: PROFILE_PREFLIGHT_SCHEMA,
        inspector_identity: PROFILE_PREFLIGHT_IDENTITY,
        header_inspection_identity: MINISEED_PROFILE_INSPECTION_IDENTITY,
        public_qualification_identity: PUBLIC_QUALIFICATION_IDENTITY,
        public_qualification_sha256: PUBLIC_QUALIFICATION_SHA256,
        evidence_class: EVIDENCE_CLASS,
        experiment_id: "EXP-0018",
        exp0018_registration_sha256: REGISTRATION_SHA256,
        configuration_sha256,
        receipt_sha256: configuration.corpus.acquisition_receipt_sha256.clone(),
        provider_id: PROVIDER_ID,
        required_streams: REQUIRED_STREAMS,
        output_value_domain: "digital_counts",
        qualified_profiles: QUALIFIED_PROFILES,
        observed_secondary_domain: SECONDARY_DOMAIN,
        object_summaries,
        object_summaries_sha256,
        observed_profile_counts: prior.observed_profile_counts,
        records_inspected: prior.records_inspected,
        qualified_records: prior.qualified_records,
        profile_rows_sha256,
        retained_failures: prior.retained_failures,
        unretained_failure_count: prior.unretained_failure_count,
        verdict: prior.verdict,
        claim_limits: CLAIM_LIMITS,
    };
    encode_preflight_core(core)
}

fn encode_preflight_core(core: ProfilePreflightCore) -> Result<Vec<u8>, Box<dyn Error>> {
    let deterministic_summary_sha256 = domain_hash(PROFILE_PREFLIGHT_HASH_DOMAIN, &core)?;
    let mut json = serde_json::to_vec_pretty(&ProfilePreflight {
        core,
        deterministic_summary_sha256,
    })?;
    json.push(b'\n');
    if json.len() > MAXIMUM_PREFLIGHT_AND_PLAN_BYTES {
        return Err(format!(
            "EXP-0018 profile preflight is {} bytes; maximum is {MAXIMUM_PREFLIGHT_AND_PLAN_BYTES}",
            json.len()
        )
        .into());
    }
    validate_value_free_json(&json)?;
    Ok(json)
}

fn build_plan(
    arguments: impl Iterator<Item = String>,
    output: &Path,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 7 {
        return Err(concat!(
            "usage: gate_a_coverage event-rich-exp0018-qualified-count-domain-plan ",
            "<private-object-root> <private-acquisition-receipt> ",
            "<run-configuration-json> <run-configuration-sha256> ",
            "<profile-preflight-json> <profile-preflight-sha256> ",
            "<exp0018-registration-sha256>"
        )
        .into());
    }
    validate_registration(&fields[6])?;
    validate_sha256(&fields[3])?;
    validate_sha256(&fields[5])?;
    let root = outside_git_root(&fields[0], "EXP-0018 object root")?;
    let preflight_path = PathBuf::from(&fields[4]).canonicalize()?;
    require_plan_output_path(output, &preflight_path)?;
    let preflight_bytes = read_bounded_file(
        &preflight_path,
        u64::try_from(MAXIMUM_PREFLIGHT_AND_PLAN_BYTES)?,
        "EXP-0018 profile preflight",
    )?;
    validate_value_free_json(&preflight_bytes)?;
    if sha256_hex(&preflight_bytes) != fields[5] {
        return Err("EXP-0018 profile-preflight hash disagrees with its binding".into());
    }
    let (configuration, observed_configuration_sha256) =
        load_configuration(Path::new(&fields[2]), &fields[3])?;
    let receipt = verify_event_rich_receipt(Path::new(&fields[1]), &configuration)?;
    let (prior, rows) = inspect_configuration(
        &root,
        &receipt,
        &configuration,
        observed_configuration_sha256.clone(),
        REGISTRATION_SHA256.to_owned(),
    )?;
    let expected_preflight = encode_profile_preflight(
        &configuration,
        observed_configuration_sha256.clone(),
        prior,
        &rows,
    )?;
    if preflight_bytes != expected_preflight {
        return Err("EXP-0018 profile preflight disagrees with fresh header inspection".into());
    }
    let plan_rows = build_plan_rows(&rows, &configuration.intervals)?;
    let profile_rows_sha256 = profile_rows_sha256(&preflight_bytes)?;
    Ok(encode_plan(
        &configuration,
        observed_configuration_sha256,
        fields[5].clone(),
        profile_rows_sha256,
        &plan_rows,
        preflight_bytes.len(),
    )?
    .bytes)
}

fn encode_plan(
    configuration: &super::EventRichConfiguration,
    configuration_sha256: String,
    profile_preflight_sha256: String,
    profile_rows_sha256: String,
    plan_rows: &[PlanRecordRow],
    preflight_bytes: usize,
) -> Result<EncodedPlan, Box<dyn Error>> {
    let record_rows_sha256 = domain_hash(
        RECORD_ROWS_HASH_DOMAIN,
        &plan_rows
            .iter()
            .map(PlanRecordRow::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let topology = summarize_plan_rows(plan_rows, &configuration.intervals)?;
    require_registered_streams(
        topology
            .candidate_valid_samples_by_stream
            .keys()
            .map(String::as_str),
    )?;
    let object_plan_summaries = fresh_plan_object_summaries(&topology.objects, plan_rows)?;
    let object_plan_summaries_sha256 = domain_hash(
        PLAN_OBJECTS_HASH_DOMAIN,
        &object_plan_summaries
            .iter()
            .map(PlanObjectSummary::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let record_rows_count = u64::try_from(plan_rows.len())?;
    let declared_input_unit_by_stream = registered_map("M/S**2", "M/S");
    let declared_output_unit_by_stream = registered_map("COUNTS", "COUNTS");
    let output_value_domain_by_stream = registered_map("digital_counts", "digital_counts");
    let core = ValueFreePlanCore {
        schema_version: PLAN_SCHEMA,
        planner_identity: PLAN_IDENTITY,
        evidence_class: EVIDENCE_CLASS,
        experiment_id: "EXP-0018",
        exp0018_registration_sha256: REGISTRATION_SHA256,
        configuration_sha256,
        receipt_sha256: configuration.corpus.acquisition_receipt_sha256.clone(),
        required_streams: REQUIRED_STREAMS,
        record_rows_emitted: false,
        record_rows_count,
        record_rows_sha256: record_rows_sha256.clone(),
        object_plan_summaries,
        object_plan_summaries_sha256,
        candidate_valid_samples_by_stream: topology.candidate_valid_samples_by_stream.clone(),
        declared_input_unit_by_stream,
        declared_output_unit_by_stream,
        output_value_domain_by_stream,
        profile_preflight_sha256,
        profile_rows_sha256,
        profile_classification_before_amplitudes: true,
        full_sample_decode_used: false,
        waveform_amplitudes_used: false,
        integer_values_emitted: false,
        sensitivity_applied_to_values: false,
        response_removed: false,
        resampled: false,
        orientation_applied: false,
        coalesced_trace_identity_used: false,
        interpolation_used: false,
        fitted_shift_used: false,
        timestamp_relabeling_used: false,
        outcome_selected_exclusion_used: false,
        warmup_samples: WARMUP_SAMPLES,
        lookahead_samples: LOOKAHEAD_SAMPLES,
        claim_limits: CLAIM_LIMITS,
    };
    let deterministic_summary_sha256 = domain_hash(PLAN_HASH_DOMAIN, &core)?;
    let mut json = serde_json::to_vec_pretty(&ValueFreePlan {
        core,
        deterministic_summary_sha256,
    })?;
    json.push(b'\n');
    if preflight_bytes.saturating_add(json.len()) > MAXIMUM_PREFLIGHT_AND_PLAN_BYTES {
        return Err("EXP-0018 profile preflight and plan exceed 8 MiB".into());
    }
    validate_value_free_json(&json)?;
    Ok(EncodedPlan {
        bytes: json,
        record_rows_sha256,
        candidate_valid_samples_by_stream: topology.candidate_valid_samples_by_stream,
    })
}

fn profile_rows_sha256(preflight_bytes: &[u8]) -> Result<String, Box<dyn Error>> {
    let preflight: serde_json::Value = serde_json::from_slice(preflight_bytes)?;
    preflight
        .get("profile_rows_sha256")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "EXP-0018 profile preflight omits its row hash".into())
}

pub(super) fn validate_production_inputs(
    root: &Path,
    receipt: &super::VerifiedEventRichReceipt,
    configuration: &super::EventRichConfiguration,
    configuration_sha256: &str,
    documents: ProductionDocumentBindings<'_>,
) -> Result<ProductionPlanBinding, Box<dyn Error>> {
    let ProductionDocumentBindings {
        profile_preflight_path,
        profile_preflight_sha256: expected_profile_preflight_sha256,
        plan_path,
        plan_sha256: expected_plan_sha256,
    } = documents;
    validate_sha256(expected_profile_preflight_sha256)?;
    validate_sha256(expected_plan_sha256)?;
    let profile_preflight_path = profile_preflight_path.canonicalize()?;
    let plan_path = plan_path.canonicalize()?;
    refuse_file_in_git_worktree(&profile_preflight_path, "EXP-0018 profile preflight")?;
    refuse_file_in_git_worktree(&plan_path, "EXP-0018 value-free plan")?;
    let preflight_bytes = read_bounded_file(
        &profile_preflight_path,
        u64::try_from(MAXIMUM_PREFLIGHT_AND_PLAN_BYTES)?,
        "EXP-0018 profile preflight",
    )?;
    let plan_bytes = read_bounded_file(
        &plan_path,
        u64::try_from(MAXIMUM_PREFLIGHT_AND_PLAN_BYTES)?,
        "EXP-0018 value-free plan",
    )?;
    if preflight_bytes.len().saturating_add(plan_bytes.len()) > MAXIMUM_PREFLIGHT_AND_PLAN_BYTES {
        return Err("EXP-0018 profile preflight and plan exceed 8 MiB".into());
    }
    validate_value_free_json(&preflight_bytes)?;
    validate_value_free_json(&plan_bytes)?;
    if sha256_hex(&preflight_bytes) != expected_profile_preflight_sha256
        || sha256_hex(&plan_bytes) != expected_plan_sha256
    {
        return Err("EXP-0018 preflight or plan hash disagrees with its binding".into());
    }

    // Rebuild every header commitment before returning rows to the caller that
    // owns the sole full-record decode.
    let (prior, profile_rows) = inspect_configuration(
        root,
        receipt,
        configuration,
        configuration_sha256.to_owned(),
        REGISTRATION_SHA256.to_owned(),
    )?;
    let expected_preflight = encode_profile_preflight(
        configuration,
        configuration_sha256.to_owned(),
        prior,
        &profile_rows,
    )?;
    if preflight_bytes != expected_preflight {
        return Err("EXP-0018 profile preflight disagrees with fresh header inspection".into());
    }
    let profile_rows_sha256 = profile_rows_sha256(&preflight_bytes)?;
    let record_rows = build_plan_rows(&profile_rows, &configuration.intervals)?;
    let expected_plan = encode_plan(
        configuration,
        configuration_sha256.to_owned(),
        expected_profile_preflight_sha256.to_owned(),
        profile_rows_sha256.clone(),
        &record_rows,
        preflight_bytes.len(),
    )?;
    if plan_bytes != expected_plan.bytes {
        return Err("EXP-0018 value-free plan disagrees with fresh header inspection".into());
    }
    Ok(ProductionPlanBinding {
        record_rows,
        record_rows_sha256: expected_plan.record_rows_sha256,
        candidate_valid_samples_by_stream: expected_plan.candidate_valid_samples_by_stream,
        profile_rows_sha256,
    })
}

fn fresh_profile_object_summaries(
    prior: &[PriorProfileObjectSummary],
    rows: &[ProfileHashRow],
) -> Result<Vec<ProfileObjectSummary>, Box<dyn Error>> {
    let mut summaries = Vec::with_capacity(prior.len());
    for item in prior {
        let object_rows = rows
            .iter()
            .filter(|row| {
                row.station_id == item.station_id
                    && row.interval_id == item.interval_id
                    && row.fdsn == item.fdsn
                    && row.object_sha256 == item.object_sha256
            })
            .collect::<Vec<_>>();
        if u64::try_from(object_rows.len())? != item.qualified_records {
            return Err("EXP-0018 qualified object-row count changed".into());
        }
        let profile_rows_sha256 = domain_hash(
            PROFILE_OBJECT_ROWS_HASH_DOMAIN,
            &object_rows
                .iter()
                .map(|row| row.hash_row())
                .collect::<Vec<_>>(),
        )?;
        summaries.push(ProfileObjectSummary {
            station_id: item.station_id.clone(),
            interval_id: item.interval_id.clone(),
            fdsn: item.fdsn.clone(),
            object_sha256: item.object_sha256.clone(),
            object_bytes: item.object_bytes,
            records_inspected: item.records_inspected,
            qualified_records: item.qualified_records,
            profile_counts: item.profile_counts.clone(),
            first_record_start_unix_nanos: item.first_record_start_unix_nanos,
            last_record_end_exclusive_unix_nanos: item.last_record_end_exclusive_unix_nanos,
            profile_rows_sha256,
            failures: item.failures,
        });
    }
    Ok(summaries)
}

fn fresh_plan_object_summaries(
    prior: &[super::observed_profile_qualified_reference::PlanObjectSummary],
    rows: &[PlanRecordRow],
) -> Result<Vec<PlanObjectSummary>, Box<dyn Error>> {
    let mut summaries = Vec::with_capacity(prior.len());
    for item in prior {
        let object_rows = rows
            .iter()
            .filter(|row| {
                row.station_id == item.station_id
                    && row.interval_id == item.interval_id
                    && row.fdsn == item.fdsn
                    && row.object_content_sha256 == item.object_content_sha256
            })
            .collect::<Vec<_>>();
        if u64::try_from(object_rows.len())? != item.records {
            return Err("EXP-0018 plan object-row count changed".into());
        }
        let record_rows_sha256 = domain_hash(
            PLAN_OBJECT_RECORD_ROWS_HASH_DOMAIN,
            &object_rows
                .iter()
                .map(|row| row.hash_row())
                .collect::<Vec<_>>(),
        )?;
        summaries.push(PlanObjectSummary {
            station_id: item.station_id.clone(),
            interval_id: item.interval_id.clone(),
            fdsn: item.fdsn.clone(),
            object_content_sha256: item.object_content_sha256.clone(),
            records: item.records,
            segments: item.segments,
            profile_counts: item.profile_counts.clone(),
            first_record_start_unix_nanos: item.first_record_start_unix_nanos,
            last_record_end_exclusive_unix_nanos: item.last_record_end_exclusive_unix_nanos,
            candidate_valid_samples: item.candidate_valid_samples,
            record_rows_sha256,
        });
    }
    Ok(summaries)
}

fn required_stream_set<'a>(streams: impl Iterator<Item = &'a str>) -> BTreeSet<String> {
    streams.map(str::to_owned).collect()
}

fn require_registered_streams<'a>(
    streams: impl Iterator<Item = &'a str>,
) -> Result<(), Box<dyn Error>> {
    if required_stream_set(streams)
        != REQUIRED_STREAMS
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
    {
        return Err("EXP-0018 does not retain both exact registered streams".into());
    }
    Ok(())
}

fn registered_map(gsc: &'static str, pasc: &'static str) -> BTreeMap<String, &'static str> {
    BTreeMap::from([
        (REQUIRED_STREAMS[0].to_owned(), gsc),
        (REQUIRED_STREAMS[1].to_owned(), pasc),
    ])
}

fn validate_registration(value: &str) -> Result<(), Box<dyn Error>> {
    validate_sha256(value)?;
    if value != REGISTRATION_SHA256 {
        return Err("EXP-0018 registration hash is not the frozen identity".into());
    }
    Ok(())
}

fn outside_git_root(value: &str, label: &str) -> Result<PathBuf, Box<dyn Error>> {
    let root = PathBuf::from(value).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err(format!("{label} must be an outside-Git directory").into());
    }
    Ok(root)
}

fn require_fresh_output_path(path: &Path, label: &str) -> Result<(), Box<dyn Error>> {
    if !path.is_absolute() || path.exists() {
        return Err(format!("{label} output must be a new absolute path").into());
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("{label} has no parent"))?;
    let parent = parent.canonicalize()?;
    if !parent.is_dir() || find_repository_root(&parent).is_some() {
        return Err(format!("{label} parent must be outside Git").into());
    }
    Ok(())
}

fn require_plan_output_path(output: &Path, preflight: &Path) -> Result<(), Box<dyn Error>> {
    require_fresh_output_path(output, "EXP-0018 plan")?;
    refuse_file_in_git_worktree(preflight, "EXP-0018 profile preflight")?;
    let parent = output
        .parent()
        .ok_or("EXP-0018 plan output has no parent")?;
    let parent = parent.canonicalize()?;
    if preflight.parent() != Some(parent.as_path()) {
        return Err("EXP-0018 profile preflight and plan must share one parent".into());
    }
    let entries = fs::read_dir(&parent)?
        .map(|entry| entry.and_then(|value| value.path().canonicalize()))
        .collect::<Result<BTreeSet<_>, _>>()?;
    if entries != BTreeSet::from([preflight.to_path_buf()]) {
        return Err("EXP-0018 plan parent must contain only its profile preflight".into());
    }
    Ok(())
}

fn domain_hash<T: Serialize>(domain: &[u8], value: &T) -> Result<String, Box<dyn Error>> {
    let encoded = serde_json::to_vec(value)?;
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(encoded);
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_domain_stream_provenance_is_exact_and_distinct() -> Result<(), Box<dyn Error>> {
        require_registered_streams(REQUIRED_STREAMS.into_iter())?;
        assert_eq!(
            registered_map("M/S**2", "M/S"),
            BTreeMap::from([
                ("CI.GSC.--.HNZ".to_owned(), "M/S**2"),
                ("CI.PASC.00.HHZ".to_owned(), "M/S"),
            ])
        );
        assert_ne!(
            PROFILE_PREFLIGHT_SCHEMA,
            super::super::observed_profile_qualified_reference::PROFILE_PREFLIGHT_SCHEMA
        );
        assert_ne!(
            PLAN_SCHEMA,
            super::super::observed_profile_qualified_reference::PLAN_SCHEMA
        );
        Ok(())
    }

    #[test]
    fn preflight_and_plan_cap_matches_registration() {
        assert_eq!(MAXIMUM_PREFLIGHT_AND_PLAN_BYTES, 8_388_608);
        assert_eq!(WARMUP_SAMPLES, 150);
        assert_eq!(LOOKAHEAD_SAMPLES, 0);
    }
}
