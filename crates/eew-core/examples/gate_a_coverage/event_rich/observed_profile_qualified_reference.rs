//! EXP-0017 observed-profile-qualified preflight contracts.
//!
//! The command reuses the strict value-free header inspector but carries fresh
//! EXP-0017 identities and admits only the six profiles qualified by EXP-0016.
//! It never invokes the waveform sample decoder or emits an amplitude.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use eew_core::{ArchiveRecordWalker, find_repository_root};
use eew_domain::ContentHash;
use eew_ingest::{
    MINISEED_PROFILE_INSPECTION_IDENTITY, MiniSeedLimits, MiniSeedProfileInspection,
    inspect_miniseed_profile,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    ConfiguredRole, EventRichConfiguration, PROVIDER_ID, load_configuration,
    observed_profile_inventory::normalized_signature_id, read_bounded_file, read_event_rich_object,
    refuse_file_in_git_worktree, sha256_hex, validate_sha256, validate_value_free_json,
    verify_event_rich_receipt, write_result_to_path,
};

pub(super) const EXP0017_REGISTRATION_SHA256: &str =
    "036c623dfbfcec54c08e061abf0d91327c70fc260f468216b8f01a356ec8bed2";
pub(super) const PROFILE_PREFLIGHT_SCHEMA: &str =
    "eew.exp0017-observed-profile-qualified-admitted-sample-profile-preflight/1";
pub(super) const PROFILE_PREFLIGHT_IDENTITY: &str =
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-profile-preflight/1";
pub(super) const PLAN_SCHEMA: &str =
    "eew.exp0017-observed-profile-qualified-admitted-sample-typed-reference-plan/1";
pub(super) const PLAN_IDENTITY: &str =
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-plan-export/1";
pub(super) const PUBLIC_QUALIFICATION_IDENTITY: &str =
    "eew-xtask/exp0016-observed-miniseed-profile-public-qualification/1";
pub(super) const PUBLIC_QUALIFICATION_SHA256: &str =
    "09c566191a9a4ba1c43f86031c217f5214b6112d4de14691ca2d3acb14a29609";
pub(super) const PROFILE_ROWS_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-profile-rows-v1\0";
pub(super) const PROFILE_OBJECTS_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-profile-objects-v1\0";
pub(super) const PROFILE_PREFLIGHT_SUMMARY_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-profile-preflight-v1\0";
pub(super) const RECORD_ROWS_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-admitted-sample-record-rows-v1\0";
pub(super) const PLAN_SUMMARY_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-admitted-sample-plan-v1\0";
pub(super) const PLAN_OBJECT_RECORD_ROWS_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-plan-object-record-rows-v1\0";
pub(super) const PLAN_OBJECTS_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-plan-objects-v1\0";

const OUTPUT_ENVIRONMENT: &str = "EEW_GATE_A_EXP0017_PROFILE_PREFLIGHT_PATH";
const PLAN_OUTPUT_ENVIRONMENT: &str = "EEW_GATE_A_EXP0017_PLAN_PATH";
const EVIDENCE_CLASS: &str = "historical_scientific_replay_without_latency_claim";
const MAX_PREFLIGHT_BYTES: usize = 16 * 1_048_576;
const MAX_RETAINED_FAILURES: usize = 16;
const SAMPLE_PERIOD_NANOS: i64 = 10_000_000;
const TIMING_QUANTUM_NANOS: u64 = 1_000;
const CONTINUITY_RESIDUAL_NANOS: u64 = 2_001;
const WARMUP_SAMPLES: u64 = 150;

pub(super) const SIGNATURE_21DA: &str =
    "21da2bd1c5f0b65d535c707574d4c147d82b62bb1c205c499eac29d051736b0d";
pub(super) const SIGNATURE_6B91: &str =
    "6b9114cf486cc9a9c0fd4e52ab9f7be976b081a001e8ac47e8ded40fa0545766";
pub(super) const SIGNATURE_85BB: &str =
    "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f";
pub(super) const SIGNATURE_8E93: &str =
    "8e934d763f98c005315ef14e3270262241721b65ab9d87e36672a7ed5d736b3b";
pub(super) const SIGNATURE_9622: &str =
    "96224b7d74bfb6f2908d65452ad674a3045f4b3701c29b0c7865d69d6b4bea35";
pub(super) const SIGNATURE_EBB1: &str =
    "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13";

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct QualifiedProfile {
    signature_id: &'static str,
    represented_observed_records: u64,
    blockette_1001_microsecond_correction: i8,
    applied_time_correction_nanos: i64,
    blockette_1001_reserved: u8,
    compatibility_class: &'static str,
}

pub(super) const QUALIFIED_PROFILES: [QualifiedProfile; 6] = [
    QualifiedProfile {
        signature_id: SIGNATURE_21DA,
        represented_observed_records: 3,
        blockette_1001_microsecond_correction: 96,
        applied_time_correction_nanos: 96_000,
        blockette_1001_reserved: 70,
        compatibility_class: "legacy_compatibility_nonzero_reserved_octet",
    },
    QualifiedProfile {
        signature_id: SIGNATURE_6B91,
        represented_observed_records: 166_834,
        blockette_1001_microsecond_correction: 93,
        applied_time_correction_nanos: 93_000,
        blockette_1001_reserved: 70,
        compatibility_class: "legacy_compatibility_nonzero_reserved_octet",
    },
    QualifiedProfile {
        signature_id: SIGNATURE_85BB,
        represented_observed_records: 20,
        blockette_1001_microsecond_correction: 0,
        applied_time_correction_nanos: 0,
        blockette_1001_reserved: 0,
        compatibility_class: "reserved_zero_baseline",
    },
    QualifiedProfile {
        signature_id: SIGNATURE_8E93,
        represented_observed_records: 10_898,
        blockette_1001_microsecond_correction: 91,
        applied_time_correction_nanos: 91_000,
        blockette_1001_reserved: 70,
        compatibility_class: "legacy_compatibility_nonzero_reserved_octet",
    },
    QualifiedProfile {
        signature_id: SIGNATURE_9622,
        represented_observed_records: 6,
        blockette_1001_microsecond_correction: 89,
        applied_time_correction_nanos: 89_000,
        blockette_1001_reserved: 70,
        compatibility_class: "legacy_compatibility_nonzero_reserved_octet",
    },
    QualifiedProfile {
        signature_id: SIGNATURE_EBB1,
        represented_observed_records: 19_922,
        blockette_1001_microsecond_correction: 94,
        applied_time_correction_nanos: 94_000,
        blockette_1001_reserved: 70,
        compatibility_class: "legacy_compatibility_nonzero_reserved_octet",
    },
];

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct SecondaryDomain {
    sample_count_minimum: usize,
    sample_count_maximum: usize,
    timing_quality_exact_set: [u8; 3],
    frame_count_exact_set: [u8; 6],
    microsecond_correction_exact_set: [i8; 6],
    blockette_1001_reserved_exact_set: [u8; 2],
    activity_flags_exact_set: [u8; 1],
    io_clock_flags_exact_set: [u8; 1],
    data_quality_flags_exact_set: [u8; 1],
    v3_flags_exact_set: [u8; 1],
}

pub(super) const SECONDARY_DOMAIN: SecondaryDomain = SecondaryDomain {
    sample_count_minimum: 4,
    sample_count_maximum: 692,
    timing_quality_exact_set: [80, 90, 100],
    frame_count_exact_set: [1, 2, 3, 5, 6, 7],
    microsecond_correction_exact_set: [0, 89, 91, 93, 94, 96],
    blockette_1001_reserved_exact_set: [0, 70],
    activity_flags_exact_set: [0],
    io_clock_flags_exact_set: [0x20],
    data_quality_flags_exact_set: [0],
    v3_flags_exact_set: [0],
};

#[derive(Clone, Debug, Serialize)]
pub(super) struct ProfileHashRow {
    pub(super) station_id: String,
    pub(super) interval_id: String,
    pub(super) fdsn: String,
    pub(super) object_sha256: String,
    archive_record_ordinal: u64,
    record_offset_bytes: usize,
    record_sha256: String,
    pub(super) profile_id: &'static str,
    record_length_bytes: usize,
    start_time_unix_nanos: i64,
    expected_next_sample_time_unix_nanos: i64,
    sample_count: usize,
    timing_quality_percent: u8,
    blockette_1001_frame_count: u8,
    activity_flags: u8,
    io_clock_flags: u8,
    data_quality_flags: u8,
}

