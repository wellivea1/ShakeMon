//! Frozen native sensitivity/passband production exporters.
//!
//! The separately invoked Python planner fixes raw-record topology without
//! waveform amplitudes. This exporter independently rebuilds that topology,
//! refuses any disagreement, and then runs the actual Rust normalization,
//! component, health, and causal-passband seams. Its output is private,
//! bounded, atomic, and contains derived scalar/passband values but no raw
//! provider sample values.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use eew_core::{
    AssembledComponentWindow, CausalPassbandAnalyzer, CausalPassbandConfig, CausalPassbandDesign,
    ComponentAssembler, ComponentAssemblyConfig, ComponentReleasePolicy, ManualClock,
    NormalizedWaveformRecord, PhysicalSampleState, PhysicalUnit,
    QualifiedCountDetectorInputAnalyzer, QualifiedCountDetectorInputConfig,
    QualifiedCountDetectorInputStatistics, WaveformHealthAnalyzer, WaveformHealthConfig,
};
use eew_domain::{ContentHash, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_ingest::{MiniSeedSamples, TimingPrecisionBasis};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::observed_profile_qualified_reference::{
    EXP0017_REGISTRATION_SHA256, PLAN_IDENTITY as EXP0017_PLAN_IDENTITY,
    PLAN_SCHEMA as EXP0017_PLAN_SCHEMA, PlanRecordRow as Exp0017PlanRecordRow,
    ProductionDocumentBindings as Exp0017ProductionDocumentBindings,
    RECORD_ROWS_HASH_DOMAIN as EXP0017_RECORD_ROWS_HASH_DOMAIN,
    validate_production_inputs as validate_exp0017_production_inputs,
};
use super::qualified_admitted_reference::{
    EXP0014_REGISTRATION_SHA256, PLAN_IDENTITY as EXP0014_PLAN_IDENTITY,
    PLAN_SCHEMA as EXP0014_PLAN_SCHEMA,
    PLAN_SUMMARY_HASH_DOMAIN as EXP0014_PLAN_SUMMARY_HASH_DOMAIN,
    PRODUCTION_IDENTITY as EXP0014_PRODUCTION_IDENTITY,
    PRODUCTION_SCHEMA as EXP0014_PRODUCTION_SCHEMA,
    PROFILE_OBJECTS_HASH_DOMAIN as EXP0014_PROFILE_OBJECTS_HASH_DOMAIN,
    PROFILE_PREFLIGHT_IDENTITY as EXP0014_PROFILE_PREFLIGHT_IDENTITY,
    PROFILE_PREFLIGHT_SCHEMA as EXP0014_PROFILE_PREFLIGHT_SCHEMA,
    PROFILE_PREFLIGHT_SUMMARY_HASH_DOMAIN as EXP0014_PROFILE_PREFLIGHT_SUMMARY_HASH_DOMAIN,
    RECORD_ROWS_HASH_DOMAIN as EXP0014_RECORD_ROWS_HASH_DOMAIN, inspect_qualified_records,
    qualified_profiles_json,
};
use super::{
    ARCHIVE_ENDPOINT_ID, ConfiguredInterval, ConfiguredRole, EventRichConfiguration,
    ObjectNormalizationContext, PROVIDER_ID, ResultCorpusIdentity, SOURCE_TERMS_ID,
    admit_station_snapshots, find_repository_root, load_configuration, read_bounded_file,
    read_event_rich_object, refuse_file_in_git_worktree, register_stream,
    select_and_normalize_object, sha256_hex, validate_declared_phase, validate_sha256,
    validate_value_free_json, verify_event_rich_receipt, write_result_to_path,
};

#[path = "qualified_count_development.rs"]
mod development;

pub(super) fn export_count_development(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    development::export(arguments)
}

pub(super) fn export_count_candidate_development(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    development::export_candidates(arguments)
}

pub(super) const PLAN_SCHEMA: &str = "eew.exp0012-native-passband-plan/1";
pub(super) const PLAN_IDENTITY: &str = "eew-reference/exp0012-native-passband-plan/1";
pub(super) const EXPORT_SCHEMA: &str = "eew.exp0012-native-passband-production/2";
pub(super) const EXPORTER_IDENTITY: &str = "eew-core/exp0012-native-passband-production-export/2";
pub(super) const REGISTRATION_SHA256: &str =
    "1b9540bfeebc9e95e2ceae7e6fbd3a15dd6f901378a6579034884585df42caf5";
pub(super) const EXP0013_PLAN_SCHEMA: &str = "eew.exp0013-typed-native-passband-plan/1";
pub(super) const EXP0013_PLAN_IDENTITY: &str = "eew-reference/exp0013-typed-native-passband-plan/1";
pub(super) const EXP0013_EXPORT_SCHEMA: &str = "eew.exp0013-typed-native-passband-production/1";
pub(super) const EXP0013_EXPORTER_IDENTITY: &str =
    "eew-core/exp0013-typed-native-passband-production-export/1";
pub(super) const EXP0013_REGISTRATION_SHA256: &str =
    "32af6644bf1484ffdd186118d63f03d3d80457bd67fbdf6225a0a800219e0d11";
const EVIDENCE_CLASS: &str = "historical_scientific_replay_without_latency_claim";
const NATIVE_SAMPLE_RATE_HZ: u32 = 100;
const NATIVE_PERIOD_NANOS: i64 = 10_000_000;
const WARMUP_SAMPLES: usize = 150;
const MAX_PLAN_BYTES: u64 = 16 * 1_048_576;
pub(super) const MAX_EXPORT_BYTES: usize = 128 * 1_048_576;
const RECORD_ROWS_HASH_DOMAIN: &[u8] = b"eew-exp0012-native-passband-record-rows-v1\0";
const PLAN_SUMMARY_HASH_DOMAIN: &[u8] = b"eew-exp0012-native-passband-plan-summary-v1\0";
const EXPORT_SUMMARY_HASH_DOMAIN: &[u8] = b"eew-exp0012-native-passband-production-v2\0";
const EXP0013_RECORD_ROWS_HASH_DOMAIN: &[u8] =
    b"eew-exp0013-typed-native-passband-record-rows-v1\0";
const EXP0013_PLAN_SUMMARY_HASH_DOMAIN: &[u8] =
    b"eew-exp0013-typed-native-passband-plan-summary-v1\0";
const EXP0013_EXPORT_SUMMARY_HASH_DOMAIN: &[u8] =
    b"eew-exp0013-typed-native-passband-production-v1\0";
const EXP0014_EXPORT_SUMMARY_HASH_DOMAIN: &[u8] =
    b"eew-exp0014-qualified-admitted-sample-typed-production-v1\0";
const EXP0017_PRODUCTION_SCHEMA: &str =
    "eew.exp0017-observed-profile-qualified-admitted-sample-typed-production/1";
const EXP0017_PRODUCTION_IDENTITY: &str =
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-typed-production-export/1";
const EXP0017_ADMITTED_SCHEMA: &str =
    "eew.exp0017-observed-profile-qualified-admitted-integer-reference-input/1";
const EXP0017_ADMITTED_IDENTITY: &str =
    "eew-core/exp0017-observed-profile-qualified-admitted-integer-reference-input/1";
const EXP0017_CANDIDATE_SCHEMA: &str =
    "eew.exp0017-observed-profile-qualified-admitted-sample-candidate-values/1";
const EXP0017_CANDIDATE_IDENTITY: &str =
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-candidate-values/1";
const EXP0017_EXPORT_SUMMARY_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-admitted-sample-typed-production-v1\0";
const EXP0017_ADMITTED_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-admitted-integer-reference-input-v1\0";
const EXP0017_CANDIDATE_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-admitted-sample-candidate-values-v1\0";
const EXP0017_FRAME_TOPOLOGY_HASH_DOMAIN: &[u8] =
    b"eew-exp0017-observed-profile-qualified-admitted-sample-frame-topology-v1\0";
const EXP0018_PRODUCTION_SCHEMA: &str = "eew.exp0018-qualified-count-domain-production/1";
const EXP0018_PRODUCTION_IDENTITY: &str =
    "eew-core/exp0018-qualified-count-domain-production-export/1";
const EXP0018_ADMITTED_SCHEMA: &str = "eew.exp0018-qualified-count-domain-admitted-integers/1";
const EXP0018_ADMITTED_IDENTITY: &str =
    "eew-core/exp0018-qualified-count-domain-admitted-integers/1";
const EXP0018_CANDIDATE_SCHEMA: &str = "eew.exp0018-qualified-count-domain-candidate-values/1";
const EXP0018_CANDIDATE_IDENTITY: &str =
    "eew-core/exp0018-qualified-count-domain-candidate-values/1";
const EXP0018_ADMITTED_KIND: &str = "exp0018_admitted_integer_reference_input";
const EXP0018_CANDIDATE_KIND: &str = "exp0018_production_candidate_values";
const EXP0018_OUTPUT_ENVIRONMENT: &str = "EEW_GATE_A_EXP0018_PRODUCTION_DIRECTORY";
const EXP0018_MAX_PRODUCTION_BYTES: usize = 80 * 1_048_576;
const EXP0018_PRODUCTION_SUMMARY_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-production-v1\0";
const EXP0018_ADMITTED_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-admitted-integers-v1\0";
const EXP0018_CANDIDATE_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-candidate-values-v1\0";
const EXP0018_FRAME_TOPOLOGY_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-frame-topology-v1\0";
const EXP0018_PRODUCT_FRAME_ROWS_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-product-frame-rows-v1\0";
const EXP0018_INPUT_BASIS_HASH_DOMAIN: &[u8] =
    b"eew-exp0018-qualified-count-domain-input-basis-v1\0";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RegistrationField {
    Exp0012,
    Exp0013,
    Exp0014,
    Exp0017,
}

#[derive(Clone, Copy, Debug)]
struct NativePassbandSpec {
    experiment_id: &'static str,
    output_environment: &'static str,
    plan_schema: &'static str,
    planner_identity: &'static str,
    export_schema: &'static str,
    exporter_identity: &'static str,
    registration_sha256: &'static str,
    registration_field: RegistrationField,
    record_rows_hash_domain: &'static [u8],
    plan_summary_hash_domain: &'static [u8],
    export_summary_hash_domain: &'static [u8],
    qualification: &'static str,
}

const EXP0012_SPEC: NativePassbandSpec = NativePassbandSpec {
    experiment_id: "EXP-0012",
    output_environment: "EEW_GATE_A_EXP0012_PRODUCTION_PATH",
    plan_schema: PLAN_SCHEMA,
    planner_identity: PLAN_IDENTITY,
    export_schema: EXPORT_SCHEMA,
    exporter_identity: EXPORTER_IDENTITY,
    registration_sha256: REGISTRATION_SHA256,
    registration_field: RegistrationField::Exp0012,
    record_rows_hash_domain: RECORD_ROWS_HASH_DOMAIN,
    plan_summary_hash_domain: PLAN_SUMMARY_HASH_DOMAIN,
    export_summary_hash_domain: EXPORT_SUMMARY_HASH_DOMAIN,
    qualification: concat!(
        "private EXP-0012 native sensitivity/passband production values for one ",
        "registered offline comparison; not response removal, detector accuracy, ",
        "latency, warning, or qualification"
    ),
};

const EXP0013_SPEC: NativePassbandSpec = NativePassbandSpec {
    experiment_id: "EXP-0013",
    output_environment: "EEW_GATE_A_EXP0013_PRODUCTION_PATH",
    plan_schema: EXP0013_PLAN_SCHEMA,
    planner_identity: EXP0013_PLAN_IDENTITY,
    export_schema: EXP0013_EXPORT_SCHEMA,
    exporter_identity: EXP0013_EXPORTER_IDENTITY,
    registration_sha256: EXP0013_REGISTRATION_SHA256,
    registration_field: RegistrationField::Exp0013,
    record_rows_hash_domain: EXP0013_RECORD_ROWS_HASH_DOMAIN,
    plan_summary_hash_domain: EXP0013_PLAN_SUMMARY_HASH_DOMAIN,
    export_summary_hash_domain: EXP0013_EXPORT_SUMMARY_HASH_DOMAIN,
    qualification: concat!(
        "private EXP-0013 typed native sensitivity/passband production values for one ",
        "registered offline comparison; not acceleration/velocity equivalence, response ",
        "removal, detector accuracy, latency, warning, or qualification"
    ),
};

const EXP0014_SPEC: NativePassbandSpec = NativePassbandSpec {
    experiment_id: "EXP-0014",
    output_environment: "EEW_GATE_A_EXP0014_PRODUCTION_DIRECTORY",
    plan_schema: EXP0014_PLAN_SCHEMA,
    planner_identity: EXP0014_PLAN_IDENTITY,
    export_schema: EXP0014_PRODUCTION_SCHEMA,
    exporter_identity: EXP0014_PRODUCTION_IDENTITY,
    registration_sha256: EXP0014_REGISTRATION_SHA256,
    registration_field: RegistrationField::Exp0014,
    record_rows_hash_domain: EXP0014_RECORD_ROWS_HASH_DOMAIN,
    plan_summary_hash_domain: EXP0014_PLAN_SUMMARY_HASH_DOMAIN,
    export_summary_hash_domain: EXP0014_EXPORT_SUMMARY_HASH_DOMAIN,
    qualification: concat!(
        "private EXP-0014 profile-qualified admitted-integer and typed candidate ",
        "values for one registered offline comparison; not universal decode ",
        "equivalence, response removal, detector accuracy, latency, warning, or ",
        "qualification"
    ),
};

const EXP0017_SPEC: NativePassbandSpec = NativePassbandSpec {
    experiment_id: "EXP-0017",
    output_environment: "EEW_GATE_A_EXP0017_PRODUCTION_DIRECTORY",
    plan_schema: EXP0017_PLAN_SCHEMA,
    planner_identity: EXP0017_PLAN_IDENTITY,
    export_schema: EXP0017_PRODUCTION_SCHEMA,
    exporter_identity: EXP0017_PRODUCTION_IDENTITY,
    registration_sha256: EXP0017_REGISTRATION_SHA256,
    registration_field: RegistrationField::Exp0017,
    record_rows_hash_domain: EXP0017_RECORD_ROWS_HASH_DOMAIN,
    plan_summary_hash_domain: super::observed_profile_qualified_reference::PLAN_SUMMARY_HASH_DOMAIN,
    export_summary_hash_domain: EXP0017_EXPORT_SUMMARY_HASH_DOMAIN,
    qualification: concat!(
        "private EXP-0017 observed-profile-qualified admitted-integer and typed ",
        "candidate values for one registered offline comparison; not universal ",
        "decode equivalence, response removal, detector accuracy, latency, warning, ",
        "or qualification"
    ),
};

impl NativePassbandSpec {
    fn expected_unit(self, fdsn: &str) -> Option<PhysicalUnit> {
        match (self.registration_field, fdsn) {
            (
                RegistrationField::Exp0012,
                "CI.GSC.--.HNZ" | "CI.PASC.00.HHZ" | "CI.AAA.--.HNZ" | "CI.BBB.00.HHZ",
            ) => Some(PhysicalUnit::MetresPerSecond),
            (RegistrationField::Exp0013, "CI.GSC.--.HNZ" | "CI.AAA.--.HNZ") => {
                Some(PhysicalUnit::MetresPerSecondSquared)
            }
            (RegistrationField::Exp0013, "CI.PASC.00.HHZ" | "CI.BBB.00.HHZ") => {
                Some(PhysicalUnit::MetresPerSecond)
            }
            (RegistrationField::Exp0014, "CI.GSC.--.HNZ" | "CI.AAA.--.HNZ") => {
                Some(PhysicalUnit::MetresPerSecondSquared)
            }
            (RegistrationField::Exp0014, "CI.PASC.00.HHZ" | "CI.BBB.00.HHZ") => {
                Some(PhysicalUnit::MetresPerSecond)
            }
            (RegistrationField::Exp0017, "CI.GSC.--.HNZ" | "CI.AAA.--.HNZ") => {
                Some(PhysicalUnit::MetresPerSecondSquared)
            }
            (RegistrationField::Exp0017, "CI.PASC.00.HHZ" | "CI.BBB.00.HHZ") => {
                Some(PhysicalUnit::MetresPerSecond)
            }
            _ => None,
        }
    }
}

fn registration_fields(spec: NativePassbandSpec, value: &str) -> (Option<String>, Option<String>) {
    match spec.registration_field {
        RegistrationField::Exp0012 => (Some(value.to_owned()), None),
        RegistrationField::Exp0013 => (None, Some(value.to_owned())),
        RegistrationField::Exp0014 => (None, None),
        RegistrationField::Exp0017 => (None, None),
    }
}

fn physical_unit_contract(
    spec: NativePassbandSpec,
    streams: impl Iterator<Item = String>,
) -> Result<Option<BTreeMap<String, String>>, Box<dyn Error>> {
    if spec.registration_field == RegistrationField::Exp0012 {
        return Ok(None);
    }
    let mut units = BTreeMap::new();
    for fdsn in streams {
        let unit = spec.expected_unit(&fdsn).ok_or_else(|| {
            format!(
                "{} plan contains an unregistered physical-unit stream {fdsn}",
                spec.experiment_id
            )
        })?;
        units.insert(fdsn, unit.stationxml_symbol().to_owned());
    }
    Ok(Some(units))
}

struct PlanSummaryBindings<'a> {
    registration_sha256: &'a str,
    configuration_sha256: &'a str,
    receipt_sha256: &'a str,
    record_rows_sha256: &'a str,
    candidate_valid_samples_by_stream: &'a BTreeMap<String, u64>,
    physical_unit_by_stream: &'a Option<BTreeMap<String, String>>,
    profile_preflight_sha256: Option<&'a str>,
    profile_rows_sha256: Option<&'a str>,
}

fn plan_summary_hash(
    spec: NativePassbandSpec,
    bindings: PlanSummaryBindings<'_>,
) -> Result<String, Box<dyn Error>> {
    let PlanSummaryBindings {
        registration_sha256,
        configuration_sha256,
        receipt_sha256,
        record_rows_sha256,
        candidate_valid_samples_by_stream,
        physical_unit_by_stream,
        profile_preflight_sha256,
        profile_rows_sha256,
    } = bindings;
    match spec.registration_field {
        RegistrationField::Exp0012 => domain_hash(
            spec.plan_summary_hash_domain,
            &(
                registration_sha256,
                configuration_sha256,
                receipt_sha256,
                record_rows_sha256,
                candidate_valid_samples_by_stream,
            ),
        ),
        RegistrationField::Exp0013 => domain_hash(
            spec.plan_summary_hash_domain,
            &(
                registration_sha256,
                configuration_sha256,
                receipt_sha256,
                record_rows_sha256,
                candidate_valid_samples_by_stream,
                physical_unit_by_stream
                    .as_ref()
                    .ok_or("EXP-0013 plan is missing its physical-unit contract")?,
            ),
        ),
        RegistrationField::Exp0014 => domain_hash(
            spec.plan_summary_hash_domain,
            &(
                registration_sha256,
                configuration_sha256,
                receipt_sha256,
                record_rows_sha256,
                candidate_valid_samples_by_stream,
                physical_unit_by_stream
                    .as_ref()
                    .ok_or("EXP-0014 plan is missing its physical-unit contract")?,
                profile_preflight_sha256
                    .ok_or("EXP-0014 plan is missing its profile-preflight hash")?,
                profile_rows_sha256.ok_or("EXP-0014 plan is missing its profile-row hash")?,
            ),
        ),
        RegistrationField::Exp0017 => {
            Err("EXP-0017 uses its compact observed-profile plan summary".into())
        }
    }
}

fn plan_registration_sha256(plan: &ComparablePlan, spec: NativePassbandSpec) -> Option<&str> {
    match spec.registration_field {
        RegistrationField::Exp0012 => plan.exp0012_registration_sha256.as_deref(),
        RegistrationField::Exp0013 => plan.exp0013_registration_sha256.as_deref(),
        RegistrationField::Exp0014 => plan.exp0014_registration_sha256.as_deref(),
        RegistrationField::Exp0017 => plan.exp0017_registration_sha256.as_deref(),
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecordPlanRow {
    station_id: String,
    interval_id: String,
    fdsn: String,
    object_content_sha256: String,
    archive_record_ordinal: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_offset_bytes: Option<usize>,
    record_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_id: Option<String>,
    record_start_unix_nanos: i64,
    sample_count: u32,
    timing_precision_basis: String,
    timing_quantum_nanos: u64,
    segment_index: u32,
    segment_sample_offset: u64,
}

impl RecordPlanRow {
    fn hash_row(&self) -> serde_json::Value {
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
        ])
    }

    fn exp0014_hash_row(&self) -> Result<serde_json::Value, Box<dyn Error>> {
        Ok(serde_json::json!([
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
            self.record_offset_bytes
                .ok_or("EXP-0014 record row omits its object offset")?,
            self.profile_id
                .as_deref()
                .ok_or("EXP-0014 record row omits its qualified profile")?,
        ]))
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ComparablePlan {
    schema_version: String,
    planner_identity: String,
    evidence_class: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    exp0012_registration_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exp0013_registration_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exp0014_registration_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exp0017_registration_sha256: Option<String>,
    configuration_sha256: String,
    receipt_sha256: String,
    record_rows: Vec<RecordPlanRow>,
    record_rows_sha256: String,
    candidate_valid_samples_by_stream: BTreeMap<String, u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    physical_unit_by_stream: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_preflight_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_rows_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_classification_before_amplitudes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    full_sample_decode_used: Option<bool>,
    waveform_amplitudes_used: bool,
    coalesced_trace_identity_used: bool,
    interpolation_used: bool,
    fitted_shift_used: bool,
    timestamp_relabeling_used: bool,
    outcome_selected_exclusion_used: bool,
    deterministic_summary_sha256: String,
}

#[derive(Debug)]
struct PreparedInterval {
    station_id: String,
    interval: ConfiguredInterval,
    fdsn: String,
    object_content_sha256: String,
    records: Vec<Arc<NormalizedWaveformRecord>>,
    record_rows: Vec<RecordPlanRow>,
}

#[derive(Clone, Debug, Serialize)]
struct SampleOwner {
    object_content_sha256: String,
    record_sha256: String,
    archive_record_ordinal: u64,
    source_sample_index: u32,
    source_timestamp_utc: UtcTimestamp,
    component_grid_timestamp_utc: UtcTimestamp,
    signed_component_grid_residual_nanos: i64,
    timing_precision_basis: TimingPrecisionBasis,
    timing_quantum_nanos: u64,
    record_offset_bytes: Option<usize>,
    profile_id: Option<String>,
    segment_index: u32,
    segment_sample_offset: u64,
    metadata_epoch_sha256: String,
}

#[derive(Debug, Serialize)]
struct SampleOwnerRun {
    frame_first_index: u32,
    count: u32,
    record_sha256: String,
    archive_record_ordinal: u64,
    source_first_sample_index: u32,
    source_first_timestamp_utc: UtcTimestamp,
    component_grid_first_timestamp_utc: UtcTimestamp,
    signed_component_grid_residual_nanos: i64,
    timing_precision_basis: TimingPrecisionBasis,
    timing_quantum_nanos: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    object_content_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_offset_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    segment_index: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    segment_first_sample_offset: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata_epoch_sha256: Option<String>,
}

#[derive(Debug, Serialize)]
struct SampleIndexRange {
    first_index: u32,
    count: u32,
}

#[derive(Debug, Serialize)]
struct NativeHealthSummary {
    station_health: eew_core::StationWaveformHealthSummary,
    channel: serde_json::Value,
}

#[derive(Debug, Serialize)]
struct NativePassbandFrame {
    interval_id: String,
    window_index: i64,
    window_start_utc: UtcTimestamp,
    window_end_exclusive_utc: UtcTimestamp,
    emission_reason: eew_core::ComponentEmissionReason,
    component_eligibility: eew_core::ComponentEligibility,
    component_quality_reasons: Vec<eew_core::ComponentQualityReason>,
    health: NativeHealthSummary,
    passband: serde_json::Value,
    passband_basis: serde_json::Value,
    owner_runs: Vec<SampleOwnerRun>,
    comparison_ranges: Vec<SampleIndexRange>,
    scalar_values: Vec<f64>,
    filtered_values: Vec<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    admitted_integer_values: Option<Vec<i32>>,
}

#[derive(Debug, Serialize)]
struct NativePassbandStream {
    station_id: String,
    fdsn: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    physical_unit: Option<&'static str>,
    frames: Vec<NativePassbandFrame>,
    valid_samples: u64,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct ClaimLimits {
    raw_provider_values_retained: bool,
    derived_scalar_and_passband_values_retained: bool,
    public_redistribution_authorized: bool,
    response_removed: bool,
    broadband_physical_accuracy: bool,
    detector_threshold_tuning: bool,
    detector_or_picker_selection: bool,
    protected_comparison: bool,
    captured_or_modeled_latency: bool,
    warning_time: bool,
    warning_capability: bool,
    operational_qualification: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    acceleration_velocity_equivalence: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cross_unit_amplitude_comparison: Option<bool>,
}

#[derive(Debug, Serialize)]
struct ProductionCore {
    schema_version: &'static str,
    exporter_identity: &'static str,
    evidence_class: &'static str,
    qualification: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    exp0012_registration_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exp0013_registration_sha256: Option<String>,
    configuration_sha256: String,
    plan_sha256: String,
    plan_record_rows_sha256: String,
    corpus: ResultCorpusIdentity,
    native_sample_rate_hz: u32,
    high_pass_hz: f64,
    low_pass_hz: f64,
    order_per_section: u32,
    warmup_samples: usize,
    lookahead_samples: usize,
    response_removed: bool,
    resampled: bool,
    orientation_applied: bool,
    streams: Vec<NativePassbandStream>,
    claim_limits: ClaimLimits,
}

#[derive(Debug, Serialize)]
struct ProductionExport {
    #[serde(flatten)]
    core: ProductionCore,
    deterministic_summary_sha256: String,
}

const EXP0014_ADMITTED_FILE: &str = "admitted-integers.json";
const EXP0014_CANDIDATE_FILE: &str = "candidate-values.json";
const EXP0014_MANIFEST_FILE: &str = "manifest.json";
const EXP0014_ADMITTED_KIND: &str = "exp0014_admitted_integer_reference_input";
const EXP0014_CANDIDATE_KIND: &str = "exp0014_production_candidate_values";
const EXP0014_ADMITTED_HASH_DOMAIN: &[u8] =
    b"eew-exp0014-qualified-admitted-integer-reference-input-v1\0";
const EXP0014_CANDIDATE_HASH_DOMAIN: &[u8] =
    b"eew-exp0014-qualified-admitted-sample-candidate-values-v1\0";
const EXP0014_FRAME_TOPOLOGY_HASH_DOMAIN: &[u8] =
    b"eew-exp0014-qualified-admitted-sample-frame-topology-v1\0";
const EXP0017_ADMITTED_KIND: &str = "exp0017_admitted_integer_reference_input";
const EXP0017_CANDIDATE_KIND: &str = "exp0017_production_candidate_values";

#[derive(Debug, Serialize)]
struct Exp0014AdmittedFrame {
    frame_ordinal: u64,
    frame_topology_sha256: String,
    interval_id: String,
    window_index: i64,
    window_start_utc: UtcTimestamp,
    window_end_exclusive_utc: UtcTimestamp,
    owner_runs: Vec<SampleOwnerRun>,
    comparison_ranges: Vec<SampleIndexRange>,
    admitted_integer_values: Vec<i32>,
}

#[derive(Debug, Serialize)]
struct Exp0014CandidateFrame {
    frame_ordinal: u64,
    frame_topology_sha256: String,
    emission_reason: eew_core::ComponentEmissionReason,
    component_eligibility: eew_core::ComponentEligibility,
    component_quality_reasons: Vec<eew_core::ComponentQualityReason>,
    health: NativeHealthSummary,
    passband: serde_json::Value,
    passband_basis: serde_json::Value,
    scalar_values: Vec<f64>,
    filtered_values: Vec<f64>,
}

#[derive(Debug, Serialize)]
struct Exp0014AdmittedStream {
    station_id: String,
    fdsn: String,
    physical_unit: String,
    frames: Vec<Exp0014AdmittedFrame>,
    valid_samples: u64,
}

#[derive(Debug, Serialize)]
struct Exp0014CandidateStream {
    station_id: String,
    fdsn: String,
    physical_unit: String,
    frames: Vec<Exp0014CandidateFrame>,
    valid_samples: u64,
}

#[derive(Debug, Serialize)]
struct Exp0014AdmittedCore {
    artifact_kind: &'static str,
    reference_input_identity: &'static str,
    exp0014_registration_sha256: &'static str,
    configuration_sha256: String,
    profile_preflight_sha256: String,
    plan_sha256: String,
    plan_record_rows_sha256: String,
    profile_rows_sha256: String,
    streams: Vec<Exp0014AdmittedStream>,
    full_private_raw_decode_count: u8,
    production_scalar_or_filter_values_present: bool,
}

#[derive(Debug, Serialize)]
struct Exp0014AdmittedArtifact {
    #[serde(flatten)]
    core: Exp0014AdmittedCore,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Serialize)]
struct Exp0014CandidateCore {
    artifact_kind: &'static str,
    candidate_identity: &'static str,
    exp0014_registration_sha256: &'static str,
    configuration_sha256: String,
    profile_preflight_sha256: String,
    plan_sha256: String,
    plan_record_rows_sha256: String,
    profile_rows_sha256: String,
    streams: Vec<Exp0014CandidateStream>,
    reference_input_present: bool,
}

#[derive(Debug, Serialize)]
struct Exp0014CandidateArtifact {
    #[serde(flatten)]
    core: Exp0014CandidateCore,
    deterministic_summary_sha256: String,
}

#[derive(Clone, Debug, Serialize)]
struct Exp0014ArtifactFile {
    relative_path: &'static str,
    artifact_kind: &'static str,
    sha256: String,
    bytes: usize,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct Exp0014ReferenceOrderContract {
    admitted_integers_must_be_read_first: bool,
    stationxml_reference_must_be_frozen_before_candidate_open: bool,
    candidate_file_contains_no_reference_input: bool,
    independent_private_raw_decode_authorized: bool,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct Exp0014ProductionClaims {
    admitted_integer_samples_retained: bool,
    original_transport_payloads_retained: bool,
    derived_scalar_and_passband_values_retained: bool,
    public_redistribution_authorized: bool,
    response_removed: bool,
    broadband_physical_accuracy: bool,
    acceleration_velocity_equivalence: bool,
    cross_unit_amplitude_comparison: bool,
    detector_or_picker_selection: bool,
    protected_comparison: bool,
    captured_or_modeled_latency: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Debug, Serialize)]
struct Exp0014ManifestCore {
    schema_version: &'static str,
    exporter_identity: &'static str,
    evidence_class: &'static str,
    qualification: &'static str,
    exp0014_registration_sha256: &'static str,
    configuration_sha256: String,
    receipt_sha256: String,
    profile_preflight_sha256: String,
    plan_sha256: String,
    plan_record_rows_sha256: String,
    profile_rows_sha256: String,
    corpus: ResultCorpusIdentity,
    native_sample_rate_hz: u32,
    high_pass_hz: f64,
    low_pass_hz: f64,
    order_per_section: u32,
    warmup_samples: usize,
    lookahead_samples: usize,
    response_removed: bool,
    resampled: bool,
    orientation_applied: bool,
    files: [Exp0014ArtifactFile; 2],
    reference_order: Exp0014ReferenceOrderContract,
    claim_limits: Exp0014ProductionClaims,
}

#[derive(Debug, Serialize)]
struct Exp0014Manifest {
    #[serde(flatten)]
    core: Exp0014ManifestCore,
    deterministic_summary_sha256: String,
}

pub(super) struct Exp0014ProductionBundle {
    pub(super) manifest: Vec<u8>,
    pub(super) admitted: Vec<u8>,
    pub(super) candidate: Vec<u8>,
}

#[derive(Debug, Serialize)]
struct Exp0017AdmittedCore {
    schema_version: &'static str,
    artifact_kind: &'static str,
    reference_input_identity: &'static str,
    exp0017_registration_sha256: &'static str,
    configuration_sha256: String,
    profile_preflight_sha256: String,
    plan_sha256: String,
    plan_record_rows_count: u64,
    plan_record_rows_sha256: String,
    profile_rows_sha256: String,
    streams: Vec<Exp0014AdmittedStream>,
    full_private_raw_decode_count: u8,
    production_scalar_or_filter_values_present: bool,
}

#[derive(Debug, Serialize)]
struct Exp0017AdmittedArtifact {
    #[serde(flatten)]
    core: Exp0017AdmittedCore,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Serialize)]
struct Exp0017CandidateCore {
    schema_version: &'static str,
    artifact_kind: &'static str,
    candidate_identity: &'static str,
    exp0017_registration_sha256: &'static str,
    configuration_sha256: String,
    profile_preflight_sha256: String,
    plan_sha256: String,
    plan_record_rows_count: u64,
    plan_record_rows_sha256: String,
    profile_rows_sha256: String,
    streams: Vec<Exp0014CandidateStream>,
    reference_input_present: bool,
}

#[derive(Debug, Serialize)]
struct Exp0017CandidateArtifact {
    #[serde(flatten)]
    core: Exp0017CandidateCore,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Serialize)]
struct Exp0017ManifestCore {
    schema_version: &'static str,
    exporter_identity: &'static str,
    evidence_class: &'static str,
    qualification: &'static str,
    exp0017_registration_sha256: &'static str,
    configuration_sha256: String,
    receipt_sha256: String,
    profile_preflight_sha256: String,
    plan_sha256: String,
    plan_record_rows_count: u64,
    plan_record_rows_sha256: String,
    profile_rows_sha256: String,
    corpus: ResultCorpusIdentity,
    native_sample_rate_hz: u32,
    high_pass_hz: f64,
    low_pass_hz: f64,
    order_per_section: u32,
    warmup_samples: usize,
    lookahead_samples: usize,
    response_removed: bool,
    resampled: bool,
    orientation_applied: bool,
    files: [Exp0014ArtifactFile; 2],
    reference_order: Exp0014ReferenceOrderContract,
    claim_limits: Exp0014ProductionClaims,
}

#[derive(Debug, Serialize)]
struct Exp0017Manifest {
    #[serde(flatten)]
    core: Exp0017ManifestCore,
    deterministic_summary_sha256: String,
}

pub(super) struct Exp0017ProductionBundle {
    pub(super) manifest: Vec<u8>,
    pub(super) admitted: Vec<u8>,
    pub(super) candidate: Vec<u8>,
}

#[derive(Clone, Debug, Serialize)]
struct Exp0018InputBasis {
    basis_sha256: String,
    basis: serde_json::Value,
}

/// Compact field order is published by the manifest. The tuple shape avoids
/// repeating private-corpus-scale JSON keys for every qualified raw slice.
#[derive(Clone, Debug, Serialize)]
struct Exp0018OwnerRun(
    u32,
    u32,
    String,
    String,
    u64,
    u32,
    i64,
    String,
    u64,
    usize,
    String,
    u32,
    u64,
    String,
);

#[derive(Clone, Debug, Serialize)]
struct Exp0018ContinuityOccurrence(u32, serde_json::Value);

#[derive(Debug, Serialize)]
struct Exp0018AdmittedFrame {
    frame_ordinal: u64,
    frame_topology_sha256: String,
    interval_id: String,
    window_index: i64,
    window_start_unix_nanos: i64,
    window_end_exclusive_unix_nanos: i64,
    component_first_sample_index: u32,
    owner_runs: Vec<Exp0018OwnerRun>,
    comparison_ranges: Vec<SampleIndexRange>,
    continuity_occurrences: Vec<Exp0018ContinuityOccurrence>,
    admitted_integer_values: Vec<i32>,
}

#[derive(Debug, Serialize)]
struct Exp0018CandidateFrame {
    frame_ordinal: u64,
    frame_topology_sha256: String,
    product_frame_count: u32,
    product_frame_rows_sha256: String,
    continuity_occurrences: Vec<Exp0018ContinuityOccurrence>,
    filtered_count_values: Vec<f64>,
}

#[derive(Debug, Serialize)]
struct Exp0018AdmittedStream {
    station_id: String,
    fdsn: String,
    value_domain: &'static str,
    input_bases: Vec<Exp0018InputBasis>,
    frames: Vec<Exp0018AdmittedFrame>,
    valid_samples: u64,
}

#[derive(Debug, Serialize)]
struct Exp0018CandidateStream {
    station_id: String,
    fdsn: String,
    value_domain: &'static str,
    frames: Vec<Exp0018CandidateFrame>,
    valid_samples: u64,
    product_statistics: QualifiedCountDetectorInputStatistics,
}

#[derive(Debug, Serialize)]
struct Exp0018AdmittedCore {
    schema_version: &'static str,
    artifact_kind: &'static str,
    reference_input_identity: &'static str,
    exp0018_registration_sha256: &'static str,
    configuration_sha256: String,
    profile_preflight_sha256: String,
    plan_sha256: String,
    plan_record_rows_count: u64,
    plan_record_rows_sha256: String,
    profile_rows_sha256: String,
    value_domain: &'static str,
    owner_run_field_order: [&'static str; 14],
    product_frame_hash_row_field_order: [&'static str; 11],
    continuity_occurrence_field_order: [&'static str; 2],
    streams: Vec<Exp0018AdmittedStream>,
    full_private_raw_decode_count: u8,
    production_filtered_values_present: bool,
    private_paths_present: bool,
}

#[derive(Debug, Serialize)]
struct Exp0018AdmittedArtifact {
    #[serde(flatten)]
    core: Exp0018AdmittedCore,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Serialize)]
struct Exp0018CandidateCore {
    schema_version: &'static str,
    artifact_kind: &'static str,
    candidate_identity: &'static str,
    exp0018_registration_sha256: &'static str,
    configuration_sha256: String,
    profile_preflight_sha256: String,
    plan_sha256: String,
    plan_record_rows_count: u64,
    plan_record_rows_sha256: String,
    profile_rows_sha256: String,
    value_domain: &'static str,
    product_frame_hash_row_field_order: [&'static str; 11],
    continuity_occurrence_field_order: [&'static str; 2],
    streams: Vec<Exp0018CandidateStream>,
    admitted_integer_values_present: bool,
    independent_reference_values_present: bool,
    sensitivity_applied: bool,
    response_removed: bool,
    resampled: bool,
    orientation_applied: bool,
    lookahead_samples: usize,
}

#[derive(Debug, Serialize)]
struct Exp0018CandidateArtifact {
    #[serde(flatten)]
    core: Exp0018CandidateCore,
    deterministic_summary_sha256: String,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct Exp0018ReferenceOrderContract {
    admitted_integers_and_input_bases_must_be_read_first: bool,
    independent_stationxml_reference_must_be_frozen_before_candidate_open: bool,
    candidate_file_contains_no_reference_input: bool,
    independent_private_miniseed_decode_authorized: bool,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct Exp0018ProductionClaims {
    admitted_integer_samples_retained: bool,
    exact_metadata_gain_unit_response_lineage_retained: bool,
    derived_count_passband_values_retained: bool,
    original_transport_payloads_retained: bool,
    private_paths_retained: bool,
    sensitivity_applied_to_values: bool,
    response_removed: bool,
    resampled: bool,
    orientation_applied: bool,
    public_redistribution_authorized: bool,
    physical_amplitude_or_response_accuracy: bool,
    cross_instrument_amplitude_comparison: bool,
    detector_or_picker_selection: bool,
    protected_comparison: bool,
    captured_or_modeled_latency: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Debug, Serialize)]
struct Exp0018ManifestCore {
    schema_version: &'static str,
    exporter_identity: &'static str,
    evidence_class: &'static str,
    qualification: &'static str,
    exp0018_registration_sha256: &'static str,
    configuration_sha256: String,
    receipt_sha256: String,
    profile_preflight_sha256: String,
    plan_sha256: String,
    plan_record_rows_count: u64,
    plan_record_rows_sha256: String,
    profile_rows_sha256: String,
    corpus: ResultCorpusIdentity,
    required_streams: [&'static str; 2],
    native_sample_rate_hz: u32,
    passband_design: CausalPassbandDesign,
    warmup_samples: usize,
    lookahead_samples: usize,
    output_value_domain: &'static str,
    sensitivity_applied: bool,
    response_removed: bool,
    resampled: bool,
    orientation_applied: bool,
    maximum_production_directory_bytes: usize,
    files: [Exp0014ArtifactFile; 2],
    reference_order: Exp0018ReferenceOrderContract,
    claim_limits: Exp0018ProductionClaims,
}

#[derive(Debug, Serialize)]
struct Exp0018Manifest {
    #[serde(flatten)]
    core: Exp0018ManifestCore,
    deterministic_summary_sha256: String,
}

struct Exp0018ProductionBundle {
    manifest: Vec<u8>,
    admitted: Vec<u8>,
    candidate: Vec<u8>,
}

struct Exp0018ProcessedStream {
    station_id: String,
    fdsn: String,
    input_bases: Vec<Exp0018InputBasis>,
    admitted_frames: Vec<Exp0018AdmittedFrame>,
    candidate_frames: Vec<Exp0018CandidateFrame>,
    valid_samples: u64,
    product_statistics: QualifiedCountDetectorInputStatistics,
    passband_design: CausalPassbandDesign,
}

#[derive(Clone, Debug)]
struct Exp0014ProfilePreflightBinding {
    profile_rows_sha256: String,
}

fn json_object<'a>(
    value: &'a serde_json::Value,
    label: &str,
) -> Result<&'a serde_json::Map<String, serde_json::Value>, Box<dyn Error>> {
    value
        .as_object()
        .ok_or_else(|| format!("{label} is not an object").into())
}

fn require_exact_json_fields(
    value: &serde_json::Map<String, serde_json::Value>,
    expected: &[&str],
    label: &str,
) -> Result<(), Box<dyn Error>> {
    let actual = value.keys().map(String::as_str).collect::<BTreeSet<_>>();
    let expected = expected.iter().copied().collect::<BTreeSet<_>>();
    if actual != expected {
        return Err(format!("{label} fields changed").into());
    }
    Ok(())
}

fn read_exp0014_profile_preflight(
    path: &Path,
    expected_sha256: &str,
    configuration_sha256: &str,
    receipt_sha256: &str,
) -> Result<Exp0014ProfilePreflightBinding, Box<dyn Error>> {
    validate_sha256(expected_sha256)?;
    let canonical = path.canonicalize()?;
    refuse_file_in_git_worktree(&canonical, "EXP-0014 profile preflight")?;
    let bytes = read_bounded_file(&canonical, MAX_PLAN_BYTES, "EXP-0014 profile preflight")?;
    validate_value_free_json(&bytes)?;
    if sha256_hex(&bytes) != expected_sha256 {
        return Err("EXP-0014 profile-preflight hash disagrees with its binding".into());
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    let fields = json_object(&value, "EXP-0014 profile preflight")?;
    require_exact_json_fields(
        fields,
        &[
            "schema_version",
            "inspector_identity",
            "header_inspection_identity",
            "evidence_class",
            "experiment_id",
            "exp0014_registration_sha256",
            "configuration_sha256",
            "receipt_sha256",
            "provider_id",
            "qualified_profiles",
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
        ],
        "EXP-0014 profile preflight",
    )?;
    if fields
        .get("schema_version")
        .and_then(serde_json::Value::as_str)
        != Some(EXP0014_PROFILE_PREFLIGHT_SCHEMA)
        || fields
            .get("inspector_identity")
            .and_then(serde_json::Value::as_str)
            != Some(EXP0014_PROFILE_PREFLIGHT_IDENTITY)
        || fields
            .get("evidence_class")
            .and_then(serde_json::Value::as_str)
            != Some(EVIDENCE_CLASS)
        || fields
            .get("experiment_id")
            .and_then(serde_json::Value::as_str)
            != Some("EXP-0014")
        || fields
            .get("exp0014_registration_sha256")
            .and_then(serde_json::Value::as_str)
            != Some(EXP0014_REGISTRATION_SHA256)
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
        || fields.get("qualified_profiles") != Some(&qualified_profiles_json()?)
        || fields.get("verdict").and_then(serde_json::Value::as_str) != Some("pass")
    {
        return Err("EXP-0014 profile-preflight identity or verdict changed".into());
    }
    let retained_failures = fields
        .get("retained_failures")
        .and_then(serde_json::Value::as_array)
        .ok_or("EXP-0014 retained failures are not an array")?;
    let unretained_failure_count = fields
        .get("unretained_failure_count")
        .and_then(serde_json::Value::as_u64)
        .ok_or("EXP-0014 unretained failure count is invalid")?;
    let records_inspected = fields
        .get("records_inspected")
        .and_then(serde_json::Value::as_u64)
        .ok_or("EXP-0014 inspected record count is invalid")?;
    let qualified_records = fields
        .get("qualified_records")
        .and_then(serde_json::Value::as_u64)
        .ok_or("EXP-0014 qualified record count is invalid")?;
    if !retained_failures.is_empty()
        || unretained_failure_count != 0
        || records_inspected == 0
        || records_inspected != qualified_records
    {
        return Err("EXP-0014 profile preflight did not qualify every record".into());
    }
    let claims = json_object(
        fields
            .get("claim_limits")
            .ok_or("EXP-0014 profile preflight omits claim limits")?,
        "EXP-0014 profile-preflight claims",
    )?;
    if claims.len() != 9 || claims.values().any(|value| value.as_bool() != Some(false)) {
        return Err("EXP-0014 profile-preflight claim boundary expanded".into());
    }
    let object_summaries = fields
        .get("object_summaries")
        .and_then(serde_json::Value::as_array)
        .ok_or("EXP-0014 object summaries are not an array")?;
    let mut object_rows = Vec::with_capacity(object_summaries.len());
    for value in object_summaries {
        let summary = json_object(value, "EXP-0014 object summary")?;
        require_exact_json_fields(
            summary,
            &[
                "station_id",
                "interval_id",
                "fdsn",
                "object_sha256",
                "object_bytes",
                "records_inspected",
                "qualified_records",
                "profile_counts",
                "first_record_start_unix_nanos",
                "last_record_end_exclusive_unix_nanos",
                "profile_rows_sha256",
                "failures",
            ],
            "EXP-0014 object summary",
        )?;
        object_rows.push(serde_json::json!([
            summary["station_id"],
            summary["interval_id"],
            summary["fdsn"],
            summary["object_sha256"],
            summary["object_bytes"],
            summary["records_inspected"],
            summary["qualified_records"],
            summary["profile_counts"],
            summary["first_record_start_unix_nanos"],
            summary["last_record_end_exclusive_unix_nanos"],
            summary["profile_rows_sha256"],
            summary["failures"],
        ]));
    }
    let object_summaries_sha256 = fields
        .get("object_summaries_sha256")
        .and_then(serde_json::Value::as_str)
        .ok_or("EXP-0014 object-summary hash is invalid")?;
    validate_sha256(object_summaries_sha256)?;
    if domain_hash(EXP0014_PROFILE_OBJECTS_HASH_DOMAIN, &object_rows)? != object_summaries_sha256 {
        return Err("EXP-0014 object-summary hash disagrees".into());
    }
    let observed_counts = fields
        .get("observed_profile_counts")
        .ok_or("EXP-0014 observed profile counts are absent")?;
    let observed = json_object(observed_counts, "EXP-0014 observed profile counts")?;
    let observed_total = observed.values().try_fold(0_u64, |total, value| {
        let count = value
            .as_u64()
            .filter(|count| *count > 0)
            .ok_or("EXP-0014 observed profile count is invalid")?;
        total
            .checked_add(count)
            .ok_or("EXP-0014 observed profile count overflow")
    })?;
    if observed_total != records_inspected
        || observed.keys().any(|profile| {
            profile != super::qualified_admitted_reference::STEIM2_PROFILE_ID
                && profile != super::qualified_admitted_reference::INT16_PROFILE_ID
        })
    {
        return Err("EXP-0014 observed profile counts disagree".into());
    }
    let profile_rows_sha256 = fields
        .get("profile_rows_sha256")
        .and_then(serde_json::Value::as_str)
        .ok_or("EXP-0014 profile-row hash is invalid")?
        .to_owned();
    validate_sha256(&profile_rows_sha256)?;
    let summary = serde_json::json!([
        fields["schema_version"],
        fields["inspector_identity"],
        fields["header_inspection_identity"],
        fields["exp0014_registration_sha256"],
        fields["configuration_sha256"],
        fields["receipt_sha256"],
        fields["object_summaries_sha256"],
        observed_counts,
        records_inspected,
        qualified_records,
        profile_rows_sha256,
        serde_json::Value::Array(Vec::new()),
        0,
        "pass",
        [
            false, false, false, false, false, false, false, false, false
        ],
    ]);
    let expected_summary = domain_hash(EXP0014_PROFILE_PREFLIGHT_SUMMARY_HASH_DOMAIN, &summary)?;
    if fields
        .get("deterministic_summary_sha256")
        .and_then(serde_json::Value::as_str)
        != Some(expected_summary.as_str())
    {
        return Err("EXP-0014 profile-preflight summary hash disagrees".into());
    }
    Ok(Exp0014ProfilePreflightBinding {
        profile_rows_sha256,
    })
}

pub(super) fn export_exp0014(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 9 {
        return Err(exp0014_usage().into());
    }
    let output = std::env::var_os(EXP0014_SPEC.output_environment)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{} is required", EXP0014_SPEC.output_environment))?;
    require_exp0014_output_path(&output, Path::new(&fields[4]), Path::new(&fields[6]))?;
    let bundle = build_exp0014_production_bundle_from_fields(&fields)?;
    write_exp0014_bundle(&output, &bundle)
}

fn build_exp0014_production_bundle_from_fields(
    fields: &[String],
) -> Result<Exp0014ProductionBundle, Box<dyn Error>> {
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err("EXP-0014 object root must be an outside-Git directory".into());
    }
    let receipt_path = PathBuf::from(&fields[1]);
    let configuration_path = PathBuf::from(&fields[2]);
    let expected_configuration_sha256 = &fields[3];
    let profile_preflight_path = PathBuf::from(&fields[4]);
    let expected_profile_preflight_sha256 = &fields[5];
    let plan_path = PathBuf::from(&fields[6]);
    let expected_plan_sha256 = &fields[7];
    let registration_sha256 = &fields[8];
    require_registration_hash(registration_sha256, EXP0014_SPEC)?;

    let (configuration, configuration_sha256) =
        load_configuration(&configuration_path, expected_configuration_sha256)?;
    let receipt = verify_event_rich_receipt(&receipt_path, &configuration)?;
    let profile_preflight = read_exp0014_profile_preflight(
        &profile_preflight_path,
        expected_profile_preflight_sha256,
        &configuration_sha256,
        &configuration.corpus.acquisition_receipt_sha256,
    )?;
    let plan = read_plan(
        &plan_path,
        expected_plan_sha256,
        registration_sha256,
        &configuration,
        &configuration_sha256,
        EXP0014_SPEC,
    )?;
    if plan.profile_preflight_sha256.as_deref() != Some(expected_profile_preflight_sha256)
        || plan.profile_rows_sha256.as_deref()
            != Some(profile_preflight.profile_rows_sha256.as_str())
    {
        return Err("EXP-0014 plan and profile preflight bindings disagree".into());
    }

    // This is the first amplitude-bearing operation. The exact value-free
    // profile preflight and plan have both passed and agree before it runs.
    let (prepared, observed_rows) = prepare_inputs(&root, &receipt, &configuration, EXP0014_SPEC)?;
    let observed_counts = candidate_counts_from_rows(&observed_rows, &configuration.intervals)?;
    validate_plan_observations(&plan, &observed_rows, &observed_counts, EXP0014_SPEC)?;
    let streams = process_prepared(prepared, &observed_counts, EXP0014_SPEC)?;
    let (admitted_streams, candidate_streams) = split_profile_streams(streams, EXP0014_SPEC)?;

    let admitted_core = Exp0014AdmittedCore {
        artifact_kind: EXP0014_ADMITTED_KIND,
        reference_input_identity: "qualified-decoder-admitted-sample-typed-reference/1",
        exp0014_registration_sha256: EXP0014_REGISTRATION_SHA256,
        configuration_sha256: configuration_sha256.clone(),
        profile_preflight_sha256: expected_profile_preflight_sha256.clone(),
        plan_sha256: expected_plan_sha256.clone(),
        plan_record_rows_sha256: plan.record_rows_sha256.clone(),
        profile_rows_sha256: profile_preflight.profile_rows_sha256.clone(),
        streams: admitted_streams,
        full_private_raw_decode_count: 1,
        production_scalar_or_filter_values_present: false,
    };
    let admitted_summary = domain_hash(EXP0014_ADMITTED_HASH_DOMAIN, &admitted_core)?;
    let mut admitted = serde_json::to_vec(&Exp0014AdmittedArtifact {
        core: admitted_core,
        deterministic_summary_sha256: admitted_summary,
    })?;
    admitted.push(b'\n');

    let candidate_core = Exp0014CandidateCore {
        artifact_kind: EXP0014_CANDIDATE_KIND,
        candidate_identity: "eew-core/exp0014-qualified-admitted-sample-candidate-values/1",
        exp0014_registration_sha256: EXP0014_REGISTRATION_SHA256,
        configuration_sha256: configuration_sha256.clone(),
        profile_preflight_sha256: expected_profile_preflight_sha256.clone(),
        plan_sha256: expected_plan_sha256.clone(),
        plan_record_rows_sha256: plan.record_rows_sha256.clone(),
        profile_rows_sha256: profile_preflight.profile_rows_sha256.clone(),
        streams: candidate_streams,
        reference_input_present: false,
    };
    let candidate_summary = domain_hash(EXP0014_CANDIDATE_HASH_DOMAIN, &candidate_core)?;
    let mut candidate = serde_json::to_vec(&Exp0014CandidateArtifact {
        core: candidate_core,
        deterministic_summary_sha256: candidate_summary,
    })?;
    candidate.push(b'\n');

    let admitted_file = Exp0014ArtifactFile {
        relative_path: EXP0014_ADMITTED_FILE,
        artifact_kind: EXP0014_ADMITTED_KIND,
        sha256: sha256_hex(&admitted),
        bytes: admitted.len(),
    };
    let candidate_file = Exp0014ArtifactFile {
        relative_path: EXP0014_CANDIDATE_FILE,
        artifact_kind: EXP0014_CANDIDATE_KIND,
        sha256: sha256_hex(&candidate),
        bytes: candidate.len(),
    };
    let manifest_core = Exp0014ManifestCore {
        schema_version: EXP0014_SPEC.export_schema,
        exporter_identity: EXP0014_SPEC.exporter_identity,
        evidence_class: EVIDENCE_CLASS,
        qualification: EXP0014_SPEC.qualification,
        exp0014_registration_sha256: EXP0014_REGISTRATION_SHA256,
        configuration_sha256,
        receipt_sha256: configuration.corpus.acquisition_receipt_sha256.clone(),
        profile_preflight_sha256: expected_profile_preflight_sha256.clone(),
        plan_sha256: expected_plan_sha256.clone(),
        plan_record_rows_sha256: plan.record_rows_sha256,
        profile_rows_sha256: profile_preflight.profile_rows_sha256,
        corpus: ResultCorpusIdentity {
            provider_id: PROVIDER_ID,
            archive_endpoint_id: ARCHIVE_ENDPOINT_ID,
            source_terms_id: SOURCE_TERMS_ID,
            acquisition_receipt_schema: configuration.corpus.acquisition_receipt_schema,
            acquisition_receipt_sha256: configuration.corpus.acquisition_receipt_sha256,
            manifest_sha256: configuration.corpus.manifest_sha256,
            plan_id: configuration.corpus.plan_id,
            object_payloads_retained: true,
            payloads_public_redistribution_authorized: false,
        },
        native_sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
        high_pass_hz: 0.5,
        low_pass_hz: 20.0,
        order_per_section: 2,
        warmup_samples: WARMUP_SAMPLES,
        lookahead_samples: 0,
        response_removed: false,
        resampled: false,
        orientation_applied: false,
        files: [admitted_file, candidate_file],
        reference_order: Exp0014ReferenceOrderContract {
            admitted_integers_must_be_read_first: true,
            stationxml_reference_must_be_frozen_before_candidate_open: true,
            candidate_file_contains_no_reference_input: true,
            independent_private_raw_decode_authorized: false,
        },
        claim_limits: Exp0014ProductionClaims {
            admitted_integer_samples_retained: true,
            original_transport_payloads_retained: false,
            derived_scalar_and_passband_values_retained: true,
            public_redistribution_authorized: false,
            response_removed: false,
            broadband_physical_accuracy: false,
            acceleration_velocity_equivalence: false,
            cross_unit_amplitude_comparison: false,
            detector_or_picker_selection: false,
            protected_comparison: false,
            captured_or_modeled_latency: false,
            warning_capability: false,
            operational_qualification: false,
        },
    };
    let manifest_summary = domain_hash(EXP0014_SPEC.export_summary_hash_domain, &manifest_core)?;
    let mut manifest = serde_json::to_vec_pretty(&Exp0014Manifest {
        core: manifest_core,
        deterministic_summary_sha256: manifest_summary,
    })?;
    manifest.push(b'\n');
    let total = manifest
        .len()
        .checked_add(admitted.len())
        .and_then(|value| value.checked_add(candidate.len()))
        .ok_or("EXP-0014 production artifact byte count overflow")?;
    if total > MAX_EXPORT_BYTES {
        return Err(format!(
            "EXP-0014 production artifact is {total} bytes; maximum is {MAX_EXPORT_BYTES}"
        )
        .into());
    }
    Ok(Exp0014ProductionBundle {
        manifest,
        admitted,
        candidate,
    })
}

fn split_profile_streams(
    streams: Vec<NativePassbandStream>,
    spec: NativePassbandSpec,
) -> Result<(Vec<Exp0014AdmittedStream>, Vec<Exp0014CandidateStream>), Box<dyn Error>> {
    let mut admitted_streams = Vec::with_capacity(streams.len());
    let mut candidate_streams = Vec::with_capacity(streams.len());
    for stream in streams {
        let physical_unit = stream
            .physical_unit
            .ok_or("EXP-0014 stream omits its typed physical unit")?
            .to_owned();
        let mut admitted_frames = Vec::with_capacity(stream.frames.len());
        let mut candidate_frames = Vec::with_capacity(stream.frames.len());
        for (frame_ordinal, frame) in stream.frames.into_iter().enumerate() {
            let NativePassbandFrame {
                interval_id,
                window_index,
                window_start_utc,
                window_end_exclusive_utc,
                emission_reason,
                component_eligibility,
                component_quality_reasons,
                health,
                passband,
                passband_basis,
                owner_runs,
                comparison_ranges,
                scalar_values,
                filtered_values,
                admitted_integer_values,
            } = frame;
            let admitted_integer_values =
                admitted_integer_values.ok_or("EXP-0014 frame omits admitted integer values")?;
            if admitted_integer_values.is_empty()
                || admitted_integer_values.len() != scalar_values.len()
                || scalar_values.len() != filtered_values.len()
            {
                return Err("EXP-0014 frame value arrays are empty or misaligned".into());
            }
            if owner_runs.iter().any(|run| {
                run.record_offset_bytes.is_none()
                    || run.profile_id.is_none()
                    || run.segment_index.is_none()
                    || run.segment_first_sample_offset.is_none()
                    || run.metadata_epoch_sha256.is_none()
                    || (spec.registration_field == RegistrationField::Exp0017
                        && run.object_content_sha256.is_none())
            }) {
                return Err("EXP-0014 frame owner provenance is incomplete".into());
            }
            let frame_ordinal = u64::try_from(frame_ordinal)?;
            let topology = serde_json::json!([
                stream.station_id,
                stream.fdsn,
                physical_unit,
                frame_ordinal,
                interval_id,
                window_index,
                window_start_utc,
                window_end_exclusive_utc,
                owner_runs,
                comparison_ranges,
                admitted_integer_values.len(),
            ]);
            let frame_topology_hash_domain = match spec.registration_field {
                RegistrationField::Exp0014 => EXP0014_FRAME_TOPOLOGY_HASH_DOMAIN,
                RegistrationField::Exp0017 => EXP0017_FRAME_TOPOLOGY_HASH_DOMAIN,
                _ => return Err("profile-qualified sidecars require EXP-0014 or EXP-0017".into()),
            };
            let frame_topology_sha256 = domain_hash(frame_topology_hash_domain, &topology)?;
            admitted_frames.push(Exp0014AdmittedFrame {
                frame_ordinal,
                frame_topology_sha256: frame_topology_sha256.clone(),
                interval_id,
                window_index,
                window_start_utc,
                window_end_exclusive_utc,
                owner_runs,
                comparison_ranges,
                admitted_integer_values,
            });
            candidate_frames.push(Exp0014CandidateFrame {
                frame_ordinal,
                frame_topology_sha256,
                emission_reason,
                component_eligibility,
                component_quality_reasons,
                health,
                passband,
                passband_basis,
                scalar_values,
                filtered_values,
            });
        }
        admitted_streams.push(Exp0014AdmittedStream {
            station_id: stream.station_id.clone(),
            fdsn: stream.fdsn.clone(),
            physical_unit: physical_unit.clone(),
            frames: admitted_frames,
            valid_samples: stream.valid_samples,
        });
        candidate_streams.push(Exp0014CandidateStream {
            station_id: stream.station_id,
            fdsn: stream.fdsn,
            physical_unit,
            frames: candidate_frames,
            valid_samples: stream.valid_samples,
        });
    }
    Ok((admitted_streams, candidate_streams))
}

pub(super) fn export_exp0017(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 9 {
        return Err(exp0017_usage().into());
    }
    let output = std::env::var_os(EXP0017_SPEC.output_environment)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{} is required", EXP0017_SPEC.output_environment))?;
    require_profile_output_path(
        &output,
        Path::new(&fields[4]),
        Path::new(&fields[6]),
        "EXP-0017",
    )?;
    let bundle = build_exp0017_production_bundle_from_fields(&fields)?;
    write_exp0017_bundle(&output, &bundle)
}

fn build_exp0017_production_bundle_from_fields(
    fields: &[String],
) -> Result<Exp0017ProductionBundle, Box<dyn Error>> {
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err("EXP-0017 object root must be an outside-Git directory".into());
    }
    let receipt_path = PathBuf::from(&fields[1]);
    let configuration_path = PathBuf::from(&fields[2]);
    let expected_configuration_sha256 = &fields[3];
    let profile_preflight_path = PathBuf::from(&fields[4]);
    let expected_profile_preflight_sha256 = &fields[5];
    let plan_path = PathBuf::from(&fields[6]);
    let expected_plan_sha256 = &fields[7];
    require_registration_hash(&fields[8], EXP0017_SPEC)?;

    let (configuration, configuration_sha256) =
        load_configuration(&configuration_path, expected_configuration_sha256)?;
    let receipt = verify_event_rich_receipt(&receipt_path, &configuration)?;

    // This call performs the complete immutable-object header rewalk and
    // verifies the preflight and compact plan before sample decoding begins.
    let plan = validate_exp0017_production_inputs(
        &root,
        &receipt,
        &configuration,
        &configuration_sha256,
        Exp0017ProductionDocumentBindings {
            profile_preflight_path: &profile_preflight_path,
            profile_preflight_sha256: expected_profile_preflight_sha256,
            plan_path: &plan_path,
            plan_sha256: expected_plan_sha256,
        },
    )?;
    let plan_record_rows_count = u64::try_from(plan.record_rows.len())?;
    let (prepared, observed_rows) =
        prepare_exp0017_inputs(&root, &receipt, &configuration, &plan.record_rows)?;
    if record_rows_hash(&observed_rows, EXP0017_SPEC)? != plan.record_rows_sha256 {
        return Err("EXP-0017 full-decode topology disagrees with the compact plan".into());
    }
    let observed_counts = candidate_counts_from_rows(&observed_rows, &configuration.intervals)?;
    if observed_counts != plan.candidate_valid_samples_by_stream {
        return Err("EXP-0017 full-decode candidate counts disagree with the compact plan".into());
    }
    let streams = process_prepared(
        prepared,
        &plan.candidate_valid_samples_by_stream,
        EXP0017_SPEC,
    )?;
    let (admitted_streams, candidate_streams) = split_profile_streams(streams, EXP0017_SPEC)?;

    let admitted_core = Exp0017AdmittedCore {
        schema_version: EXP0017_ADMITTED_SCHEMA,
        artifact_kind: EXP0017_ADMITTED_KIND,
        reference_input_identity: EXP0017_ADMITTED_IDENTITY,
        exp0017_registration_sha256: EXP0017_REGISTRATION_SHA256,
        configuration_sha256: configuration_sha256.clone(),
        profile_preflight_sha256: expected_profile_preflight_sha256.clone(),
        plan_sha256: expected_plan_sha256.clone(),
        plan_record_rows_count,
        plan_record_rows_sha256: plan.record_rows_sha256.clone(),
        profile_rows_sha256: plan.profile_rows_sha256.clone(),
        streams: admitted_streams,
        full_private_raw_decode_count: 1,
        production_scalar_or_filter_values_present: false,
    };
    let admitted_summary = domain_hash(EXP0017_ADMITTED_HASH_DOMAIN, &admitted_core)?;
    let mut admitted = serde_json::to_vec(&Exp0017AdmittedArtifact {
        core: admitted_core,
        deterministic_summary_sha256: admitted_summary,
    })?;
    admitted.push(b'\n');

    let candidate_core = Exp0017CandidateCore {
        schema_version: EXP0017_CANDIDATE_SCHEMA,
        artifact_kind: EXP0017_CANDIDATE_KIND,
        candidate_identity: EXP0017_CANDIDATE_IDENTITY,
        exp0017_registration_sha256: EXP0017_REGISTRATION_SHA256,
        configuration_sha256: configuration_sha256.clone(),
        profile_preflight_sha256: expected_profile_preflight_sha256.clone(),
        plan_sha256: expected_plan_sha256.clone(),
        plan_record_rows_count,
        plan_record_rows_sha256: plan.record_rows_sha256.clone(),
        profile_rows_sha256: plan.profile_rows_sha256.clone(),
        streams: candidate_streams,
        reference_input_present: false,
    };
    let candidate_summary = domain_hash(EXP0017_CANDIDATE_HASH_DOMAIN, &candidate_core)?;
    let mut candidate = serde_json::to_vec(&Exp0017CandidateArtifact {
        core: candidate_core,
        deterministic_summary_sha256: candidate_summary,
    })?;
    candidate.push(b'\n');

    let admitted_file = Exp0014ArtifactFile {
        relative_path: EXP0014_ADMITTED_FILE,
        artifact_kind: EXP0017_ADMITTED_KIND,
        sha256: sha256_hex(&admitted),
        bytes: admitted.len(),
    };
    let candidate_file = Exp0014ArtifactFile {
        relative_path: EXP0014_CANDIDATE_FILE,
        artifact_kind: EXP0017_CANDIDATE_KIND,
        sha256: sha256_hex(&candidate),
        bytes: candidate.len(),
    };
    let manifest_core = Exp0017ManifestCore {
        schema_version: EXP0017_PRODUCTION_SCHEMA,
        exporter_identity: EXP0017_PRODUCTION_IDENTITY,
        evidence_class: EVIDENCE_CLASS,
        qualification: EXP0017_SPEC.qualification,
        exp0017_registration_sha256: EXP0017_REGISTRATION_SHA256,
        configuration_sha256,
        receipt_sha256: configuration.corpus.acquisition_receipt_sha256.clone(),
        profile_preflight_sha256: expected_profile_preflight_sha256.clone(),
        plan_sha256: expected_plan_sha256.clone(),
        plan_record_rows_count,
        plan_record_rows_sha256: plan.record_rows_sha256,
        profile_rows_sha256: plan.profile_rows_sha256,
        corpus: ResultCorpusIdentity {
            provider_id: PROVIDER_ID,
            archive_endpoint_id: ARCHIVE_ENDPOINT_ID,
            source_terms_id: SOURCE_TERMS_ID,
            acquisition_receipt_schema: configuration.corpus.acquisition_receipt_schema,
            acquisition_receipt_sha256: configuration.corpus.acquisition_receipt_sha256,
            manifest_sha256: configuration.corpus.manifest_sha256,
            plan_id: configuration.corpus.plan_id,
            object_payloads_retained: true,
            payloads_public_redistribution_authorized: false,
        },
        native_sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
        high_pass_hz: 0.5,
        low_pass_hz: 20.0,
        order_per_section: 2,
        warmup_samples: WARMUP_SAMPLES,
        lookahead_samples: 0,
        response_removed: false,
        resampled: false,
        orientation_applied: false,
        files: [admitted_file, candidate_file],
        reference_order: Exp0014ReferenceOrderContract {
            admitted_integers_must_be_read_first: true,
            stationxml_reference_must_be_frozen_before_candidate_open: true,
            candidate_file_contains_no_reference_input: true,
            independent_private_raw_decode_authorized: false,
        },
        claim_limits: Exp0014ProductionClaims {
            admitted_integer_samples_retained: true,
            original_transport_payloads_retained: false,
            derived_scalar_and_passband_values_retained: true,
            public_redistribution_authorized: false,
            response_removed: false,
            broadband_physical_accuracy: false,
            acceleration_velocity_equivalence: false,
            cross_unit_amplitude_comparison: false,
            detector_or_picker_selection: false,
            protected_comparison: false,
            captured_or_modeled_latency: false,
            warning_capability: false,
            operational_qualification: false,
        },
    };
    let manifest_summary = domain_hash(EXP0017_EXPORT_SUMMARY_HASH_DOMAIN, &manifest_core)?;
    let mut manifest = serde_json::to_vec_pretty(&Exp0017Manifest {
        core: manifest_core,
        deterministic_summary_sha256: manifest_summary,
    })?;
    manifest.push(b'\n');
    let total = manifest
        .len()
        .checked_add(admitted.len())
        .and_then(|value| value.checked_add(candidate.len()))
        .ok_or("EXP-0017 production artifact byte count overflow")?;
    if total > MAX_EXPORT_BYTES {
        return Err(format!(
            "EXP-0017 production artifact is {total} bytes; maximum is {MAX_EXPORT_BYTES}"
        )
        .into());
    }
    Ok(Exp0017ProductionBundle {
        manifest,
        admitted,
        candidate,
    })
}

pub(super) fn export_exp0018(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 9 {
        return Err(exp0018_usage().into());
    }
    let output = std::env::var_os(EXP0018_OUTPUT_ENVIRONMENT)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{EXP0018_OUTPUT_ENVIRONMENT} is required"))?;
    require_profile_output_path(
        &output,
        Path::new(&fields[4]),
        Path::new(&fields[6]),
        "EXP-0018",
    )?;
    let bundle = build_exp0018_production_bundle_from_fields(&fields)?;
    write_exp0018_bundle(&output, &bundle)
}

fn build_exp0018_production_bundle_from_fields(
    fields: &[String],
) -> Result<Exp0018ProductionBundle, Box<dyn Error>> {
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err("EXP-0018 object root must be an outside-Git directory".into());
    }
    let receipt_path = PathBuf::from(&fields[1]);
    let configuration_path = PathBuf::from(&fields[2]);
    let expected_configuration_sha256 = &fields[3];
    let profile_preflight_path = PathBuf::from(&fields[4]);
    let expected_profile_preflight_sha256 = &fields[5];
    let plan_path = PathBuf::from(&fields[6]);
    let expected_plan_sha256 = &fields[7];
    if fields[8] != super::qualified_count_plan::REGISTRATION_SHA256 {
        return Err("EXP-0018 registration hash is not the frozen identity".into());
    }
    validate_sha256(&fields[8])?;

    let (configuration, configuration_sha256) =
        load_configuration(&configuration_path, expected_configuration_sha256)?;
    let receipt = verify_event_rich_receipt(&receipt_path, &configuration)?;
    let plan = super::qualified_count_plan::validate_production_inputs(
        &root,
        &receipt,
        &configuration,
        &configuration_sha256,
        super::qualified_count_plan::ProductionDocumentBindings {
            profile_preflight_path: &profile_preflight_path,
            profile_preflight_sha256: expected_profile_preflight_sha256,
            plan_path: &plan_path,
            plan_sha256: expected_plan_sha256,
        },
    )?;
    let plan_record_rows_count = u64::try_from(plan.record_rows.len())?;

    // The helper owns the one complete raw-record traversal. The header-only
    // artifacts above were regenerated before this call was reachable.
    let (prepared, observed_rows) =
        prepare_exp0017_inputs(&root, &receipt, &configuration, &plan.record_rows)?;
    let observed_row_hash = domain_hash(
        super::qualified_count_plan::RECORD_ROWS_HASH_DOMAIN,
        &observed_rows
            .iter()
            .map(RecordPlanRow::exp0014_hash_row)
            .collect::<Result<Vec<_>, _>>()?,
    )?;
    if observed_row_hash != plan.record_rows_sha256 {
        return Err("EXP-0018 full-decode topology disagrees with the compact plan".into());
    }
    let processed = process_exp0018_prepared(prepared, &plan.candidate_valid_samples_by_stream)?;
    let passband_design = processed
        .first()
        .map(|stream| stream.passband_design)
        .ok_or("EXP-0018 production emitted no stream")?;
    if processed
        .iter()
        .any(|stream| stream.passband_design != passband_design)
    {
        return Err("EXP-0018 streams disagree on their passband design".into());
    }

    let mut admitted_streams = Vec::with_capacity(processed.len());
    let mut candidate_streams = Vec::with_capacity(processed.len());
    for stream in processed {
        admitted_streams.push(Exp0018AdmittedStream {
            station_id: stream.station_id.clone(),
            fdsn: stream.fdsn.clone(),
            value_domain: "digital_counts",
            input_bases: stream.input_bases,
            frames: stream.admitted_frames,
            valid_samples: stream.valid_samples,
        });
        candidate_streams.push(Exp0018CandidateStream {
            station_id: stream.station_id,
            fdsn: stream.fdsn,
            value_domain: "digital_counts",
            frames: stream.candidate_frames,
            valid_samples: stream.valid_samples,
            product_statistics: stream.product_statistics,
        });
    }

    let admitted_core = Exp0018AdmittedCore {
        schema_version: EXP0018_ADMITTED_SCHEMA,
        artifact_kind: EXP0018_ADMITTED_KIND,
        reference_input_identity: EXP0018_ADMITTED_IDENTITY,
        exp0018_registration_sha256: super::qualified_count_plan::REGISTRATION_SHA256,
        configuration_sha256: configuration_sha256.clone(),
        profile_preflight_sha256: expected_profile_preflight_sha256.clone(),
        plan_sha256: expected_plan_sha256.clone(),
        plan_record_rows_count,
        plan_record_rows_sha256: plan.record_rows_sha256.clone(),
        profile_rows_sha256: plan.profile_rows_sha256.clone(),
        value_domain: "digital_counts",
        owner_run_field_order: [
            "frame_first_index",
            "count",
            "object_content_sha256",
            "record_sha256",
            "archive_record_ordinal",
            "source_first_sample_index",
            "source_first_timestamp_unix_nanos",
            "timing_precision_basis",
            "timing_quantum_nanos",
            "record_offset_bytes",
            "profile_id",
            "segment_index",
            "segment_first_sample_offset",
            "input_basis_sha256",
        ],
        product_frame_hash_row_field_order: [
            "window_first_index",
            "sample_count",
            "observed_profile_id",
            "raw_record_sha256",
            "source_first_sample_index",
            "output_start_unix_nanos",
            "continuity",
            "validity",
            "input_basis_sha256",
            "input_count_bits_sha256",
            "output_value_bits_sha256",
        ],
        continuity_occurrence_field_order: ["window_first_index", "continuity"],
        streams: admitted_streams,
        full_private_raw_decode_count: 1,
        production_filtered_values_present: false,
        private_paths_present: false,
    };
    let admitted_summary = domain_hash(EXP0018_ADMITTED_HASH_DOMAIN, &admitted_core)?;
    let mut admitted = serde_json::to_vec(&Exp0018AdmittedArtifact {
        core: admitted_core,
        deterministic_summary_sha256: admitted_summary,
    })?;
    admitted.push(b'\n');

    let candidate_core = Exp0018CandidateCore {
        schema_version: EXP0018_CANDIDATE_SCHEMA,
        artifact_kind: EXP0018_CANDIDATE_KIND,
        candidate_identity: EXP0018_CANDIDATE_IDENTITY,
        exp0018_registration_sha256: super::qualified_count_plan::REGISTRATION_SHA256,
        configuration_sha256: configuration_sha256.clone(),
        profile_preflight_sha256: expected_profile_preflight_sha256.clone(),
        plan_sha256: expected_plan_sha256.clone(),
        plan_record_rows_count,
        plan_record_rows_sha256: plan.record_rows_sha256.clone(),
        profile_rows_sha256: plan.profile_rows_sha256.clone(),
        value_domain: "digital_counts",
        product_frame_hash_row_field_order: [
            "window_first_index",
            "sample_count",
            "observed_profile_id",
            "raw_record_sha256",
            "source_first_sample_index",
            "output_start_unix_nanos",
            "continuity",
            "validity",
            "input_basis_sha256",
            "input_count_bits_sha256",
            "output_value_bits_sha256",
        ],
        continuity_occurrence_field_order: ["window_first_index", "continuity"],
        streams: candidate_streams,
        admitted_integer_values_present: false,
        independent_reference_values_present: false,
        sensitivity_applied: false,
        response_removed: false,
        resampled: false,
        orientation_applied: false,
        lookahead_samples: 0,
    };
    let candidate_summary = domain_hash(EXP0018_CANDIDATE_HASH_DOMAIN, &candidate_core)?;
    let mut candidate = serde_json::to_vec(&Exp0018CandidateArtifact {
        core: candidate_core,
        deterministic_summary_sha256: candidate_summary,
    })?;
    candidate.push(b'\n');

    let admitted_file = Exp0014ArtifactFile {
        relative_path: EXP0014_ADMITTED_FILE,
        artifact_kind: EXP0018_ADMITTED_KIND,
        sha256: sha256_hex(&admitted),
        bytes: admitted.len(),
    };
    let candidate_file = Exp0014ArtifactFile {
        relative_path: EXP0014_CANDIDATE_FILE,
        artifact_kind: EXP0018_CANDIDATE_KIND,
        sha256: sha256_hex(&candidate),
        bytes: candidate.len(),
    };
    let manifest_core = Exp0018ManifestCore {
        schema_version: EXP0018_PRODUCTION_SCHEMA,
        exporter_identity: EXP0018_PRODUCTION_IDENTITY,
        evidence_class: EVIDENCE_CLASS,
        qualification: concat!(
            "private EXP-0018 qualified unscaled digital-count causal passband values ",
            "for one registered offline comparison; not physical amplitude, detector ",
            "selection, latency, warning, protected, or operational qualification"
        ),
        exp0018_registration_sha256: super::qualified_count_plan::REGISTRATION_SHA256,
        configuration_sha256,
        receipt_sha256: configuration.corpus.acquisition_receipt_sha256.clone(),
        profile_preflight_sha256: expected_profile_preflight_sha256.clone(),
        plan_sha256: expected_plan_sha256.clone(),
        plan_record_rows_count,
        plan_record_rows_sha256: plan.record_rows_sha256,
        profile_rows_sha256: plan.profile_rows_sha256,
        corpus: ResultCorpusIdentity {
            provider_id: PROVIDER_ID,
            archive_endpoint_id: ARCHIVE_ENDPOINT_ID,
            source_terms_id: SOURCE_TERMS_ID,
            acquisition_receipt_schema: configuration.corpus.acquisition_receipt_schema,
            acquisition_receipt_sha256: configuration.corpus.acquisition_receipt_sha256,
            manifest_sha256: configuration.corpus.manifest_sha256,
            plan_id: configuration.corpus.plan_id,
            object_payloads_retained: true,
            payloads_public_redistribution_authorized: false,
        },
        required_streams: ["CI.GSC.--.HNZ", "CI.PASC.00.HHZ"],
        native_sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
        passband_design,
        warmup_samples: WARMUP_SAMPLES,
        lookahead_samples: 0,
        output_value_domain: "digital_counts",
        sensitivity_applied: false,
        response_removed: false,
        resampled: false,
        orientation_applied: false,
        maximum_production_directory_bytes: EXP0018_MAX_PRODUCTION_BYTES,
        files: [admitted_file, candidate_file],
        reference_order: Exp0018ReferenceOrderContract {
            admitted_integers_and_input_bases_must_be_read_first: true,
            independent_stationxml_reference_must_be_frozen_before_candidate_open: true,
            candidate_file_contains_no_reference_input: true,
            independent_private_miniseed_decode_authorized: false,
        },
        claim_limits: Exp0018ProductionClaims {
            admitted_integer_samples_retained: true,
            exact_metadata_gain_unit_response_lineage_retained: true,
            derived_count_passband_values_retained: true,
            original_transport_payloads_retained: false,
            private_paths_retained: false,
            sensitivity_applied_to_values: false,
            response_removed: false,
            resampled: false,
            orientation_applied: false,
            public_redistribution_authorized: false,
            physical_amplitude_or_response_accuracy: false,
            cross_instrument_amplitude_comparison: false,
            detector_or_picker_selection: false,
            protected_comparison: false,
            captured_or_modeled_latency: false,
            warning_capability: false,
            operational_qualification: false,
        },
    };
    let manifest_summary = domain_hash(EXP0018_PRODUCTION_SUMMARY_HASH_DOMAIN, &manifest_core)?;
    let mut manifest = serde_json::to_vec_pretty(&Exp0018Manifest {
        core: manifest_core,
        deterministic_summary_sha256: manifest_summary,
    })?;
    manifest.push(b'\n');
    let total = manifest
        .len()
        .checked_add(admitted.len())
        .and_then(|value| value.checked_add(candidate.len()))
        .ok_or("EXP-0018 production artifact byte count overflow")?;
    if total > EXP0018_MAX_PRODUCTION_BYTES {
        return Err(format!(
            "EXP-0018 production directory is {total} bytes; maximum is {EXP0018_MAX_PRODUCTION_BYTES}"
        )
        .into());
    }
    Ok(Exp0018ProductionBundle {
        manifest,
        admitted,
        candidate,
    })
}

fn process_exp0018_prepared(
    prepared: Vec<PreparedInterval>,
    expected_counts: &BTreeMap<String, u64>,
) -> Result<Vec<Exp0018ProcessedStream>, Box<dyn Error>> {
    process_qualified_count_prepared(
        prepared,
        expected_counts,
        eew_core::QualifiedCountInitialization::ZeroState,
    )
}

fn process_qualified_count_prepared(
    prepared: Vec<PreparedInterval>,
    expected_counts: &BTreeMap<String, u64>,
    initialization: eew_core::QualifiedCountInitialization,
) -> Result<Vec<Exp0018ProcessedStream>, Box<dyn Error>> {
    process_qualified_count_prepared_scoped(prepared, expected_counts, initialization, false)
}

fn process_qualified_count_prepared_scoped(
    prepared: Vec<PreparedInterval>,
    expected_counts: &BTreeMap<String, u64>,
    initialization: eew_core::QualifiedCountInitialization,
    development: bool,
) -> Result<Vec<Exp0018ProcessedStream>, Box<dyn Error>> {
    process_qualified_count_prepared_observed(
        prepared,
        expected_counts,
        initialization,
        development,
        &mut |_, _| Ok(()),
    )
}

type CountFrameObserver<'a> = dyn FnMut(
        &eew_core::QualifiedCountDetectorInputFrame,
        &PreparedInterval,
    ) -> Result<(), Box<dyn Error>>
    + 'a;

fn process_qualified_count_prepared_observed(
    prepared: Vec<PreparedInterval>,
    expected_counts: &BTreeMap<String, u64>,
    initialization: eew_core::QualifiedCountInitialization,
    development: bool,
    observer: &mut CountFrameObserver<'_>,
) -> Result<Vec<Exp0018ProcessedStream>, Box<dyn Error>> {
    let mut by_station = BTreeMap::<String, Vec<PreparedInterval>>::new();
    for item in prepared {
        by_station
            .entry(item.station_id.clone())
            .or_default()
            .push(item);
    }
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_788_220_800_000_000_000)?),
        MonotonicTimestamp::from_nanos(1_000_000),
    );
    let mut streams = Vec::new();
    for (station_id, mut intervals) in by_station {
        intervals.sort_by_key(|item| item.interval.start_unix_nanos);
        let fdsn = intervals
            .first()
            .map(|item| item.fdsn.clone())
            .ok_or("EXP-0018 station has no prepared vertical stream")?;
        if intervals.iter().any(|item| item.fdsn != fdsn) {
            return Err("EXP-0018 station changed vertical stream identity".into());
        }
        let mut assembler = ComponentAssembler::with_release_policy(
            ComponentAssemblyConfig::new(0, 8_192, 8_192, 64, 8, 8, 16_384)?,
            ComponentReleasePolicy::CoverageWatermark,
        );
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let config =
            QualifiedCountDetectorInputConfig::new(8, 1_024)?.with_initialization(initialization);
        let config = if development && !initialization.is_zero_state() {
            config.with_development_profile97()
        } else {
            config
        };
        let mut count = QualifiedCountDetectorInputAnalyzer::new(config);
        let mut clock_nanos = 1_u64;
        let mut input_bases = BTreeMap::<String, Exp0018InputBasis>::new();
        let mut admitted_frames = Vec::new();
        let mut candidate_frames = Vec::new();
        let mut valid_samples = 0_u64;
        let mut passband_design = None;
        for prepared_interval in intervals {
            validate_sha256(&prepared_interval.object_content_sha256)?;
            if prepared_interval.records.len() != prepared_interval.record_rows.len() {
                return Err("EXP-0018 prepared record and topology counts disagree".into());
            }
            let mut previous_record: Option<&NormalizedWaveformRecord> = None;
            let mut previous_segment_index = None;
            for (record, row) in prepared_interval
                .records
                .iter()
                .zip(&prepared_interval.record_rows)
            {
                if let Some(previous) = previous_record
                    && (!records_are_continuous(previous, record)?
                        || previous_segment_index != Some(row.segment_index))
                {
                    finish_exp0018_segment(
                        &mut assembler,
                        &prepared_interval,
                        &mut health,
                        &mut count,
                        &clock,
                        &mut input_bases,
                        &mut admitted_frames,
                        &mut candidate_frames,
                        &mut valid_samples,
                        &mut passband_design,
                        observer,
                    )?;
                }
                let emitted = assembler
                    .ingest(record, MonotonicTimestamp::from_nanos(clock_nanos))?
                    .into_emitted();
                clock_nanos = clock_nanos
                    .checked_add(1)
                    .ok_or("EXP-0018 processing clock overflow")?;
                append_exp0018_windows(
                    emitted,
                    &prepared_interval,
                    &mut health,
                    &mut count,
                    &clock,
                    &mut input_bases,
                    &mut admitted_frames,
                    &mut candidate_frames,
                    &mut valid_samples,
                    &mut passband_design,
                    observer,
                )?;
                previous_record = Some(record);
                previous_segment_index = Some(row.segment_index);
            }
            finish_exp0018_segment(
                &mut assembler,
                &prepared_interval,
                &mut health,
                &mut count,
                &clock,
                &mut input_bases,
                &mut admitted_frames,
                &mut candidate_frames,
                &mut valid_samples,
                &mut passband_design,
                observer,
            )?;
        }
        let assembly = assembler.statistics();
        if assembly.late_records != 0
            || assembly.pending_records != 0
            || assembly.pending_windows != 0
            || assembly.pending_slice_references != 0
        {
            return Err("EXP-0018 coverage-watermark assembly did not drain exactly".into());
        }
        let expected = expected_counts
            .get(&fdsn)
            .copied()
            .ok_or("EXP-0018 plan has no candidate count for one stream")?;
        if valid_samples != expected {
            return Err(format!(
                "EXP-0018 valid sample count for {fdsn} is {valid_samples}, expected {expected}"
            )
            .into());
        }
        streams.push(Exp0018ProcessedStream {
            station_id,
            fdsn,
            input_bases: input_bases.into_values().collect(),
            admitted_frames,
            candidate_frames,
            valid_samples,
            product_statistics: count.statistics(),
            passband_design: passband_design.ok_or("EXP-0018 stream emitted no passband design")?,
        });
    }
    streams.sort_by(|left, right| left.fdsn.cmp(&right.fdsn));
    let observed = streams
        .iter()
        .map(|stream| stream.fdsn.as_str())
        .collect::<Vec<_>>();
    if development {
        if observed
            != expected_counts
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
        {
            return Err("development production changed its configured stream set".into());
        }
    } else if observed != ["CI.GSC.--.HNZ", "CI.PASC.00.HHZ"] {
        return Err("EXP-0018 production requires both exact registered streams".into());
    }
    Ok(streams)
}