impl ProfileHashRow {
    pub(super) fn hash_row(&self) -> serde_json::Value {
        serde_json::json!([
            self.station_id,
            self.interval_id,
            self.fdsn,
            self.object_sha256,
            self.archive_record_ordinal,
            self.record_offset_bytes,
            self.record_sha256,
            self.profile_id,
            self.record_length_bytes,
            self.start_time_unix_nanos,
            self.expected_next_sample_time_unix_nanos,
            self.sample_count,
            self.timing_quality_percent,
            self.blockette_1001_frame_count,
            self.activity_flags,
            self.io_clock_flags,
            self.data_quality_flags,
        ])
    }
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ProfileObjectSummary {
    pub(super) station_id: String,
    pub(super) interval_id: String,
    pub(super) fdsn: String,
    pub(super) object_sha256: String,
    pub(super) object_bytes: usize,
    pub(super) records_inspected: u64,
    pub(super) qualified_records: u64,
    pub(super) profile_counts: BTreeMap<&'static str, u64>,
    pub(super) first_record_start_unix_nanos: Option<i64>,
    pub(super) last_record_end_exclusive_unix_nanos: Option<i64>,
    profile_rows_sha256: String,
    pub(super) failures: u64,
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

#[derive(Clone, Debug, Serialize)]
pub(super) struct ProfileFailure {
    station_id: String,
    interval_id: String,
    fdsn: String,
    object_sha256: String,
    archive_record_ordinal: Option<u64>,
    record_sha256: Option<String>,
    reason: &'static str,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct ClaimLimits {
    waveform_amplitudes_accessed: bool,
    full_sample_decode_used: bool,
    private_paths_emitted: bool,
    profile_substitution_addition_merge_rewrite_or_relaxation_authorized: bool,
    reserved_octet_70_interpreted_semantically: bool,
    reserved_octet_70_fdsn_conformance_claimed: bool,
    natural_waveform_suitability: bool,
    universal_miniseed_equivalence: bool,
    detector_or_picker_selection: bool,
    captured_or_modeled_latency: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct ProfilePreflightCore {
    schema_version: &'static str,
    inspector_identity: &'static str,
    header_inspection_identity: &'static str,
    public_qualification_identity: &'static str,
    public_qualification_sha256: &'static str,
    evidence_class: &'static str,
    experiment_id: &'static str,
    exp0017_registration_sha256: String,
    configuration_sha256: String,
    receipt_sha256: String,
    provider_id: &'static str,
    qualified_profiles: [QualifiedProfile; 6],
    observed_secondary_domain: SecondaryDomain,
    pub(super) object_summaries: Vec<ProfileObjectSummary>,
    object_summaries_sha256: String,
    pub(super) observed_profile_counts: BTreeMap<&'static str, u64>,
    pub(super) records_inspected: u64,
    pub(super) qualified_records: u64,
    profile_rows_sha256: String,
    pub(super) retained_failures: Vec<ProfileFailure>,
    pub(super) unretained_failure_count: u64,
    pub(super) verdict: &'static str,
    claim_limits: ClaimLimits,
}

#[derive(Debug, Serialize)]
struct ProfilePreflight {
    #[serde(flatten)]
    core: ProfilePreflightCore,
    deterministic_summary_sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(super) struct PlanRecordRow {
    pub(super) station_id: String,
    pub(super) interval_id: String,
    pub(super) fdsn: String,
    pub(super) object_content_sha256: String,
    pub(super) archive_record_ordinal: u64,
    pub(super) record_sha256: String,
    pub(super) record_start_unix_nanos: i64,
    pub(super) sample_count: u32,
    pub(super) timing_precision_basis: &'static str,
    pub(super) timing_quantum_nanos: u64,
    pub(super) segment_index: u32,
    pub(super) segment_sample_offset: u64,
    pub(super) record_offset_bytes: usize,
    pub(super) profile_id: &'static str,
}

impl PlanRecordRow {
    pub(super) fn hash_row(&self) -> serde_json::Value {
        serde_json::json!([
            self.station_id,
            self.interval_id,
            self.fdsn,
            self.object_content_sha256,
            self.archive_record_ordinal,
            self.record_sha256,
            self.record_start_unix_nanos,
            self.sample_count,
            self.timing_precision_basis,
            self.timing_quantum_nanos,
            self.segment_index,
            self.segment_sample_offset,
            self.record_offset_bytes,
            self.profile_id,
        ])
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(super) struct PlanObjectSummary {
    pub(super) station_id: String,
    pub(super) interval_id: String,
    pub(super) fdsn: String,
    pub(super) object_content_sha256: String,
    pub(super) records: u64,
    pub(super) segments: u32,
    pub(super) profile_counts: BTreeMap<&'static str, u64>,
    pub(super) first_record_start_unix_nanos: i64,
    pub(super) last_record_end_exclusive_unix_nanos: i64,
    pub(super) candidate_valid_samples: u64,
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

pub(super) struct PlanTopologySummary {
    pub(super) objects: Vec<PlanObjectSummary>,
    pub(super) candidate_valid_samples_by_stream: BTreeMap<String, u64>,
}

#[derive(Debug, Serialize)]
struct ValueFreePlan {
    schema_version: &'static str,
    planner_identity: &'static str,
    evidence_class: &'static str,
    exp0017_registration_sha256: &'static str,
    configuration_sha256: String,
    receipt_sha256: String,
    record_rows_emitted: bool,
    record_rows_count: u64,
    record_rows_sha256: String,
    object_plan_summaries: Vec<PlanObjectSummary>,
    object_plan_summaries_sha256: String,
    candidate_valid_samples_by_stream: BTreeMap<String, u64>,
    physical_unit_by_stream: BTreeMap<String, &'static str>,
    profile_preflight_sha256: String,
    profile_rows_sha256: String,
    profile_classification_before_amplitudes: bool,
    full_sample_decode_used: bool,
    waveform_amplitudes_used: bool,
    coalesced_trace_identity_used: bool,
    interpolation_used: bool,
    fitted_shift_used: bool,
    timestamp_relabeling_used: bool,
    outcome_selected_exclusion_used: bool,
    deterministic_summary_sha256: String,
}

/// Header-only commitments that a production exporter must verify before its
/// first sample decode. The rows cover only records intersecting the frozen
/// configured intervals; the profile preflight still covers every record in
/// every immutable daily object.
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

pub(super) fn export_profile_preflight(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    let output = std::env::var_os(OUTPUT_ENVIRONMENT)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{OUTPUT_ENVIRONMENT} is required"))?;
    require_fresh_output_path(&output)?;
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

fn build_plan(
    arguments: impl Iterator<Item = String>,
    output: &Path,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 7 {
        return Err(concat!(
            "usage: gate_a_coverage ",
            "event-rich-exp0017-observed-profile-qualified-admitted-sample-plan ",
            "<private-object-root> <private-acquisition-receipt> ",
            "<run-configuration-json> <run-configuration-sha256> ",
            "<profile-preflight-json> <profile-preflight-sha256> ",
            "<exp0017-registration-sha256>"
        )
        .into());
    }
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err("EXP-0017 object root must be an outside-Git directory".into());
    }
    validate_sha256(&fields[3])?;
    validate_sha256(&fields[5])?;
    validate_sha256(&fields[6])?;
    if fields[6] != EXP0017_REGISTRATION_SHA256 {
        return Err("EXP-0017 registration hash is not the frozen identity".into());
    }
    let preflight_path = PathBuf::from(&fields[4]).canonicalize()?;
    require_plan_output_path(output, &preflight_path)?;
    let preflight_bytes = read_bounded_file(
        &preflight_path,
        u64::try_from(MAX_PREFLIGHT_BYTES)?,
        "EXP-0017 profile preflight",
    )?;
    validate_value_free_json(&preflight_bytes)?;
    if sha256_hex(&preflight_bytes) != fields[5] {
        return Err("EXP-0017 profile-preflight hash disagrees with its binding".into());
    }
    let preflight: serde_json::Value = serde_json::from_slice(&preflight_bytes)?;
    let (configuration, configuration_sha256) =
        load_configuration(Path::new(&fields[2]), &fields[3])?;
    let receipt = verify_event_rich_receipt(Path::new(&fields[1]), &configuration)?;
    let (observed_core, observed_rows) = inspect_configuration(
        &root,
        &receipt,
        &configuration,
        configuration_sha256.clone(),
        fields[6].clone(),
    )?;
    validate_bound_preflight(
        &preflight,
        &observed_core,
        &configuration_sha256,
        &configuration.corpus.acquisition_receipt_sha256,
    )?;
    let record_rows = build_plan_rows(&observed_rows, &configuration.intervals)?;
    let record_rows_sha256 = domain_hash(
        RECORD_ROWS_HASH_DOMAIN,
        &record_rows
            .iter()
            .map(PlanRecordRow::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let topology = summarize_plan_rows(&record_rows, &configuration.intervals)?;
    let object_plan_summaries = topology.objects;
    let candidate_valid_samples_by_stream = topology.candidate_valid_samples_by_stream;
    let object_plan_summaries_sha256 = domain_hash(
        PLAN_OBJECTS_HASH_DOMAIN,
        &object_plan_summaries
            .iter()
            .map(PlanObjectSummary::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let record_rows_count = u64::try_from(record_rows.len())?;
    let physical_unit_by_stream =
        registered_units(candidate_valid_samples_by_stream.keys().map(String::as_str))?;
    let profile_rows_sha256 = observed_core.profile_rows_sha256.clone();
    let deterministic_summary_sha256 = domain_hash(
        PLAN_SUMMARY_HASH_DOMAIN,
        &serde_json::json!([
            EXP0017_REGISTRATION_SHA256,
            configuration_sha256,
            configuration.corpus.acquisition_receipt_sha256,
            record_rows_sha256,
            record_rows_count,
            object_plan_summaries_sha256,
            candidate_valid_samples_by_stream,
            physical_unit_by_stream,
            fields[5],
            profile_rows_sha256,
        ]),
    )?;
    let plan = ValueFreePlan {
        schema_version: PLAN_SCHEMA,
        planner_identity: PLAN_IDENTITY,
        evidence_class: EVIDENCE_CLASS,
        exp0017_registration_sha256: EXP0017_REGISTRATION_SHA256,
        configuration_sha256,
        receipt_sha256: configuration.corpus.acquisition_receipt_sha256,
        record_rows_emitted: false,
        record_rows_count,
        record_rows_sha256,
        object_plan_summaries,
        object_plan_summaries_sha256,
        candidate_valid_samples_by_stream,
        physical_unit_by_stream,
        profile_preflight_sha256: fields[5].clone(),
        profile_rows_sha256,
        profile_classification_before_amplitudes: true,
        full_sample_decode_used: false,
        waveform_amplitudes_used: false,
        coalesced_trace_identity_used: false,
        interpolation_used: false,
        fitted_shift_used: false,
        timestamp_relabeling_used: false,
        outcome_selected_exclusion_used: false,
        deterministic_summary_sha256,
    };
    let mut json = serde_json::to_vec_pretty(&plan)?;
    json.push(b'\n');
    if preflight_bytes.len().saturating_add(json.len()) > MAX_PREFLIGHT_BYTES {
        return Err("EXP-0017 profile preflight and plan exceed 16 MiB".into());
    }
    validate_value_free_json(&json)?;
    Ok(json)
}

fn build_profile_preflight(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 5 {
        return Err(concat!(
            "usage: gate_a_coverage event-rich-exp0017-observed-profile-preflight ",
            "<private-object-root> <private-acquisition-receipt> ",
            "<run-configuration-json> <run-configuration-sha256> ",
            "<exp0017-registration-sha256>"
        )
        .into());
    }
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err("EXP-0017 object root must be an outside-Git directory".into());
    }
    let registration_sha256 = &fields[4];
    validate_sha256(registration_sha256)?;
    if registration_sha256 != EXP0017_REGISTRATION_SHA256 {
        return Err("EXP-0017 registration hash is not the frozen identity".into());
    }
    let (configuration, configuration_sha256) =
        load_configuration(Path::new(&fields[2]), &fields[3])?;
    let receipt = verify_event_rich_receipt(Path::new(&fields[1]), &configuration)?;
    let (core, _) = inspect_configuration(
        &root,
        &receipt,
        &configuration,
        configuration_sha256,
        registration_sha256.clone(),
    )?;
    let deterministic_summary_sha256 = preflight_summary_hash(&core)?;
    let mut json = serde_json::to_vec_pretty(&ProfilePreflight {
        core,
        deterministic_summary_sha256,
    })?;
    json.push(b'\n');
    if json.len() > MAX_PREFLIGHT_BYTES {
        return Err(format!(
            "EXP-0017 profile preflight is {} bytes; maximum is {MAX_PREFLIGHT_BYTES}",
            json.len()
        )
        .into());
    }
    Ok(json)
}

pub(super) fn inspect_configuration(
    root: &Path,
    receipt: &super::VerifiedEventRichReceipt,
    configuration: &EventRichConfiguration,
    configuration_sha256: String,
    registration_sha256: String,
) -> Result<(ProfilePreflightCore, Vec<ProfileHashRow>), Box<dyn Error>> {
    inspect_configuration_scoped(
        root,
        receipt,
        configuration,
        configuration_sha256,
        registration_sha256,
        false,
    )
}

pub(super) fn inspect_development_configuration(
    root: &Path,
    receipt: &super::VerifiedEventRichReceipt,
    configuration: &EventRichConfiguration,
    configuration_sha256: String,
    registration_sha256: String,
) -> Result<(ProfilePreflightCore, Vec<ProfileHashRow>), Box<dyn Error>> {
    inspect_configuration_scoped(
        root,
        receipt,
        configuration,
        configuration_sha256,
        registration_sha256,
        true,
    )
}

fn inspect_configuration_scoped(
    root: &Path,
    receipt: &super::VerifiedEventRichReceipt,
    configuration: &EventRichConfiguration,
    configuration_sha256: String,
    registration_sha256: String,
    development: bool,
) -> Result<(ProfilePreflightCore, Vec<ProfileHashRow>), Box<dyn Error>> {
    if configuration.native_sample_rate_hz != 100 {
        return Err("EXP-0017 configuration is not native 100 Hz".into());
    }
    let mut object_summaries = Vec::new();
    let mut all_rows = Vec::new();
    let mut observed_profile_counts = BTreeMap::<&'static str, u64>::new();
    let mut retained_failures = Vec::new();
    let mut total_failures = 0_u64;
    for station in &configuration.stations {
        let vertical = station
            .streams
            .iter()
            .filter(|stream| stream.role == ConfiguredRole::Vertical)
            .collect::<Vec<_>>();
        if vertical.len() != 1 {
            return Err("EXP-0017 requires one exact vertical stream per station".into());
        }
        let stream = vertical[0];
        for object in &stream.objects {
            let bytes = read_event_rich_object(root, receipt, &object.key, &object.content_sha256)?;
            let mut walker = ArchiveRecordWalker::new(&bytes);
            let mut object_rows = Vec::new();
            let mut profile_counts = BTreeMap::<&'static str, u64>::new();
            let mut records_inspected = 0_u64;
            let mut qualified_records = 0_u64;
            let mut failures = 0_u64;
            let mut offset = 0_usize;
            let mut first_start = None;
            let mut last_end = None;
            while let Some(next) = walker.next_record() {
                let (ordinal, record_bytes) = match next {
                    Ok(value) => value,
                    Err(_) => {
                        count_failure(&mut total_failures, &mut failures)?;
                        retain_failure(
                            &mut retained_failures,
                            ProfileFailure {
                                station_id: station.station_id.clone(),
                                interval_id: object.interval_id.clone(),
                                fdsn: stream.fdsn.clone(),
                                object_sha256: object.content_sha256.clone(),
                                archive_record_ordinal: None,
                                record_sha256: None,
                                reason: "record_framing_rejected",
                            },
                        );
                        break;
                    }
                };
                records_inspected = records_inspected
                    .checked_add(1)
                    .ok_or("EXP-0017 record count overflow")?;
                let inspection =
                    match inspect_miniseed_profile(record_bytes, MiniSeedLimits::default()) {
                        Ok(value) => value,
                        Err(_) => {
                            count_failure(&mut total_failures, &mut failures)?;
                            retain_failure(
                                &mut retained_failures,
                                ProfileFailure {
                                    station_id: station.station_id.clone(),
                                    interval_id: object.interval_id.clone(),
                                    fdsn: stream.fdsn.clone(),
                                    object_sha256: object.content_sha256.clone(),
                                    archive_record_ordinal: Some(ordinal),
                                    record_sha256: Some(sha256_hex(record_bytes)),
                                    reason: "header_preflight_rejected",
                                },
                            );
                            offset = offset
                                .checked_add(record_bytes.len())
                                .ok_or("EXP-0017 record offset overflow")?;
                            continue;
                        }
                    };
                if inspection_fdsn(&inspection) != stream.fdsn {
                    count_failure(&mut total_failures, &mut failures)?;
                    retain_failure(
                        &mut retained_failures,
                        ProfileFailure {
                            station_id: station.station_id.clone(),
                            interval_id: object.interval_id.clone(),
                            fdsn: stream.fdsn.clone(),
                            object_sha256: object.content_sha256.clone(),
                            archive_record_ordinal: Some(ordinal),
                            record_sha256: Some(inspection.raw_sha256.to_hex()),
                            reason: "stream_identity_mismatch",
                        },
                    );
                    offset = offset
                        .checked_add(record_bytes.len())
                        .ok_or("EXP-0017 record offset overflow")?;
                    continue;
                }
                let classification = if development {
                    classify_development_profile(&inspection)
                } else {
                    classify_profile(&inspection)
                };
                let profile_id = match classification {
                    Ok(value) => value,
                    Err(reason) => {
                        count_failure(&mut total_failures, &mut failures)?;
                        retain_failure(
                            &mut retained_failures,
                            ProfileFailure {
                                station_id: station.station_id.clone(),
                                interval_id: object.interval_id.clone(),
                                fdsn: stream.fdsn.clone(),
                                object_sha256: object.content_sha256.clone(),
                                archive_record_ordinal: Some(ordinal),
                                record_sha256: Some(inspection.raw_sha256.to_hex()),
                                reason,
                            },
                        );
                        offset = offset
                            .checked_add(record_bytes.len())
                            .ok_or("EXP-0017 record offset overflow")?;
                        continue;
                    }
                };
                qualified_records = qualified_records
                    .checked_add(1)
                    .ok_or("EXP-0017 qualified count overflow")?;
                increment(&mut profile_counts, profile_id)?;
                increment(&mut observed_profile_counts, profile_id)?;
                let timing_quality_percent = inspection
                    .timing_quality
                    .timing_quality_percent
                    .ok_or("qualified EXP-0017 profile has no timing quality")?;
                let frame_count = inspection
                    .timing_quality
                    .blockette_1001_frame_count
                    .ok_or("qualified EXP-0017 profile has no frame count")?;
                first_start.get_or_insert(inspection.start_time_utc.unix_nanos());
                last_end = Some(inspection.expected_next_sample_time_utc.unix_nanos());
                object_rows.push(ProfileHashRow {
                    station_id: station.station_id.clone(),
                    interval_id: object.interval_id.clone(),
                    fdsn: stream.fdsn.clone(),
                    object_sha256: object.content_sha256.clone(),
                    archive_record_ordinal: ordinal,
                    record_offset_bytes: offset,
                    record_sha256: inspection.raw_sha256.to_hex(),
                    profile_id,
                    record_length_bytes: inspection.record_length_bytes,
                    start_time_unix_nanos: inspection.start_time_utc.unix_nanos(),
                    expected_next_sample_time_unix_nanos: inspection
                        .expected_next_sample_time_utc
                        .unix_nanos(),
                    sample_count: inspection.sample_count,
                    timing_quality_percent,
                    blockette_1001_frame_count: frame_count,
                    activity_flags: inspection.timing_quality.activity_flags,
                    io_clock_flags: inspection.timing_quality.io_clock_flags,
                    data_quality_flags: inspection.timing_quality.data_quality_flags,
                });
                offset = offset
                    .checked_add(record_bytes.len())
                    .ok_or("EXP-0017 record offset overflow")?;
            }
            let profile_rows_sha256 = domain_hash(
                PROFILE_ROWS_HASH_DOMAIN,
                &object_rows
                    .iter()
                    .map(ProfileHashRow::hash_row)
                    .collect::<Vec<_>>(),
            )?;
            all_rows.extend(object_rows);
            object_summaries.push(ProfileObjectSummary {
                station_id: station.station_id.clone(),
                interval_id: object.interval_id.clone(),
                fdsn: stream.fdsn.clone(),
                object_sha256: object.content_sha256.clone(),
                object_bytes: bytes.len(),
                records_inspected,
                qualified_records,
                profile_counts,
                first_record_start_unix_nanos: first_start,
                last_record_end_exclusive_unix_nanos: last_end,
                profile_rows_sha256,
                failures,
            });
        }
    }
    object_summaries.sort_by(|left, right| {
        (
            left.station_id.as_str(),
            left.interval_id.as_str(),
            left.fdsn.as_str(),
            left.object_sha256.as_str(),
        )
            .cmp(&(
                right.station_id.as_str(),
                right.interval_id.as_str(),
                right.fdsn.as_str(),
                right.object_sha256.as_str(),
            ))
    });
    all_rows.sort_by(|left, right| {
        (
            left.station_id.as_str(),
            left.interval_id.as_str(),
            left.fdsn.as_str(),
            left.archive_record_ordinal,
        )
            .cmp(&(
                right.station_id.as_str(),
                right.interval_id.as_str(),
                right.fdsn.as_str(),
                right.archive_record_ordinal,
            ))
    });
    let profile_rows_sha256 = domain_hash(
        PROFILE_ROWS_HASH_DOMAIN,
        &all_rows
            .iter()
            .map(ProfileHashRow::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let object_summaries_sha256 = domain_hash(
        PROFILE_OBJECTS_HASH_DOMAIN,
        &object_summaries
            .iter()
            .map(ProfileObjectSummary::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let records_inspected = object_summaries.iter().try_fold(0_u64, |total, item| {
        total
            .checked_add(item.records_inspected)
            .ok_or("EXP-0017 record total overflow")
    })?;
    let qualified_records = object_summaries.iter().try_fold(0_u64, |total, item| {
        total
            .checked_add(item.qualified_records)
            .ok_or("EXP-0017 qualified total overflow")
    })?;
    let verdict = if total_failures == 0 && records_inspected == qualified_records {
        "pass"
    } else {
        "insufficient_evidence"
    };
    let retained_failure_count = u64::try_from(retained_failures.len())?;
    let core = ProfilePreflightCore {
        schema_version: PROFILE_PREFLIGHT_SCHEMA,
        inspector_identity: PROFILE_PREFLIGHT_IDENTITY,
        header_inspection_identity: MINISEED_PROFILE_INSPECTION_IDENTITY,
        public_qualification_identity: PUBLIC_QUALIFICATION_IDENTITY,
        public_qualification_sha256: PUBLIC_QUALIFICATION_SHA256,
        evidence_class: EVIDENCE_CLASS,
        experiment_id: "EXP-0017",
        exp0017_registration_sha256: registration_sha256,
        configuration_sha256,
        receipt_sha256: configuration.corpus.acquisition_receipt_sha256.clone(),
        provider_id: PROVIDER_ID,
        qualified_profiles: QUALIFIED_PROFILES,
        observed_secondary_domain: SECONDARY_DOMAIN,
        object_summaries,
        object_summaries_sha256,
        observed_profile_counts,
        records_inspected,
        qualified_records,
        profile_rows_sha256,
        retained_failures,
        unretained_failure_count: total_failures.saturating_sub(retained_failure_count),
        verdict,
        claim_limits: ClaimLimits {
            waveform_amplitudes_accessed: false,
            full_sample_decode_used: false,
            private_paths_emitted: false,
            profile_substitution_addition_merge_rewrite_or_relaxation_authorized: false,
            reserved_octet_70_interpreted_semantically: false,
            reserved_octet_70_fdsn_conformance_claimed: false,
            natural_waveform_suitability: false,
            universal_miniseed_equivalence: false,
            detector_or_picker_selection: false,
            captured_or_modeled_latency: false,
            warning_capability: false,
            operational_qualification: false,
        },
    };
    Ok((core, all_rows))
}

fn validate_bound_preflight(
    preflight: &serde_json::Value,
    observed: &ProfilePreflightCore,
    configuration_sha256: &str,
    receipt_sha256: &str,
) -> Result<(), Box<dyn Error>> {
    let fields = preflight
        .as_object()
        .ok_or("EXP-0017 profile preflight is not an object")?;
    let expected_fields = BTreeSet::from([
        "schema_version",
        "inspector_identity",
        "header_inspection_identity",
        "public_qualification_identity",
        "public_qualification_sha256",
        "evidence_class",
        "experiment_id",
        "exp0017_registration_sha256",
        "configuration_sha256",
        "receipt_sha256",
        "provider_id",
        "qualified_profiles",
        "observed_secondary_domain",
        "object_summaries",
        "object_summaries_sha256",
        "observed_profile_counts",
        "records_inspected",
        "qualified_records",
        "profile_rows_sha256",
        "retained_failures",
        "unretained_failure_count",
        "verdict",
        "claim_limits",
        "deterministic_summary_sha256",
    ]);
    if fields.keys().map(String::as_str).collect::<BTreeSet<_>>() != expected_fields {
        return Err("EXP-0017 profile-preflight fields changed".into());
    }
    if fields
        .get("schema_version")
        .and_then(serde_json::Value::as_str)
        != Some(PROFILE_PREFLIGHT_SCHEMA)
        || fields
            .get("inspector_identity")
            .and_then(serde_json::Value::as_str)
            != Some(PROFILE_PREFLIGHT_IDENTITY)
        || fields
            .get("header_inspection_identity")
            .and_then(serde_json::Value::as_str)
            != Some(MINISEED_PROFILE_INSPECTION_IDENTITY)
        || fields
            .get("public_qualification_identity")
            .and_then(serde_json::Value::as_str)
            != Some(PUBLIC_QUALIFICATION_IDENTITY)
        || fields
            .get("public_qualification_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(PUBLIC_QUALIFICATION_SHA256)
        || fields
            .get("evidence_class")
            .and_then(serde_json::Value::as_str)
            != Some(EVIDENCE_CLASS)
        || fields
            .get("experiment_id")
            .and_then(serde_json::Value::as_str)
            != Some("EXP-0017")
        || fields
            .get("exp0017_registration_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(EXP0017_REGISTRATION_SHA256)
        || fields
            .get("configuration_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(configuration_sha256)
        || fields
            .get("receipt_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(receipt_sha256)
        || fields
            .get("provider_id")
            .and_then(serde_json::Value::as_str)
            != Some(PROVIDER_ID)
        || fields.get("verdict").and_then(serde_json::Value::as_str) != Some("pass")
        || fields.get("retained_failures") != Some(&serde_json::json!([]))
        || fields
            .get("unretained_failure_count")
            .and_then(serde_json::Value::as_u64)
            != Some(0)
    {
        return Err("EXP-0017 profile preflight did not pass its frozen identity".into());
    }
    let records_inspected = fields
        .get("records_inspected")
        .and_then(serde_json::Value::as_u64)
        .ok_or("EXP-0017 preflight record count is invalid")?;
    let qualified_records = fields
        .get("qualified_records")
        .and_then(serde_json::Value::as_u64)
        .ok_or("EXP-0017 preflight qualified count is invalid")?;
    if records_inspected == 0 || records_inspected != qualified_records {
        return Err("EXP-0017 preflight did not qualify every record".into());
    }
    let expected_dynamic = [
        (
            "qualified_profiles",
            serde_json::to_value(observed.qualified_profiles)?,
        ),
        (
            "observed_secondary_domain",
            serde_json::to_value(observed.observed_secondary_domain)?,
        ),
        (
            "object_summaries",
            serde_json::to_value(&observed.object_summaries)?,
        ),
        (
            "object_summaries_sha256",
            serde_json::to_value(&observed.object_summaries_sha256)?,
        ),
        (
            "observed_profile_counts",
            serde_json::to_value(&observed.observed_profile_counts)?,
        ),
        (
            "records_inspected",
            serde_json::to_value(observed.records_inspected)?,
        ),
        (
            "qualified_records",
            serde_json::to_value(observed.qualified_records)?,
        ),
        (
            "profile_rows_sha256",
            serde_json::to_value(&observed.profile_rows_sha256)?,
        ),
        ("claim_limits", serde_json::to_value(observed.claim_limits)?),
    ];
    for (name, expected) in expected_dynamic {
        if fields.get(name) != Some(&expected) {
            return Err(format!(
                "EXP-0017 profile preflight disagrees with the independent {name} observation"
            )
            .into());
        }
    }
    let summary = domain_hash(
        PROFILE_PREFLIGHT_SUMMARY_HASH_DOMAIN,
        &serde_json::json!([
            fields["schema_version"],
            fields["inspector_identity"],
            fields["header_inspection_identity"],
            fields["public_qualification_identity"],
            fields["public_qualification_sha256"],
            fields["exp0017_registration_sha256"],
            fields["configuration_sha256"],
            fields["receipt_sha256"],
            fields["qualified_profiles"],
            fields["observed_secondary_domain"],
            fields["object_summaries_sha256"],
            fields["observed_profile_counts"],
            fields["records_inspected"],
            fields["qualified_records"],
            fields["profile_rows_sha256"],
            fields["retained_failures"],
            fields["unretained_failure_count"],
            fields["verdict"],
            fields["claim_limits"],
        ]),
    )?;
    if fields
        .get("deterministic_summary_sha256")
        .and_then(serde_json::Value::as_str)
        != Some(summary.as_str())
    {
        return Err("EXP-0017 profile-preflight summary hash disagrees".into());
    }
    Ok(())
}

pub(super) fn validate_production_inputs(
    root: &Path,
    receipt: &super::VerifiedEventRichReceipt,
    configuration: &EventRichConfiguration,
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
    refuse_file_in_git_worktree(&profile_preflight_path, "EXP-0017 profile preflight")?;
    refuse_file_in_git_worktree(&plan_path, "EXP-0017 value-free plan")?;
    let preflight_bytes = read_bounded_file(
        &profile_preflight_path,
        u64::try_from(MAX_PREFLIGHT_BYTES)?,
        "EXP-0017 profile preflight",
    )?;
    let plan_bytes = read_bounded_file(
        &plan_path,
        u64::try_from(MAX_PREFLIGHT_BYTES)?,
        "EXP-0017 value-free plan",
    )?;
    if preflight_bytes.len().saturating_add(plan_bytes.len()) > MAX_PREFLIGHT_BYTES {
        return Err("EXP-0017 profile preflight and plan exceed 16 MiB".into());
    }
    validate_value_free_json(&preflight_bytes)?;
    validate_value_free_json(&plan_bytes)?;
    if sha256_hex(&preflight_bytes) != expected_profile_preflight_sha256
        || sha256_hex(&plan_bytes) != expected_plan_sha256
    {
        return Err("EXP-0017 preflight or plan hash disagrees with its binding".into());
    }

    // Rebuild the complete header observation before any caller is permitted
    // to invoke the waveform sample decoder.
    let (observed_preflight, observed_profile_rows) = inspect_configuration(
        root,
        receipt,
        configuration,
        configuration_sha256.to_owned(),
        EXP0017_REGISTRATION_SHA256.to_owned(),
    )?;
    let preflight: serde_json::Value = serde_json::from_slice(&preflight_bytes)?;
    validate_bound_preflight(
        &preflight,
        &observed_preflight,
        configuration_sha256,
        &configuration.corpus.acquisition_receipt_sha256,
    )?;

    let record_rows = build_plan_rows(&observed_profile_rows, &configuration.intervals)?;
    let record_rows_sha256 = domain_hash(
        RECORD_ROWS_HASH_DOMAIN,
        &record_rows
            .iter()
            .map(PlanRecordRow::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let topology = summarize_plan_rows(&record_rows, &configuration.intervals)?;
    let object_plan_summaries_sha256 = domain_hash(
        PLAN_OBJECTS_HASH_DOMAIN,
        &topology
            .objects
            .iter()
            .map(PlanObjectSummary::hash_row)
            .collect::<Vec<_>>(),
    )?;
    let physical_unit_by_stream = registered_units(
        topology
            .candidate_valid_samples_by_stream
            .keys()
            .map(String::as_str),
    )?;

    let plan: serde_json::Value = serde_json::from_slice(&plan_bytes)?;
    let fields = plan
        .as_object()
        .ok_or("EXP-0017 value-free plan is not an object")?;
    let expected_fields = BTreeSet::from([
        "schema_version",
        "planner_identity",
        "evidence_class",
        "exp0017_registration_sha256",
        "configuration_sha256",
        "receipt_sha256",
        "record_rows_emitted",
        "record_rows_count",
        "record_rows_sha256",
        "object_plan_summaries",
        "object_plan_summaries_sha256",
        "candidate_valid_samples_by_stream",
        "physical_unit_by_stream",
        "profile_preflight_sha256",
        "profile_rows_sha256",
        "profile_classification_before_amplitudes",
        "full_sample_decode_used",
        "waveform_amplitudes_used",
        "coalesced_trace_identity_used",
        "interpolation_used",
        "fitted_shift_used",
        "timestamp_relabeling_used",
        "outcome_selected_exclusion_used",
        "deterministic_summary_sha256",
    ]);
    if fields.keys().map(String::as_str).collect::<BTreeSet<_>>() != expected_fields {
        return Err("EXP-0017 value-free plan fields changed".into());
    }
    let record_rows_count = u64::try_from(record_rows.len())?;
    let object_plan_summaries = serde_json::to_value(&topology.objects)?;
    let candidate_counts = serde_json::to_value(&topology.candidate_valid_samples_by_stream)?;
    let units = serde_json::to_value(&physical_unit_by_stream)?;
    if fields
        .get("schema_version")
        .and_then(serde_json::Value::as_str)
        != Some(PLAN_SCHEMA)
        || fields
            .get("planner_identity")
            .and_then(serde_json::Value::as_str)
            != Some(PLAN_IDENTITY)
        || fields
            .get("evidence_class")
            .and_then(serde_json::Value::as_str)
            != Some(EVIDENCE_CLASS)
        || fields
            .get("exp0017_registration_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(EXP0017_REGISTRATION_SHA256)
        || fields
            .get("configuration_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(configuration_sha256)
        || fields
            .get("receipt_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(configuration.corpus.acquisition_receipt_sha256.as_str())
        || fields
            .get("record_rows_emitted")
            .and_then(serde_json::Value::as_bool)
            != Some(false)
        || fields
            .get("record_rows_count")
            .and_then(serde_json::Value::as_u64)
            != Some(record_rows_count)
        || fields
            .get("record_rows_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(record_rows_sha256.as_str())
        || fields.get("object_plan_summaries") != Some(&object_plan_summaries)
        || fields
            .get("object_plan_summaries_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(object_plan_summaries_sha256.as_str())
        || fields.get("candidate_valid_samples_by_stream") != Some(&candidate_counts)
        || fields.get("physical_unit_by_stream") != Some(&units)
        || fields
            .get("profile_preflight_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(expected_profile_preflight_sha256)
        || fields
            .get("profile_rows_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(observed_preflight.profile_rows_sha256.as_str())
        || fields
            .get("profile_classification_before_amplitudes")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
        || fields
            .get("full_sample_decode_used")
            .and_then(serde_json::Value::as_bool)
            != Some(false)
        || [
            "waveform_amplitudes_used",
            "coalesced_trace_identity_used",
            "interpolation_used",
            "fitted_shift_used",
            "timestamp_relabeling_used",
            "outcome_selected_exclusion_used",
        ]
        .iter()
        .any(|name| fields.get(*name).and_then(serde_json::Value::as_bool) != Some(false))
    {
        return Err("EXP-0017 value-free plan lineage or topology changed".into());
    }
    let expected_summary = domain_hash(
        PLAN_SUMMARY_HASH_DOMAIN,
        &serde_json::json!([
            EXP0017_REGISTRATION_SHA256,
            configuration_sha256,
            configuration.corpus.acquisition_receipt_sha256,
            record_rows_sha256,
            record_rows_count,
            object_plan_summaries_sha256,
            topology.candidate_valid_samples_by_stream,
            physical_unit_by_stream,
            expected_profile_preflight_sha256,
            observed_preflight.profile_rows_sha256,
        ]),
    )?;
    if fields
        .get("deterministic_summary_sha256")
        .and_then(serde_json::Value::as_str)
        != Some(expected_summary.as_str())
    {
        return Err("EXP-0017 value-free plan summary hash disagrees".into());
    }
    Ok(ProductionPlanBinding {
        record_rows,
        record_rows_sha256,
        candidate_valid_samples_by_stream: topology.candidate_valid_samples_by_stream,
        profile_rows_sha256: observed_preflight.profile_rows_sha256,
    })
}

pub(super) fn build_plan_rows(
    rows: &[ProfileHashRow],
    intervals: &[super::ConfiguredInterval],
) -> Result<Vec<PlanRecordRow>, Box<dyn Error>> {
    let bounds = intervals
        .iter()
        .map(|interval| {
            (
                interval.interval_id.as_str(),
                (interval.start_unix_nanos, interval.end_exclusive_unix_nanos),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut plan_rows = Vec::with_capacity(rows.len());
    let mut previous_object: Option<(String, String, String, String)> = None;
    let mut previous_end = 0_i64;
    let mut previous_profile = "";
    let mut segment_index = 0_u32;
    let mut segment_sample_offset = 0_u64;
    for row in rows {
        let (interval_start, interval_end) = bounds
            .get(row.interval_id.as_str())
            .copied()
            .ok_or("EXP-0017 profile row names an unknown interval")?;
        if row.expected_next_sample_time_unix_nanos <= interval_start
            || row.start_time_unix_nanos >= interval_end
        {
            continue;
        }
        let object = (
            row.station_id.clone(),
            row.interval_id.clone(),
            row.fdsn.clone(),
            row.object_sha256.clone(),
        );
        if previous_object.as_ref() != Some(&object) {
            segment_index = 0;
            segment_sample_offset = 0;
        } else {
            let residual = row
                .start_time_unix_nanos
                .checked_sub(previous_end)
                .ok_or("EXP-0017 continuity residual overflow")?;
            if residual.unsigned_abs() > CONTINUITY_RESIDUAL_NANOS
                || row.profile_id != previous_profile
            {
                segment_index = segment_index
                    .checked_add(1)
                    .ok_or("EXP-0017 segment index overflow")?;
                segment_sample_offset = 0;
            }
        }
        let sample_count = u32::try_from(row.sample_count)?;
        plan_rows.push(PlanRecordRow {
            station_id: row.station_id.clone(),
            interval_id: row.interval_id.clone(),
            fdsn: row.fdsn.clone(),
            object_content_sha256: row.object_sha256.clone(),
            archive_record_ordinal: row.archive_record_ordinal,
            record_sha256: row.record_sha256.clone(),
            record_start_unix_nanos: row.start_time_unix_nanos,
            sample_count,
            timing_precision_basis: "mini_seed2_blockette1001",
            timing_quantum_nanos: TIMING_QUANTUM_NANOS,
            segment_index,
            segment_sample_offset,
            record_offset_bytes: row.record_offset_bytes,
            profile_id: row.profile_id,
        });
        segment_sample_offset = segment_sample_offset
            .checked_add(u64::from(sample_count))
            .ok_or("EXP-0017 segment sample offset overflow")?;
        previous_object = Some(object);
        previous_end = row.expected_next_sample_time_unix_nanos;
        previous_profile = row.profile_id;
    }
    Ok(plan_rows)
}

pub(super) fn summarize_plan_rows(
    rows: &[PlanRecordRow],
    intervals: &[super::ConfiguredInterval],
) -> Result<PlanTopologySummary, Box<dyn Error>> {
    if rows.is_empty() {
        return Err("EXP-0017 plan contains no record commitments".into());
    }
    let bounds = intervals
        .iter()
        .map(|interval| {
            (
                interval.interval_id.as_str(),
                (interval.start_unix_nanos, interval.end_exclusive_unix_nanos),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut counts = BTreeMap::<String, u64>::new();
    let mut summaries = Vec::new();
    let mut first = 0_usize;
    while first < rows.len() {
        let identity = (
            rows[first].station_id.as_str(),
            rows[first].interval_id.as_str(),
            rows[first].fdsn.as_str(),
            rows[first].object_content_sha256.as_str(),
        );
        let mut end = first + 1;
        while end < rows.len()
            && (
                rows[end].station_id.as_str(),
                rows[end].interval_id.as_str(),
                rows[end].fdsn.as_str(),
                rows[end].object_content_sha256.as_str(),
            ) == identity
        {
            end += 1;
        }
        let object_rows = &rows[first..end];
        let mut profile_counts = BTreeMap::<&'static str, u64>::new();
        let mut object_candidates = 0_u64;
        for row in object_rows {
            let count = candidate_count(row, &bounds)?;
            object_candidates = object_candidates
                .checked_add(count)
                .ok_or("EXP-0017 object candidate count overflow")?;
            let stream_count = counts.entry(row.fdsn.clone()).or_default();
            *stream_count = stream_count
                .checked_add(count)
                .ok_or("EXP-0017 candidate count overflow")?;
            increment(&mut profile_counts, row.profile_id)?;
        }
        let last = object_rows
            .last()
            .ok_or("EXP-0017 object plan summary is empty")?;
        let last_end = last
            .record_start_unix_nanos
            .checked_add(i64::from(last.sample_count) * SAMPLE_PERIOD_NANOS)
            .ok_or("EXP-0017 object end timestamp overflow")?;
        let segments = object_rows
            .iter()
            .map(|row| row.segment_index)
            .max()
            .ok_or("EXP-0017 object has no segment")?
            .checked_add(1)
            .ok_or("EXP-0017 segment count overflow")?;
        summaries.push(PlanObjectSummary {
            station_id: identity.0.to_owned(),
            interval_id: identity.1.to_owned(),
            fdsn: identity.2.to_owned(),
            object_content_sha256: identity.3.to_owned(),
            records: u64::try_from(object_rows.len())?,
            segments,
            profile_counts,
            first_record_start_unix_nanos: object_rows[0].record_start_unix_nanos,
            last_record_end_exclusive_unix_nanos: last_end,
            candidate_valid_samples: object_candidates,
            record_rows_sha256: domain_hash(
                PLAN_OBJECT_RECORD_ROWS_HASH_DOMAIN,
                &object_rows
                    .iter()
                    .map(|row| row.hash_row())
                    .collect::<Vec<_>>(),
            )?,
        });
        first = end;
    }
    Ok(PlanTopologySummary {
        objects: summaries,
        candidate_valid_samples_by_stream: counts,
    })
}

fn candidate_count(
    row: &PlanRecordRow,
    bounds: &BTreeMap<&str, (i64, i64)>,
) -> Result<u64, Box<dyn Error>> {
    let (start, end) = bounds
        .get(row.interval_id.as_str())
        .copied()
        .ok_or("EXP-0017 plan row names an unknown interval")?;
    let mut count = 0_u64;
    for source_index in 0..row.sample_count {
        let timestamp = row
            .record_start_unix_nanos
            .checked_add(i64::from(source_index) * SAMPLE_PERIOD_NANOS)
            .ok_or("EXP-0017 sample timestamp overflow")?;
        let segment_offset = row
            .segment_sample_offset
            .checked_add(u64::from(source_index))
            .ok_or("EXP-0017 segment sample offset overflow")?;
        if timestamp >= start && timestamp < end && segment_offset >= WARMUP_SAMPLES {
            count = count
                .checked_add(1)
                .ok_or("EXP-0017 candidate count overflow")?;
        }
    }
    Ok(count)
}

fn registered_units<'a>(
    streams: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, &'static str>, Box<dyn Error>> {
    let mut units = BTreeMap::new();
    for fdsn in streams {
        let unit = match fdsn {
            "CI.GSC.--.HNZ" | "CI.AAA.--.HNZ" => "M/S**2",
            "CI.PASC.00.HHZ" | "CI.BBB.00.HHZ" => "M/S",
            _ => return Err(format!("EXP-0017 has no unit contract for {fdsn}").into()),
        };
        units.insert(fdsn.to_owned(), unit);
    }
    if units.len() != 2 {
        return Err("EXP-0017 plan does not retain both registered typed streams".into());
    }
    Ok(units)
}

fn require_plan_output_path(output: &Path, preflight: &Path) -> Result<(), Box<dyn Error>> {
    if !output.is_absolute() || output.exists() {
        return Err("EXP-0017 plan output must be a new absolute path".into());
    }
    refuse_file_in_git_worktree(preflight, "EXP-0017 profile preflight")?;
    let parent = output
        .parent()
        .ok_or("EXP-0017 plan output has no parent")?
        .canonicalize()?;
    if !parent.is_dir() || find_repository_root(&parent).is_some() {
        return Err("EXP-0017 plan parent must be outside Git".into());
    }
    if preflight.parent() != Some(parent.as_path()) {
        return Err("EXP-0017 profile preflight and plan must share one parent".into());
    }
    let entries = fs::read_dir(&parent)?
        .map(|entry| entry.and_then(|value| value.path().canonicalize()))
        .collect::<Result<BTreeSet<_>, _>>()?;
    if entries != BTreeSet::from([preflight.to_path_buf()]) {
        return Err("EXP-0017 plan parent must contain only its profile preflight".into());
    }
    Ok(())
}

pub(super) fn classify_profile(
    inspection: &MiniSeedProfileInspection,
) -> Result<&'static str, &'static str> {
    let timing_quality = inspection
        .timing_quality
        .timing_quality_percent
        .ok_or("unqualified_secondary_domain")?;
    let frame_count = inspection
        .timing_quality
        .blockette_1001_frame_count
        .ok_or("unqualified_secondary_domain")?;
    if !(SECONDARY_DOMAIN.sample_count_minimum..=SECONDARY_DOMAIN.sample_count_maximum)
        .contains(&inspection.sample_count)
        || !SECONDARY_DOMAIN
            .timing_quality_exact_set
            .contains(&timing_quality)
        || !SECONDARY_DOMAIN
            .frame_count_exact_set
            .contains(&frame_count)
    {
        return Err("unqualified_secondary_domain");
    }
    let signature =
        normalized_signature_id(inspection).map_err(|_| "normalized_signature_hash_failed")?;
    match signature.as_str() {
        SIGNATURE_21DA => Ok(SIGNATURE_21DA),
        SIGNATURE_6B91 => Ok(SIGNATURE_6B91),
        SIGNATURE_85BB => Ok(SIGNATURE_85BB),
        SIGNATURE_8E93 => Ok(SIGNATURE_8E93),
        SIGNATURE_9622 => Ok(SIGNATURE_9622),
        SIGNATURE_EBB1 => Ok(SIGNATURE_EBB1),
        _ => Err("unqualified_profile_signature"),
    }
}

// Exact additional development signature: +97 us, reserved octet 70. All 440
// retained DJJ records matched libmseed/ObsPy, including timing-quality 90/100.
// The frozen six-profile registered classifier and its domain are unchanged.
pub(super) const DEVELOPMENT_PROFILE_97: &str =
    "39495b9151adc561130a2db7c6fa867c038366b144ae1cfe3651e3ce8974d128";

fn classify_development_profile(
    inspection: &MiniSeedProfileInspection,
) -> Result<&'static str, &'static str> {
    match classify_profile(inspection) {
        Err("unqualified_profile_signature") => {
            let signature = normalized_signature_id(inspection)
                .map_err(|_| "normalized_signature_hash_failed")?;
            if signature == DEVELOPMENT_PROFILE_97 {
                Ok(DEVELOPMENT_PROFILE_97)
            } else {
                Err("unqualified_profile_signature")
            }
        }
        result => result,
    }
}

fn preflight_summary_hash(core: &ProfilePreflightCore) -> Result<String, Box<dyn Error>> {
    let failures = core
        .retained_failures
        .iter()
        .map(|failure| {
            serde_json::json!([
                failure.station_id,
                failure.interval_id,
                failure.fdsn,
                failure.object_sha256,
                failure.archive_record_ordinal,
                failure.record_sha256,
                failure.reason,
            ])
        })
        .collect::<Vec<_>>();
    domain_hash(
        PROFILE_PREFLIGHT_SUMMARY_HASH_DOMAIN,
        &serde_json::json!([
            core.schema_version,
            core.inspector_identity,
            core.header_inspection_identity,
            core.public_qualification_identity,
            core.public_qualification_sha256,
            core.exp0017_registration_sha256,
            core.configuration_sha256,
            core.receipt_sha256,
            core.qualified_profiles,
            core.observed_secondary_domain,
            core.object_summaries_sha256,
            core.observed_profile_counts,
            core.records_inspected,
            core.qualified_records,
            core.profile_rows_sha256,
            failures,
            core.unretained_failure_count,
            core.verdict,
            core.claim_limits,
        ]),
    )
}

fn inspection_fdsn(value: &MiniSeedProfileInspection) -> String {
    let source = &value.source;
    let location = if source.location().is_empty() {
        "--"
    } else {
        source.location()
    };
    format!(
        "{}.{}.{}.{}",
        source.network(),
        source.station(),
        location,
        source.channel()
    )
}

fn count_failure(total: &mut u64, object: &mut u64) -> Result<(), Box<dyn Error>> {
    *total = total
        .checked_add(1)
        .ok_or("EXP-0017 failure count overflow")?;
    *object = object
        .checked_add(1)
        .ok_or("EXP-0017 failure count overflow")?;
    Ok(())
}

fn increment(
    counts: &mut BTreeMap<&'static str, u64>,
    key: &'static str,
) -> Result<(), Box<dyn Error>> {
    let next = counts
        .get(key)
        .copied()
        .unwrap_or_default()
        .checked_add(1)
        .ok_or("EXP-0017 profile count overflow")?;
    counts.insert(key, next);
    Ok(())
}

fn retain_failure(destination: &mut Vec<ProfileFailure>, failure: ProfileFailure) {
    if destination.len() < MAX_RETAINED_FAILURES {
        destination.push(failure);
    }
}

fn domain_hash<T: Serialize>(domain: &[u8], value: &T) -> Result<String, Box<dyn Error>> {
    let bytes = serde_json::to_vec(value)?;
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(bytes);
    Ok(ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

fn require_fresh_output_path(path: &Path) -> Result<(), Box<dyn Error>> {
    if !path.is_absolute() || path.exists() {
        return Err("EXP-0017 profile-preflight output must be a new absolute path".into());
    }
    let parent = path
        .parent()
        .ok_or("EXP-0017 profile-preflight output has no parent")?
        .canonicalize()?;
    if !parent.is_dir() || find_repository_root(&parent).is_some() {
        return Err("EXP-0017 profile-preflight parent must be outside Git".into());
    }
    if fs::read_dir(&parent)?.next().transpose()?.is_some() {
        return Err("EXP-0017 profile-preflight parent must be freshly empty".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CASES: [(&[u8], &str); 7] = [
        (
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/miniseed-differential/v2/records/",
                "exp0016-21da-corr96-reserved70-frame6.mseed"
            )),
            SIGNATURE_21DA,
        ),
        (
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/miniseed-differential/v2/records/",
                "exp0016-6b91-corr93-reserved70-samples692.mseed"
            )),
            SIGNATURE_6B91,
        ),
        (
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/miniseed-differential/v2/records/",
                "exp0016-85bb-corr00-reserved00-samples200.mseed"
            )),
            SIGNATURE_85BB,
        ),
        (
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/miniseed-differential/v2/records/",
                "exp0016-85bb-corr00-reserved00-samples4.mseed"
            )),
            SIGNATURE_85BB,
        ),
        (
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/miniseed-differential/v2/records/",
                "exp0016-8e93-corr91-reserved70-frame3.mseed"
            )),
            SIGNATURE_8E93,
        ),
        (
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/miniseed-differential/v2/records/",
                "exp0016-9622-corr89-reserved70-frame2.mseed"
            )),
            SIGNATURE_9622,
        ),
        (
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/miniseed-differential/v2/records/",
                "exp0016-ebb1-corr94-reserved70-frame5.mseed"
            )),
            SIGNATURE_EBB1,
        ),
    ];

    #[test]
    fn every_publicly_qualified_signature_is_admitted() -> Result<(), Box<dyn Error>> {
        for (raw, expected) in CASES {
            let inspection = inspect_miniseed_profile(raw, MiniSeedLimits::default())?;
            assert_eq!(normalized_signature_id(&inspection)?, expected);
            assert_eq!(classify_profile(&inspection), Ok(expected));
        }
        Ok(())
    }

    #[test]
    fn development_profile_97_keeps_registered_scope_and_domain_failures()
    -> Result<(), Box<dyn Error>> {
        let mut raw = CASES[1].0.to_vec();
        raw[61] = 97;
        let inspect = |bytes: &[u8]| inspect_miniseed_profile(bytes, MiniSeedLimits::default());
        let inspection = inspect(&raw)?;
        assert_eq!(
            normalized_signature_id(&inspection)?,
            DEVELOPMENT_PROFILE_97
        );
        assert_eq!(
            classify_profile(&inspection),
            Err("unqualified_profile_signature")
        );
        assert_eq!(
            classify_development_profile(&inspection),
            Ok(DEVELOPMENT_PROFILE_97)
        );
        for (offset, value, expected) in [
            (61, 98, "unqualified_profile_signature"),
            (62, 0, "unqualified_profile_signature"),
            (60, 95, "unqualified_secondary_domain"),
            (63, 4, "unqualified_secondary_domain"),
        ] {
            let mut changed = raw.clone();
            changed[offset] = value;
            assert_eq!(
                classify_development_profile(&inspect(&changed)?),
                Err(expected)
            );
        }
        for (raw, expected) in CASES {
            assert_eq!(classify_development_profile(&inspect(raw)?), Ok(expected));
        }
        Ok(())
    }

    #[test]
    fn secondary_domain_and_signature_mutations_fail_closed() -> Result<(), Box<dyn Error>> {
        let mut timing_quality = CASES[2].0.to_vec();
        timing_quality[60] = 95;
        let inspection = inspect_miniseed_profile(&timing_quality, MiniSeedLimits::default())?;
        assert_eq!(
            classify_profile(&inspection),
            Err("unqualified_secondary_domain")
        );

        let mut frame_count = CASES[2].0.to_vec();
        frame_count[63] = 4;
        let inspection = inspect_miniseed_profile(&frame_count, MiniSeedLimits::default())?;
        assert_eq!(
            classify_profile(&inspection),
            Err("unqualified_secondary_domain")
        );

        let mut reserved = CASES[2].0.to_vec();
        reserved[62] = 70;
        let inspection = inspect_miniseed_profile(&reserved, MiniSeedLimits::default())?;
        assert_eq!(
            classify_profile(&inspection),
            Err("unqualified_profile_signature")
        );
        Ok(())
    }

    fn profile_row(ordinal: u64, start: i64, end: i64, profile_id: &'static str) -> ProfileHashRow {
        ProfileHashRow {
            station_id: "AAA".to_owned(),
            interval_id: "window_01".to_owned(),
            fdsn: "CI.AAA.--.HNZ".to_owned(),
            object_sha256: "a".repeat(64),
            archive_record_ordinal: ordinal,
            record_offset_bytes: usize::try_from(ordinal).unwrap_or_default() * 512,
            record_sha256: format!("{ordinal:064x}"),
            profile_id,
            record_length_bytes: 512,
            start_time_unix_nanos: start,
            expected_next_sample_time_unix_nanos: end,
            sample_count: 200,
            timing_quality_percent: 100,
            blockette_1001_frame_count: 6,
            activity_flags: 0,
            io_clock_flags: 0x20,
            data_quality_flags: 0,
        }
    }

    fn interval(start: i64, end: i64) -> super::super::ConfiguredInterval {
        super::super::ConfiguredInterval {
            interval_id: "window_01".to_owned(),
            start_unix_nanos: start,
            end_exclusive_unix_nanos: end,
        }
    }

    #[test]
    fn plan_segmentation_resets_on_true_gap_and_profile_change() -> Result<(), Box<dyn Error>> {
        let rows = vec![
            profile_row(0, 0, 2_000_000_000, SIGNATURE_85BB),
            profile_row(1, 2_000_000_000, 4_000_000_000, SIGNATURE_85BB),
            profile_row(2, 4_000_000_000, 6_000_000_000, SIGNATURE_6B91),
            profile_row(3, 7_000_000_000, 9_000_000_000, SIGNATURE_6B91),
        ];
        let plan = build_plan_rows(&rows, &[interval(0, 9_000_000_000)])?;
        assert_eq!(
            plan.iter()
                .map(|row| (row.segment_index, row.segment_sample_offset))
                .collect::<Vec<_>>(),
            [(0, 0), (0, 200), (1, 0), (2, 0)]
        );
        assert_ne!(
            domain_hash(
                RECORD_ROWS_HASH_DOMAIN,
                &plan.iter().map(PlanRecordRow::hash_row).collect::<Vec<_>>()
            )?,
            "0".repeat(64)
        );
        Ok(())
    }

    #[test]
    fn plan_commits_only_records_intersecting_the_frozen_interval() -> Result<(), Box<dyn Error>> {
        let rows = vec![
            profile_row(0, -4_000_000_000, -2_000_000_000, SIGNATURE_85BB),
            profile_row(1, -1_000_000_000, 1_000_000_000, SIGNATURE_85BB),
            profile_row(2, 1_000_000_000, 3_000_000_000, SIGNATURE_85BB),
            profile_row(3, 4_000_000_000, 6_000_000_000, SIGNATURE_85BB),
        ];
        let plan = build_plan_rows(&rows, &[interval(0, 4_000_000_000)])?;
        assert_eq!(
            plan.iter()
                .map(|row| row.archive_record_ordinal)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(plan[0].segment_index, 0);
        assert_eq!(plan[0].segment_sample_offset, 0);
        assert_eq!(plan[1].segment_sample_offset, 200);
        Ok(())
    }

    #[test]
    fn public_aliases_keep_the_two_registered_typed_units() -> Result<(), Box<dyn Error>> {
        assert_eq!(
            registered_units(["CI.AAA.--.HNZ", "CI.BBB.00.HHZ"].into_iter())?,
            BTreeMap::from([
                ("CI.AAA.--.HNZ".to_owned(), "M/S**2"),
                ("CI.BBB.00.HHZ".to_owned(), "M/S"),
            ])
        );
        Ok(())
    }
}