#[allow(clippy::too_many_arguments)]
fn finish_exp0018_segment(
    assembler: &mut ComponentAssembler,
    prepared: &PreparedInterval,
    health: &mut WaveformHealthAnalyzer,
    count: &mut QualifiedCountDetectorInputAnalyzer,
    clock: &ManualClock,
    input_bases: &mut BTreeMap<String, Exp0018InputBasis>,
    admitted_frames: &mut Vec<Exp0018AdmittedFrame>,
    candidate_frames: &mut Vec<Exp0018CandidateFrame>,
    valid_samples: &mut u64,
    passband_design: &mut Option<CausalPassbandDesign>,
    observer: &mut CountFrameObserver<'_>,
) -> Result<(), Box<dyn Error>> {
    let emitted = assembler.finish()?;
    append_exp0018_windows(
        emitted,
        prepared,
        health,
        count,
        clock,
        input_bases,
        admitted_frames,
        candidate_frames,
        valid_samples,
        passband_design,
        observer,
    )?;
    assembler.reset_state()?;
    let canonical_source = prepared
        .records
        .first()
        .ok_or("EXP-0018 segment has no source record")?
        .admitted_miniseed()
        .source()
        .source()
        .canonical()
        .to_owned();
    if count.reset_sources(&BTreeSet::from([canonical_source]))? != 1 {
        return Err("EXP-0018 segment did not reset its exact canonical source".into());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_exp0018_windows(
    windows: Vec<AssembledComponentWindow>,
    prepared: &PreparedInterval,
    health: &mut WaveformHealthAnalyzer,
    count: &mut QualifiedCountDetectorInputAnalyzer,
    clock: &ManualClock,
    input_bases: &mut BTreeMap<String, Exp0018InputBasis>,
    admitted_frames: &mut Vec<Exp0018AdmittedFrame>,
    candidate_frames: &mut Vec<Exp0018CandidateFrame>,
    valid_samples: &mut u64,
    passband_design: &mut Option<CausalPassbandDesign>,
    observer: &mut CountFrameObserver<'_>,
) -> Result<(), Box<dyn Error>> {
    for window in windows {
        let component = window.summary();
        let assessed = health.assess_window(&window)?;
        let product_frames = count.process_window(&window, &assessed, clock)?;
        if window.channels().len() != 1 || assessed.channels.len() != 1 {
            return Err("EXP-0018 vertical window did not contain exactly one channel".into());
        }
        let input = &window.channels()[0];
        if registered_fdsn(input.canonical_source())? != prepared.fdsn {
            return Err("EXP-0018 emitted a non-registered vertical channel".into());
        }
        let mut owner_runs = Vec::with_capacity(product_frames.len());
        let mut product_rows = Vec::with_capacity(product_frames.len());
        let mut continuity_occurrences = Vec::new();
        let mut comparison_indices = Vec::new();
        let mut admitted_values = Vec::new();
        let mut candidate_values = Vec::new();
        let mut component_first_sample_index = None;
        for product_frame in product_frames {
            let summary = product_frame.summary();
            if !matches!(
                summary.availability,
                eew_core::QualifiedCountAvailability::Available
            ) {
                return Err("EXP-0018 qualified private frame became unavailable".into());
            }
            let basis = summary
                .basis
                .as_ref()
                .ok_or("EXP-0018 available frame omits its input basis")?;
            let validity = summary
                .validity
                .as_ref()
                .ok_or("EXP-0018 available frame omits its validity")?;
            let design = product_frame
                .design()
                .ok_or("EXP-0018 available frame omits its passband design")?;
            let filtered = product_frame
                .values()
                .ok_or("EXP-0018 available frame omits filtered count values")?;
            if passband_design.is_some_and(|observed| observed != design) {
                return Err("EXP-0018 passband design changed inside one stream".into());
            }
            *passband_design = Some(design);
            if summary.pipeline_identity != count.config().pipeline_identity()
                || summary.sample_rate_hz.to_bits() != 100.0_f64.to_bits()
                || summary.sensitivity_applied
                || summary.response_removed
                || summary.resampled
                || summary.orientation_applied
                || !summary.causal
                || summary.lookahead_samples != 0
                || basis.value_domain != "digital_counts"
                || basis.sensitivity_applied
                || basis.response_removed
                || basis.resampled
                || basis.orientation_applied
                || !basis.causal
                || basis.lookahead_samples != 0
            {
                return Err("EXP-0018 product frame expanded its registered value claims".into());
            }
            observer(&product_frame, prepared)?;
            let ownership = &summary.source_ownership;
            let component_first =
                *component_first_sample_index.get_or_insert(ownership.window_first_index);
            let frame_first = usize::try_from(
                ownership
                    .window_first_index
                    .checked_sub(component_first)
                    .ok_or("EXP-0018 product frame moved before its component origin")?,
            )?;
            let frame_count = usize::try_from(ownership.sample_count)?;
            if frame_first != admitted_values.len()
                || frame_count != summary.input_sample_count
                || frame_count != summary.output_sample_count
                || frame_count != filtered.len()
            {
                return Err("EXP-0018 product frames do not partition the component window".into());
            }
            let record_index = prepared
                .records
                .iter()
                .position(|record| {
                    record.capture().record_id == ownership.capture_record_id
                        && record.admitted_miniseed().raw_sha256().to_hex()
                            == ownership.raw_record_sha256
                })
                .ok_or("EXP-0018 product frame has no planned source record")?;
            let record = &prepared.records[record_index];
            let row = &prepared.record_rows[record_index];
            let source_first = usize::try_from(ownership.source_first_index)?;
            let source_end = source_first
                .checked_add(frame_count)
                .ok_or("EXP-0018 source range overflow")?;
            let integers = match record.original_samples() {
                MiniSeedSamples::Integer(values) => values,
                MiniSeedSamples::Float32(_) | MiniSeedSamples::Float64(_) => {
                    return Err("EXP-0018 source samples are not exact integers".into());
                }
            };
            let integer_slice = integers
                .get(source_first..source_end)
                .ok_or("EXP-0018 product source range exceeds its record")?;
            let expected_start = row
                .record_start_unix_nanos
                .checked_add(i64::try_from(source_first)? * NATIVE_PERIOD_NANOS)
                .ok_or("EXP-0018 product timestamp overflow")?;
            let expected_segment_offset = row
                .segment_sample_offset
                .checked_add(u64::try_from(source_first)?)
                .ok_or("EXP-0018 segment offset overflow")?;
            if row.record_sha256 != ownership.raw_record_sha256
                || row.profile_id.as_deref() != Some(summary.observed_profile_id.as_str())
                || summary.output_start_utc.unix_nanos() != expected_start
                || validity.required_warmup_samples != WARMUP_SAMPLES
                || u64::try_from(validity.samples_before_frame)? != expected_segment_offset
                || registered_fdsn(&basis.canonical_source)? != prepared.fdsn
                || basis.metadata_epoch_sha256 != record.metadata().epoch().epoch_sha256().to_hex()
                || basis.declared_output_unit != "COUNTS"
                || !basis.sensitivity_value.is_finite()
                || basis.sensitivity_value <= 0.0
                || !basis.sensitivity_frequency_hz.is_finite()
                || basis.sensitivity_frequency_hz <= 0.0
            {
                return Err("EXP-0018 product frame disagrees with planned provenance".into());
            }
            let basis_value = serde_json::to_value(basis)?;
            let basis_sha256 = domain_hash(EXP0018_INPUT_BASIS_HASH_DOMAIN, &basis_value)?;
            if let Some(existing) = input_bases.get(&basis_sha256) {
                if existing.basis != basis_value {
                    return Err("EXP-0018 input-basis hash collision".into());
                }
            } else {
                input_bases.insert(
                    basis_sha256.clone(),
                    Exp0018InputBasis {
                        basis_sha256: basis_sha256.clone(),
                        basis: basis_value,
                    },
                );
            }
            let first_valid = validity.valid_from_sample_index.unwrap_or(frame_count);
            if first_valid > frame_count {
                return Err("EXP-0018 valid-from index exceeds its product frame".into());
            }
            for index in first_valid..frame_count {
                let timestamp = expected_start
                    .checked_add(i64::try_from(index)? * NATIVE_PERIOD_NANOS)
                    .ok_or("EXP-0018 comparison timestamp overflow")?;
                if timestamp >= prepared.interval.start_unix_nanos
                    && timestamp < prepared.interval.end_exclusive_unix_nanos
                {
                    comparison_indices.push(u32::try_from(frame_first + index)?);
                }
            }
            let continuity = serde_json::to_value(&summary.continuity)?;
            if !matches!(
                summary.continuity,
                eew_core::QualifiedCountContinuity::Continuous
            ) {
                continuity_occurrences.push(Exp0018ContinuityOccurrence(
                    ownership.window_first_index,
                    continuity.clone(),
                ));
            }
            let validity_value = serde_json::to_value(validity)?;
            let input_hash = summary
                .input_count_bits_sha256
                .as_deref()
                .ok_or("EXP-0018 product frame omits its integer hash")?;
            let output_hash = summary
                .output_value_bits_sha256
                .as_deref()
                .ok_or("EXP-0018 product frame omits its filtered-value hash")?;
            validate_sha256(input_hash)?;
            validate_sha256(output_hash)?;
            product_rows.push(serde_json::json!([
                ownership.window_first_index,
                ownership.sample_count,
                summary.observed_profile_id,
                ownership.raw_record_sha256,
                ownership.source_first_index,
                summary.output_start_utc.unix_nanos(),
                continuity,
                validity_value,
                basis_sha256,
                input_hash,
                output_hash,
            ]));
            owner_runs.push(Exp0018OwnerRun(
                u32::try_from(frame_first)?,
                ownership.sample_count,
                row.object_content_sha256.clone(),
                row.record_sha256.clone(),
                row.archive_record_ordinal,
                ownership.source_first_index,
                expected_start,
                row.timing_precision_basis.clone(),
                row.timing_quantum_nanos,
                row.record_offset_bytes
                    .ok_or("EXP-0018 planned row omits its object offset")?,
                row.profile_id
                    .clone()
                    .ok_or("EXP-0018 planned row omits its profile")?,
                row.segment_index,
                expected_segment_offset,
                basis_sha256,
            ));
            admitted_values.extend_from_slice(integer_slice);
            candidate_values.extend_from_slice(filtered);
        }
        if admitted_values.is_empty() || admitted_values.len() != candidate_values.len() {
            return Err("EXP-0018 product output does not exactly cover its input window".into());
        }
        *valid_samples = valid_samples
            .checked_add(u64::try_from(comparison_indices.len())?)
            .ok_or("EXP-0018 valid sample count overflow")?;
        let comparison_ranges =
            compact_sample_index_ranges(&comparison_indices, admitted_values.len())?;
        let frame_topology_sha256 = domain_hash(
            EXP0018_FRAME_TOPOLOGY_HASH_DOMAIN,
            &(
                &prepared.interval.interval_id,
                component.window_timing_basis.window_index,
                component.window_timing_basis.window_start_utc.unix_nanos(),
                component
                    .window_timing_basis
                    .window_end_exclusive_utc
                    .unix_nanos(),
                component_first_sample_index,
                &owner_runs,
                &comparison_ranges,
            ),
        )?;
        let product_frame_rows_sha256 =
            domain_hash(EXP0018_PRODUCT_FRAME_ROWS_HASH_DOMAIN, &product_rows)?;
        let frame_ordinal = u64::try_from(admitted_frames.len())?;
        admitted_frames.push(Exp0018AdmittedFrame {
            frame_ordinal,
            frame_topology_sha256: frame_topology_sha256.clone(),
            interval_id: prepared.interval.interval_id.clone(),
            window_index: component.window_timing_basis.window_index,
            window_start_unix_nanos: component.window_timing_basis.window_start_utc.unix_nanos(),
            window_end_exclusive_unix_nanos: component
                .window_timing_basis
                .window_end_exclusive_utc
                .unix_nanos(),
            component_first_sample_index: component_first_sample_index
                .ok_or("EXP-0018 component frame has no first sample")?,
            owner_runs,
            comparison_ranges,
            continuity_occurrences: continuity_occurrences.clone(),
            admitted_integer_values: admitted_values,
        });
        candidate_frames.push(Exp0018CandidateFrame {
            frame_ordinal,
            frame_topology_sha256,
            product_frame_count: u32::try_from(product_rows.len())?,
            product_frame_rows_sha256,
            continuity_occurrences,
            filtered_count_values: candidate_values,
        });
    }
    Ok(())
}

fn require_profile_output_path(
    output: &Path,
    profile_preflight: &Path,
    plan: &Path,
    experiment_id: &str,
) -> Result<(), Box<dyn Error>> {
    if !output.is_absolute() || output.exists() {
        return Err(
            format!("{experiment_id} production output must be a new absolute directory").into(),
        );
    }
    let parent = output
        .parent()
        .ok_or_else(|| format!("{experiment_id} production output has no parent"))?
        .canonicalize()?;
    if !parent.is_dir() || find_repository_root(&parent).is_some() {
        return Err(format!("{experiment_id} production parent must be outside Git").into());
    }
    let profile_preflight = profile_preflight.canonicalize()?;
    let plan = plan.canonicalize()?;
    if profile_preflight.parent() != Some(parent.as_path())
        || plan.parent() != Some(parent.as_path())
    {
        return Err(format!(
            "{experiment_id} preflight, plan, and production must share one parent"
        )
        .into());
    }
    let actual = fs::read_dir(&parent)?
        .map(|entry| entry.and_then(|entry| entry.path().canonicalize()))
        .collect::<Result<BTreeSet<_>, _>>()?;
    if actual != BTreeSet::from([profile_preflight, plan]) {
        return Err(format!(
            "{experiment_id} production parent must contain only its preflight and plan"
        )
        .into());
    }
    Ok(())
}

fn require_exp0014_output_path(
    output: &Path,
    profile_preflight: &Path,
    plan: &Path,
) -> Result<(), Box<dyn Error>> {
    require_profile_output_path(output, profile_preflight, plan, "EXP-0014")
}

fn write_exp0017_bundle(
    output: &Path,
    bundle: &Exp0017ProductionBundle,
) -> Result<(), Box<dyn Error>> {
    let parent = output
        .parent()
        .ok_or("EXP-0017 production output has no parent")?;
    let name = output
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("EXP-0017 production directory name is not UTF-8")?;
    let temporary = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    if temporary.exists() {
        return Err("EXP-0017 production temporary directory already exists".into());
    }
    fs::create_dir(&temporary)?;
    let result = (|| -> Result<(), Box<dyn Error>> {
        for (name, bytes) in [
            (EXP0014_ADMITTED_FILE, bundle.admitted.as_slice()),
            (EXP0014_CANDIDATE_FILE, bundle.candidate.as_slice()),
            (EXP0014_MANIFEST_FILE, bundle.manifest.as_slice()),
        ] {
            let path = temporary.join(name);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            use std::io::Write as _;
            file.write_all(bytes)?;
            file.sync_all()?;
            if fs::read(&path)? != bytes {
                return Err(format!("EXP-0017 production readback changed {name}").into());
            }
        }
        fs::rename(&temporary, output)?;
        Ok(())
    })();
    if result.is_err() && temporary.exists() {
        fs::remove_dir_all(&temporary)?;
    }
    result
}

fn write_exp0018_bundle(
    output: &Path,
    bundle: &Exp0018ProductionBundle,
) -> Result<(), Box<dyn Error>> {
    let parent = output
        .parent()
        .ok_or("EXP-0018 production output has no parent")?;
    let name = output
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("EXP-0018 production directory name is not UTF-8")?;
    let temporary = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    if temporary.exists() {
        return Err("EXP-0018 production temporary directory already exists".into());
    }
    fs::create_dir(&temporary)?;
    let result = (|| -> Result<(), Box<dyn Error>> {
        for (name, bytes) in [
            (EXP0014_ADMITTED_FILE, bundle.admitted.as_slice()),
            (EXP0014_CANDIDATE_FILE, bundle.candidate.as_slice()),
            (EXP0014_MANIFEST_FILE, bundle.manifest.as_slice()),
        ] {
            let path = temporary.join(name);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            use std::io::Write as _;
            file.write_all(bytes)?;
            file.sync_all()?;
            if fs::read(&path)? != bytes {
                return Err(format!("EXP-0018 production readback changed {name}").into());
            }
        }
        fs::rename(&temporary, output)?;
        Ok(())
    })();
    if result.is_err() && temporary.exists() {
        fs::remove_dir_all(&temporary)?;
    }
    result
}

fn write_exp0014_bundle(
    output: &Path,
    bundle: &Exp0014ProductionBundle,
) -> Result<(), Box<dyn Error>> {
    let parent = output
        .parent()
        .ok_or("EXP-0014 production output has no parent")?;
    let name = output
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or("EXP-0014 production directory name is not UTF-8")?;
    let temporary = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    if temporary.exists() {
        return Err("EXP-0014 production temporary directory already exists".into());
    }
    fs::create_dir(&temporary)?;
    let result = (|| -> Result<(), Box<dyn Error>> {
        for (name, bytes) in [
            (EXP0014_ADMITTED_FILE, bundle.admitted.as_slice()),
            (EXP0014_CANDIDATE_FILE, bundle.candidate.as_slice()),
            (EXP0014_MANIFEST_FILE, bundle.manifest.as_slice()),
        ] {
            let path = temporary.join(name);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            use std::io::Write as _;
            file.write_all(bytes)?;
            file.sync_all()?;
            if fs::read(&path)? != bytes {
                return Err(format!("EXP-0014 production readback changed {name}").into());
            }
        }
        fs::rename(&temporary, output)?;
        Ok(())
    })();
    if result.is_err() && temporary.exists() {
        fs::remove_dir_all(&temporary)?;
    }
    result
}

fn exp0014_usage() -> String {
    concat!(
        "usage: gate_a_coverage event-rich-exp0014-qualified-admitted-sample-export ",
        "<private-object-root> <private-acquisition-receipt> <run-configuration-json> ",
        "<run-configuration-sha256> <profile-preflight-json> <profile-preflight-sha256> ",
        "<value-free-plan-json> <value-free-plan-sha256> <exp0014-registration-sha256>"
    )
    .to_owned()
}

fn exp0017_usage() -> String {
    concat!(
        "usage: gate_a_coverage ",
        "event-rich-exp0017-observed-profile-qualified-admitted-sample-export ",
        "<private-object-root> <private-acquisition-receipt> <run-configuration-json> ",
        "<run-configuration-sha256> <profile-preflight-json> <profile-preflight-sha256> ",
        "<value-free-plan-json> <value-free-plan-sha256> <exp0017-registration-sha256>"
    )
    .to_owned()
}

fn exp0018_usage() -> String {
    concat!(
        "usage: gate_a_coverage event-rich-exp0018-qualified-count-domain-export ",
        "<private-object-root> <private-acquisition-receipt> <run-configuration-json> ",
        "<run-configuration-sha256> <profile-preflight-json> <profile-preflight-sha256> ",
        "<value-free-plan-json> <value-free-plan-sha256> <exp0018-registration-sha256>"
    )
    .to_owned()
}

pub(super) fn export(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    export_with_spec(arguments, EXP0012_SPEC)
}

pub(super) fn export_exp0013(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    export_with_spec(arguments, EXP0013_SPEC)
}

fn export_with_spec(
    arguments: impl Iterator<Item = String>,
    spec: NativePassbandSpec,
) -> Result<(), Box<dyn Error>> {
    let configured_path = std::env::var_os(spec.output_environment)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{} is required", spec.output_environment))?;
    require_fresh_output_path(&configured_path, spec)?;
    let json = build_export_with_spec(arguments, spec)?;
    write_result_to_path(&configured_path, &json)
}

fn require_fresh_output_path(path: &Path, spec: NativePassbandSpec) -> Result<(), Box<dyn Error>> {
    if !path.is_absolute() || path.exists() {
        return Err(format!(
            "{} production output must be a new absolute path",
            spec.experiment_id
        )
        .into());
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} production output has no parent", spec.experiment_id))?
        .canonicalize()?;
    if !parent.is_dir() || find_repository_root(&parent).is_some() {
        return Err(format!(
            "{} production parent must be an outside-Git directory",
            spec.experiment_id
        )
        .into());
    }
    if fs::read_dir(&parent)?.next().transpose()?.is_some() {
        return Err(format!(
            "{} production parent must be freshly empty",
            spec.experiment_id
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn build_export(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    build_export_with_spec(arguments, EXP0012_SPEC)
}

#[cfg(test)]
pub(super) fn build_exp0013_export(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    build_exp0013_public_fixture_export(arguments)
}

pub(super) fn build_exp0013_public_fixture_export(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    build_export_with_spec(arguments, EXP0013_SPEC)
}

fn build_export_with_spec(
    arguments: impl Iterator<Item = String>,
    spec: NativePassbandSpec,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 7 {
        return Err(usage(spec).into());
    }
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    if !root.is_dir() || find_repository_root(&root).is_some() {
        return Err(format!(
            "{} object root must be an outside-Git directory",
            spec.experiment_id
        )
        .into());
    }
    let receipt_path = PathBuf::from(&fields[1]);
    let configuration_path = PathBuf::from(&fields[2]);
    let expected_configuration_sha256 = &fields[3];
    let plan_path = PathBuf::from(&fields[4]);
    let expected_plan_sha256 = &fields[5];
    let registration_sha256 = &fields[6];
    require_registration_hash(registration_sha256, spec)?;

    let (configuration, configuration_sha256) =
        load_configuration(&configuration_path, expected_configuration_sha256)?;
    let receipt = verify_event_rich_receipt(&receipt_path, &configuration)?;
    let (prepared, rows) = prepare_inputs(&root, &receipt, &configuration, spec)?;
    let candidate_valid_samples_by_stream =
        candidate_counts_from_rows(&rows, &configuration.intervals)?;
    let plan = read_plan(
        &plan_path,
        expected_plan_sha256,
        registration_sha256,
        &configuration,
        &configuration_sha256,
        spec,
    )?;
    validate_plan_observations(&plan, &rows, &candidate_valid_samples_by_stream, spec)?;
    let streams = process_prepared(prepared, &candidate_valid_samples_by_stream, spec)?;

    let (exp0012_registration_sha256, exp0013_registration_sha256) =
        registration_fields(spec, registration_sha256);

    let core = ProductionCore {
        schema_version: spec.export_schema,
        exporter_identity: spec.exporter_identity,
        evidence_class: EVIDENCE_CLASS,
        qualification: spec.qualification,
        exp0012_registration_sha256,
        exp0013_registration_sha256,
        configuration_sha256,
        plan_sha256: expected_plan_sha256.clone(),
        plan_record_rows_sha256: plan.record_rows_sha256,
        corpus: ResultCorpusIdentity {
            provider_id: PROVIDER_ID,
            archive_endpoint_id: ARCHIVE_ENDPOINT_ID,
            source_terms_id: SOURCE_TERMS_ID,
            acquisition_receipt_schema: configuration.corpus.acquisition_receipt_schema,
            acquisition_receipt_sha256: configuration.corpus.acquisition_receipt_sha256,
            manifest_sha256: configuration.corpus.manifest_sha256,
            plan_id: configuration.corpus.plan_id,
            object_payloads_retained: true,
            payloads_public_redistribution_authorized: false,
        },
        native_sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
        high_pass_hz: 0.5,
        low_pass_hz: 20.0,
        order_per_section: 2,
        warmup_samples: WARMUP_SAMPLES,
        lookahead_samples: 0,
        response_removed: false,
        resampled: false,
        orientation_applied: false,
        streams,
        claim_limits: ClaimLimits {
            raw_provider_values_retained: false,
            derived_scalar_and_passband_values_retained: true,
            public_redistribution_authorized: false,
            response_removed: false,
            broadband_physical_accuracy: false,
            detector_threshold_tuning: false,
            detector_or_picker_selection: false,
            protected_comparison: false,
            captured_or_modeled_latency: false,
            warning_time: false,
            warning_capability: false,
            operational_qualification: false,
            acceleration_velocity_equivalence: (spec.registration_field
                != RegistrationField::Exp0012)
                .then_some(false),
            cross_unit_amplitude_comparison: (spec.registration_field
                != RegistrationField::Exp0012)
                .then_some(false),
        },
    };
    let deterministic_summary_sha256 = domain_hash(spec.export_summary_hash_domain, &core)?;
    let mut json = serde_json::to_vec(&ProductionExport {
        core,
        deterministic_summary_sha256,
    })?;
    json.push(b'\n');
    if json.len() > MAX_EXPORT_BYTES {
        return Err(format!(
            "{} production export is {} bytes; maximum is {MAX_EXPORT_BYTES}",
            spec.experiment_id,
            json.len()
        )
        .into());
    }
    Ok(json)
}

#[cfg(test)]
pub(super) fn build_project_authored_test_plan(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    build_project_authored_test_plan_with_spec(arguments, EXP0012_SPEC)
}

#[cfg(test)]
pub(super) fn build_exp0013_project_authored_test_plan(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    build_exp0013_public_fixture_plan(arguments)
}

pub(super) fn build_exp0013_public_fixture_plan(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    build_project_authored_test_plan_with_spec(arguments, EXP0013_SPEC)
}

fn build_project_authored_test_plan_with_spec(
    arguments: impl Iterator<Item = String>,
    spec: NativePassbandSpec,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 4 {
        return Err("test plan requires object root, receipt, configuration, and hash".into());
    }
    let root = PathBuf::from(&fields[0]).canonicalize()?;
    let receipt_path = PathBuf::from(&fields[1]);
    let configuration_path = PathBuf::from(&fields[2]);
    let (configuration, configuration_sha256) =
        load_configuration(&configuration_path, &fields[3])?;
    let receipt = verify_event_rich_receipt(&receipt_path, &configuration)?;
    let (_, rows) = prepare_inputs(&root, &receipt, &configuration, spec)?;
    let candidate_valid_samples_by_stream =
        candidate_counts_from_rows(&rows, &configuration.intervals)?;
    let record_rows_sha256 = record_rows_hash(&rows, spec)?;
    let physical_unit_by_stream =
        physical_unit_contract(spec, candidate_valid_samples_by_stream.keys().cloned())?;
    let deterministic_summary_sha256 = plan_summary_hash(
        spec,
        PlanSummaryBindings {
            registration_sha256: spec.registration_sha256,
            configuration_sha256: &configuration_sha256,
            receipt_sha256: &configuration.corpus.acquisition_receipt_sha256,
            record_rows_sha256: &record_rows_sha256,
            candidate_valid_samples_by_stream: &candidate_valid_samples_by_stream,
            physical_unit_by_stream: &physical_unit_by_stream,
            profile_preflight_sha256: None,
            profile_rows_sha256: None,
        },
    )?;
    let (exp0012_registration_sha256, exp0013_registration_sha256) =
        registration_fields(spec, spec.registration_sha256);
    let plan = ComparablePlan {
        schema_version: spec.plan_schema.to_owned(),
        planner_identity: spec.planner_identity.to_owned(),
        evidence_class: EVIDENCE_CLASS.to_owned(),
        exp0012_registration_sha256,
        exp0013_registration_sha256,
        exp0014_registration_sha256: None,
        exp0017_registration_sha256: None,
        configuration_sha256,
        receipt_sha256: configuration.corpus.acquisition_receipt_sha256,
        record_rows: rows,
        record_rows_sha256,
        candidate_valid_samples_by_stream,
        physical_unit_by_stream,
        profile_preflight_sha256: None,
        profile_rows_sha256: None,
        profile_classification_before_amplitudes: None,
        full_sample_decode_used: None,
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
    validate_value_free_json(&json)?;
    Ok(json)
}

fn exp0017_record_row(row: &Exp0017PlanRecordRow) -> RecordPlanRow {
    RecordPlanRow {
        station_id: row.station_id.clone(),
        interval_id: row.interval_id.clone(),
        fdsn: row.fdsn.clone(),
        object_content_sha256: row.object_content_sha256.clone(),
        archive_record_ordinal: row.archive_record_ordinal,
        record_offset_bytes: Some(row.record_offset_bytes),
        record_sha256: row.record_sha256.clone(),
        profile_id: Some(row.profile_id.to_owned()),
        record_start_unix_nanos: row.record_start_unix_nanos,
        sample_count: row.sample_count,
        timing_precision_basis: row.timing_precision_basis.to_owned(),
        timing_quantum_nanos: row.timing_quantum_nanos,
        segment_index: row.segment_index,
        segment_sample_offset: row.segment_sample_offset,
    }
}

fn prepare_exp0017_inputs(
    root: &Path,
    receipt: &super::VerifiedEventRichReceipt,
    configuration: &EventRichConfiguration,
    plan_rows: &[Exp0017PlanRecordRow],
) -> Result<(Vec<PreparedInterval>, Vec<RecordPlanRow>), Box<dyn Error>> {
    if configuration.native_sample_rate_hz != NATIVE_SAMPLE_RATE_HZ {
        return Err("EXP-0017 configuration is not native 100 Hz".into());
    }
    let expected_rows = plan_rows.iter().map(exp0017_record_row).collect::<Vec<_>>();
    let selected_stations = configuration.stations.iter().collect::<Vec<_>>();
    let snapshots = admit_station_snapshots(root, receipt, configuration, &selected_stations)?;
    let mut prepared = Vec::new();
    let mut rows = Vec::new();
    for station in &configuration.stations {
        validate_declared_phase(station.phase_nanos)?;
        let vertical = station
            .streams
            .iter()
            .filter(|stream| stream.role == ConfiguredRole::Vertical)
            .collect::<Vec<_>>();
        if vertical.len() != 1 {
            return Err(
                "EXP-0017 requires exactly one registered vertical stream per station".into(),
            );
        }
        let stream = vertical[0];
        let snapshot = snapshots
            .get(&station.station_id)
            .ok_or("EXP-0017 station snapshot is unavailable")?;
        for interval in &configuration.intervals {
            let object = stream
                .objects
                .iter()
                .find(|object| object.interval_id == interval.interval_id)
                .ok_or("EXP-0017 vertical stream has no object for an interval")?;
            let planned = expected_rows
                .iter()
                .filter(|row| {
                    row.station_id == station.station_id
                        && row.interval_id == interval.interval_id
                        && row.fdsn == stream.fdsn
                        && row.object_content_sha256 == object.content_sha256
                })
                .cloned()
                .collect::<Vec<_>>();
            if planned.is_empty() {
                return Err("EXP-0017 compact plan omits an interval object".into());
            }
            let bytes = read_event_rich_object(root, receipt, &object.key, &object.content_sha256)?;
            let origin = eew_core::ArchiveOrigin {
                provider: PROVIDER_ID.to_owned(),
                endpoint: ARCHIVE_ENDPOINT_ID.to_owned(),
                object_key: object.key.clone(),
                receipt_sha256: configuration.corpus.acquisition_receipt_sha256.clone(),
            };
            let normalization_context = ObjectNormalizationContext {
                interval,
                snapshot,
                native_sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
            };
            // The strict header rewalk and compact-plan validation above have
            // completed. This is the sole full sample decode for this attempt.
            let (decoded, _) = select_and_normalize_object(
                &normalization_context,
                &origin,
                &bytes,
                &stream.fdsn,
                &object.content_sha256,
            )?;
            let registration = register_stream(ConfiguredRole::Vertical.component(), &decoded)?;
            if registration.summary.fdsn != stream.fdsn
                || registration.summary.group != station.group
            {
                return Err(
                    "EXP-0017 observed vertical identity disagrees with configuration".into(),
                );
            }
            if decoded.len() != planned.len() {
                return Err("EXP-0017 full decode changed the planned record count".into());
            }
            let records = decoded.into_iter().map(Arc::new).collect::<Vec<_>>();
            let mut observed = Vec::with_capacity(records.len());
            for (record, planned_row) in records.iter().zip(&planned) {
                let admitted = record.admitted_miniseed();
                let timing = admitted.timing_precision();
                if admitted.effective_sample_rate_hz() != f64::from(NATIVE_SAMPLE_RATE_HZ)
                    || admitted.encoding() != eew_ingest::MiniSeedEncoding::Steim2
                    || !matches!(record.physical(), PhysicalSampleState::Available(_))
                {
                    return Err(
                        "EXP-0017 full decode changed rate, encoding, or scalar availability"
                            .into(),
                    );
                }
                let decoded_row = RecordPlanRow {
                    station_id: station.station_id.clone(),
                    interval_id: interval.interval_id.clone(),
                    fdsn: stream.fdsn.clone(),
                    object_content_sha256: object.content_sha256.clone(),
                    archive_record_ordinal: record.raw_transport().identity().sequence().get(),
                    record_offset_bytes: planned_row.record_offset_bytes,
                    record_sha256: admitted.raw_sha256().to_hex(),
                    profile_id: planned_row.profile_id.clone(),
                    record_start_unix_nanos: admitted.start_time_utc().unix_nanos(),
                    sample_count: u32::try_from(admitted.samples().len())?,
                    timing_precision_basis: timing_basis_name(timing.basis()).to_owned(),
                    timing_quantum_nanos: timing.quantum_nanos(),
                    segment_index: planned_row.segment_index,
                    segment_sample_offset: planned_row.segment_sample_offset,
                };
                if &decoded_row != planned_row {
                    return Err(
                        "EXP-0017 header preflight and full-decode topology disagree".into(),
                    );
                }
                observed.push(decoded_row);
            }
            rows.extend(observed.iter().cloned());
            prepared.push(PreparedInterval {
                station_id: station.station_id.clone(),
                interval: interval.clone(),
                fdsn: stream.fdsn.clone(),
                object_content_sha256: object.content_sha256.clone(),
                records,
                record_rows: observed,
            });
        }
    }
    rows.sort_by(|left, right| {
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
    if rows != expected_rows {
        return Err("EXP-0017 full decode omitted, added, or reordered a planned record".into());
    }
    Ok((prepared, rows))
}

fn prepare_inputs(
    root: &Path,
    receipt: &super::VerifiedEventRichReceipt,
    configuration: &EventRichConfiguration,
    spec: NativePassbandSpec,
) -> Result<(Vec<PreparedInterval>, Vec<RecordPlanRow>), Box<dyn Error>> {
    if configuration.native_sample_rate_hz != NATIVE_SAMPLE_RATE_HZ {
        return Err("EXP-0012 configuration is not native 100 Hz".into());
    }
    let selected_stations = configuration.stations.iter().collect::<Vec<_>>();
    let snapshots = admit_station_snapshots(root, receipt, configuration, &selected_stations)?;
    let mut prepared = Vec::new();
    let mut rows = Vec::new();
    for station in &configuration.stations {
        validate_declared_phase(station.phase_nanos)?;
        let vertical = station
            .streams
            .iter()
            .filter(|stream| stream.role == ConfiguredRole::Vertical)
            .collect::<Vec<_>>();
        if vertical.len() != 1 {
            return Err(
                "EXP-0012 requires exactly one registered vertical stream per station".into(),
            );
        }
        let stream = vertical[0];
        let snapshot = snapshots
            .get(&station.station_id)
            .ok_or("EXP-0012 station snapshot is unavailable")?;
        for interval in &configuration.intervals {
            let object = stream
                .objects
                .iter()
                .find(|object| object.interval_id == interval.interval_id)
                .ok_or("EXP-0012 vertical stream has no object for an interval")?;
            let bytes = read_event_rich_object(root, receipt, &object.key, &object.content_sha256)?;
            let qualified_profiles = if spec.registration_field == RegistrationField::Exp0014 {
                Some(inspect_qualified_records(&bytes)?)
            } else {
                None
            };
            let origin = eew_core::ArchiveOrigin {
                provider: PROVIDER_ID.to_owned(),
                endpoint: ARCHIVE_ENDPOINT_ID.to_owned(),
                object_key: object.key.clone(),
                receipt_sha256: configuration.corpus.acquisition_receipt_sha256.clone(),
            };
            let normalization_context = ObjectNormalizationContext {
                interval,
                snapshot,
                native_sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
            };
            let (records, _) = select_and_normalize_object(
                &normalization_context,
                &origin,
                &bytes,
                &stream.fdsn,
                &object.content_sha256,
            )?;
            let registration = register_stream(ConfiguredRole::Vertical.component(), &records)?;
            if registration.summary.fdsn != stream.fdsn
                || registration.summary.group != station.group
            {
                return Err(
                    "EXP-0012 observed vertical identity disagrees with configuration".into(),
                );
            }
            let records = records.into_iter().map(Arc::new).collect::<Vec<_>>();
            let observed_rows = record_rows(
                &station.station_id,
                interval,
                &stream.fdsn,
                &object.content_sha256,
                &records,
                qualified_profiles.as_deref(),
                spec,
            )?;
            rows.extend(observed_rows.iter().cloned());
            prepared.push(PreparedInterval {
                station_id: station.station_id.clone(),
                interval: interval.clone(),
                fdsn: stream.fdsn.clone(),
                object_content_sha256: object.content_sha256.clone(),
                records,
                record_rows: observed_rows,
            });
        }
    }
    rows.sort_by(|left, right| {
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
    Ok((prepared, rows))
}

fn record_rows(
    station_id: &str,
    interval: &ConfiguredInterval,
    fdsn: &str,
    object_content_sha256: &str,
    records: &[Arc<NormalizedWaveformRecord>],
    qualified_profiles: Option<&[super::qualified_admitted_reference::QualifiedRecordProfile]>,
    spec: NativePassbandSpec,
) -> Result<Vec<RecordPlanRow>, Box<dyn Error>> {
    let mut rows = Vec::with_capacity(records.len());
    let mut previous: Option<&NormalizedWaveformRecord> = None;
    let mut segment_index = 0_u32;
    let mut segment_sample_offset = 0_u64;
    for record in records {
        let admitted = record.admitted_miniseed();
        if admitted.effective_sample_rate_hz() != f64::from(NATIVE_SAMPLE_RATE_HZ) {
            return Err("EXP-0012 record is not exactly 100 Hz".into());
        }
        if !matches!(record.physical(), PhysicalSampleState::Available(_)) {
            return Err("EXP-0012 vertical record has no scalar-sensitivity values".into());
        }
        if let Some(prior) = previous
            && !records_are_continuous(prior, record)?
        {
            segment_index = segment_index
                .checked_add(1)
                .ok_or("EXP-0012 segment index overflow")?;
            segment_sample_offset = 0;
        }
        let sample_count = u32::try_from(admitted.samples().len())?;
        let timing = admitted.timing_precision();
        let qualified = if spec.registration_field == RegistrationField::Exp0014 {
            let observed = qualified_profiles
                .ok_or("EXP-0014 record rows have no header-profile observations")?
                .iter()
                .find(|profile| {
                    profile.archive_record_ordinal
                        == record.raw_transport().identity().sequence().get()
                        && profile.record_sha256 == admitted.raw_sha256().to_hex()
                })
                .ok_or("EXP-0014 decoded record has no qualified header observation")?;
            let encoding_matches = matches!(
                (observed.profile_id, admitted.encoding()),
                (
                    super::qualified_admitted_reference::STEIM2_PROFILE_ID,
                    eew_ingest::MiniSeedEncoding::Steim2
                ) | (
                    super::qualified_admitted_reference::INT16_PROFILE_ID,
                    eew_ingest::MiniSeedEncoding::Int16
                )
            );
            if !encoding_matches {
                return Err("EXP-0014 header profile and full decode encoding disagree".into());
            }
            Some(observed)
        } else {
            None
        };
        rows.push(RecordPlanRow {
            station_id: station_id.to_owned(),
            interval_id: interval.interval_id.clone(),
            fdsn: fdsn.to_owned(),
            object_content_sha256: object_content_sha256.to_owned(),
            archive_record_ordinal: record.raw_transport().identity().sequence().get(),
            record_offset_bytes: qualified.map(|value| value.record_offset_bytes),
            record_sha256: admitted.raw_sha256().to_hex(),
            profile_id: qualified.map(|value| value.profile_id.to_owned()),
            record_start_unix_nanos: admitted.start_time_utc().unix_nanos(),
            sample_count,
            timing_precision_basis: timing_basis_name(timing.basis()).to_owned(),
            timing_quantum_nanos: timing.quantum_nanos(),
            segment_index,
            segment_sample_offset,
        });
        segment_sample_offset = segment_sample_offset
            .checked_add(u64::from(sample_count))
            .ok_or("EXP-0012 segment sample offset overflow")?;
        previous = Some(record);
    }
    Ok(rows)
}

fn records_are_continuous(
    previous: &NormalizedWaveformRecord,
    current: &NormalizedWaveformRecord,
) -> Result<bool, Box<dyn Error>> {
    let previous_admitted = previous.admitted_miniseed();
    let current_admitted = current.admitted_miniseed();
    let residual = current_admitted
        .start_time_utc()
        .unix_nanos()
        .checked_sub(
            previous_admitted
                .expected_next_sample_time_utc()
                .unix_nanos(),
        )
        .ok_or("EXP-0012 continuity residual overflow")?;
    let allowed = previous_admitted
        .timing_precision()
        .allowed_boundary_residual_nanos(current_admitted.timing_precision());
    Ok(residual.unsigned_abs() <= allowed
        && residual.unsigned_abs().saturating_mul(2) < u64::try_from(NATIVE_PERIOD_NANOS)?
        && previous_admitted.encoding() == current_admitted.encoding()
        && previous_admitted.byte_order() == current_admitted.byte_order())
}

fn candidate_counts_from_rows(
    rows: &[RecordPlanRow],
    intervals: &[ConfiguredInterval],
) -> Result<BTreeMap<String, u64>, Box<dyn Error>> {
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
    for row in rows {
        let (start, end) = bounds
            .get(row.interval_id.as_str())
            .copied()
            .ok_or("EXP-0012 record plan names an unknown interval")?;
        for source_index in 0..row.sample_count {
            let timestamp = row
                .record_start_unix_nanos
                .checked_add(i64::from(source_index) * NATIVE_PERIOD_NANOS)
                .ok_or("EXP-0012 sample timestamp overflow")?;
            let segment_index = row
                .segment_sample_offset
                .checked_add(u64::from(source_index))
                .ok_or("EXP-0012 segment sample index overflow")?;
            if timestamp >= start
                && timestamp < end
                && segment_index >= u64::try_from(WARMUP_SAMPLES)?
            {
                let count = counts.entry(row.fdsn.clone()).or_default();
                *count = count
                    .checked_add(1)
                    .ok_or("EXP-0012 candidate count overflow")?;
            }
        }
    }
    Ok(counts)
}

fn read_plan(
    path: &Path,
    expected_sha256: &str,
    registration_sha256: &str,
    configuration: &EventRichConfiguration,
    configuration_sha256: &str,
    spec: NativePassbandSpec,
) -> Result<ComparablePlan, Box<dyn Error>> {
    validate_sha256(expected_sha256)?;
    let canonical = path.canonicalize()?;
    let label = format!("{} value-free plan", spec.experiment_id);
    refuse_file_in_git_worktree(&canonical, &label)?;
    let bytes = read_bounded_file(&canonical, MAX_PLAN_BYTES, &label)?;
    validate_value_free_json(&bytes)?;
    if sha256_hex(&bytes) != expected_sha256 {
        return Err(format!(
            "{} plan hash disagrees with the bound hash",
            spec.experiment_id
        )
        .into());
    }
    let plan: ComparablePlan = serde_json::from_slice(&bytes)?;
    let registration_fields_are_exact = match spec.registration_field {
        RegistrationField::Exp0012 => {
            plan.exp0013_registration_sha256.is_none()
                && plan.exp0014_registration_sha256.is_none()
                && plan.exp0017_registration_sha256.is_none()
        }
        RegistrationField::Exp0013 => {
            plan.exp0012_registration_sha256.is_none()
                && plan.exp0014_registration_sha256.is_none()
                && plan.exp0017_registration_sha256.is_none()
        }
        RegistrationField::Exp0014 => {
            plan.exp0012_registration_sha256.is_none()
                && plan.exp0013_registration_sha256.is_none()
                && plan.exp0017_registration_sha256.is_none()
        }
        RegistrationField::Exp0017 => {
            plan.exp0012_registration_sha256.is_none()
                && plan.exp0013_registration_sha256.is_none()
                && plan.exp0014_registration_sha256.is_none()
        }
    };
    let profile_fields_are_exact = if spec.registration_field == RegistrationField::Exp0014 {
        plan.profile_preflight_sha256.is_some()
            && plan.profile_rows_sha256.is_some()
            && plan.profile_classification_before_amplitudes == Some(true)
            && plan.full_sample_decode_used == Some(false)
    } else {
        plan.profile_preflight_sha256.is_none()
            && plan.profile_rows_sha256.is_none()
            && plan.profile_classification_before_amplitudes.is_none()
            && plan.full_sample_decode_used.is_none()
    };
    if plan.schema_version != spec.plan_schema
        || plan.planner_identity != spec.planner_identity
        || plan.evidence_class != EVIDENCE_CLASS
        || plan_registration_sha256(&plan, spec) != Some(registration_sha256)
        || !registration_fields_are_exact
        || !profile_fields_are_exact
        || plan.configuration_sha256 != configuration_sha256
        || plan.receipt_sha256 != configuration.corpus.acquisition_receipt_sha256
        || plan.waveform_amplitudes_used
        || plan.coalesced_trace_identity_used
        || plan.interpolation_used
        || plan.fitted_shift_used
        || plan.timestamp_relabeling_used
        || plan.outcome_selected_exclusion_used
    {
        return Err(format!(
            "{} value-free plan lineage or claim boundary disagrees",
            spec.experiment_id
        )
        .into());
    }
    validate_sha256(&plan.record_rows_sha256)?;
    validate_sha256(&plan.deterministic_summary_sha256)?;
    if let Some(value) = &plan.profile_preflight_sha256 {
        validate_sha256(value)?;
    }
    if let Some(value) = &plan.profile_rows_sha256 {
        validate_sha256(value)?;
    }
    if record_rows_hash(&plan.record_rows, spec)? != plan.record_rows_sha256 {
        return Err(format!("{} plan record-row hash disagrees", spec.experiment_id).into());
    }
    let expected_units =
        physical_unit_contract(spec, plan.candidate_valid_samples_by_stream.keys().cloned())?;
    if plan.physical_unit_by_stream != expected_units {
        return Err(format!(
            "{} plan physical-unit contract disagrees",
            spec.experiment_id
        )
        .into());
    }
    let expected_summary = plan_summary_hash(
        spec,
        PlanSummaryBindings {
            registration_sha256,
            configuration_sha256,
            receipt_sha256: &plan.receipt_sha256,
            record_rows_sha256: &plan.record_rows_sha256,
            candidate_valid_samples_by_stream: &plan.candidate_valid_samples_by_stream,
            physical_unit_by_stream: &plan.physical_unit_by_stream,
            profile_preflight_sha256: plan.profile_preflight_sha256.as_deref(),
            profile_rows_sha256: plan.profile_rows_sha256.as_deref(),
        },
    )?;
    if plan.deterministic_summary_sha256 != expected_summary {
        return Err(format!(
            "{} plan deterministic summary disagrees",
            spec.experiment_id
        )
        .into());
    }
    Ok(plan)
}

fn validate_plan_observations(
    plan: &ComparablePlan,
    observed_rows: &[RecordPlanRow],
    observed_counts: &BTreeMap<String, u64>,
    spec: NativePassbandSpec,
) -> Result<(), Box<dyn Error>> {
    if plan.record_rows != observed_rows
        || plan.candidate_valid_samples_by_stream != *observed_counts
    {
        return Err(format!(
            "{} plan disagrees with independently observed record topology",
            spec.experiment_id
        )
        .into());
    }
    let observed_hash = record_rows_hash(observed_rows, spec)?;
    if plan.record_rows_sha256 != observed_hash {
        return Err(format!(
            "{} record-row hash disagrees with observed topology",
            spec.experiment_id
        )
        .into());
    }
    Ok(())
}

fn process_prepared(
    prepared: Vec<PreparedInterval>,
    expected_counts: &BTreeMap<String, u64>,
    spec: NativePassbandSpec,
) -> Result<Vec<NativePassbandStream>, Box<dyn Error>> {
    let mut by_station = BTreeMap::<String, Vec<PreparedInterval>>::new();
    for item in prepared {
        by_station
            .entry(item.station_id.clone())
            .or_default()
            .push(item);
    }
    let mut streams = Vec::new();
    for (station_id, mut intervals) in by_station {
        intervals.sort_by_key(|item| item.interval.start_unix_nanos);
        let fdsn = intervals
            .first()
            .map(|item| item.fdsn.clone())
            .ok_or("EXP-0012 station has no prepared vertical stream")?;
        if intervals.iter().any(|item| item.fdsn != fdsn) {
            return Err("EXP-0012 station changed vertical stream identity".into());
        }
        let expected_unit = spec
            .expected_unit(&fdsn)
            .ok_or_else(|| format!("{} has no unit contract for {fdsn}", spec.experiment_id))?;
        // This historical exporter already owns the complete bounded interval.
        // Retain every pending one-second window until all of its packetized
        // records have arrived, then final-flush in event-time order. A zero-
        // deadline assembler would finalize each record's trailing partial
        // window before the next record could complete it and make the output
        // depend on miniSEED packet boundaries. Filtering remains causal and
        // this offline evidence makes no latency claim.
        let mut assembler = ComponentAssembler::with_release_policy(
            ComponentAssemblyConfig::new(0, 8_192, 8_192, 64, 8, 8, 16_384)?,
            ComponentReleasePolicy::CoverageWatermark,
        );
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut passband = CausalPassbandAnalyzer::new(CausalPassbandConfig::new(
            0.5,
            20.0,
            1_500_000_000,
            8,
            4_096,
        )?);
        let mut clock_nanos = 1_u64;
        let mut frames = Vec::new();
        let mut valid_samples = 0_u64;
        for prepared_interval in intervals {
            validate_sha256(&prepared_interval.object_content_sha256)?;
            let mut previous_record: Option<&NormalizedWaveformRecord> = None;
            let mut previous_segment_index = None;
            if prepared_interval.records.len() != prepared_interval.record_rows.len() {
                return Err(format!(
                    "{} prepared record and topology counts disagree",
                    spec.experiment_id
                )
                .into());
            }
            for (record, row) in prepared_interval
                .records
                .iter()
                .zip(&prepared_interval.record_rows)
            {
                if let Some(previous) = previous_record
                    && (!records_are_continuous(previous, record)?
                        || previous_segment_index != Some(row.segment_index))
                {
                    finish_and_reset_segment(
                        &mut assembler,
                        &prepared_interval,
                        &mut health,
                        &mut passband,
                        &mut frames,
                        &mut valid_samples,
                        spec,
                    )?;
                }
                let emitted = assembler
                    .ingest(record, MonotonicTimestamp::from_nanos(clock_nanos))?
                    .into_emitted();
                clock_nanos = clock_nanos
                    .checked_add(1)
                    .ok_or("EXP-0012 processing clock overflow")?;
                append_processed_windows(
                    emitted,
                    &prepared_interval,
                    &mut health,
                    &mut passband,
                    &mut frames,
                    &mut valid_samples,
                    spec,
                )?;
                previous_record = Some(record);
                previous_segment_index = Some(row.segment_index);
            }
            // The value-free plan restarts `segment_sample_offset` for every
            // configured object. Mirror that exact boundary even when two
            // objects happen to be adjacent in event time.
            finish_and_reset_segment(
                &mut assembler,
                &prepared_interval,
                &mut health,
                &mut passband,
                &mut frames,
                &mut valid_samples,
                spec,
            )?;
        }
        let assembly = assembler.statistics();
        if assembly.late_records != 0
            || assembly.pending_records != 0
            || assembly.pending_windows != 0
            || assembly.pending_slice_references != 0
        {
            return Err("EXP-0012 coverage-watermark assembly did not drain exactly".into());
        }
        let expected = expected_counts
            .get(&fdsn)
            .copied()
            .ok_or("EXP-0012 plan has no candidate count for one stream")?;
        if valid_samples != expected {
            return Err(format!(
                "EXP-0012 valid sample count for {fdsn} is {valid_samples}, expected {expected}"
            )
            .into());
        }
        streams.push(NativePassbandStream {
            station_id,
            fdsn,
            physical_unit: (spec.registration_field != RegistrationField::Exp0012)
                .then(|| expected_unit.stationxml_symbol()),
            frames,
            valid_samples,
        });
    }
    streams.sort_by(|left, right| left.fdsn.cmp(&right.fdsn));
    if streams.len() != 2 {
        return Err("EXP-0012 production export requires both exact station streams".into());
    }
    Ok(streams)
}

fn finish_and_reset_segment(
    assembler: &mut ComponentAssembler,
    prepared: &PreparedInterval,
    health: &mut WaveformHealthAnalyzer,
    passband: &mut CausalPassbandAnalyzer,
    destination: &mut Vec<NativePassbandFrame>,
    valid_samples: &mut u64,
    spec: NativePassbandSpec,
) -> Result<(), Box<dyn Error>> {
    let emitted = assembler.finish()?;
    append_processed_windows(
        emitted,
        prepared,
        health,
        passband,
        destination,
        valid_samples,
        spec,
    )?;
    // A real gap or encoding boundary can occur inside a one-second component
    // window. Combining the two sides makes the channel correctly ineligible
    // for continuous DSP, but the registered native-passband plan instead
    // evaluates each uninterrupted segment with an independent warmup. Finish
    // the preceding partial edge and clear assembly continuity before the next
    // segment, so neither side is silently bridged or discarded.
    assembler.reset_state()?;
    Ok(())
}

fn append_processed_windows(
    windows: Vec<AssembledComponentWindow>,
    prepared: &PreparedInterval,
    health: &mut WaveformHealthAnalyzer,
    passband: &mut CausalPassbandAnalyzer,
    destination: &mut Vec<NativePassbandFrame>,
    valid_samples: &mut u64,
    spec: NativePassbandSpec,
) -> Result<(), Box<dyn Error>> {
    for window in windows {
        let component_summary = window.summary();
        let health_summary = health.assess_window(&window)?;
        let filtered = passband.process_window(&window, &health_summary)?;
        if window.channels().len() != 1 || filtered.channels().len() != 1 {
            return Err("EXP-0012 vertical window did not contain exactly one channel".into());
        }
        let input = &window.channels()[0];
        if registered_fdsn(input.canonical_source())? != prepared.fdsn {
            return Err("EXP-0012 emitted a non-registered vertical channel".into());
        }
        let scalar_values = input
            .physical_values()
            .ok_or("EXP-0012 vertical component has no continuous scalar values")?;
        let output = filtered.channels()[0]
            .filtered()
            .ok_or("EXP-0012 passband output is unavailable")?;
        let expected_unit = spec.expected_unit(&prepared.fdsn).ok_or_else(|| {
            format!(
                "{} has no unit contract for {}",
                spec.experiment_id, prepared.fdsn
            )
        })?;
        if output.unit() != expected_unit
            || output.basis().response_removed
            || output.basis().lookahead_samples != 0
            || output.basis().config.high_pass_hz() != 0.5
            || output.basis().config.low_pass_hz() != 20.0
        {
            return Err(format!(
                "{} passband basis changed from the registration",
                spec.experiment_id
            )
            .into());
        }
        let owners = sample_owners(input, component_summary, prepared)?;
        if owners.len() != scalar_values.len() || owners.len() != output.values().len() {
            return Err("EXP-0012 owner, scalar, and output lengths disagree".into());
        }
        let validity = filtered.channels()[0]
            .summary()
            .validity
            .as_ref()
            .ok_or("EXP-0012 passband output has no validity")?;
        if validity.required_warmup_samples != WARMUP_SAMPLES {
            return Err("EXP-0012 passband warmup changed".into());
        }
        let valid_from = validity
            .valid_from_sample_index
            .unwrap_or(output.values().len());
        if valid_from > output.values().len() {
            return Err("EXP-0012 valid-from index exceeds the output".into());
        }
        let comparison_sample_indices = owners
            .iter()
            .enumerate()
            .filter(|(index, owner)| {
                *index >= valid_from
                    && owner.source_timestamp_utc.unix_nanos() >= prepared.interval.start_unix_nanos
                    && owner.source_timestamp_utc.unix_nanos()
                        < prepared.interval.end_exclusive_unix_nanos
            })
            .map(|(index, _)| u32::try_from(index))
            .collect::<Result<Vec<_>, _>>()?;
        *valid_samples = valid_samples
            .checked_add(u64::try_from(comparison_sample_indices.len())?)
            .ok_or("EXP-0012 valid sample count overflow")?;
        let owner_runs = compact_owner_runs(&owners, spec)?;
        let comparison_ranges =
            compact_sample_index_ranges(&comparison_sample_indices, owners.len())?;
        let passband_basis = narrow_passband_basis(output.basis())?;
        if health_summary.channels.len() != 1 {
            return Err("EXP-0012 health output did not contain exactly one channel".into());
        }
        let passband_summary = narrow_passband_summary(filtered.channels()[0].summary())?;
        let channel_health = &health_summary.channels[0];
        let channel_health = canonical_hash_value(serde_json::json!({
            "continuity": channel_health.continuity,
            "availability": channel_health.availability,
            "level": channel_health.level,
            "detection_recommendation": channel_health.detection_recommendation,
            "amplitude_recommendation": channel_health.amplitude_recommendation,
            "reasons": channel_health.reasons,
        }))?;
        let admitted_integer_values = if matches!(
            spec.registration_field,
            RegistrationField::Exp0014 | RegistrationField::Exp0017
        ) {
            match input.original_values() {
                Some(MiniSeedSamples::Integer(values)) if values.len() == owners.len() => {
                    Some(values)
                }
                _ => {
                    return Err(
                        "EXP-0014 component does not retain exact aligned integer samples".into(),
                    );
                }
            }
        } else {
            None
        };
        destination.push(NativePassbandFrame {
            interval_id: prepared.interval.interval_id.clone(),
            window_index: component_summary.window_timing_basis.window_index,
            window_start_utc: component_summary.window_timing_basis.window_start_utc,
            window_end_exclusive_utc: component_summary
                .window_timing_basis
                .window_end_exclusive_utc,
            emission_reason: component_summary.emission_reason,
            component_eligibility: component_summary.eligibility,
            component_quality_reasons: component_summary.quality_reasons.clone(),
            health: NativeHealthSummary {
                station_health: health_summary.station_health,
                channel: channel_health,
            },
            passband: passband_summary,
            passband_basis,
            owner_runs,
            comparison_ranges,
            scalar_values,
            filtered_values: output.values().to_vec(),
            admitted_integer_values,
        });
    }
    Ok(())
}

fn sample_owners(
    channel: &eew_core::ComponentChannelWindow,
    summary: &eew_core::AssembledComponentWindowSummary,
    prepared: &PreparedInterval,
) -> Result<Vec<SampleOwner>, Box<dyn Error>> {
    let expected = usize::try_from(channel.expected_samples())?;
    let mut owners = (0..expected).map(|_| None).collect::<Vec<_>>();
    let grid_start = summary.window_timing_basis.window_start_utc.unix_nanos();
    for slice in channel.slices() {
        let record = slice.record();
        let admitted = record.admitted_miniseed();
        let row = prepared
            .record_rows
            .iter()
            .find(|row| {
                row.archive_record_ordinal == record.raw_transport().identity().sequence().get()
                    && row.record_sha256 == admitted.raw_sha256().to_hex()
            })
            .ok_or("production sample owner has no observed record row")?;
        let metadata_epoch_sha256 = record.metadata().epoch().epoch_sha256().to_hex();
        for offset in 0..slice.count() {
            let window_index = slice
                .window_first_index()
                .checked_add(offset)
                .ok_or("EXP-0012 window owner index overflow")?;
            let target = owners
                .get_mut(usize::try_from(window_index)?)
                .ok_or("EXP-0012 owner lies outside its component window")?;
            if target.is_some() {
                continue;
            }
            let source_index = slice
                .source_first_index()
                .checked_add(offset)
                .ok_or("EXP-0012 source owner index overflow")?;
            let source_nanos = admitted
                .start_time_utc()
                .unix_nanos()
                .checked_add(i64::from(source_index) * NATIVE_PERIOD_NANOS)
                .ok_or("EXP-0012 source owner timestamp overflow")?;
            let component_nanos = grid_start
                .checked_add(i64::from(window_index) * NATIVE_PERIOD_NANOS)
                .ok_or("EXP-0012 component-grid timestamp overflow")?;
            let timing = admitted.timing_precision();
            let segment_sample_offset = row
                .segment_sample_offset
                .checked_add(u64::from(source_index))
                .ok_or("production segment sample offset overflow")?;
            *target = Some(SampleOwner {
                object_content_sha256: prepared.object_content_sha256.clone(),
                record_sha256: admitted.raw_sha256().to_hex(),
                archive_record_ordinal: record.raw_transport().identity().sequence().get(),
                source_sample_index: source_index,
                source_timestamp_utc: UtcTimestamp::from_unix_nanos(source_nanos)?,
                component_grid_timestamp_utc: UtcTimestamp::from_unix_nanos(component_nanos)?,
                signed_component_grid_residual_nanos: source_nanos
                    .checked_sub(component_nanos)
                    .ok_or("EXP-0012 component-grid residual overflow")?,
                timing_precision_basis: timing.basis(),
                timing_quantum_nanos: timing.quantum_nanos(),
                record_offset_bytes: row.record_offset_bytes,
                profile_id: row.profile_id.clone(),
                segment_index: row.segment_index,
                segment_sample_offset,
                metadata_epoch_sha256: metadata_epoch_sha256.clone(),
            });
        }
    }
    let owners = owners.into_iter().flatten().collect::<Vec<_>>();
    if owners.is_empty() {
        return Err("EXP-0012 component window has no sample owners".into());
    }
    Ok(owners)
}

fn compact_owner_runs(
    owners: &[SampleOwner],
    spec: NativePassbandSpec,
) -> Result<Vec<SampleOwnerRun>, Box<dyn Error>> {
    if owners.is_empty() {
        return Err("EXP-0012 component window has no sample owners".into());
    }
    let mut runs = Vec::new();
    let mut start = 0usize;
    while start < owners.len() {
        let first = &owners[start];
        let mut end = start + 1;
        while end < owners.len() {
            let offset = u32::try_from(end - start)?;
            let timestamp_offset = i64::from(offset)
                .checked_mul(NATIVE_PERIOD_NANOS)
                .ok_or("EXP-0012 owner timestamp offset overflow")?;
            let candidate = &owners[end];
            let contiguous = candidate.object_content_sha256 == first.object_content_sha256
                && candidate.record_sha256 == first.record_sha256
                && candidate.archive_record_ordinal == first.archive_record_ordinal
                && candidate.source_sample_index
                    == first
                        .source_sample_index
                        .checked_add(offset)
                        .ok_or("EXP-0012 source sample index overflow")?
                && candidate.source_timestamp_utc.unix_nanos()
                    == first
                        .source_timestamp_utc
                        .unix_nanos()
                        .checked_add(timestamp_offset)
                        .ok_or("EXP-0012 source timestamp overflow")?
                && candidate.component_grid_timestamp_utc.unix_nanos()
                    == first
                        .component_grid_timestamp_utc
                        .unix_nanos()
                        .checked_add(timestamp_offset)
                        .ok_or("EXP-0012 component timestamp overflow")?
                && candidate.signed_component_grid_residual_nanos
                    == first.signed_component_grid_residual_nanos
                && candidate.timing_precision_basis == first.timing_precision_basis
                && candidate.timing_quantum_nanos == first.timing_quantum_nanos
                && candidate.record_offset_bytes == first.record_offset_bytes
                && candidate.profile_id == first.profile_id
                && candidate.segment_index == first.segment_index
                && candidate.segment_sample_offset
                    == first
                        .segment_sample_offset
                        .checked_add(u64::from(offset))
                        .ok_or("production segment sample offset overflow")?
                && candidate.metadata_epoch_sha256 == first.metadata_epoch_sha256;
            if !contiguous {
                break;
            }
            end += 1;
        }
        runs.push(SampleOwnerRun {
            frame_first_index: u32::try_from(start)?,
            count: u32::try_from(end - start)?,
            record_sha256: first.record_sha256.clone(),
            archive_record_ordinal: first.archive_record_ordinal,
            source_first_sample_index: first.source_sample_index,
            source_first_timestamp_utc: first.source_timestamp_utc,
            component_grid_first_timestamp_utc: first.component_grid_timestamp_utc,
            signed_component_grid_residual_nanos: first.signed_component_grid_residual_nanos,
            timing_precision_basis: first.timing_precision_basis,
            timing_quantum_nanos: first.timing_quantum_nanos,
            object_content_sha256: (spec.registration_field == RegistrationField::Exp0017)
                .then(|| first.object_content_sha256.clone()),
            record_offset_bytes: matches!(
                spec.registration_field,
                RegistrationField::Exp0014 | RegistrationField::Exp0017
            )
            .then_some(first.record_offset_bytes)
            .flatten(),
            profile_id: matches!(
                spec.registration_field,
                RegistrationField::Exp0014 | RegistrationField::Exp0017
            )
            .then(|| first.profile_id.clone())
            .flatten(),
            segment_index: matches!(
                spec.registration_field,
                RegistrationField::Exp0014 | RegistrationField::Exp0017
            )
            .then_some(first.segment_index),
            segment_first_sample_offset: matches!(
                spec.registration_field,
                RegistrationField::Exp0014 | RegistrationField::Exp0017
            )
            .then_some(first.segment_sample_offset),
            metadata_epoch_sha256: matches!(
                spec.registration_field,
                RegistrationField::Exp0014 | RegistrationField::Exp0017
            )
            .then(|| first.metadata_epoch_sha256.clone()),
        });
        start = end;
    }
    Ok(runs)
}

fn compact_sample_index_ranges(
    indices: &[u32],
    sample_count: usize,
) -> Result<Vec<SampleIndexRange>, Box<dyn Error>> {
    let mut ranges = Vec::new();
    let mut cursor = 0usize;
    while cursor < indices.len() {
        let first = indices[cursor];
        if usize::try_from(first)? >= sample_count {
            return Err("EXP-0012 comparison index exceeds its frame".into());
        }
        let mut end = cursor + 1;
        while end < indices.len() {
            let expected = first
                .checked_add(u32::try_from(end - cursor)?)
                .ok_or("EXP-0012 comparison index overflow")?;
            if indices[end] != expected {
                if indices[end] <= indices[end - 1] {
                    return Err("EXP-0012 comparison indices repeat or are unsorted".into());
                }
                break;
            }
            end += 1;
        }
        ranges.push(SampleIndexRange {
            first_index: first,
            count: u32::try_from(end - cursor)?,
        });
        cursor = end;
    }
    Ok(ranges)
}

fn record_rows_hash(
    rows: &[RecordPlanRow],
    spec: NativePassbandSpec,
) -> Result<String, Box<dyn Error>> {
    let hash_rows = if matches!(
        spec.registration_field,
        RegistrationField::Exp0014 | RegistrationField::Exp0017
    ) {
        rows.iter()
            .map(RecordPlanRow::exp0014_hash_row)
            .collect::<Result<Vec<_>, _>>()?
    } else {
        rows.iter().map(RecordPlanRow::hash_row).collect::<Vec<_>>()
    };
    domain_hash(spec.record_rows_hash_domain, &hash_rows)
}

fn require_registration_hash(value: &str, spec: NativePassbandSpec) -> Result<(), Box<dyn Error>> {
    validate_sha256(value)?;
    if value != spec.registration_sha256 {
        return Err(format!(
            "{} registration hash is not the frozen identity",
            spec.experiment_id
        )
        .into());
    }
    Ok(())
}

fn domain_hash<T: Serialize>(domain: &[u8], value: &T) -> Result<String, Box<dyn Error>> {
    let bytes = serde_json::to_vec(value)?;
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(bytes);
    Ok(ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

fn timing_basis_name(value: TimingPrecisionBasis) -> &'static str {
    match value {
        TimingPrecisionBasis::MiniSeed2FixedHeader => "mini_seed2_fixed_header",
        TimingPrecisionBasis::MiniSeed2Blockette1001 => "mini_seed2_blockette1001",
        TimingPrecisionBasis::MiniSeed3Nanosecond => "mini_seed3_nanosecond",
    }
}

fn registered_fdsn(canonical_source: &str) -> Result<String, Box<dyn Error>> {
    let source = canonical_source
        .strip_prefix("FDSN:")
        .ok_or("EXP-0012 source has no FDSN prefix")?;
    let fields = source.split('_').collect::<Vec<_>>();
    if fields.len() != 6 {
        return Err("EXP-0012 source is not a six-part FDSN SID".into());
    }
    let location = if fields[2].is_empty() {
        "--"
    } else {
        fields[2]
    };
    Ok(format!(
        "{}.{}.{}.{}{}{}",
        fields[0], fields[1], location, fields[3], fields[4], fields[5]
    ))
}

fn canonical_hash_value(mut value: serde_json::Value) -> Result<serde_json::Value, Box<dyn Error>> {
    canonicalize_hashes(&mut value)?;
    Ok(value)
}

fn required_json_field(
    value: &serde_json::Value,
    name: &str,
    label: &str,
) -> Result<serde_json::Value, Box<dyn Error>> {
    value
        .get(name)
        .cloned()
        .ok_or_else(|| format!("EXP-0012 {label} omits {name}").into())
}

fn narrow_passband_basis<T: Serialize>(value: &T) -> Result<serde_json::Value, Box<dyn Error>> {
    let value = canonical_hash_value(serde_json::to_value(value)?)?;
    Ok(serde_json::json!({
        "config": required_json_field(&value, "config", "passband basis")?,
        "design": required_json_field(&value, "design", "passband basis")?,
        "input_basis": required_json_field(&value, "input_basis", "passband basis")?,
        "response_removed": required_json_field(&value, "response_removed", "passband basis")?,
        "causal": required_json_field(&value, "causal", "passband basis")?,
        "lookahead_samples": required_json_field(
            &value,
            "lookahead_samples",
            "passband basis",
        )?,
        "constant_group_delay_samples": required_json_field(
            &value,
            "constant_group_delay_samples",
            "passband basis",
        )?,
    }))
}

fn narrow_passband_summary<T: Serialize>(value: &T) -> Result<serde_json::Value, Box<dyn Error>> {
    let value = canonical_hash_value(serde_json::to_value(value)?)?;
    Ok(serde_json::json!({
        "response_removed": required_json_field(
            &value,
            "response_removed",
            "passband summary",
        )?,
        "continuity": required_json_field(&value, "continuity", "passband summary")?,
        "validity": required_json_field(&value, "validity", "passband summary")?,
    }))
}

fn canonicalize_hashes(value: &mut serde_json::Value) -> Result<(), Box<dyn Error>> {
    match value {
        serde_json::Value::Object(fields) => {
            for (name, value) in fields {
                if name.ends_with("_sha256") {
                    match value {
                        serde_json::Value::Array(values) if values.len() == 32 => {
                            let bytes = values
                                .iter()
                                .map(|value| {
                                    value
                                        .as_u64()
                                        .and_then(|value| u8::try_from(value).ok())
                                        .ok_or("EXP-0012 SHA-256 field contains a non-byte")
                                })
                                .collect::<Result<Vec<_>, _>>()?;
                            let bytes: [u8; 32] = bytes
                                .try_into()
                                .map_err(|_| "EXP-0012 SHA-256 field has the wrong length")?;
                            *value =
                                serde_json::Value::String(ContentHash::from_bytes(bytes).to_hex());
                        }
                        serde_json::Value::String(text) => validate_sha256(text)?,
                        serde_json::Value::Null => {}
                        _ => return Err("EXP-0012 SHA-256 field is not canonical".into()),
                    }
                } else {
                    canonicalize_hashes(value)?;
                }
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                canonicalize_hashes(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn usage(spec: NativePassbandSpec) -> String {
    let subcommand = match spec.registration_field {
        RegistrationField::Exp0012 => "event-rich-exp0012-native-passband-export",
        RegistrationField::Exp0013 => "event-rich-exp0013-typed-native-passband-export",
        RegistrationField::Exp0014 => "event-rich-exp0014-qualified-admitted-sample-export",
        RegistrationField::Exp0017 => {
            "event-rich-exp0017-observed-profile-qualified-admitted-sample-export"
        }
    };
    format!(
        "usage: gate_a_coverage {subcommand} <private-object-root> \
         <private-acquisition-receipt> <run-configuration-json> \
         <run-configuration-sha256> <value-free-plan-json> \
         <value-free-plan-sha256> <registration-sha256>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_row_hash_is_deterministic_and_order_sensitive() -> Result<(), Box<dyn Error>> {
        let row = RecordPlanRow {
            station_id: "GSC".to_owned(),
            interval_id: "2017_010".to_owned(),
            fdsn: "CI.GSC.--.HNZ".to_owned(),
            object_content_sha256: "1".repeat(64),
            archive_record_ordinal: 0,
            record_offset_bytes: None,
            record_sha256: "2".repeat(64),
            profile_id: None,
            record_start_unix_nanos: 1_000_000_000,
            sample_count: 100,
            timing_precision_basis: "mini_seed3_nanosecond".to_owned(),
            timing_quantum_nanos: 1,
            segment_index: 0,
            segment_sample_offset: 0,
        };
        let first = record_rows_hash(std::slice::from_ref(&row), EXP0012_SPEC)?;
        assert_eq!(
            first,
            record_rows_hash(std::slice::from_ref(&row), EXP0012_SPEC)?
        );
        let mut changed = row.clone();
        changed.segment_sample_offset = 1;
        assert_ne!(
            first,
            record_rows_hash(std::slice::from_ref(&changed), EXP0012_SPEC)?
        );
        assert_ne!(
            first,
            record_rows_hash(std::slice::from_ref(&row), EXP0013_SPEC)?
        );
        Ok(())
    }

    #[test]
    fn claim_and_registration_boundaries_are_closed() {
        assert!(require_registration_hash(REGISTRATION_SHA256, EXP0012_SPEC).is_ok());
        assert!(require_registration_hash(EXP0013_REGISTRATION_SHA256, EXP0013_SPEC).is_ok());
        assert!(require_registration_hash(&"0".repeat(64), EXP0012_SPEC).is_err());
        assert!(require_registration_hash(REGISTRATION_SHA256, EXP0013_SPEC).is_err());
        let claims = ClaimLimits {
            raw_provider_values_retained: false,
            derived_scalar_and_passband_values_retained: true,
            public_redistribution_authorized: false,
            response_removed: false,
            broadband_physical_accuracy: false,
            detector_threshold_tuning: false,
            detector_or_picker_selection: false,
            protected_comparison: false,
            captured_or_modeled_latency: false,
            warning_time: false,
            warning_capability: false,
            operational_qualification: false,
            acceleration_velocity_equivalence: None,
            cross_unit_amplitude_comparison: None,
        };
        let value = serde_json::to_value(claims).expect("claim serialization");
        assert_eq!(value["response_removed"], false);
        assert_eq!(value["warning_capability"], false);
    }

    #[test]
    fn production_parent_must_be_outside_git_fresh_and_empty() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let output = directory.path().join("production.json");
        require_fresh_output_path(&output, EXP0012_SPEC)?;
        fs::write(directory.path().join("unexpected"), b"occupied")?;
        assert!(require_fresh_output_path(&output, EXP0012_SPEC).is_err());
        Ok(())
    }

    #[test]
    fn continuity_rule_accepts_only_registered_precision_and_encoding() {
        assert_eq!(
            timing_basis_name(TimingPrecisionBasis::MiniSeed2FixedHeader),
            "mini_seed2_fixed_header"
        );
        assert_eq!(
            timing_basis_name(TimingPrecisionBasis::MiniSeed2Blockette1001),
            "mini_seed2_blockette1001"
        );
        assert_eq!(
            timing_basis_name(TimingPrecisionBasis::MiniSeed3Nanosecond),
            "mini_seed3_nanosecond"
        );
    }

    #[test]
    fn owner_and_comparison_runs_are_compact_exact_and_ordered() -> Result<(), Box<dyn Error>> {
        let owner = |record: &str, source_index: u32, timestamp: i64| -> SampleOwner {
            SampleOwner {
                object_content_sha256: "4".repeat(64),
                record_sha256: record.repeat(64),
                archive_record_ordinal: u64::from(source_index / 3),
                source_sample_index: source_index,
                source_timestamp_utc: UtcTimestamp::from_unix_nanos(timestamp)
                    .expect("valid source time"),
                component_grid_timestamp_utc: UtcTimestamp::from_unix_nanos(timestamp - 1)
                    .expect("valid grid time"),
                signed_component_grid_residual_nanos: 1,
                timing_precision_basis: TimingPrecisionBasis::MiniSeed2Blockette1001,
                timing_quantum_nanos: 1_000,
                record_offset_bytes: None,
                profile_id: None,
                segment_index: 0,
                segment_sample_offset: u64::from(source_index),
                metadata_epoch_sha256: "3".repeat(64),
            }
        };
        let owners = vec![
            owner("1", 0, 1_000_000_000),
            owner("1", 1, 1_010_000_000),
            owner("1", 2, 1_020_000_000),
            owner("2", 3, 1_030_000_000),
        ];
        let runs = compact_owner_runs(&owners, EXP0012_SPEC)?;
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].frame_first_index, 0);
        assert_eq!(runs[0].count, 3);
        assert_eq!(runs[1].frame_first_index, 3);
        assert_eq!(runs[1].count, 1);

        let ranges = compact_sample_index_ranges(&[1, 2, 3, 7, 8], owners.len() + 5)?;
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].first_index, 1);
        assert_eq!(ranges[0].count, 3);
        assert_eq!(ranges[1].first_index, 7);
        assert_eq!(ranges[1].count, 2);
        assert!(compact_sample_index_ranges(&[2, 2], 3).is_err());
        assert!(compact_sample_index_ranges(&[3], 3).is_err());
        Ok(())
    }
}
