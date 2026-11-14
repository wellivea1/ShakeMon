//! Hash-bound EXP-0008 event-rich Stage-1 runner and four-result evaluator.
//!
//! The configuration contains provider object keys and hashes but no local
//! paths. Local payload placement comes only from the independently hashed
//! acquisition receipt. Neither the run result nor the evaluation result
//! serializes a local path, StationXML body, miniSEED body, or sample value.

#[path = "event_rich/development_request.rs"]
mod development_request;
#[path = "event_rich/native_passband.rs"]
mod native_passband;
#[path = "event_rich/observed_profile_inventory.rs"]
mod observed_profile_inventory;
#[path = "event_rich/observed_profile_qualified_reference.rs"]
mod observed_profile_qualified_reference;
#[path = "event_rich/physical_development.rs"]
mod physical_development;
#[path = "event_rich/physical_station_input.rs"]
mod physical_station_input;
#[path = "event_rich/physical_station_products.rs"]
mod physical_station_products;
#[path = "event_rich/public_typed_fixture.rs"]
mod public_typed_fixture;
#[path = "event_rich/qualified_admitted_reference.rs"]
mod qualified_admitted_reference;
#[path = "event_rich/qualified_count_plan.rs"]
mod qualified_count_plan;
#[path = "event_rich/stage_two.rs"]
mod stage_two;

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use eew_core::{
    ArchiveOrigin, ArchiveRecordWalker, CanonicalOrientationConfig, CausalArchiveReplayLimits,
    CausalPassbandConfig, CausalResamplingConfig, ComponentAssemblyConfig,
    ComponentCoherenceConfig, ComponentRole, CoverageWatermarkReplaySummary, DetectorInputFrame,
    DetectorInputPipelineConfig, ExpectedStreamIdentity, ExpectedStreamRegistry,
    NormalizedWaveformRecord, WaveformHealthConfig, find_repository_root,
    normalize_verified_archive_record, plan_causal_archive_replay, run_coverage_watermark_replay,
};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    AdmittedStationXmlSnapshot, MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance,
    admit_miniseed, admit_stationxml,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    CandidateSegmentProfile, MAX_RESULT_BYTES, NATIVE_SAMPLE_RATE_HZ, SAMPLE_FLOOR,
    StationStageOneSummary, StreamRegistrationSummary, TARGET_SAMPLE_RATE_HZ, UnsignedDistribution,
    emit_result, freeze_station_registry, normalize_relative_path, register_stream, sha256_hex,
    summarize_stations_within_profile, unsigned_distribution, validate_declared_phase,
    write_result_to_path,
};

const CONFIGURATION_SCHEMA: &str = "eew.gate-a-event-rich-run-configuration/1";
const RUNNER_IDENTITY: &str = "eew-core/event-rich-coverage-watermark-gate-a-replay/1";
const RESULT_SCHEMA: &str = "eew.gate-a-event-rich-stage-1/1";
const EVALUATOR_IDENTITY: &str = "eew-core/event-rich-coverage-watermark-gate-a-evaluator/1";
const EVALUATION_SCHEMA: &str = "eew.gate-a-event-rich-stage-1-evaluation/1";
const RECEIPT_SCHEMA: &str = "eew.scedc-corpus-plan.acquisition-receipt/1";
const EVIDENCE_CLASS: &str = "historical_scientific_replay_without_latency_claim";
const PROVIDER_ID: &str = "scedc-pds";
const ARCHIVE_ENDPOINT_ID: &str = "scedc-pds";
const SCEDC_BUCKET: &str = "scedc-pds";
const SCEDC_REGION: &str = "us-west-2";
const SCEDC_HOST: &str = "scedc-pds.s3.us-west-2.amazonaws.com";
const SOURCE_TERMS_ID: &str = "scedc-aws-direct-grant/2026-08-16";
const STORAGE_NAMESPACE: &str = "scedc-ci";
const QUALIFICATION: &str = concat!(
    "value-free registered Stage 1 only; no response comparison, detector accuracy, ",
    "captured or modeled latency, warning, or operational qualification"
);
const EDGE_RULE: &str = "ceil(0.05 * uninterrupted segment duration) + 60 seconds from both ends";
const MAX_CONFIGURATION_BYTES: u64 = 4 * 1_048_576;
const MAX_INPUT_RESULT_BYTES: u64 = 16 * 1_048_576;
const MAX_OBJECT_BYTES: u64 = 256 * 1_048_576;
const MAX_ADMITTED_RECORDS_PER_OBJECT: u64 = 1_000_000;
const MAX_INTERVALS: usize = 32;
const MAX_INTERVAL_DURATION_NANOS: i64 = 3_600_000_000_000;

pub(super) fn export_stage_two(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    stage_two::export(arguments)
}

pub(super) fn export_stage_two_semantic(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    stage_two::export_semantic(arguments)
}

pub(super) fn export_stage_two_record_sample(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    stage_two::export_record_sample(arguments)
}

pub(super) fn export_exp0010_public_fixture(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    stage_two::export_public_record_fixture(arguments)
}

pub(super) fn export_adr0077_public_fixture(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    public_typed_fixture::export(arguments)
}

pub(super) fn export_exp0012_native_passband(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    native_passband::export(arguments)
}

pub(super) fn export_exp0013_typed_native_passband(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    native_passband::export_exp0013(arguments)
}

pub(super) fn export_exp0014_profile_preflight(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    qualified_admitted_reference::export_profile_preflight(arguments)
}

pub(super) fn export_exp0014_qualified_admitted_samples(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    native_passband::export_exp0014(arguments)
}

pub(super) fn export_exp0015_observed_profile_inventory(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    observed_profile_inventory::export(arguments)
}

pub(super) fn export_exp0017_profile_preflight(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    observed_profile_qualified_reference::export_profile_preflight(arguments)
}

pub(super) fn export_exp0017_value_free_plan(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    observed_profile_qualified_reference::export_plan(arguments)
}

pub(super) fn export_exp0017_qualified_admitted_samples(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    native_passband::export_exp0017(arguments)
}

pub(super) fn export_exp0018_profile_preflight(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    qualified_count_plan::export_profile_preflight(arguments)
}

pub(super) fn export_exp0018_value_free_plan(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    qualified_count_plan::export_plan(arguments)
}

pub(super) fn export_exp0018_qualified_count_values(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    native_passband::export_exp0018(arguments)
}

pub(super) fn export_qualified_count_development(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    native_passband::export_count_development(arguments)
}

pub(super) fn export_qualified_count_candidate_development(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    native_passband::export_count_candidate_development(arguments)
}

pub(super) fn export_physical_development(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    physical_development::export(arguments)
}

pub(super) fn export_physical_station_products(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    physical_development::export_station_products(arguments)
}

pub(super) fn export_physical_station_diagnostics(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    physical_development::export_station_diagnostics(arguments)
}

pub(super) fn check_physical_station_input(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    physical_development::export_with_station_check(arguments)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum ConfiguredRole {
    Vertical,
    NorthHorizontal,
    EastHorizontal,
}

impl ConfiguredRole {
    const fn component(self) -> ComponentRole {
        match self {
            Self::Vertical => ComponentRole::Vertical,
            Self::NorthHorizontal => ComponentRole::NorthHorizontal,
            Self::EastHorizontal => ComponentRole::EastHorizontal,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EventRichConfiguration {
    schema_version: String,
    runner_identity: String,
    result_schema: String,
    evidence_class: String,
    corpus: ConfiguredCorpus,
    native_sample_rate_hz: u32,
    target_sample_rate_hz: u32,
    candidate_valid_sample_floor_per_station: u64,
    frozen_edge_rule: String,
    maximum_result_bytes: usize,
    intervals: Vec<ConfiguredInterval>,
    stations: Vec<ConfiguredStation>,
    required_runs: Vec<ConfiguredRun>,
    claim_limits: ConfiguredClaimLimits,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredCorpus {
    acquisition_receipt_schema: String,
    acquisition_receipt_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metadata_acquisition_receipt_sha256: Option<String>,
    manifest_sha256: String,
    plan_id: String,
    acquisition_completed_at_utc: String,
    metadata_server_receipt_unix_nanos: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredInterval {
    interval_id: String,
    start_unix_nanos: i64,
    end_exclusive_unix_nanos: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredStation {
    station_id: String,
    group: String,
    stationxml_key: String,
    stationxml_sha256: String,
    phase_nanos: i64,
    sample_rate_hz: u32,
    streams: Vec<ConfiguredStream>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredStream {
    fdsn: String,
    role: ConfiguredRole,
    objects: Vec<ConfiguredWaveformObject>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredWaveformObject {
    interval_id: String,
    key: String,
    content_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredRun {
    run_id: String,
    station_order: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredClaimLimits {
    detector_threshold_tuning: bool,
    detector_or_picker_selection: bool,
    protected_comparison: bool,
    captured_or_modeled_latency: bool,
    warning_time: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Debug, Deserialize)]
struct EventRichReceipt {
    schema_version: String,
    plan_id: String,
    manifest_sha256: String,
    bucket: String,
    region: String,
    host: String,
    completed_at_utc: String,
    #[serde(default)]
    prior_receipt_sha256: Option<String>,
    objects: Vec<EventRichReceiptObject>,
    object_payloads_retained: bool,
    payloads_public_redistribution_authorized: bool,
    warning_capability: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct EventRichReceiptObject {
    key: String,
    status: String,
    received_size_bytes: Option<u64>,
    content_sha256: Option<String>,
    storage_relative_path: String,
    source_terms_id: String,
    storage_namespace: String,
}

#[derive(Debug)]
struct VerifiedEventRichReceipt {
    objects: BTreeMap<String, EventRichReceiptObject>,
}

struct IntervalExecutionContext<'a> {
    root: &'a Path,
    receipt: &'a VerifiedEventRichReceipt,
    configuration: &'a EventRichConfiguration,
    selected_run: &'a ConfiguredRun,
    snapshots: &'a BTreeMap<String, AdmittedStationXmlSnapshot>,
}

struct ObjectNormalizationContext<'a> {
    interval: &'a ConfiguredInterval,
    snapshot: &'a AdmittedStationXmlSnapshot,
    native_sample_rate_hz: u32,
}

struct ExecutedInterval {
    result: EventRichIntervalResult,
    frames: Vec<DetectorInputFrame>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct EventRichObjectInputSummary {
    interval_id: String,
    object_key: String,
    object_content_sha256: String,
    admitted_records: u64,
    selected_intersecting_records: u64,
    selected_fully_contained_records: u64,
    selected_left_boundary_overlap_records: u64,
    selected_right_boundary_overlap_records: u64,
    excluded_non_intersecting_records: u64,
    selected_record_duration_nanos: UnsignedDistribution,
    earliest_selected_record_start_utc: UtcTimestamp,
    latest_selected_complete_record_availability_utc: UtcTimestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct EventRichIntervalResult {
    interval_id: String,
    start_utc: UtcTimestamp,
    end_exclusive_utc: UtcTimestamp,
    selection_rule: &'static str,
    object_inputs: Vec<EventRichObjectInputSummary>,
    observed_phase_nanos_by_stream: BTreeMap<String, i64>,
    stations: BTreeMap<String, StationStageOneSummary>,
    replay: CoverageWatermarkReplaySummary,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct StationComparisonContract {
    group: String,
    station_summary_sha256: String,
    replay_group_summary_sha256: String,
    scientific_output_sha256: String,
    remaining_candidate_valid_samples: u64,
    frozen_sample_floor: u64,
    meets_station_sample_floor: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct ComparisonContract {
    run_schedule_sha256: String,
    run_decision_sha256: String,
    stations: BTreeMap<String, StationComparisonContract>,
}

#[derive(Debug, Serialize)]
struct EventRichStageOneResult {
    schema_version: &'static str,
    runner_identity: &'static str,
    evidence_class: &'static str,
    qualification: &'static str,
    configuration_schema: &'static str,
    configuration_sha256: String,
    run_id: String,
    run_station_order: Vec<String>,
    corpus: ResultCorpusIdentity,
    native_sample_rate_hz: u32,
    target_sample_rate_hz: u32,
    frozen_edge_rule: &'static str,
    intervals: Vec<EventRichIntervalResult>,
    stream_registrations: Vec<StreamRegistrationSummary>,
    stream_registration_observation_note: &'static str,
    comparison: ComparisonContract,
    all_run_stations_meet_floor: bool,
    stage_two_authorized: bool,
    stage_two_authorization_note: &'static str,
    warning_capability: bool,
    deterministic_summary_sha256: String,
    wall_execution_duration_nanos: u64,
}

#[derive(Debug, Serialize)]
struct ResultCorpusIdentity {
    provider_id: &'static str,
    archive_endpoint_id: &'static str,
    source_terms_id: &'static str,
    acquisition_receipt_schema: String,
    acquisition_receipt_sha256: String,
    manifest_sha256: String,
    plan_id: String,
    object_payloads_retained: bool,
    payloads_public_redistribution_authorized: bool,
}

#[derive(Debug, Deserialize)]
struct ComparableStageOneResult {
    schema_version: String,
    runner_identity: String,
    evidence_class: String,
    configuration_schema: String,
    configuration_sha256: String,
    run_id: String,
    run_station_order: Vec<String>,
    corpus: ComparableCorpusIdentity,
    native_sample_rate_hz: u32,
    target_sample_rate_hz: u32,
    frozen_edge_rule: String,
    comparison: ComparisonContract,
    all_run_stations_meet_floor: bool,
    stage_two_authorized: bool,
    warning_capability: bool,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Deserialize)]
struct ComparableCorpusIdentity {
    provider_id: String,
    archive_endpoint_id: String,
    source_terms_id: String,
    acquisition_receipt_schema: String,
    acquisition_receipt_sha256: String,
    manifest_sha256: String,
    plan_id: String,
    object_payloads_retained: bool,
    payloads_public_redistribution_authorized: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct StationEqualityVerdict {
    isolated_and_first_combined_station_summary_equal: bool,
    isolated_and_second_combined_station_summary_equal: bool,
    isolated_and_first_combined_replay_group_equal: bool,
    isolated_and_second_combined_replay_group_equal: bool,
    isolated_and_first_combined_scientific_output_equal: bool,
    isolated_and_second_combined_scientific_output_equal: bool,
    candidate_floor_met: bool,
    all_required_equalities_pass: bool,
}

#[derive(Debug, Serialize)]
struct EventRichStageOneEvaluation {
    schema_version: &'static str,
    evaluator_identity: &'static str,
    evidence_class: &'static str,
    qualification: &'static str,
    configuration_sha256: String,
    input_result_sha256_by_run: BTreeMap<String, String>,
    required_runs_present: bool,
    combined_station_order_schedule_equal: bool,
    combined_station_order_decision_equal: bool,
    station_equalities: BTreeMap<String, StationEqualityVerdict>,
    all_registered_stage_one_invariants_pass: bool,
    both_exact_stations_meet_floor: bool,
    stage_two_authorized: bool,
    scientific_gate_c1: &'static str,
    warning_capability: bool,
    deterministic_summary_sha256: String,
}

pub(super) fn run(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    emit_result(&build_stage_one(arguments)?)
}

fn build_stage_one(arguments: impl Iterator<Item = String>) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 5 {
        return Err(run_usage().into());
    }
    let corpus_root = PathBuf::from(&fields[0]);
    let receipt_path = PathBuf::from(&fields[1]);
    let configuration_path = PathBuf::from(&fields[2]);
    let expected_configuration_sha256 = &fields[3];
    let run_id = &fields[4];

    let (configuration, configuration_sha256) =
        load_configuration(&configuration_path, expected_configuration_sha256)?;
    let selected_run = configuration
        .required_runs
        .iter()
        .find(|candidate| candidate.run_id == *run_id)
        .ok_or_else(|| format!("run id {run_id:?} is not registered"))?
        .clone();
    let root = corpus_root.canonicalize()?;
    if !root.is_dir() {
        return Err("the corpus object root is not a directory".into());
    }
    if find_repository_root(&root).is_some() {
        return Err("refusing to read provider payloads from a Git worktree".into());
    }
    let receipt = verify_event_rich_receipt(&receipt_path, &configuration)?;

    let selected_stations = selected_run
        .station_order
        .iter()
        .map(|station_id| configured_station(&configuration, station_id))
        .collect::<Result<Vec<_>, _>>()?;
    let snapshots = admit_station_snapshots(&root, &receipt, &configuration, &selected_stations)?;

    let started = Instant::now();
    let mut interval_results = Vec::with_capacity(configuration.intervals.len());
    let mut stable_registrations: BTreeMap<String, StreamRegistrationSummary> = BTreeMap::new();
    let execution_context = IntervalExecutionContext {
        root: &root,
        receipt: &receipt,
        configuration: &configuration,
        selected_run: &selected_run,
        snapshots: &snapshots,
    };
    for interval in &configuration.intervals {
        interval_results.push(
            execute_interval(&execution_context, interval, &mut stable_registrations)?.result,
        );
    }
    let wall_execution_duration_nanos = u64::try_from(started.elapsed().as_nanos())?;
    let comparison = build_comparison_contract(&configuration, &selected_run, &interval_results)?;
    let all_run_stations_meet_floor = !comparison.stations.is_empty()
        && comparison
            .stations
            .values()
            .all(|station| station.meets_station_sample_floor);
    let stream_registrations = stable_registrations.into_values().collect::<Vec<_>>();
    let deterministic_summary_sha256 = event_hash(
        b"eew-gate-a-event-rich-stage-1-deterministic-summary-v1\0",
        &(
            &configuration_sha256,
            &selected_run.run_id,
            &selected_run.station_order,
            &interval_results,
            &stream_registrations,
            &comparison,
            all_run_stations_meet_floor,
        ),
    )?;
    let result = EventRichStageOneResult {
        schema_version: RESULT_SCHEMA,
        runner_identity: RUNNER_IDENTITY,
        evidence_class: EVIDENCE_CLASS,
        qualification: QUALIFICATION,
        configuration_schema: CONFIGURATION_SCHEMA,
        configuration_sha256,
        run_id: selected_run.run_id,
        run_station_order: selected_run.station_order,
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
        native_sample_rate_hz: configuration.native_sample_rate_hz,
        target_sample_rate_hz: configuration.target_sample_rate_hz,
        frozen_edge_rule: EDGE_RULE,
        intervals: interval_results,
        stream_registrations,
        stream_registration_observation_note: concat!(
            "stream_registrations retains the first registered interval's observed phase; ",
            "each interval's observed_phase_nanos_by_stream is the complete observation set"
        ),
        comparison,
        all_run_stations_meet_floor,
        stage_two_authorized: false,
        stage_two_authorization_note: concat!(
            "an individual run never authorizes Stage 2; run event-rich-evaluate over all four ",
            "uninspected registered results to check cross-run invariants and both station floors"
        ),
        warning_capability: false,
        deterministic_summary_sha256,
        wall_execution_duration_nanos,
    };
    let json = serde_json::to_vec_pretty(&result)?;
    validate_value_free_json(&json)?;
    if json.len() > configuration.maximum_result_bytes {
        return Err(format!(
            "value-free result is {} bytes; configured maximum is {}",
            json.len(),
            configuration.maximum_result_bytes
        )
        .into());
    }
    Ok(json)
}

pub(super) fn evaluate(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let json = build_evaluation(arguments)?;
    let configured_path = std::env::var_os("EEW_GATE_A_EVALUATION_PATH")
        .map(PathBuf::from)
        .ok_or("EEW_GATE_A_EVALUATION_PATH is required")?;
    write_result_to_path(&configured_path, &json)
}

fn build_evaluation(arguments: impl Iterator<Item = String>) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 6 {
        return Err(evaluation_usage().into());
    }
    let configuration_path = PathBuf::from(&fields[0]);
    let expected_configuration_sha256 = &fields[1];
    let (configuration, configuration_sha256) =
        load_configuration(&configuration_path, expected_configuration_sha256)?;

    let mut results = BTreeMap::new();
    let mut result_hashes = BTreeMap::new();
    for path in &fields[2..] {
        let result_path = Path::new(path).canonicalize()?;
        refuse_file_in_git_worktree(&result_path, "Stage-1 result")?;
        let bytes = read_bounded_file(&result_path, MAX_INPUT_RESULT_BYTES, "Stage-1 result")?;
        validate_value_free_json(&bytes)?;
        let hash = sha256_hex(&bytes);
        let result: ComparableStageOneResult = serde_json::from_slice(&bytes)?;
        validate_comparable_result(&result, &configuration, &configuration_sha256)?;
        let result_run_id = result.run_id.clone();
        if results.insert(result_run_id.clone(), result).is_some() {
            return Err("the evaluator received the same registered run more than once".into());
        }
        result_hashes.insert(result_run_id, hash);
    }
    let expected_run_ids = configuration
        .required_runs
        .iter()
        .map(|run| run.run_id.clone())
        .collect::<BTreeSet<_>>();
    if results.keys().cloned().collect::<BTreeSet<_>>() != expected_run_ids {
        return Err("the evaluator did not receive exactly the four registered runs".into());
    }

    let first_station = &configuration.stations[0].station_id;
    let second_station = &configuration.stations[1].station_id;
    let first_isolated_id = format!("{first_station}_isolated");
    let second_isolated_id = format!("{second_station}_isolated");
    let first_combined_id = format!("{first_station}_then_{second_station}");
    let second_combined_id = format!("{second_station}_then_{first_station}");
    let first_isolated = result_for(&results, &first_isolated_id)?;
    let second_isolated = result_for(&results, &second_isolated_id)?;
    let first_combined = result_for(&results, &first_combined_id)?;
    let second_combined = result_for(&results, &second_combined_id)?;

    let combined_station_order_schedule_equal = first_combined.comparison.run_schedule_sha256
        == second_combined.comparison.run_schedule_sha256;
    let combined_station_order_decision_equal = first_combined.comparison.run_decision_sha256
        == second_combined.comparison.run_decision_sha256;
    let mut station_equalities = BTreeMap::new();
    for (station_id, isolated) in [
        (first_station.as_str(), first_isolated),
        (second_station.as_str(), second_isolated),
    ] {
        let isolated_station = station_contract(isolated, station_id)?;
        let first_combined_station = station_contract(first_combined, station_id)?;
        let second_combined_station = station_contract(second_combined, station_id)?;
        let verdict = StationEqualityVerdict {
            isolated_and_first_combined_station_summary_equal: isolated_station
                .station_summary_sha256
                == first_combined_station.station_summary_sha256,
            isolated_and_second_combined_station_summary_equal: isolated_station
                .station_summary_sha256
                == second_combined_station.station_summary_sha256,
            isolated_and_first_combined_replay_group_equal: isolated_station
                .replay_group_summary_sha256
                == first_combined_station.replay_group_summary_sha256,
            isolated_and_second_combined_replay_group_equal: isolated_station
                .replay_group_summary_sha256
                == second_combined_station.replay_group_summary_sha256,
            isolated_and_first_combined_scientific_output_equal: isolated_station
                .scientific_output_sha256
                == first_combined_station.scientific_output_sha256,
            isolated_and_second_combined_scientific_output_equal: isolated_station
                .scientific_output_sha256
                == second_combined_station.scientific_output_sha256,
            candidate_floor_met: isolated_station.meets_station_sample_floor
                && isolated_station.remaining_candidate_valid_samples
                    >= configuration.candidate_valid_sample_floor_per_station,
            all_required_equalities_pass: isolated_station == first_combined_station
                && isolated_station == second_combined_station,
        };
        station_equalities.insert(station_id.to_owned(), verdict);
    }
    let both_exact_stations_meet_floor = station_equalities.len() == 2
        && station_equalities
            .values()
            .all(|verdict| verdict.candidate_floor_met);
    let all_registered_stage_one_invariants_pass = combined_station_order_schedule_equal
        && combined_station_order_decision_equal
        && station_equalities
            .values()
            .all(|verdict| verdict.all_required_equalities_pass);
    let stage_two_authorized =
        both_exact_stations_meet_floor && all_registered_stage_one_invariants_pass;
    let deterministic_summary_sha256 = event_hash(
        b"eew-gate-a-event-rich-stage-1-evaluation-v1\0",
        &(
            &configuration_sha256,
            &result_hashes,
            combined_station_order_schedule_equal,
            combined_station_order_decision_equal,
            &station_equalities,
            all_registered_stage_one_invariants_pass,
            both_exact_stations_meet_floor,
            stage_two_authorized,
        ),
    )?;
    let evaluation = EventRichStageOneEvaluation {
        schema_version: EVALUATION_SCHEMA,
        evaluator_identity: EVALUATOR_IDENTITY,
        evidence_class: EVIDENCE_CLASS,
        qualification: QUALIFICATION,
        configuration_sha256,
        input_result_sha256_by_run: result_hashes,
        required_runs_present: true,
        combined_station_order_schedule_equal,
        combined_station_order_decision_equal,
        station_equalities,
        all_registered_stage_one_invariants_pass,
        both_exact_stations_meet_floor,
        stage_two_authorized,
        scientific_gate_c1: "unchanged_insufficient_evidence_until_registered_stage_2",
        warning_capability: false,
        deterministic_summary_sha256,
    };
    let json = serde_json::to_vec_pretty(&evaluation)?;
    validate_value_free_json(&json)?;
    if json.len() > configuration.maximum_result_bytes {
        return Err("the evaluation exceeds the configured result bound".into());
    }
    Ok(json)
}

fn execute_interval(
    context: &IntervalExecutionContext<'_>,
    interval: &ConfiguredInterval,
    stable_registrations: &mut BTreeMap<String, StreamRegistrationSummary>,
) -> Result<ExecutedInterval, Box<dyn Error>> {
    let mut all_records = Vec::new();
    let mut object_inputs = Vec::new();
    let mut registrations = Vec::new();
    let mut observed_phase_nanos_by_stream = BTreeMap::new();
    for station_id in &context.selected_run.station_order {
        let station = configured_station(context.configuration, station_id)?;
        let snapshot = context
            .snapshots
            .get(station_id)
            .ok_or("registered station snapshot was not admitted")?;
        let mut station_registrations = Vec::new();
        for stream in &station.streams {
            let object = stream
                .objects
                .iter()
                .find(|object| object.interval_id == interval.interval_id)
                .ok_or("registered stream has no object for interval")?;
            let bytes = read_event_rich_object(
                context.root,
                context.receipt,
                &object.key,
                &object.content_sha256,
            )?;
            let origin = ArchiveOrigin {
                provider: PROVIDER_ID.to_owned(),
                endpoint: ARCHIVE_ENDPOINT_ID.to_owned(),
                object_key: object.key.clone(),
                receipt_sha256: context
                    .configuration
                    .corpus
                    .acquisition_receipt_sha256
                    .clone(),
            };
            let normalization_context = ObjectNormalizationContext {
                interval,
                snapshot,
                native_sample_rate_hz: context.configuration.native_sample_rate_hz,
            };
            let (records, summary) = select_and_normalize_object(
                &normalization_context,
                &origin,
                &bytes,
                &stream.fdsn,
                &object.content_sha256,
            )?;
            let registration = register_stream(stream.role.component(), &records)?;
            if registration.summary.fdsn != stream.fdsn
                || registration.summary.group != station.group
            {
                return Err("observed stream identity disagrees with the registered stream".into());
            }
            object_inputs.push(summary);
            station_registrations.push(registration);
            all_records.extend(records);
        }
        freeze_station_registry(&mut station_registrations, station.phase_nanos)?;
        for registration in &station_registrations {
            if observed_phase_nanos_by_stream
                .insert(
                    registration.summary.fdsn.clone(),
                    registration.summary.observed_phase_nanos,
                )
                .is_some()
            {
                return Err("interval repeated one stream phase observation".into());
            }
            if let Some(stable) = stable_registrations.get(&registration.summary.fdsn) {
                let differences =
                    static_registration_difference_fields(stable, &registration.summary);
                if !differences.is_empty() {
                    return Err(format!(
                        "stream {} changed static registration fields between replay intervals: {}",
                        registration.summary.fdsn,
                        differences.join(", ")
                    )
                    .into());
                }
            } else {
                stable_registrations.insert(
                    registration.summary.fdsn.clone(),
                    registration.summary.clone(),
                );
            }
        }
        registrations.extend(station_registrations);
    }
    object_inputs.sort_by(|left, right| left.object_key.cmp(&right.object_key));
    let registry = ExpectedStreamRegistry::new(
        registrations
            .into_iter()
            .map(|registration| registration.expected)
            .collect(),
    )?;
    let mut pipeline_config = DetectorInputPipelineConfig::new(
        ComponentAssemblyConfig::new(250_000_000, 512, 2_048, 64, 32, 128, 512)?,
        WaveformHealthConfig::default(),
        CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 64, 4_096)?,
        CausalResamplingConfig::new(
            context.configuration.target_sample_rate_hz,
            64,
            32,
            4_096,
            4_096,
        )?,
        CanonicalOrientationConfig::bounded(),
        ComponentCoherenceConfig::new(2, 32, 32, 4_096)?,
    );
    if physical_development::uses_complete_anchor(context.configuration) {
        pipeline_config = pipeline_config.with_response_correction_profile(
            physical_development::response_profile(context.configuration),
        );
    }
    let plan = plan_causal_archive_replay(all_records, CausalArchiveReplayLimits::default())?;
    let execution = run_coverage_watermark_replay(
        plan,
        registry,
        pipeline_config,
        CausalArchiveReplayLimits::default(),
    )?;
    if execution.summary().unregistered_records != 0 {
        return Err("registered interval replay emitted unregistered records".into());
    }
    let stations = summarize_stations_within_profile(
        &execution,
        context
            .configuration
            .candidate_valid_sample_floor_per_station,
        Some((interval.start_unix_nanos, interval.end_exclusive_unix_nanos)),
        if physical_development::uses_admitted_continuity(context.configuration) {
            CandidateSegmentProfile::AdmittedPrecisionContinuityV2
        } else {
            CandidateSegmentProfile::ExactReportedTimeV1
        },
    )?;
    let expected_groups = context
        .selected_run
        .station_order
        .iter()
        .map(|station_id| {
            configured_station(context.configuration, station_id).map(|s| s.group.clone())
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    if stations.keys().cloned().collect::<BTreeSet<_>>() != expected_groups {
        return Err("interval replay station groups disagree with the registered run".into());
    }
    let expected_streams = context
        .selected_run
        .station_order
        .iter()
        .map(|station_id| configured_station(context.configuration, station_id))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flat_map(|station| station.streams.iter().map(|stream| stream.fdsn.clone()))
        .collect::<BTreeSet<_>>();
    if observed_phase_nanos_by_stream
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>()
        != expected_streams
    {
        return Err("interval phase observations disagree with the registered streams".into());
    }
    let result = EventRichIntervalResult {
        interval_id: interval.interval_id.clone(),
        start_utc: UtcTimestamp::from_unix_nanos(interval.start_unix_nanos)?,
        end_exclusive_utc: UtcTimestamp::from_unix_nanos(interval.end_exclusive_unix_nanos)?,
        selection_rule: concat!(
            "admit every complete miniSEED record in the bound object; replay only records ",
            "whose [start,end) intersects the registered half-open interval; candidate ",
            "denominators use only detector windows fully inside that interval"
        ),
        object_inputs,
        observed_phase_nanos_by_stream,
        stations,
        replay: execution.summary().clone(),
    };
    Ok(ExecutedInterval {
        result,
        frames: execution.into_frames(),
    })
}

fn static_registration_difference_fields(
    stable: &StreamRegistrationSummary,
    observed: &StreamRegistrationSummary,
) -> Vec<&'static str> {
    [
        ("fdsn", stable.fdsn != observed.fdsn),
        ("group", stable.group != observed.group),
        ("role", stable.role != observed.role),
        (
            "metadata_snapshot_sha256",
            stable.metadata_snapshot_sha256 != observed.metadata_snapshot_sha256,
        ),
        (
            "metadata_epoch_sha256",
            stable.metadata_epoch_sha256 != observed.metadata_epoch_sha256,
        ),
        (
            "response_sha256",
            stable.response_sha256 != observed.response_sha256,
        ),
        (
            "physical_unit",
            stable.physical_unit != observed.physical_unit,
        ),
        (
            "sample_rate_hz",
            stable.sample_rate_hz != observed.sample_rate_hz,
        ),
        ("phase_nanos", stable.phase_nanos != observed.phase_nanos),
        ("timing_basis", stable.timing_basis != observed.timing_basis),
        (
            "timing_quantum_nanos",
            stable.timing_quantum_nanos != observed.timing_quantum_nanos,
        ),
        (
            "azimuth_degrees",
            stable.azimuth_degrees.to_bits() != observed.azimuth_degrees.to_bits(),
        ),
        (
            "dip_degrees",
            stable.dip_degrees.to_bits() != observed.dip_degrees.to_bits(),
        ),
    ]
    .into_iter()
    .filter_map(|(field, changed)| changed.then_some(field))
    .collect()
}

fn select_and_normalize_object(
    context: &ObjectNormalizationContext<'_>,
    origin: &ArchiveOrigin,
    bytes: &[u8],
    expected_fdsn: &str,
    object_content_sha256: &str,
) -> Result<(Vec<NormalizedWaveformRecord>, EventRichObjectInputSummary), Box<dyn Error>> {
    let mut walker = ArchiveRecordWalker::new(bytes);
    let mut records = Vec::new();
    let mut admitted_records = 0_u64;
    let mut fully_contained = 0_u64;
    let mut left_overlap = 0_u64;
    let mut right_overlap = 0_u64;
    let mut excluded = 0_u64;
    let mut durations = Vec::new();
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    while let Some(next) = walker.next_record() {
        let (ordinal, record_bytes) = next?;
        let admitted = admit_miniseed(record_bytes, MiniSeedLimits::default())?;
        admitted_records = admitted_records
            .checked_add(1)
            .ok_or("record counter overflow")?;
        if admitted_records > MAX_ADMITTED_RECORDS_PER_OBJECT {
            return Err(format!(
                "object {} exceeds the {}-record admission bound",
                origin.object_key, MAX_ADMITTED_RECORDS_PER_OBJECT
            )
            .into());
        }
        if waveform_fdsn(admitted.source()) != expected_fdsn {
            return Err(format!(
                "object {} contains a record for an unregistered stream",
                origin.object_key
            )
            .into());
        }
        let observed_rate = admitted.effective_sample_rate_hz();
        if (observed_rate - f64::from(context.native_sample_rate_hz)).abs()
            > f64::EPSILON * observed_rate.max(1.0)
        {
            return Err(format!("{expected_fdsn} changed from its registered sample rate").into());
        }
        let start = admitted.start_time_utc().unix_nanos();
        let end = admitted.expected_next_sample_time_utc().unix_nanos();
        if end <= start {
            return Err("admitted miniSEED record has a non-positive duration".into());
        }
        if start >= context.interval.end_exclusive_unix_nanos
            || end <= context.interval.start_unix_nanos
        {
            excluded = excluded.checked_add(1).ok_or("record counter overflow")?;
            continue;
        }
        if start < context.interval.start_unix_nanos {
            left_overlap = left_overlap
                .checked_add(1)
                .ok_or("record counter overflow")?;
        }
        if end > context.interval.end_exclusive_unix_nanos {
            right_overlap = right_overlap
                .checked_add(1)
                .ok_or("record counter overflow")?;
        }
        if start >= context.interval.start_unix_nanos
            && end <= context.interval.end_exclusive_unix_nanos
        {
            fully_contained = fully_contained
                .checked_add(1)
                .ok_or("record counter overflow")?;
        }
        durations.push(u64::try_from(end - start)?);
        starts.push(UtcTimestamp::from_unix_nanos(start)?);
        ends.push(UtcTimestamp::from_unix_nanos(end)?);
        // The acquisition receipt and retained-object hash already verify these
        // bytes. Re-capturing them would invent a second ledger and make the
        // object-local ordinal collide when this stream advances to another
        // registered day.
        records.push(normalize_verified_archive_record(
            origin,
            record_bytes,
            ordinal,
            MiniSeedLimits::default(),
            &[context.snapshot],
        )?);
    }
    if records.is_empty() {
        return Err(format!(
            "object {} has no complete record intersecting interval {}",
            origin.object_key, context.interval.interval_id
        )
        .into());
    }
    starts.sort_unstable();
    ends.sort_unstable();
    let selected = u64::try_from(records.len())?;
    if admitted_records.checked_sub(excluded) != Some(selected) {
        return Err("record selection denominator is inconsistent".into());
    }
    Ok((
        records,
        EventRichObjectInputSummary {
            interval_id: context.interval.interval_id.clone(),
            object_key: origin.object_key.clone(),
            object_content_sha256: object_content_sha256.to_owned(),
            admitted_records,
            selected_intersecting_records: selected,
            selected_fully_contained_records: fully_contained,
            selected_left_boundary_overlap_records: left_overlap,
            selected_right_boundary_overlap_records: right_overlap,
            excluded_non_intersecting_records: excluded,
            selected_record_duration_nanos: unsigned_distribution(&durations)?,
            earliest_selected_record_start_utc: starts[0],
            latest_selected_complete_record_availability_utc: ends[ends.len() - 1],
        },
    ))
}

fn build_comparison_contract(
    configuration: &EventRichConfiguration,
    selected_run: &ConfiguredRun,
    intervals: &[EventRichIntervalResult],
) -> Result<ComparisonContract, Box<dyn Error>> {
    let schedule_parts = intervals
        .iter()
        .map(|interval| {
            (
                interval.interval_id.as_str(),
                interval.replay.plan.schedule_sha256.as_str(),
            )
        })
        .collect::<Vec<_>>();
    let decision_parts = intervals
        .iter()
        .map(|interval| {
            (
                interval.interval_id.as_str(),
                interval.replay.decision_summary_sha256.as_str(),
            )
        })
        .collect::<Vec<_>>();
    let run_schedule_sha256 =
        event_hash(b"eew-gate-a-event-rich-run-schedules-v1\0", &schedule_parts)?;
    let run_decision_sha256 =
        event_hash(b"eew-gate-a-event-rich-run-decisions-v1\0", &decision_parts)?;
    let mut stations = BTreeMap::new();
    for station_id in &selected_run.station_order {
        let configured = configured_station(configuration, station_id)?;
        let mut station_summaries = Vec::new();
        let mut phase_observations = Vec::new();
        let mut replay_groups = Vec::new();
        let mut scientific_hashes = Vec::new();
        let mut remaining_candidate_valid_samples = 0_u64;
        for interval in intervals {
            let station = interval
                .stations
                .get(&configured.group)
                .ok_or("interval omitted a registered station summary")?;
            let replay_group = interval
                .replay
                .groups
                .iter()
                .find(|group| group.group == configured.group)
                .ok_or("interval omitted a registered replay group")?;
            station_summaries.push((interval.interval_id.as_str(), station));
            let interval_phases = configured
                .streams
                .iter()
                .map(|stream| {
                    interval
                        .observed_phase_nanos_by_stream
                        .get(&stream.fdsn)
                        .copied()
                        .map(|phase| (stream.fdsn.as_str(), phase))
                        .ok_or("interval omitted a registered stream phase observation")
                })
                .collect::<Result<Vec<_>, _>>()?;
            phase_observations.push((interval.interval_id.as_str(), interval_phases));
            replay_groups.push((interval.interval_id.as_str(), replay_group));
            scientific_hashes.push((
                interval.interval_id.as_str(),
                replay_group.scientific_output_sha256.as_str(),
            ));
            remaining_candidate_valid_samples = remaining_candidate_valid_samples
                .checked_add(station.candidate_samples.remaining_candidate_valid_samples)
                .ok_or("candidate sample counter overflow")?;
        }
        let station_summary_sha256 = event_hash(
            b"eew-gate-a-event-rich-station-summaries-v2\0",
            &(&station_summaries, &phase_observations),
        )?;
        let replay_group_summary_sha256 =
            event_hash(b"eew-gate-a-event-rich-replay-groups-v1\0", &replay_groups)?;
        let scientific_output_sha256 = event_hash(
            b"eew-gate-a-event-rich-scientific-outputs-v1\0",
            &scientific_hashes,
        )?;
        stations.insert(
            station_id.clone(),
            StationComparisonContract {
                group: configured.group.clone(),
                station_summary_sha256,
                replay_group_summary_sha256,
                scientific_output_sha256,
                remaining_candidate_valid_samples,
                frozen_sample_floor: configuration.candidate_valid_sample_floor_per_station,
                meets_station_sample_floor: remaining_candidate_valid_samples
                    >= configuration.candidate_valid_sample_floor_per_station,
            },
        );
    }
    Ok(ComparisonContract {
        run_schedule_sha256,
        run_decision_sha256,
        stations,
    })
}

fn admit_station_snapshots(
    root: &Path,
    receipt: &VerifiedEventRichReceipt,
    configuration: &EventRichConfiguration,
    stations: &[&ConfiguredStation],
) -> Result<BTreeMap<String, AdmittedStationXmlSnapshot>, Box<dyn Error>> {
    let mut snapshots = BTreeMap::new();
    for station in stations {
        let bytes = read_event_rich_object(
            root,
            receipt,
            &station.stationxml_key,
            &station.stationxml_sha256,
        )?;
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new(PROVIDER_ID)?,
            EndpointId::new("ARCHIVE:stationxml")?,
            TransportSessionId::new(format!(
                "RECEIPT:{}",
                configuration
                    .corpus
                    .metadata_acquisition_receipt_sha256
                    .as_ref()
                    .unwrap_or(&configuration.corpus.acquisition_receipt_sha256)
            ))?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                configuration.corpus.metadata_server_receipt_unix_nanos,
            )?),
            "https://scedc-pds.s3.us-west-2.amazonaws.com/FDSNstationXML",
        )?;
        let snapshot = admit_stationxml(&bytes, provenance, StationXmlLimits::default())?;
        if snapshot.raw_sha256().to_hex() != station.stationxml_sha256 {
            return Err("admitted StationXML hash disagrees with configuration".into());
        }
        snapshots.insert(station.station_id.clone(), snapshot);
    }
    Ok(snapshots)
}

fn verify_event_rich_receipt(
    path: &Path,
    configuration: &EventRichConfiguration,
) -> Result<VerifiedEventRichReceipt, Box<dyn Error>> {
    verify_event_rich_receipt_with_metadata(path, configuration, None)
}

fn read_pinned_event_rich_receipt(
    path: &Path,
    expected_sha256: &str,
) -> Result<EventRichReceipt, Box<dyn Error>> {
    let canonical_path = path.canonicalize()?;
    refuse_file_in_git_worktree(&canonical_path, "acquisition receipt")?;
    let bytes = read_bounded_file(
        &canonical_path,
        MAX_INPUT_RESULT_BYTES,
        "acquisition receipt",
    )?;
    let observed = sha256_hex(&bytes);
    if observed != expected_sha256 {
        return Err(
            format!("acquisition receipt hash is {observed}, not the configured hash").into(),
        );
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn verify_event_rich_receipt_with_metadata(
    path: &Path,
    configuration: &EventRichConfiguration,
    metadata_path: Option<&Path>,
) -> Result<VerifiedEventRichReceipt, Box<dyn Error>> {
    let mut receipt =
        read_pinned_event_rich_receipt(path, &configuration.corpus.acquisition_receipt_sha256)?;
    if receipt.schema_version != configuration.corpus.acquisition_receipt_schema
        || receipt.plan_id != configuration.corpus.plan_id
        || receipt.manifest_sha256 != configuration.corpus.manifest_sha256
        || receipt.bucket != SCEDC_BUCKET
        || receipt.region != SCEDC_REGION
        || receipt.host != SCEDC_HOST
        || receipt.completed_at_utc != configuration.corpus.acquisition_completed_at_utc
        || !receipt.object_payloads_retained
        || receipt.payloads_public_redistribution_authorized
        || receipt.warning_capability
    {
        return Err(
            "acquisition receipt identity or safety boundary disagrees with configuration".into(),
        );
    }
    match (
        &configuration.corpus.metadata_acquisition_receipt_sha256,
        metadata_path,
    ) {
        (None, None) => {}
        (Some(expected), Some(metadata_path)) => {
            if receipt.prior_receipt_sha256.as_ref() != Some(expected) {
                return Err(
                    "waveform receipt does not bind the configured metadata receipt".into(),
                );
            }
            let metadata = read_pinned_event_rich_receipt(metadata_path, expected)?;
            if metadata.schema_version != receipt.schema_version
                || metadata.plan_id != receipt.plan_id
                || metadata.manifest_sha256 != receipt.manifest_sha256
                || metadata.bucket != receipt.bucket
                || metadata.region != receipt.region
                || metadata.host != receipt.host
                || !metadata.object_payloads_retained
                || metadata.payloads_public_redistribution_authorized
                || metadata.warning_capability
                || parse_second_precision_utc(&metadata.completed_at_utc)?
                    != configuration.corpus.metadata_server_receipt_unix_nanos
            {
                return Err("metadata receipt identity, time or safety boundary disagrees".into());
            }
            receipt.objects.extend(metadata.objects);
        }
        _ => {
            return Err(
                "separate metadata receipt requires its configured hash and explicit input path"
                    .into(),
            );
        }
    }
    let mut objects = BTreeMap::new();
    let mut placements = BTreeSet::new();
    for object in receipt.objects {
        if object.source_terms_id != SOURCE_TERMS_ID
            || object.storage_namespace != STORAGE_NAMESPACE
        {
            return Err(
                "acquisition receipt object has unregistered terms or storage namespace".into(),
            );
        }
        normalize_provider_key(&object.key)?;
        let placement = normalize_relative_path(&object.storage_relative_path)?;
        if placement.len() > 1_024 {
            return Err("acquisition receipt storage placement is too long".into());
        }
        if !placements.insert(placement) {
            return Err("acquisition receipt repeats a storage placement".into());
        }
        if objects.insert(object.key.clone(), object).is_some() {
            return Err("acquisition receipt repeats a provider object key".into());
        }
    }
    Ok(VerifiedEventRichReceipt { objects })
}

fn read_event_rich_object(
    root: &Path,
    receipt: &VerifiedEventRichReceipt,
    key: &str,
    configured_hash: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let object = receipt
        .objects
        .get(key)
        .ok_or_else(|| format!("acquisition receipt does not register object {key}"))?;
    if !matches!(object.status.as_str(), "retrieved" | "already_present") {
        return Err(format!("receipt object {key} has status {}", object.status).into());
    }
    let receipt_hash = object
        .content_sha256
        .as_deref()
        .ok_or_else(|| format!("receipt object {key} has no content hash"))?;
    if receipt_hash != configured_hash {
        return Err(format!("receipt and configuration disagree on object {key}").into());
    }
    let relative = normalize_relative_path(&object.storage_relative_path)?;
    let path = root.join(Path::new(&relative)).canonicalize()?;
    if !path.starts_with(root) || !path.is_file() {
        return Err(format!("receipt placement for {key} escapes the corpus root").into());
    }
    let expected_size = object
        .received_size_bytes
        .ok_or_else(|| format!("receipt object {key} has no received size"))?;
    if expected_size > MAX_OBJECT_BYTES {
        return Err(format!(
            "receipt object {key} is {expected_size} bytes; maximum is {MAX_OBJECT_BYTES}"
        )
        .into());
    }
    if fs::metadata(&path)?.len() != expected_size {
        return Err(format!("receipt object {key} has the wrong retained size").into());
    }
    let bytes = fs::read(path)?;
    if u64::try_from(bytes.len())? != expected_size {
        return Err(format!("receipt object {key} has the wrong retained size").into());
    }
    if sha256_hex(&bytes) != configured_hash {
        return Err(format!("receipt object {key} has the wrong retained hash").into());
    }
    Ok(bytes)
}

fn load_configuration(
    path: &Path,
    expected_sha256: &str,
) -> Result<(EventRichConfiguration, String), Box<dyn Error>> {
    load_configuration_scoped(path, expected_sha256, false)
}

fn load_development_configuration(
    path: &Path,
    expected_sha256: &str,
) -> Result<(EventRichConfiguration, String), Box<dyn Error>> {
    load_configuration_scoped(path, expected_sha256, true)
}

fn load_physical_development_configuration(
    path: &Path,
    expected_sha256: &str,
) -> Result<(EventRichConfiguration, String), Box<dyn Error>> {
    validate_sha256(expected_sha256)?;
    let bytes = read_bounded_file(
        path,
        MAX_CONFIGURATION_BYTES,
        "physical development configuration",
    )?;
    let observed = sha256_hex(&bytes);
    if observed != expected_sha256 {
        return Err("physical development configuration hash disagrees".into());
    }
    let configuration: EventRichConfiguration = serde_json::from_slice(&bytes)?;
    validate_configuration_with_identities(
        &configuration,
        true,
        physical_development::identities(&configuration),
    )?;
    Ok((configuration, observed))
}

fn load_configuration_scoped(
    path: &Path,
    expected_sha256: &str,
    development: bool,
) -> Result<(EventRichConfiguration, String), Box<dyn Error>> {
    validate_sha256(expected_sha256)?;
    let bytes = read_bounded_file(path, MAX_CONFIGURATION_BYTES, "event-rich configuration")?;
    let observed = sha256_hex(&bytes);
    if observed != expected_sha256 {
        return Err(format!(
            "event-rich configuration hash is {observed}, not the command-bound hash"
        )
        .into());
    }
    let configuration: EventRichConfiguration = serde_json::from_slice(&bytes)?;
    if development
        && configuration.schema_version == "eew.qualified-count-development-run-configuration/1"
    {
        validate_configuration_scoped(&configuration, true)?;
    } else {
        validate_configuration(&configuration)?;
    }
    Ok((configuration, observed))
}

fn validate_configuration(configuration: &EventRichConfiguration) -> Result<(), Box<dyn Error>> {
    validate_configuration_scoped(configuration, false)
}

fn validate_configuration_scoped(
    configuration: &EventRichConfiguration,
    development: bool,
) -> Result<(), Box<dyn Error>> {
    let (schema, runner, result) = if development {
        (
            "eew.qualified-count-development-run-configuration/1",
            "eew-core/qualified-count-development/1",
            "eew.qualified-count-development-production/2",
        )
    } else {
        (CONFIGURATION_SCHEMA, RUNNER_IDENTITY, RESULT_SCHEMA)
    };
    validate_configuration_with_identities(configuration, development, (schema, runner, result))
}

fn validate_configuration_with_identities(
    configuration: &EventRichConfiguration,
    development: bool,
    (schema, runner, result): (&str, &str, &str),
) -> Result<(), Box<dyn Error>> {
    if configuration.schema_version != schema
        || configuration.runner_identity != runner
        || configuration.result_schema != result
        || configuration.evidence_class != EVIDENCE_CLASS
        || configuration.corpus.acquisition_receipt_schema != RECEIPT_SCHEMA
    {
        return Err("event-rich configuration has an unsupported identity".into());
    }
    if configuration.native_sample_rate_hz != NATIVE_SAMPLE_RATE_HZ
        || configuration.target_sample_rate_hz != TARGET_SAMPLE_RATE_HZ
        || configuration.candidate_valid_sample_floor_per_station != SAMPLE_FLOOR
        || configuration.frozen_edge_rule != EDGE_RULE
        || configuration.maximum_result_bytes != MAX_RESULT_BYTES
    {
        return Err("event-rich configuration changed a frozen Stage-1 limit".into());
    }
    validate_sha256(&configuration.corpus.acquisition_receipt_sha256)?;
    validate_sha256(&configuration.corpus.manifest_sha256)?;
    validate_identifier(&configuration.corpus.plan_id, "plan id")?;
    let completed_at_nanos =
        parse_second_precision_utc(&configuration.corpus.acquisition_completed_at_utc)?;
    if let Some(metadata_hash) = &configuration.corpus.metadata_acquisition_receipt_sha256 {
        validate_sha256(metadata_hash)?;
        if !development
            || configuration.corpus.metadata_server_receipt_unix_nanos > completed_at_nanos
        {
            return Err("separate metadata receipt requires development mode and cannot follow waveform acquisition".into());
        }
        UtcTimestamp::from_unix_nanos(configuration.corpus.metadata_server_receipt_unix_nanos)?;
    } else if completed_at_nanos != configuration.corpus.metadata_server_receipt_unix_nanos {
        return Err("configured acquisition UTC and metadata receipt timestamp disagree".into());
    }
    UtcTimestamp::from_unix_nanos(completed_at_nanos)?;
    if configuration.claim_limits.detector_threshold_tuning
        || configuration.claim_limits.detector_or_picker_selection
        || configuration.claim_limits.protected_comparison
        || configuration.claim_limits.captured_or_modeled_latency
        || configuration.claim_limits.warning_time
        || configuration.claim_limits.warning_capability
        || configuration.claim_limits.operational_qualification
    {
        return Err("event-rich configuration attempts to enable a prohibited claim".into());
    }
    if configuration.intervals.is_empty() || configuration.intervals.len() > MAX_INTERVALS {
        return Err("event-rich interval count is outside the bounded domain".into());
    }
    let mut last_end = None;
    let mut interval_ids = BTreeSet::new();
    for interval in &configuration.intervals {
        validate_identifier(&interval.interval_id, "interval id")?;
        if !interval_ids.insert(interval.interval_id.clone()) {
            return Err("event-rich configuration repeats an interval id".into());
        }
        UtcTimestamp::from_unix_nanos(interval.start_unix_nanos)?;
        UtcTimestamp::from_unix_nanos(interval.end_exclusive_unix_nanos)?;
        let duration = interval
            .end_exclusive_unix_nanos
            .checked_sub(interval.start_unix_nanos)
            .ok_or("event-rich interval duration overflow")?;
        if duration <= 0 || duration > MAX_INTERVAL_DURATION_NANOS {
            return Err("event-rich interval duration is outside the bounded domain".into());
        }
        if last_end.is_some_and(|end| interval.start_unix_nanos < end) {
            return Err("event-rich intervals overlap or are not chronological".into());
        }
        last_end = Some(interval.end_exclusive_unix_nanos);
    }
    if (!development && configuration.stations.len() != 2)
        || (development && !(1..=2).contains(&configuration.stations.len()))
    {
        return Err("event-rich configuration must contain exactly two stations".into());
    }
    let mut station_ids = Vec::new();
    let mut groups = BTreeSet::new();
    let mut fdsn_identities = BTreeSet::new();
    let mut provider_keys = BTreeSet::new();
    for station in &configuration.stations {
        validate_identifier(&station.station_id, "station id")?;
        station_ids.push(station.station_id.clone());
        if !groups.insert(station.group.clone()) {
            return Err("event-rich configuration repeats a station group".into());
        }
        normalize_provider_key(&station.stationxml_key)?;
        if !provider_keys.insert(station.stationxml_key.clone()) {
            return Err("event-rich configuration repeats a provider object key".into());
        }
        validate_sha256(&station.stationxml_sha256)?;
        validate_declared_phase(station.phase_nanos)?;
        if station.sample_rate_hz != configuration.native_sample_rate_hz
            || station.streams.len() != 3
        {
            return Err("event-rich station changed its frozen grid or role count".into());
        }
        let expected_roles = [
            ConfiguredRole::Vertical,
            ConfiguredRole::NorthHorizontal,
            ConfiguredRole::EastHorizontal,
        ];
        if station
            .streams
            .iter()
            .map(|stream| stream.role)
            .collect::<Vec<_>>()
            != expected_roles
        {
            return Err("event-rich station roles are missing, repeated, or out of order".into());
        }
        for stream in &station.streams {
            let identity = parse_fdsn(&stream.fdsn)?;
            if identity.group().label() != station.group || identity.station() != station.station_id
            {
                return Err("configured stream does not belong to its station group".into());
            }
            if !fdsn_identities.insert(stream.fdsn.clone()) {
                return Err("event-rich configuration repeats a stream identity".into());
            }
            if stream.objects.len() != configuration.intervals.len() {
                return Err(
                    "configured stream does not bind exactly one object per interval".into(),
                );
            }
            for (interval, object) in configuration.intervals.iter().zip(&stream.objects) {
                if object.interval_id != interval.interval_id {
                    return Err(
                        "waveform object bindings are not in registered interval order".into(),
                    );
                }
                normalize_provider_key(&object.key)?;
                validate_sha256(&object.content_sha256)?;
                if !provider_keys.insert(object.key.clone()) {
                    return Err("event-rich configuration repeats a provider object key".into());
                }
            }
        }
    }
    let mut sorted_station_ids = station_ids.clone();
    sorted_station_ids.sort();
    if station_ids != sorted_station_ids || station_ids.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err("event-rich stations must be unique and ordinally sorted".into());
    }
    let first = &station_ids[0];
    let mut expected_runs = vec![ConfiguredRun {
        run_id: format!("{first}_isolated"),
        station_order: vec![first.clone()],
    }];
    if let Some(second) = station_ids.get(1) {
        expected_runs.extend(vec![
            ConfiguredRun {
                run_id: format!("{second}_isolated"),
                station_order: vec![second.clone()],
            },
            ConfiguredRun {
                run_id: format!("{first}_then_{second}"),
                station_order: vec![first.clone(), second.clone()],
            },
            ConfiguredRun {
                run_id: format!("{second}_then_{first}"),
                station_order: vec![second.clone(), first.clone()],
            },
        ]);
    }
    if configuration.required_runs.len() != expected_runs.len()
        || configuration
            .required_runs
            .iter()
            .zip(expected_runs)
            .any(|(observed, expected)| {
                observed.run_id != expected.run_id
                    || observed.station_order != expected.station_order
            })
    {
        return Err("event-rich configuration does not contain the exact four run orders".into());
    }
    Ok(())
}

fn validate_comparable_result(
    result: &ComparableStageOneResult,
    configuration: &EventRichConfiguration,
    configuration_sha256: &str,
) -> Result<(), Box<dyn Error>> {
    if result.schema_version != RESULT_SCHEMA
        || result.runner_identity != RUNNER_IDENTITY
        || result.evidence_class != EVIDENCE_CLASS
        || result.configuration_schema != CONFIGURATION_SCHEMA
        || result.configuration_sha256 != configuration_sha256
        || result.corpus.provider_id != PROVIDER_ID
        || result.corpus.archive_endpoint_id != ARCHIVE_ENDPOINT_ID
        || result.corpus.source_terms_id != SOURCE_TERMS_ID
        || result.corpus.acquisition_receipt_schema
            != configuration.corpus.acquisition_receipt_schema
        || result.corpus.acquisition_receipt_sha256
            != configuration.corpus.acquisition_receipt_sha256
        || result.corpus.manifest_sha256 != configuration.corpus.manifest_sha256
        || result.corpus.plan_id != configuration.corpus.plan_id
        || !result.corpus.object_payloads_retained
        || result.corpus.payloads_public_redistribution_authorized
        || result.native_sample_rate_hz != configuration.native_sample_rate_hz
        || result.target_sample_rate_hz != configuration.target_sample_rate_hz
        || result.frozen_edge_rule != EDGE_RULE
        || result.stage_two_authorized
        || result.warning_capability
    {
        return Err("Stage-1 result identity or safety boundary is invalid".into());
    }
    let configured = configuration
        .required_runs
        .iter()
        .find(|run| run.run_id == result.run_id)
        .ok_or("Stage-1 result names an unregistered run")?;
    if result.run_station_order != configured.station_order {
        return Err("Stage-1 result station order disagrees with configuration".into());
    }
    let expected_stations = configured
        .station_order
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    if result
        .comparison
        .stations
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>()
        != expected_stations
    {
        return Err("Stage-1 comparison contract has the wrong station set".into());
    }
    for station in result.comparison.stations.values() {
        validate_sha256(&station.station_summary_sha256)?;
        validate_sha256(&station.replay_group_summary_sha256)?;
        validate_sha256(&station.scientific_output_sha256)?;
        if station.frozen_sample_floor != configuration.candidate_valid_sample_floor_per_station
            || station.meets_station_sample_floor
                != (station.remaining_candidate_valid_samples
                    >= configuration.candidate_valid_sample_floor_per_station)
        {
            return Err("Stage-1 result carries an inconsistent candidate floor".into());
        }
    }
    for station_id in &configured.station_order {
        let expected_group = &configured_station(configuration, station_id)?.group;
        if result
            .comparison
            .stations
            .get(station_id)
            .is_none_or(|station| &station.group != expected_group)
        {
            return Err("Stage-1 result station group disagrees with configuration".into());
        }
    }
    let all_run_stations_meet_floor = !result.comparison.stations.is_empty()
        && result
            .comparison
            .stations
            .values()
            .all(|station| station.meets_station_sample_floor);
    if result.all_run_stations_meet_floor != all_run_stations_meet_floor {
        return Err("Stage-1 result carries an inconsistent run-level floor verdict".into());
    }
    validate_sha256(&result.comparison.run_schedule_sha256)?;
    validate_sha256(&result.comparison.run_decision_sha256)?;
    validate_sha256(&result.deterministic_summary_sha256)?;
    Ok(())
}

fn configured_station<'a>(
    configuration: &'a EventRichConfiguration,
    station_id: &str,
) -> Result<&'a ConfiguredStation, Box<dyn Error>> {
    configuration
        .stations
        .iter()
        .find(|station| station.station_id == station_id)
        .ok_or_else(|| format!("configuration has no station {station_id:?}").into())
}

fn result_for<'a>(
    results: &'a BTreeMap<String, ComparableStageOneResult>,
    run_id: &str,
) -> Result<&'a ComparableStageOneResult, Box<dyn Error>> {
    results
        .get(run_id)
        .ok_or_else(|| format!("missing registered result {run_id}").into())
}

fn station_contract<'a>(
    result: &'a ComparableStageOneResult,
    station_id: &str,
) -> Result<&'a StationComparisonContract, Box<dyn Error>> {
    result
        .comparison
        .stations
        .get(station_id)
        .ok_or_else(|| format!("run {} omitted station {station_id}", result.run_id).into())
}

fn parse_fdsn(value: &str) -> Result<ExpectedStreamIdentity, Box<dyn Error>> {
    let fields = value.split('.').collect::<Vec<_>>();
    if fields.len() != 4 {
        return Err("configured FDSN identity must have four dot-separated fields".into());
    }
    let location = if fields[2] == "--" { "" } else { fields[2] };
    let identity = ExpectedStreamIdentity::new(fields[0], fields[1], location, fields[3])?;
    if identity.fdsn() != value {
        return Err("configured FDSN identity is not canonical".into());
    }
    Ok(identity)
}

fn waveform_fdsn(source: &eew_ingest::WaveformSourceIdentity) -> String {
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

fn normalize_provider_key(value: &str) -> Result<(), Box<dyn Error>> {
    if value.len() > 512
        || !value.is_ascii()
        || normalize_relative_path(value)? != value.replace('\\', "/")
        || value.contains('\\')
    {
        return Err("provider object key must use canonical forward-slash components".into());
    }
    Ok(())
}

fn parse_second_precision_utc(value: &str) -> Result<i64, Box<dyn Error>> {
    fn number(bytes: &[u8], start: usize, length: usize) -> Result<u32, Box<dyn Error>> {
        let digits = bytes
            .get(start..start + length)
            .ok_or("UTC timestamp field is truncated")?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return Err("UTC timestamp field is not numeric".into());
        }
        Ok(digits
            .iter()
            .fold(0_u32, |value, digit| value * 10 + u32::from(digit - b'0')))
    }

    let bytes = value.as_bytes();
    if bytes.len() != 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return Err("acquisition completion must be second-precision UTC RFC 3339".into());
    }
    let year = number(bytes, 0, 4)?;
    let month = number(bytes, 5, 2)?;
    let day = number(bytes, 8, 2)?;
    let hour = number(bytes, 11, 2)?;
    let minute = number(bytes, 14, 2)?;
    let second = number(bytes, 17, 2)?;
    if !(1970..=2100).contains(&year)
        || !(1..=12).contains(&month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err("acquisition completion UTC is outside the supported calendar".into());
    }
    let leap = |candidate: u32| {
        candidate.is_multiple_of(4)
            && (!candidate.is_multiple_of(100) || candidate.is_multiple_of(400))
    };
    let mut month_days = [31_u32, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if leap(year) {
        month_days[1] = 29;
    }
    if day == 0 || day > month_days[usize::try_from(month - 1)?] {
        return Err("acquisition completion UTC has an invalid day".into());
    }
    let prior_year_days = (1970..year)
        .try_fold(0_u64, |days, candidate| {
            days.checked_add(if leap(candidate) { 366 } else { 365 })
        })
        .ok_or("UTC day count overflow")?;
    let prior_month_days = month_days[..usize::try_from(month - 1)?]
        .iter()
        .try_fold(0_u64, |days, count| days.checked_add(u64::from(*count)))
        .ok_or("UTC day count overflow")?;
    let days = prior_year_days
        .checked_add(prior_month_days)
        .and_then(|days| days.checked_add(u64::from(day - 1)))
        .ok_or("UTC day count overflow")?;
    let seconds = days
        .checked_mul(86_400)
        .and_then(|seconds| seconds.checked_add(u64::from(hour) * 3_600))
        .and_then(|seconds| seconds.checked_add(u64::from(minute) * 60))
        .and_then(|seconds| seconds.checked_add(u64::from(second)))
        .ok_or("UTC second count overflow")?;
    i64::try_from(
        u128::from(seconds)
            .checked_mul(1_000_000_000)
            .ok_or("UTC nanosecond count overflow")?,
    )
    .map_err(Into::into)
}

fn validate_identifier(value: &str, field: &str) -> Result<(), Box<dyn Error>> {
    if value.is_empty()
        || value.len() > 160
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(format!("{field} is not a bounded portable identifier").into());
    }
    Ok(())
}

fn validate_sha256(value: &str) -> Result<(), Box<dyn Error>> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("SHA-256 identities must be 64 lowercase hexadecimal characters".into());
    }
    Ok(())
}

fn read_bounded_file(path: &Path, maximum: u64, label: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let length = fs::metadata(path)?.len();
    if length > maximum {
        return Err(format!("{label} is {length} bytes; maximum is {maximum}").into());
    }
    let bytes = fs::read(path)?;
    if u64::try_from(bytes.len())? > maximum {
        return Err(format!("{label} grew beyond its {maximum}-byte bound while reading").into());
    }
    Ok(bytes)
}

fn refuse_file_in_git_worktree(path: &Path, label: &str) -> Result<(), Box<dyn Error>> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{label} has no parent"))?;
    if find_repository_root(parent).is_some() {
        return Err(format!("refusing to read private {label} from a Git worktree").into());
    }
    Ok(())
}

fn event_hash<T: Serialize>(domain: &[u8], value: &T) -> Result<String, Box<dyn Error>> {
    let bytes = serde_json::to_vec(value)?;
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(bytes);
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn validate_value_free_json(bytes: &[u8]) -> Result<(), Box<dyn Error>> {
    fn visit(value: &serde_json::Value) -> Result<(), Box<dyn Error>> {
        match value {
            serde_json::Value::Object(fields) => {
                for (name, value) in fields {
                    let forbidden = matches!(
                        name.as_str(),
                        "raw_document"
                            | "raw_record"
                            | "samples"
                            | "stationxml_body"
                            | "storage_relative_path"
                            | "values"
                    ) || name.ends_with("_path")
                        || name.ends_with("_root");
                    if forbidden {
                        return Err(format!(
                            "value-free result contains prohibited field {name:?}"
                        )
                        .into());
                    }
                    visit(value)?;
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    visit(value)?;
                }
            }
            serde_json::Value::String(value) => {
                let bytes = value.as_bytes();
                let windows_absolute = bytes.len() >= 3
                    && bytes[0].is_ascii_alphabetic()
                    && bytes[1] == b':'
                    && matches!(bytes[2], b'\\' | b'/');
                if windows_absolute || value.starts_with('/') || value.starts_with("\\\\") {
                    return Err("value-free result contains an absolute local path".into());
                }
            }
            _ => {}
        }
        Ok(())
    }

    visit(&serde_json::from_slice(bytes)?)
}

fn run_usage() -> String {
    concat!(
        "usage: gate_a_coverage event-rich <private-object-root> ",
        "<private-acquisition-receipt> <run-configuration-json> ",
        "<run-configuration-sha256> <registered-run-id>"
    )
    .to_owned()
}

fn evaluation_usage() -> String {
    concat!(
        "usage: gate_a_coverage event-rich-evaluate <run-configuration-json> ",
        "<run-configuration-sha256> <stage-1-result-1> <stage-1-result-2> ",
        "<stage-1-result-3> <stage-1-result-4>"
    )
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
    use serde_json::json;

    struct SyntheticRunFixture {
        _directory: tempfile::TempDir,
        object_root: PathBuf,
        receipt_path: PathBuf,
        configuration_path: PathBuf,
        configuration_sha256: String,
    }

    fn assert_stage_two_hash_contract(value: &serde_json::Value) -> Result<(), Box<dyn Error>> {
        match value {
            serde_json::Value::Object(fields) => {
                for (name, value) in fields {
                    if name.ends_with("_sha256") {
                        match value {
                            serde_json::Value::String(text) => {
                                validate_sha256(text).map_err(|error| {
                                    format!("Stage-2 field {name} is invalid: {error}")
                                })?
                            }
                            serde_json::Value::Null => {}
                            _ => {
                                return Err(format!(
                                    "Stage-2 field {name} is not canonical hexadecimal"
                                )
                                .into());
                            }
                        }
                    } else {
                        assert_stage_two_hash_contract(value)?;
                    }
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    assert_stage_two_hash_contract(value)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn assert_stage_two_utc_contract(value: &serde_json::Value) -> Result<(), Box<dyn Error>> {
        match value {
            serde_json::Value::Object(fields) => {
                for (name, value) in fields {
                    if name.ends_with("_utc") {
                        if !value.is_null()
                            && !value.as_i64().is_some_and(|nanos| {
                                (0..=4_102_444_800_000_000_000).contains(&nanos)
                            })
                        {
                            return Err(format!(
                                "Stage-2 field {name} is not exact Unix nanoseconds"
                            )
                            .into());
                        }
                    } else {
                        assert_stage_two_utc_contract(value)?;
                    }
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    assert_stage_two_utc_contract(value)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    #[test]
    fn separate_metadata_receipt_requires_development_and_an_earlier_bound_time() {
        let mut configuration = test_configuration();
        configuration.corpus.metadata_acquisition_receipt_sha256 = Some("c".repeat(64));
        configuration.corpus.metadata_server_receipt_unix_nanos -= 1_000_000_000;
        let identities = (CONFIGURATION_SCHEMA, RUNNER_IDENTITY, RESULT_SCHEMA);
        assert!(validate_configuration_with_identities(&configuration, false, identities).is_err());
        assert!(validate_configuration_with_identities(&configuration, true, identities).is_ok());
        configuration.corpus.metadata_acquisition_receipt_sha256 = Some("invalid".to_owned());
        assert!(validate_configuration_with_identities(&configuration, true, identities).is_err());
        configuration.corpus.metadata_acquisition_receipt_sha256 = Some("c".repeat(64));
        configuration.corpus.metadata_server_receipt_unix_nanos += 2_000_000_000;
        assert!(validate_configuration_with_identities(&configuration, true, identities).is_err());
        configuration.corpus.metadata_server_receipt_unix_nanos -= 2_000_000_000;
        configuration.corpus.metadata_acquisition_receipt_sha256 = None;
        assert!(validate_configuration_with_identities(&configuration, true, identities).is_err());
    }

    #[test]
    fn metadata_receipt_union_requires_hash_chain_identity_time_and_disjoint_objects()
    -> Result<(), Box<dyn Error>> {
        for failure in [
            "none",
            "missing",
            "unexpected",
            "hash",
            "parent",
            "plan",
            "time",
            "duplicate",
        ] {
            let fixture = synthetic_run_fixture()?;
            let mut configuration: EventRichConfiguration =
                serde_json::from_slice(&fs::read(&fixture.configuration_path)?)?;
            let mut current: serde_json::Value =
                serde_json::from_slice(&fs::read(&fixture.receipt_path)?)?;
            let mut metadata = current.clone();
            let keys = configuration
                .stations
                .iter()
                .map(|s| s.stationxml_key.as_str())
                .collect::<BTreeSet<_>>();
            let all = current["objects"]
                .as_array()
                .ok_or("fixture objects")?
                .clone();
            let original_count = all.len();
            current["objects"] = json!(
                all.iter()
                    .filter(|o| !keys.contains(o["key"].as_str().unwrap_or_default()))
                    .collect::<Vec<_>>()
            );
            metadata["objects"] = json!(
                all.iter()
                    .filter(|o| keys.contains(o["key"].as_str().unwrap_or_default()))
                    .collect::<Vec<_>>()
            );
            assert!(
                !metadata["objects"]
                    .as_array()
                    .ok_or("metadata objects")?
                    .is_empty()
            );
            metadata["completed_at_utc"] = json!("2027-01-15T07:59:59Z");
            configuration.corpus.metadata_server_receipt_unix_nanos -= 1_000_000_000;
            match failure {
                "plan" => metadata["plan_id"] = json!("unrelated-plan"),
                "time" => metadata["completed_at_utc"] = current["completed_at_utc"].clone(),
                "duplicate" => {
                    let repeated = current["objects"][0].clone();
                    metadata["objects"]
                        .as_array_mut()
                        .ok_or("metadata objects")?
                        .push(repeated);
                }
                _ => {}
            }
            let metadata_path = fixture.receipt_path.with_file_name("metadata-receipt.json");
            let bytes = serde_json::to_vec(&metadata)?;
            let hash = sha256_hex(&bytes);
            fs::write(&metadata_path, &bytes)?;
            configuration.corpus.metadata_acquisition_receipt_sha256 = Some(hash.clone());
            current["prior_receipt_sha256"] = json!(if failure == "parent" {
                "0".repeat(64)
            } else {
                hash
            });
            let bytes = serde_json::to_vec(&current)?;
            configuration.corpus.acquisition_receipt_sha256 = sha256_hex(&bytes);
            fs::write(&fixture.receipt_path, bytes)?;
            if failure == "hash" {
                fs::write(&metadata_path, b"changed receipt")?;
            }
            if failure == "unexpected" {
                configuration.corpus.metadata_acquisition_receipt_sha256 = None;
            }
            let result = verify_event_rich_receipt_with_metadata(
                &fixture.receipt_path,
                &configuration,
                (failure != "missing").then_some(metadata_path.as_path()),
            );
            if failure == "none" {
                assert_eq!(result?.objects.len(), original_count);
                assert!(verify_event_rich_receipt(&fixture.receipt_path, &configuration).is_err());
            } else {
                assert!(result.is_err(), "unbound receipt case {failure} must fail");
            }
        }
        Ok(())
    }

    fn test_configuration() -> EventRichConfiguration {
        let intervals = vec![ConfiguredInterval {
            interval_id: "window_01".to_owned(),
            start_unix_nanos: 1_500_000_000_000_000_000,
            end_exclusive_unix_nanos: 1_500_000_900_000_000_000,
        }];
        let station = |station_id: &str, group: &str, location: &str, family: &str| {
            let channel = |suffix: char, role| ConfiguredStream {
                fdsn: format!("CI.{station_id}.{location}.{family}{suffix}"),
                role,
                objects: vec![ConfiguredWaveformObject {
                    interval_id: "window_01".to_owned(),
                    key: format!("continuous/{station_id}/{family}{suffix}.ms"),
                    content_sha256: match suffix {
                        'Z' => "1".repeat(64),
                        'N' => "2".repeat(64),
                        _ => "3".repeat(64),
                    },
                }],
            };
            ConfiguredStation {
                station_id: station_id.to_owned(),
                group: group.to_owned(),
                stationxml_key: format!("stationxml/{station_id}.xml"),
                stationxml_sha256: if station_id == "AAA" {
                    "4".repeat(64)
                } else {
                    "5".repeat(64)
                },
                phase_nanos: 0,
                sample_rate_hz: 100,
                streams: vec![
                    channel('Z', ConfiguredRole::Vertical),
                    channel('N', ConfiguredRole::NorthHorizontal),
                    channel('E', ConfiguredRole::EastHorizontal),
                ],
            }
        };
        EventRichConfiguration {
            schema_version: CONFIGURATION_SCHEMA.to_owned(),
            runner_identity: RUNNER_IDENTITY.to_owned(),
            result_schema: RESULT_SCHEMA.to_owned(),
            evidence_class: EVIDENCE_CLASS.to_owned(),
            corpus: ConfiguredCorpus {
                acquisition_receipt_schema: RECEIPT_SCHEMA.to_owned(),
                acquisition_receipt_sha256: "a".repeat(64),
                metadata_acquisition_receipt_sha256: None,
                manifest_sha256: "b".repeat(64),
                plan_id: "test-plan-v1".to_owned(),
                acquisition_completed_at_utc: "2027-01-15T08:00:00Z".to_owned(),
                metadata_server_receipt_unix_nanos: 1_800_000_000_000_000_000,
            },
            native_sample_rate_hz: 100,
            target_sample_rate_hz: 50,
            candidate_valid_sample_floor_per_station: 30_000,
            frozen_edge_rule: EDGE_RULE.to_owned(),
            maximum_result_bytes: MAX_RESULT_BYTES,
            intervals,
            stations: vec![
                station("AAA", "CI.AAA.--.HN", "--", "HN"),
                station("BBB", "CI.BBB.00.HH", "00", "HH"),
            ],
            required_runs: vec![
                ConfiguredRun {
                    run_id: "AAA_isolated".to_owned(),
                    station_order: vec!["AAA".to_owned()],
                },
                ConfiguredRun {
                    run_id: "BBB_isolated".to_owned(),
                    station_order: vec!["BBB".to_owned()],
                },
                ConfiguredRun {
                    run_id: "AAA_then_BBB".to_owned(),
                    station_order: vec!["AAA".to_owned(), "BBB".to_owned()],
                },
                ConfiguredRun {
                    run_id: "BBB_then_AAA".to_owned(),
                    station_order: vec!["BBB".to_owned(), "AAA".to_owned()],
                },
            ],
            claim_limits: ConfiguredClaimLimits {
                detector_threshold_tuning: false,
                detector_or_picker_selection: false,
                protected_comparison: false,
                captured_or_modeled_latency: false,
                warning_time: false,
                warning_capability: false,
                operational_qualification: false,
            },
        }
    }

    fn synthetic_stationxml_with_unit(station: &ConfiguredStation, input_unit: &str) -> String {
        let channel_xml = station
            .streams
            .iter()
            .map(|stream| {
                let identity = parse_fdsn(&stream.fdsn).expect("synthetic FDSN identity");
                let location = if identity.location() == "--" {
                    ""
                } else {
                    identity.location()
                };
                let (azimuth, dip) = match stream.role {
                    ConfiguredRole::Vertical => (0.0, -90.0),
                    ConfiguredRole::NorthHorizontal => (0.0, 0.0),
                    ConfiguredRole::EastHorizontal => (90.0, 0.0),
                };
                format!(
                    r#"<Channel code="{}" locationCode="{location}" startDate="2017-01-01T00:00:00Z">
  <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip><SampleRate>100</SampleRate>
  <Response>
    <InstrumentSensitivity><Value>2000</Value><Frequency>10</Frequency>
      <InputUnits><Name>{input_unit}</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
    </InstrumentSensitivity>
    <Stage number="1"><PolesZeros>
      <InputUnits><Name>{input_unit}</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits>
      <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
      <NormalizationFactor>1.0007860909905932</NormalizationFactor>
      <NormalizationFrequency>10</NormalizationFrequency>
      <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
      <Zero number="1"><Real>0</Real><Imaginary>0</Imaginary></Zero>
      <Pole number="2"><Real>-8.884</Real><Imaginary>-8.887</Imaginary></Pole>
      <Pole number="3"><Real>-8.884</Real><Imaginary>8.887</Imaginary></Pole>
    </PolesZeros><StageGain><Value>2</Value><Frequency>10</Frequency></StageGain></Stage>
    <Stage number="2"><PolesZeros>
      <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
      <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
      <NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency>
    </PolesZeros><StageGain><Value>1000</Value><Frequency>10</Frequency></StageGain></Stage>
  </Response>
</Channel>"#,
                    identity.channel()
                )
            })
            .collect::<Vec<_>>()
            .join("");
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>event-rich-synthetic-gate</Source><Created>2017-01-01T00:00:00Z</Created>
  <Network code="CI" startDate="2017-01-01T00:00:00Z">
    <Station code="{}" startDate="2017-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
      <Site><Name>Synthetic event-rich gate</Name></Site>{channel_xml}
    </Station>
  </Network>
</FDSNStationXML>"#,
            station.station_id
        )
    }

    fn synthetic_bounded_full_stationxml(station: &ConfiguredStation) -> String {
        let channel_xml = station
            .streams
            .iter()
            .map(|stream| {
                let identity = parse_fdsn(&stream.fdsn).expect("synthetic FDSN identity");
                let location = if identity.location() == "--" {
                    ""
                } else {
                    identity.location()
                };
                let (azimuth, dip) = match stream.role {
                    ConfiguredRole::Vertical => (0.0, -90.0),
                    ConfiguredRole::NorthHorizontal => (0.0, 0.0),
                    ConfiguredRole::EastHorizontal => (90.0, 0.0),
                };
                format!(
                    r#"<Channel code="{}" locationCode="{location}" startDate="2017-01-01T00:00:00Z">
  <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip><SampleRate>100</SampleRate>
  <Response>
    <InstrumentSensitivity><Value>2000</Value><Frequency>1</Frequency>
      <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
    </InstrumentSensitivity>
    <Stage number="1"><PolesZeros>
      <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits>
      <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
      <NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency>
      <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
      <Zero number="1"><Real>0</Real><Imaginary>0</Imaginary></Zero>
      <Zero number="2"><Real>-0.02</Real><Imaginary>0</Imaginary></Zero>
      <Zero number="3"><Real>-0.02</Real><Imaginary>0</Imaginary></Zero>
      <Pole number="0"><Real>-0.015</Real><Imaginary>-0.015</Imaginary></Pole>
      <Pole number="1"><Real>-0.015</Real><Imaginary>0.015</Imaginary></Pole>
      <Pole number="2"><Real>-0.02</Real><Imaginary>0</Imaginary></Pole>
      <Pole number="3"><Real>-0.03</Real><Imaginary>0</Imaginary></Pole>
      <Pole number="4"><Real>-35</Real><Imaginary>-70</Imaginary></Pole>
      <Pole number="5"><Real>-35</Real><Imaginary>70</Imaginary></Pole>
    </PolesZeros><StageGain><Value>2</Value><Frequency>1</Frequency></StageGain></Stage>
    <Stage number="2"><FIR>
      <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
      <Symmetry>NONE</Symmetry>
      <NumeratorCoefficient i="0">0.02</NumeratorCoefficient>
      <NumeratorCoefficient i="1">-0.03</NumeratorCoefficient>
      <NumeratorCoefficient i="2">0.05</NumeratorCoefficient>
      <NumeratorCoefficient i="3">0.78</NumeratorCoefficient>
      <NumeratorCoefficient i="4">0.25</NumeratorCoefficient>
      <NumeratorCoefficient i="5">-0.10</NumeratorCoefficient>
      <NumeratorCoefficient i="6">0.04</NumeratorCoefficient>
      <NumeratorCoefficient i="7">-0.02</NumeratorCoefficient>
      <NumeratorCoefficient i="8">0.01</NumeratorCoefficient>
    </FIR><Decimation><InputSampleRate>100</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0.03</Delay><Correction>0.02</Correction></Decimation>
      <StageGain><Value>1000</Value><Frequency>1</Frequency></StageGain></Stage>
  </Response>
</Channel>"#,
                    identity.channel()
                )
            })
            .collect::<Vec<_>>()
            .join("");
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>event-rich-bounded-full-stage-two</Source><Created>2017-01-01T00:00:00Z</Created>
  <Network code="CI" startDate="2017-01-01T00:00:00Z">
    <Station code="{}" startDate="2017-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
      <Site><Name>Synthetic bounded-full Stage 2</Name></Site>{channel_xml}
    </Station>
  </Network>
</FDSNStationXML>"#,
            station.station_id
        )
    }

    fn synthetic_waveform(
        stream: &ConfiguredStream,
        interval_day: u16,
        phase_nanos: u32,
        partial_edge_window: bool,
    ) -> Result<Vec<u8>, Box<dyn Error>> {
        let identity = parse_fdsn(&stream.fdsn)?;
        let mut bytes = Vec::new();
        let record_count = if partial_edge_window { 4 } else { 3 };
        for record_index in 0_u8..record_count {
            let sample_count = match record_index {
                0 if partial_edge_window => 199,
                1 if partial_edge_window => 150,
                2 if partial_edge_window => 20,
                1 => 100,
                _ => 200,
            };
            let samples = (0_i32..sample_count)
                .map(|index| {
                    let pulse = if record_index == 1 && index >= 35 {
                        500
                    } else {
                        0
                    };
                    index % 11 - 5 + pulse
                })
                .collect::<Vec<_>>();
            let (day, hour, minute, second, nanosecond) = match record_index {
                0 => (interval_day - 1, 23, 59, 59, phase_nanos),
                1 => (interval_day, 0, 0, 1, phase_nanos),
                2 if partial_edge_window => (
                    interval_day,
                    0,
                    0,
                    2,
                    phase_nanos
                        .checked_add(500_000_000)
                        .ok_or("synthetic typed record phase overflow")?,
                ),
                _ if partial_edge_window => (
                    interval_day,
                    0,
                    0,
                    2,
                    phase_nanos
                        .checked_add(800_000_000)
                        .ok_or("synthetic typed record phase overflow")?,
                ),
                _ => (interval_day, 0, 0, 2, phase_nanos),
            };
            let record = MseedRecord::new_v3()
                .with_nslc(
                    identity.network(),
                    identity.station(),
                    identity.location(),
                    identity.channel(),
                )
                .with_start_time(NanoTime {
                    year: 2017,
                    day,
                    hour,
                    minute,
                    second,
                    nanosecond,
                })
                .with_sample_rate(100.0)
                .with_encoding(EncodingFormat::Int32)
                .with_samples(Samples::Int(samples));
            bytes.extend(encode(&record)?);
        }
        Ok(bytes)
    }

    fn synthetic_stage_two_waveform(
        stream: &ConfiguredStream,
        interval_day: u16,
        phase_nanos: u32,
        nyquist: bool,
    ) -> Result<Vec<u8>, Box<dyn Error>> {
        let identity = parse_fdsn(&stream.fdsn)?;
        let channel_seed = i32::from(identity.channel().as_bytes()[2]);
        let mut bytes = Vec::new();
        for record_index in 0_u32..450 {
            let elapsed_seconds = record_index * 2;
            let minute = u8::try_from(elapsed_seconds / 60)?;
            let second = u8::try_from(elapsed_seconds % 60)?;
            let samples = (0_i32..200)
                .map(|index| {
                    let global = i32::try_from(record_index).unwrap_or_default() * 200 + index;
                    let burst = if nyquist && (6_000..6_400).contains(&global) {
                        // Authored post-warmup burst exercises nonempty product lineage.
                        // Keep old fixtures and all detector thresholds unchanged.
                        if global % 14 < 7 { 100_000 } else { -100_000 }
                    } else {
                        0
                    };
                    ((global * (channel_seed % 13 + 3)) % 2_000) - 1_000 + burst
                })
                .collect::<Vec<_>>();
            let record = MseedRecord::new_v3()
                .with_nslc(
                    identity.network(),
                    identity.station(),
                    identity.location(),
                    identity.channel(),
                )
                .with_start_time(NanoTime {
                    year: 2017,
                    day: interval_day,
                    hour: 0,
                    minute,
                    second,
                    nanosecond: phase_nanos,
                })
                .with_sample_rate(100.0)
                .with_encoding(EncodingFormat::Int32)
                .with_samples(Samples::Int(samples));
            bytes.extend(encode(&record)?);
        }
        Ok(bytes)
    }

    fn synthetic_stage_two_fixture() -> Result<SyntheticRunFixture, Box<dyn Error>> {
        synthetic_stage_two_fixture_with_nyquist(false)
    }

    fn synthetic_stage_two_fixture_with_nyquist(
        nyquist: bool,
    ) -> Result<SyntheticRunFixture, Box<dyn Error>> {
        let fixture = synthetic_run_fixture()?;
        let mut configuration: EventRichConfiguration =
            serde_json::from_slice(&fs::read(&fixture.configuration_path)?)?;
        configuration.intervals = vec![
            ConfiguredInterval {
                interval_id: "window_01".to_owned(),
                start_unix_nanos: 1_484_006_401_000_000_000,
                end_exclusive_unix_nanos: 1_484_007_299_000_000_000,
            },
            ConfiguredInterval {
                interval_id: "window_02".to_owned(),
                start_unix_nanos: 1_484_092_801_000_000_000,
                end_exclusive_unix_nanos: 1_484_093_699_000_000_000,
            },
        ];
        let synthetic_intervals = configuration.intervals.clone();
        let mut receipt_objects = Vec::new();
        for station in &mut configuration.stations {
            let stationxml = if nyquist {
                synthetic_nyquist_stationxml(station)?
            } else {
                synthetic_bounded_full_stationxml(station)
            }
            .into_bytes();
            station.stationxml_sha256 = sha256_hex(&stationxml);
            receipt_objects.push(write_synthetic_object(
                &fixture.object_root,
                &station.stationxml_key,
                &stationxml,
            )?);
            for stream in &mut station.streams {
                let mut objects = Vec::new();
                for (index, interval) in synthetic_intervals.iter().enumerate() {
                    let key = format!(
                        "continuous/{}/{}-stage-two-{}.ms",
                        station.station_id, stream.fdsn, interval.interval_id
                    );
                    let waveform = synthetic_stage_two_waveform(
                        stream,
                        u16::try_from(10 + index)?,
                        u32::try_from(index)?,
                        nyquist,
                    )?;
                    let content_sha256 = sha256_hex(&waveform);
                    receipt_objects.push(write_synthetic_object(
                        &fixture.object_root,
                        &key,
                        &waveform,
                    )?);
                    objects.push(ConfiguredWaveformObject {
                        interval_id: interval.interval_id.clone(),
                        key,
                        content_sha256,
                    });
                }
                stream.objects = objects;
            }
        }
        let receipt = serde_json::json!({
            "schema_version": RECEIPT_SCHEMA,
            "plan_id": configuration.corpus.plan_id,
            "manifest_sha256": configuration.corpus.manifest_sha256,
            "bucket": SCEDC_BUCKET,
            "region": SCEDC_REGION,
            "host": SCEDC_HOST,
            "completed_at_utc": configuration.corpus.acquisition_completed_at_utc,
            "objects": receipt_objects,
            "object_payloads_retained": true,
            "payloads_public_redistribution_authorized": false,
            "warning_capability": false
        });
        let receipt_bytes = serde_json::to_vec_pretty(&receipt)?;
        configuration.corpus.acquisition_receipt_sha256 = sha256_hex(&receipt_bytes);
        fs::write(&fixture.receipt_path, receipt_bytes)?;
        let configuration_bytes = serde_json::to_vec_pretty(&configuration)?;
        let configuration_sha256 = sha256_hex(&configuration_bytes);
        fs::write(&fixture.configuration_path, configuration_bytes)?;
        Ok(SyntheticRunFixture {
            _directory: fixture._directory,
            object_root: fixture.object_root,
            receipt_path: fixture.receipt_path,
            configuration_path: fixture.configuration_path,
            configuration_sha256,
        })
    }

    fn synthetic_nyquist_stationxml(station: &ConfiguredStation) -> Result<String, Box<dyn Error>> {
        // Reuse authored v3 roots, never private provider metadata.
        let reference: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/scipy-response-correction/v3/reference.json"
        ))?;
        let mut roots = String::new();
        for (name, key) in [("Zero", "sensor_zeros"), ("Pole", "sensor_poles")] {
            for (index, root) in reference["configuration"][key]
                .as_array()
                .ok_or("missing authored roots")?
                .iter()
                .enumerate()
            {
                roots.push_str(&format!(
                    "<{name} number=\"{index}\"><Real>{}</Real><Imaginary>{}</Imaginary></{name}>",
                    root[0], root[1]
                ));
            }
        }
        let document = synthetic_bounded_full_stationxml(station);
        let mut remaining = document.as_str();
        let mut output = String::new();
        while let Some(first) = remaining.find("<Zero number=\"0\">") {
            output.push_str(&remaining[..first]);
            output.push_str(&roots);
            let end = remaining[first..]
                .find("</PolesZeros>")
                .ok_or("missing authored PZ end")?
                + first;
            remaining = &remaining[end..];
        }
        output.push_str(remaining);
        Ok(output)
    }

    fn write_synthetic_object(
        root: &Path,
        key: &str,
        bytes: &[u8],
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        let path = root.join(key);
        fs::create_dir_all(path.parent().ok_or("synthetic object has no parent")?)?;
        fs::write(&path, bytes)?;
        Ok(serde_json::json!({
            "key": key,
            "status": "retrieved",
            "received_size_bytes": bytes.len(),
            "content_sha256": sha256_hex(bytes),
            "storage_relative_path": key,
            "source_terms_id": SOURCE_TERMS_ID,
            "storage_namespace": STORAGE_NAMESPACE
        }))
    }

    fn synthetic_run_fixture() -> Result<SyntheticRunFixture, Box<dyn Error>> {
        synthetic_run_fixture_with_units(false, false)
    }

    fn synthetic_typed_run_fixture() -> Result<SyntheticRunFixture, Box<dyn Error>> {
        synthetic_run_fixture_with_units(true, true)
    }

    fn synthetic_run_fixture_with_units(
        typed_units: bool,
        partial_edge_window: bool,
    ) -> Result<SyntheticRunFixture, Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let object_root = directory.path().join("objects");
        fs::create_dir(&object_root)?;
        let mut configuration = test_configuration();
        configuration.intervals = vec![
            ConfiguredInterval {
                interval_id: "window_01".to_owned(),
                start_unix_nanos: 1_484_006_400_000_000_000,
                end_exclusive_unix_nanos: 1_484_006_403_000_000_000,
            },
            ConfiguredInterval {
                interval_id: "window_02".to_owned(),
                start_unix_nanos: 1_484_092_800_000_000_000,
                end_exclusive_unix_nanos: 1_484_092_803_000_000_000,
            },
        ];
        let synthetic_intervals = configuration.intervals.clone();
        let mut receipt_objects = Vec::new();
        for station in &mut configuration.stations {
            let input_unit = if typed_units && station.station_id == "AAA" {
                "M/S**2"
            } else {
                "M/S"
            };
            let stationxml = synthetic_stationxml_with_unit(station, input_unit).into_bytes();
            station.stationxml_sha256 = sha256_hex(&stationxml);
            receipt_objects.push(write_synthetic_object(
                &object_root,
                &station.stationxml_key,
                &stationxml,
            )?);
            for stream in &mut station.streams {
                let base_key = stream.objects[0]
                    .key
                    .strip_suffix(".ms")
                    .ok_or("synthetic waveform key has no suffix")?
                    .to_owned();
                let mut objects = Vec::new();
                for (index, interval) in synthetic_intervals.iter().enumerate() {
                    let interval_day = u16::try_from(10 + index)?;
                    let waveform = synthetic_waveform(
                        stream,
                        interval_day,
                        u32::try_from(index)?,
                        partial_edge_window,
                    )?;
                    let key = format!("{base_key}-{}.ms", interval.interval_id);
                    let content_sha256 = sha256_hex(&waveform);
                    receipt_objects.push(write_synthetic_object(&object_root, &key, &waveform)?);
                    objects.push(ConfiguredWaveformObject {
                        interval_id: interval.interval_id.clone(),
                        key,
                        content_sha256,
                    });
                }
                stream.objects = objects;
            }
        }
        let receipt = serde_json::json!({
            "schema_version": RECEIPT_SCHEMA,
            "plan_id": configuration.corpus.plan_id,
            "manifest_sha256": configuration.corpus.manifest_sha256,
            "bucket": SCEDC_BUCKET,
            "region": SCEDC_REGION,
            "host": SCEDC_HOST,
            "completed_at_utc": configuration.corpus.acquisition_completed_at_utc,
            "objects": receipt_objects,
            "object_payloads_retained": true,
            "payloads_public_redistribution_authorized": false,
            "warning_capability": false
        });
        let receipt_bytes = serde_json::to_vec_pretty(&receipt)?;
        configuration.corpus.acquisition_receipt_sha256 = sha256_hex(&receipt_bytes);
        let receipt_path = directory.path().join("acquisition-receipt.json");
        fs::write(&receipt_path, receipt_bytes)?;
        let configuration_bytes = serde_json::to_vec_pretty(&configuration)?;
        let configuration_sha256 = sha256_hex(&configuration_bytes);
        let configuration_path = directory.path().join("run-configuration.json");
        fs::write(&configuration_path, configuration_bytes)?;
        Ok(SyntheticRunFixture {
            _directory: directory,
            object_root,
            receipt_path,
            configuration_path,
            configuration_sha256,
        })
    }

    fn fixture_run_arguments(fixture: &SyntheticRunFixture, run_id: &str) -> Vec<String> {
        vec![
            fixture.object_root.display().to_string(),
            fixture.receipt_path.display().to_string(),
            fixture.configuration_path.display().to_string(),
            fixture.configuration_sha256.clone(),
            run_id.to_owned(),
        ]
    }

    #[test]
    fn physical_development_export_retains_values_lineage_and_explicit_claim_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export(physical_development::CONFIGURATION_IDENTITIES)
    }

    #[test]
    fn physical_development_export_v2_retains_values_lineage_and_claim_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export(physical_development::CONFIGURATION_IDENTITIES_V2)
    }

    #[test]
    fn physical_development_export_v3_retains_values_lineage_and_claim_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export(physical_development::CONFIGURATION_IDENTITIES_V3)
    }

    #[test]
    fn physical_development_export_v4_retains_values_lineage_and_claim_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export(physical_development::CONFIGURATION_IDENTITIES_V4)
    }

    #[test]
    fn physical_development_export_v5_retains_values_lineage_and_claim_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export(physical_development::CONFIGURATION_IDENTITIES_V5)
    }

    #[test]
    fn physical_development_export_v6_retains_values_lineage_and_claim_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export(physical_development::CONFIGURATION_IDENTITIES_V6)
    }

    fn check_physical_development_export(
        identity: (&str, &str, &str),
    ) -> Result<(), Box<dyn Error>> {
        check_physical_development_export_mode(identity, PhysicalExportTestMode::Values)
    }

    #[test]
    fn physical_station_consumer_check_preserves_export_and_admission_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export_mode(
            physical_development::CONFIGURATION_IDENTITIES_V5,
            PhysicalExportTestMode::InputCheck,
        )
    }

    #[test]
    fn physical_station_consumer_v6_checks_exact_consumed_bits_and_masks()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export_mode(
            physical_development::CONFIGURATION_IDENTITIES_V6,
            PhysicalExportTestMode::InputCheck,
        )
    }

    #[test]
    fn physical_station_products_preserve_export_products_and_admission_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export_mode(
            physical_development::CONFIGURATION_IDENTITIES_V5,
            PhysicalExportTestMode::Products,
        )
    }

    #[test]
    fn physical_station_products_v6_preserve_export_products_and_admission_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export_mode(
            physical_development::CONFIGURATION_IDENTITIES_V6,
            PhysicalExportTestMode::Products,
        )
    }

    #[test]
    fn physical_station_diagnostics_preserve_products_and_admission_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export_mode(
            physical_development::CONFIGURATION_IDENTITIES_V5,
            PhysicalExportTestMode::Diagnostics,
        )
    }

    #[test]
    fn physical_station_diagnostics_v6_preserve_products_and_admission_limits()
    -> Result<(), Box<dyn Error>> {
        check_physical_development_export_mode(
            physical_development::CONFIGURATION_IDENTITIES_V6,
            PhysicalExportTestMode::Diagnostics,
        )
    }

    #[derive(Clone, Copy, PartialEq)]
    enum PhysicalExportTestMode {
        Values,
        InputCheck,
        Products,
        Diagnostics,
    }

    fn check_physical_development_export_mode(
        identity: (&str, &str, &str),
        mode: PhysicalExportTestMode,
    ) -> Result<(), Box<dyn Error>> {
        let run_export = |arguments: std::vec::IntoIter<String>| match mode {
            PhysicalExportTestMode::Values => physical_development::export(arguments),
            PhysicalExportTestMode::InputCheck => {
                physical_development::export_with_station_check(arguments)
            }
            PhysicalExportTestMode::Products => {
                physical_development::export_station_products(arguments)
            }
            PhysicalExportTestMode::Diagnostics => {
                physical_development::export_station_diagnostics(arguments)
            }
        };
        {
            let fixture = synthetic_stage_two_fixture_with_nyquist(
                identity == physical_development::CONFIGURATION_IDENTITIES_V6,
            )?;
            let mut configuration: EventRichConfiguration =
                serde_json::from_slice(&fs::read(&fixture.configuration_path)?)?;
            configuration.schema_version = identity.0.to_owned();
            configuration.runner_identity = identity.1.to_owned();
            configuration.result_schema = identity.2.to_owned();
            configuration.intervals.truncate(1);
            configuration.intervals[0].end_exclusive_unix_nanos =
                configuration.intervals[0].start_unix_nanos + 120_000_000_000;
            for station in &mut configuration.stations {
                for stream in &mut station.streams {
                    stream.objects.truncate(1);
                }
            }
            assert!(validate_configuration(&configuration).is_err());
            assert!(validate_configuration_scoped(&configuration, true).is_err());
            let configuration_bytes = serde_json::to_vec(&configuration)?;
            fs::write(&fixture.configuration_path, &configuration_bytes)?;
            let request = serde_json::json!({"schema_version":"eew.scedc-corpus-plan.request/1","stage":"gate_a_development",
            "plan_id":configuration.corpus.plan_id,"days":["2017-010"],
            "stations":configuration.stations.iter().map(|s| serde_json::json!({"station":s.station_id,
                "location":s.streams[0].fdsn.split('.').nth(2),"split_role":"development",
                "channels":s.streams.iter().map(|stream|stream.fdsn.split('.').nth(3)).collect::<Vec<_>>() })).collect::<Vec<_>>()});
            let request_path = fixture._directory.path().join("development-request.json");
            let request_bytes = serde_json::to_vec(&request)?;
            fs::write(&request_path, &request_bytes)?;
            let output = fixture._directory.path().join("physical-development.json");
            let mut arguments = vec![
                fixture.object_root.display().to_string(),
                fixture.receipt_path.display().to_string(),
                fixture.configuration_path.display().to_string(),
                sha256_hex(&configuration_bytes),
                request_path.display().to_string(),
                sha256_hex(&request_bytes),
                output.display().to_string(),
            ];
            run_export(arguments.clone().into_iter())?;
            let bytes = fs::read(&output)?;
            let mut result: serde_json::Value = serde_json::from_slice(&bytes)?;
            if mode == PhysicalExportTestMode::InputCheck {
                assert_eq!(
                    result["schema_version"],
                    "eew.physical-station-input-development-check/1"
                );
                assert_eq!(result["consumer_identity"], "eew-station/frame-to-pick/5");
                assert_eq!(result["pass"], true);
                assert_eq!(result["scientific_qualification"], false);
                assert_eq!(result["warning_capability"], false);
                let checks = result["station_input_checks"]
                    .as_array()
                    .ok_or("missing consumer checks")?;
                assert_eq!(checks.len(), 1);
                assert_eq!(checks[0]["pass"], true);
                assert!(
                    checks[0]["valid_vertical_values"]
                        .as_u64()
                        .ok_or("missing valid count")?
                        > 0
                );
                assert!(
                    checks[0]["invalid_values_skipped"]
                        .as_u64()
                        .ok_or("missing excluded count")?
                        > 0
                );
                assert_eq!(checks[0]["statistics"]["candidates"], 0);
                assert_eq!(checks[0]["statistics"]["picks"], 0);
                result = result["physical_export"].take();
            }
            if matches!(
                mode,
                PhysicalExportTestMode::Products | PhysicalExportTestMode::Diagnostics
            ) {
                check_physical_station_product_result(
                    &result,
                    mode == PhysicalExportTestMode::Diagnostics,
                )?;
                result = result["physical_export"].take();
                let mut baseline_arguments = arguments.clone();
                baseline_arguments[6] = fixture
                    ._directory
                    .path()
                    .join("values-baseline.json")
                    .display()
                    .to_string();
                physical_development::export(baseline_arguments.into_iter())?;
                let baseline: serde_json::Value = serde_json::from_slice(&fs::read(
                    fixture._directory.path().join("values-baseline.json"),
                )?)?;
                assert_eq!(result, baseline);
                let mut unsupported = configuration.clone();
                let previous = physical_development::CONFIGURATION_IDENTITIES_V4;
                unsupported.schema_version = previous.0.to_owned();
                unsupported.runner_identity = previous.1.to_owned();
                unsupported.result_schema = previous.2.to_owned();
                let unsupported_bytes = serde_json::to_vec(&unsupported)?;
                fs::write(&fixture.configuration_path, &unsupported_bytes)?;
                let mut unsupported_arguments = arguments.clone();
                unsupported_arguments[3] = sha256_hex(&unsupported_bytes);
                unsupported_arguments[6] = fixture
                    ._directory
                    .path()
                    .join("unsupported.json")
                    .display()
                    .to_string();
                assert!(
                    run_export(unsupported_arguments.into_iter())
                        .unwrap_err()
                        .to_string()
                        .contains("configuration /5")
                );
                assert!(!fixture._directory.path().join("unsupported.json").exists());
                fs::write(&fixture.configuration_path, &configuration_bytes)?;
            }
            assert_eq!(result["schema_version"], identity.2);
            if physical_development::uses_admitted_continuity(&configuration) {
                assert_eq!(
                    result["readiness_segment_profile"],
                    "admitted_precision_continuity_v2"
                );
            } else {
                assert!(result.get("readiness_segment_profile").is_none());
            }
            if identity != physical_development::CONFIGURATION_IDENTITIES {
                let (profile, correction_identity) =
                    if identity == physical_development::CONFIGURATION_IDENTITIES_V5 {
                        (
                            "compensated_anchor_v5",
                            eew_core::CAUSAL_RESPONSE_CORRECTION_COMPENSATED_IDENTITY,
                        )
                    } else if identity == physical_development::CONFIGURATION_IDENTITIES_V6 {
                        (
                            "nyquist_regularized_v6",
                            eew_core::CAUSAL_RESPONSE_CORRECTION_NYQUIST_REGULARIZED_IDENTITY,
                        )
                    } else {
                        (
                            "complete_anchor_v4",
                            eew_core::CAUSAL_RESPONSE_CORRECTION_COMPLETE_ANCHOR_IDENTITY,
                        )
                    };
                assert_eq!(result["response_correction_profile"], profile);
                assert_eq!(
                    result["frames"][0]["processing"]["component_coherence"]["orientation_window"]
                        ["resampling_window"]["correction_window"]["correction_identity"],
                    correction_identity
                );
            } else {
                assert!(result.get("response_correction_profile").is_none());
            }
            assert_eq!(result["scientific_qualification"], false);
            assert_eq!(result["stage_two_authorized"], false);
            assert_eq!(result["warning_capability"], false);
            assert_eq!(result["protected_access"], false);
            let frames = result["frames"].as_array().ok_or("missing frames")?;
            assert!(!frames.is_empty());
            assert!(frames.iter().any(|frame| !frame["canonical"].is_null()));
            let records = result["records"].as_object().ok_or("missing records")?;
            assert!(!records.is_empty());
            for frame in frames {
                for slice in frame["slices"].as_array().ok_or("missing slices")? {
                    let record = records
                        .get(
                            slice["record_reference_sha256"]
                                .as_str()
                                .ok_or("missing reference")?,
                        )
                        .ok_or("lost owner")?;
                    assert_eq!(
                        slice["raw_record_sha256"],
                        record["normalization"]["miniseed_payload_sha256"]
                    );
                    assert!(record["archive_origin"]["record_ordinal"].is_u64());
                }
                assert_eq!(
                    frame["processing"]["component_coherence"]["orientation_window"]["resampling_window"]["correction_window"]["channels"].as_array().ok_or("missing owned channels")?.len(),
                    frame["corrected_channels"].as_array().ok_or("missing data channels")?.len()
                );
            }
            let mut checked = result.clone();
            stage_two::canonicalize_archive_sha256_fields(&mut checked)?;
            assert_eq!(checked, result);
            assert!(run_export(arguments.clone().into_iter()).is_err());
            assert_eq!(fs::read(&output)?, bytes);
            arguments[6] = fixture
                ._directory
                .path()
                .join("refused.json")
                .display()
                .to_string();
            arguments[3] = "0".repeat(64);
            assert!(run_export(arguments.clone().into_iter()).is_err());
            assert!(!Path::new(&arguments[6]).exists());
            arguments[3] = sha256_hex(&configuration_bytes);
            let mut protected = request;
            protected["stations"][0]["split_role"] = serde_json::json!("protected");
            let protected_bytes = serde_json::to_vec(&protected)?;
            fs::write(&request_path, &protected_bytes)?;
            arguments[5] = sha256_hex(&protected_bytes);
            assert!(
                run_export(arguments.into_iter())
                    .unwrap_err()
                    .to_string()
                    .contains("protected")
            );
            assert_eq!(fs::read(&output)?, bytes);
        }
        Ok(())
    }

    fn check_physical_station_product_result(
        result: &serde_json::Value,
        diagnostics_enabled: bool,
    ) -> Result<(), Box<dyn Error>> {
        assert_eq!(
            result["schema_version"],
            if diagnostics_enabled {
                "eew.physical-station-products-development/2"
            } else {
                "eew.physical-station-products-development/1"
            }
        );
        for flag in [
            "network_access",
            "protected_access",
            "human_review",
            "detector_threshold_tuning",
            "detector_or_picker_selection",
            "scientific_qualification",
            "warning_capability",
            "public_redistribution_authorized",
        ] {
            assert_eq!(result[flag], false);
        }
        let census = result["station_product_census"]
            .as_array()
            .ok_or("missing census")?;
        assert_eq!(census.len(), 1);
        let census = &census[0];
        assert_eq!(
            census["consumer_identity"],
            eew_station::STATION_PROCESSOR_IDENTITY
        );
        assert_eq!(
            census["declined_pick_reasons_available"],
            diagnostics_enabled
        );
        assert_eq!(
            census["method_noise_learning_and_warmup_ranges_available"],
            diagnostics_enabled
        );
        if diagnostics_enabled {
            assert_eq!(census["pick_assessment_inputs_available"], true);
        } else {
            assert!(census.get("pick_assessment_inputs_available").is_none());
        }
        let methods = census["methods"].as_array().ok_or("missing methods")?;
        assert_eq!(methods.len(), 2);
        let producer_frames = result["physical_export"]["frames"]
            .as_array()
            .ok_or("missing producer frames")?;
        let mut total_candidates = 0;
        for method in methods {
            let configurations = method["factory_configurations_by_canonical_rate"]
                .as_object()
                .ok_or("missing configurations")?;
            assert_eq!(configurations.len(), 1);
            let config = configurations.get("50").ok_or("missing canonical rate")?;
            let rows = method["frames"]
                .as_array()
                .ok_or("missing station frames")?;
            assert_eq!(rows.len(), producer_frames.len());
            let mut candidates = std::collections::BTreeSet::new();
            let mut picks = 0_u64;
            let mut offered = 0_u64;
            let mut declined = 0_u64;
            for (ordinal, row) in rows.iter().enumerate() {
                assert_eq!(row["interval_frame_ordinal"], ordinal);
                offered += row["valid_values_offered"]
                    .as_u64()
                    .ok_or("missing offered count")?;
                declined += row["declined_picks"]
                    .as_u64()
                    .ok_or("missing decline count")?;
                if diagnostics_enabled {
                    let diagnostics = &row["station_frame_diagnostics"];
                    assert_eq!(
                        diagnostics["schema_version"],
                        eew_station::STATION_FRAME_DIAGNOSTICS_SCHEMA
                    );
                    assert_eq!(
                        diagnostics["declined_picks"]
                            .as_array()
                            .ok_or("missing individual declines")?
                            .len() as u64,
                        row["declined_picks"].as_u64().ok_or("missing declines")?
                    );
                    let mut count = 0;
                    let mut previous_end = None;
                    for range in diagnostics["method_ranges"]
                        .as_array()
                        .ok_or("missing observations")?
                    {
                        let start = range["first_canonical_sample_index"]
                            .as_u64()
                            .ok_or("missing start")?;
                        let end = range["end_canonical_sample_index_exclusive"]
                            .as_u64()
                            .ok_or("missing end")?;
                        assert!(end > start);
                        if let Some(previous) = previous_end {
                            assert_eq!(start, previous);
                        }
                        previous_end = Some(end);
                        count += end - start;
                    }
                    assert_eq!(
                        count,
                        row["valid_values_offered"]
                            .as_u64()
                            .ok_or("missing supplied count")?
                    );
                    let assessments = diagnostics
                        .get("pick_assessments")
                        .and_then(serde_json::Value::as_array);
                    let originals = row["picks"].as_array().ok_or("missing picks")?;
                    assert_eq!(assessments.map_or(0, Vec::len), originals.len());
                    for (assessment, original) in assessments.into_iter().flatten().zip(originals) {
                        assert_eq!(
                            assessment["candidate_id"],
                            original["product"]["candidate_id"]
                        );
                        assert_eq!(assessment["family"], original["product"]["family"]);
                        assert_eq!(
                            assessment["picker"],
                            original["product"]["picker"]["algorithm"]
                        );
                    }
                } else {
                    assert!(row.get("station_frame_diagnostics").is_none());
                }
                for candidate in row["candidates"].as_array().ok_or("missing candidates")? {
                    assert_eq!(candidate["review_status"], "unreviewed");
                    let product = &candidate["product"];
                    assert_eq!(
                        product["detector"]["configuration_sha256"],
                        config["station_configuration_sha256"]
                    );
                    assert_eq!(product["detector"]["detector"], config["detector"]);
                    assert_eq!(
                        product["detector"]["detector_version"],
                        config["detector_version"]
                    );
                    assert_eq!(product["lineage"]["sample_rate_hz"], 50.0);
                    if result["physical_export"]["response_correction_profile"]
                        == "nyquist_regularized_v6"
                    {
                        assert!(
                            product["lineage"]["pipeline_identity"]
                                .as_str()
                                .ok_or("missing pipeline identity")?
                                .contains(
                                    eew_core::CAUSAL_RESPONSE_CORRECTION_NYQUIST_REGULARIZED_IDENTITY
                                )
                        );
                    }
                    assert!(
                        candidates.insert(
                            product["candidate_id"]
                                .as_str()
                                .ok_or("missing candidate identity")?
                                .to_owned()
                        )
                    );
                }
                for pick in row["picks"].as_array().ok_or("missing picks")? {
                    assert_eq!(pick["review_status"], "unreviewed");
                    let product = &pick["product"];
                    assert!(
                        candidates.contains(
                            product["candidate_id"]
                                .as_str()
                                .ok_or("missing pick owner")?
                        )
                    );
                    assert_eq!(product["confidence"]["score"], 0.0);
                    assert_eq!(
                        product["confidence"]["calibration_version"],
                        serde_json::Value::Null
                    );
                    assert_eq!(product["experimental"], true);
                    assert_eq!(product["warning_capability"], false);
                    picks += 1;
                }
            }
            assert!(offered > 0);
            assert_eq!(method["statistics"]["frames_observed"], rows.len());
            assert_eq!(method["statistics"]["samples_observed"], offered);
            assert_eq!(method["statistics"]["candidates"], candidates.len());
            assert_eq!(method["statistics"]["picks"], picks);
            assert_eq!(method["statistics"]["declined_picks"], declined);
            total_candidates += candidates.len();
        }
        assert!(
            total_candidates > 0,
            "the complete-product check must emit candidates"
        );
        Ok(())
    }

    #[test]
    fn development_station_subset_preserves_the_original_request_boundary()
    -> Result<(), Box<dyn Error>> {
        let fixture = synthetic_stage_two_fixture()?;
        let mut configuration: EventRichConfiguration =
            serde_json::from_slice(&fs::read(&fixture.configuration_path)?)?;
        let original = json!({"schema_version":"eew.scedc-corpus-plan.request/1",
            "stage":"gate_a_development", "plan_id":configuration.corpus.plan_id,
            "days":["2017-010", "2017-011"], "stations":configuration.stations.iter().map(|station|
                json!({"station":station.station_id,"location":station.streams[0].fdsn.split('.').nth(2),
                    "split_role":"development","channels":station.streams.iter().map(|stream|
                        stream.fdsn.split('.').nth(3)).collect::<Vec<_>>() })).collect::<Vec<_>>()});
        configuration.stations.truncate(1);
        let path = fixture._directory.path().join("subset-request.json");
        for failure in ["none", "missing", "protected", "channel", "day"] {
            let mut request = original.clone();
            match failure {
                "missing" => request["stations"][0]["station"] = json!("OTHER"),
                "protected" => request["stations"][1]["split_role"] = json!("protected"),
                "channel" => request["stations"][0]["channels"] = json!(["BHZ"]),
                "day" => request["days"] = json!(["2017-012"]),
                _ => {}
            }
            let bytes = serde_json::to_vec(&request)?;
            fs::write(&path, &bytes)?;
            let result = development_request::verify(&path, &sha256_hex(&bytes), &configuration);
            assert_eq!(
                result.is_ok(),
                failure == "none",
                "case {failure}: {result:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn single_station_development_preserves_registered_configuration_scope()
    -> Result<(), Box<dyn Error>> {
        let mut configuration = test_configuration();
        configuration.stations.truncate(1);
        configuration.required_runs.truncate(1);
        assert!(validate_configuration(&configuration).is_err());
        configuration.schema_version =
            "eew.qualified-count-development-run-configuration/1".to_owned();
        configuration.runner_identity = "eew-core/qualified-count-development/1".to_owned();
        configuration.result_schema = "eew.qualified-count-development-production/2".to_owned();
        validate_configuration_scoped(&configuration, true)?;
        assert!(validate_configuration(&configuration).is_err());
        configuration.claim_limits.detector_threshold_tuning = true;
        assert!(validate_configuration_scoped(&configuration, true).is_err());
        configuration.claim_limits.detector_threshold_tuning = false;
        configuration.stations[0].streams[0].fdsn = "CI.OTHER.--.HNZ".to_owned();
        assert!(validate_configuration_scoped(&configuration, true).is_err());
        Ok(())
    }

    #[test]
    fn physical_development_declared_first_isolated() -> Result<(), Box<dyn Error>> {
        check_physical_development_declared_run("AAA_isolated", &["AAA"])
    }

    #[test]
    fn physical_development_declared_second_isolated() -> Result<(), Box<dyn Error>> {
        check_physical_development_declared_run("BBB_isolated", &["BBB"])
    }

    #[test]
    fn physical_development_declared_forward_order() -> Result<(), Box<dyn Error>> {
        check_physical_development_declared_run("AAA_then_BBB", &["AAA", "BBB"])
    }

    #[test]
    fn physical_development_declared_reverse_order() -> Result<(), Box<dyn Error>> {
        check_physical_development_declared_run("BBB_then_AAA", &["BBB", "AAA"])
    }

    #[test]
    fn physical_development_undeclared_run_refused_before_output() -> Result<(), Box<dyn Error>> {
        check_physical_development_declared_run("undeclared", &[])
    }

    fn check_physical_development_declared_run(
        run_id: &str,
        expected: &[&str],
    ) -> Result<(), Box<dyn Error>> {
        let fixture = synthetic_stage_two_fixture()?;
        let mut configuration: EventRichConfiguration =
            serde_json::from_slice(&fs::read(&fixture.configuration_path)?)?;
        let identity = physical_development::CONFIGURATION_IDENTITIES_V4;
        configuration.schema_version = identity.0.to_owned();
        configuration.runner_identity = identity.1.to_owned();
        configuration.result_schema = identity.2.to_owned();
        configuration.intervals.truncate(1);
        configuration.intervals[0].end_exclusive_unix_nanos =
            configuration.intervals[0].start_unix_nanos + 120_000_000_000;
        for station in &mut configuration.stations {
            for stream in &mut station.streams {
                stream.objects.truncate(1);
            }
        }
        let configuration_bytes = serde_json::to_vec(&configuration)?;
        fs::write(&fixture.configuration_path, &configuration_bytes)?;
        let request = serde_json::json!({"schema_version":"eew.scedc-corpus-plan.request/1","stage":"gate_a_development",
            "plan_id":configuration.corpus.plan_id,"days":["2017-010"],
            "stations":configuration.stations.iter().map(|s| serde_json::json!({"station":s.station_id,
                "location":s.streams[0].fdsn.split('.').nth(2),"split_role":"development",
                "channels":s.streams.iter().map(|stream|stream.fdsn.split('.').nth(3)).collect::<Vec<_>>() })).collect::<Vec<_>>()});
        let request_bytes = serde_json::to_vec(&request)?;
        let request_path = fixture._directory.path().join("request.json");
        fs::write(&request_path, &request_bytes)?;
        let output = fixture._directory.path().join("selected.json");
        let arguments = vec![
            fixture.object_root.display().to_string(),
            fixture.receipt_path.display().to_string(),
            fixture.configuration_path.display().to_string(),
            sha256_hex(&configuration_bytes),
            request_path.display().to_string(),
            sha256_hex(&request_bytes),
            output.display().to_string(),
            run_id.to_owned(),
        ];
        if expected.is_empty() {
            assert!(
                physical_development::export(arguments.into_iter())
                    .unwrap_err()
                    .to_string()
                    .contains("not declared")
            );
            assert!(!output.exists());
            return Ok(());
        }
        physical_development::export(arguments.into_iter())?;
        let selected: serde_json::Value = serde_json::from_slice(&fs::read(&output)?)?;
        assert_eq!(selected["station_order"], serde_json::to_value(expected)?);
        assert!(
            !selected["frames"]
                .as_array()
                .ok_or("selected frames")?
                .is_empty()
        );
        for record in selected["records"]
            .as_object()
            .ok_or("selected records")?
            .values()
        {
            let fdsn = stage_two::registered_fdsn(
                record["normalization"]["canonical_source"]
                    .as_str()
                    .ok_or("source")?,
            )?;
            assert!(
                expected
                    .iter()
                    .any(|station| fdsn.split('.').nth(1) == Some(*station))
            );
        }
        assert_eq!(selected["warning_capability"], false);
        assert_eq!(selected["scientific_qualification"], false);
        Ok(())
    }

    #[test]
    fn configuration_accepts_only_the_frozen_four_run_contract() -> Result<(), Box<dyn Error>> {
        let configuration = test_configuration();
        validate_configuration(&configuration)?;
        let mut changed = test_configuration();
        changed.required_runs.swap(2, 3);
        assert!(validate_configuration(&changed).is_err());
        Ok(())
    }

    #[test]
    fn configuration_rejects_overlap_duplicate_objects_and_claim_expansion() {
        let mut overlapping = test_configuration();
        overlapping.intervals.push(ConfiguredInterval {
            interval_id: "window_02".to_owned(),
            start_unix_nanos: 1_500_000_800_000_000_000,
            end_exclusive_unix_nanos: 1_500_001_700_000_000_000,
        });
        assert!(validate_configuration(&overlapping).is_err());

        let mut duplicate = test_configuration();
        duplicate.stations[1].streams[0].objects[0].key =
            duplicate.stations[0].streams[0].objects[0].key.clone();
        assert!(validate_configuration(&duplicate).is_err());

        let mut claims = test_configuration();
        claims.claim_limits.warning_capability = true;
        assert!(validate_configuration(&claims).is_err());
    }

    #[test]
    fn record_intersection_is_half_open() {
        let intersects = |record_start: i64, record_end: i64| {
            let interval_start = 100_i64;
            let interval_end = 200_i64;
            record_start < interval_end && record_end > interval_start
        };
        assert!(!intersects(0, 100));
        assert!(intersects(99, 101));
        assert!(intersects(100, 200));
        assert!(intersects(199, 201));
        assert!(!intersects(200, 300));
    }

    #[test]
    fn configuration_hash_is_domain_separated_and_deterministic() -> Result<(), Box<dyn Error>> {
        let configuration = test_configuration();
        assert_eq!(
            event_hash(b"domain-a\0", &configuration)?,
            event_hash(b"domain-a\0", &configuration)?
        );
        assert_ne!(
            event_hash(b"domain-a\0", &configuration)?,
            event_hash(b"domain-b\0", &configuration)?
        );
        Ok(())
    }

    #[test]
    fn acquisition_completion_utc_is_exact_and_calendar_checked() -> Result<(), Box<dyn Error>> {
        assert_eq!(
            parse_second_precision_utc("2026-08-24T13:20:55Z")?,
            1_787_577_655_000_000_000
        );
        assert_eq!(
            parse_second_precision_utc("2024-02-29T00:00:00Z")?,
            1_709_164_800_000_000_000
        );
        for invalid in [
            "2026-08-24T13:20:55+00:00",
            "2026-02-29T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-01-01T24:00:00Z",
        ] {
            assert!(parse_second_precision_utc(invalid).is_err(), "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn comparable_result_refuses_individual_stage_two_authorization() {
        let configuration = test_configuration();
        let station = StationComparisonContract {
            group: "CI.AAA.--.HN".to_owned(),
            station_summary_sha256: "1".repeat(64),
            replay_group_summary_sha256: "2".repeat(64),
            scientific_output_sha256: "3".repeat(64),
            remaining_candidate_valid_samples: 30_000,
            frozen_sample_floor: 30_000,
            meets_station_sample_floor: true,
        };
        let result = ComparableStageOneResult {
            schema_version: RESULT_SCHEMA.to_owned(),
            runner_identity: RUNNER_IDENTITY.to_owned(),
            evidence_class: EVIDENCE_CLASS.to_owned(),
            configuration_schema: CONFIGURATION_SCHEMA.to_owned(),
            configuration_sha256: "a".repeat(64),
            run_id: "AAA_isolated".to_owned(),
            run_station_order: vec!["AAA".to_owned()],
            corpus: ComparableCorpusIdentity {
                provider_id: PROVIDER_ID.to_owned(),
                archive_endpoint_id: ARCHIVE_ENDPOINT_ID.to_owned(),
                source_terms_id: SOURCE_TERMS_ID.to_owned(),
                acquisition_receipt_schema: RECEIPT_SCHEMA.to_owned(),
                acquisition_receipt_sha256: configuration.corpus.acquisition_receipt_sha256.clone(),
                manifest_sha256: configuration.corpus.manifest_sha256.clone(),
                plan_id: configuration.corpus.plan_id.clone(),
                object_payloads_retained: true,
                payloads_public_redistribution_authorized: false,
            },
            native_sample_rate_hz: 100,
            target_sample_rate_hz: 50,
            frozen_edge_rule: EDGE_RULE.to_owned(),
            comparison: ComparisonContract {
                run_schedule_sha256: "4".repeat(64),
                run_decision_sha256: "5".repeat(64),
                stations: BTreeMap::from([("AAA".to_owned(), station)]),
            },
            all_run_stations_meet_floor: true,
            stage_two_authorized: true,
            warning_capability: false,
            deterministic_summary_sha256: "6".repeat(64),
        };
        assert!(validate_comparable_result(&result, &configuration, &"a".repeat(64)).is_err());
    }

    #[test]
    fn serialized_contract_contains_no_local_path_field() -> Result<(), Box<dyn Error>> {
        let configuration = serde_json::to_string(&test_configuration())?;
        for forbidden in [
            "storage_relative_path",
            "corpus_root",
            "receipt_path",
            "configuration_path",
        ] {
            assert!(!configuration.contains(forbidden));
        }
        Ok(())
    }

    #[test]
    fn runtime_privacy_guard_rejects_payload_fields_and_absolute_paths() {
        assert!(validate_value_free_json(br#"{"count": 3, "object_key": "relative/key"}"#).is_ok());
        assert!(
            validate_value_free_json(br#"{"storage_relative_path": "objects/private"}"#).is_err()
        );
        assert!(validate_value_free_json(br#"{"message": "C:\\private\\result.json"}"#).is_err());
        assert!(validate_value_free_json(br#"{"samples": [1, 2, 3]}"#).is_err());
    }

    #[test]
    fn configuration_and_payload_tampering_fail_before_a_result() -> Result<(), Box<dyn Error>> {
        let fixture = synthetic_run_fixture()?;
        let mut wrong_configuration = fixture_run_arguments(&fixture, "AAA_isolated");
        wrong_configuration[3] = "0".repeat(64);
        assert!(build_stage_one(wrong_configuration.into_iter()).is_err());

        let waveform = fixture.object_root.join("continuous/AAA/HNZ-window_01.ms");
        let mut tampered = fs::read(&waveform)?;
        tampered.push(0);
        fs::write(waveform, tampered)?;
        assert!(
            build_stage_one(fixture_run_arguments(&fixture, "AAA_isolated").into_iter()).is_err()
        );
        Ok(())
    }

    #[test]
    fn synthetic_multi_interval_four_run_gate_is_deterministic_value_free_and_evaluable()
    -> Result<(), Box<dyn Error>> {
        let fixture = synthetic_run_fixture()?;
        let result_directory = tempfile::tempdir()?;
        let run_ids = [
            "AAA_isolated",
            "BBB_isolated",
            "AAA_then_BBB",
            "BBB_then_AAA",
        ];
        let mut result_paths = Vec::new();
        for run_id in run_ids {
            let bytes = build_stage_one(fixture_run_arguments(&fixture, run_id).into_iter())?;
            validate_value_free_json(&bytes)?;
            let mut value: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(value["schema_version"], RESULT_SCHEMA);
            assert_eq!(value["runner_identity"], RUNNER_IDENTITY);
            assert_eq!(value["run_id"], run_id);
            assert_eq!(value["stage_two_authorized"], false);
            assert_eq!(value["warning_capability"], false);
            let intervals = value["intervals"]
                .as_array()
                .ok_or("synthetic result intervals are not an array")?;
            assert_eq!(intervals.len(), 2);
            for (interval_index, interval) in intervals.iter().enumerate() {
                for phase in interval["observed_phase_nanos_by_stream"]
                    .as_object()
                    .ok_or("synthetic phase observations are not an object")?
                    .values()
                {
                    assert_eq!(phase.as_i64(), Some(i64::try_from(interval_index)?));
                }
                for object in interval["object_inputs"]
                    .as_array()
                    .ok_or("synthetic result object inputs are not an array")?
                {
                    assert_eq!(object["admitted_records"], 3);
                    assert_eq!(object["selected_intersecting_records"], 3);
                    assert_eq!(object["selected_left_boundary_overlap_records"], 1);
                    assert_eq!(object["selected_right_boundary_overlap_records"], 1);
                }
            }
            if run_id == "AAA_isolated" {
                let repeated =
                    build_stage_one(fixture_run_arguments(&fixture, run_id).into_iter())?;
                let mut repeated_value: serde_json::Value = serde_json::from_slice(&repeated)?;
                assert_eq!(
                    value["deterministic_summary_sha256"],
                    repeated_value["deterministic_summary_sha256"]
                );
                value
                    .as_object_mut()
                    .ok_or("synthetic Stage-1 result is not an object")?
                    .remove("wall_execution_duration_nanos");
                repeated_value
                    .as_object_mut()
                    .ok_or("repeated Stage-1 result is not an object")?
                    .remove("wall_execution_duration_nanos");
                assert_eq!(value, repeated_value);
            }
            let path = result_directory.path().join(format!("{run_id}.json"));
            fs::write(&path, bytes)?;
            result_paths.push(path);
        }

        // Scrambled paths prove file order cannot change run/hash association.
        result_paths.swap(0, 3);
        result_paths.swap(1, 2);
        let mut evaluation_arguments = vec![
            fixture.configuration_path.display().to_string(),
            fixture.configuration_sha256.clone(),
        ];
        evaluation_arguments.extend(result_paths.iter().map(|path| path.display().to_string()));
        let evaluation = build_evaluation(evaluation_arguments.into_iter())?;
        validate_value_free_json(&evaluation)?;
        let value: serde_json::Value = serde_json::from_slice(&evaluation)?;
        assert_eq!(value["schema_version"], EVALUATION_SCHEMA);
        assert_eq!(value["required_runs_present"], true);
        assert_eq!(value["combined_station_order_schedule_equal"], true);
        assert_eq!(value["combined_station_order_decision_equal"], true);
        assert_eq!(value["all_registered_stage_one_invariants_pass"], true);
        assert_eq!(value["both_exact_stations_meet_floor"], false);
        assert_eq!(value["stage_two_authorized"], false);
        assert_eq!(
            value["input_result_sha256_by_run"]
                .as_object()
                .ok_or("evaluation result hash map is not an object")?
                .len(),
            4
        );

        let duplicate_result = vec![
            fixture.configuration_path.display().to_string(),
            fixture.configuration_sha256.clone(),
            result_paths[0].display().to_string(),
            result_paths[0].display().to_string(),
            result_paths[1].display().to_string(),
            result_paths[2].display().to_string(),
        ];
        assert!(build_evaluation(duplicate_result.into_iter()).is_err());
        Ok(())
    }

    #[test]
    fn stage_two_export_requires_authorization_and_retains_private_production_values()
    -> Result<(), Box<dyn Error>> {
        let fixture = synthetic_stage_two_fixture()?;
        let configuration: EventRichConfiguration =
            serde_json::from_slice(&fs::read(&fixture.configuration_path)?)?;
        let result_hashes = configuration
            .required_runs
            .iter()
            .map(|run| (run.run_id.clone(), sha256_hex(run.run_id.as_bytes())))
            .collect::<BTreeMap<_, _>>();
        let station_equalities = configuration
            .stations
            .iter()
            .map(|station| {
                (
                    station.station_id.clone(),
                    StationEqualityVerdict {
                        isolated_and_first_combined_station_summary_equal: true,
                        isolated_and_second_combined_station_summary_equal: true,
                        isolated_and_first_combined_replay_group_equal: true,
                        isolated_and_second_combined_replay_group_equal: true,
                        isolated_and_first_combined_scientific_output_equal: true,
                        isolated_and_second_combined_scientific_output_equal: true,
                        candidate_floor_met: true,
                        all_required_equalities_pass: true,
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        let evaluation = EventRichStageOneEvaluation {
            schema_version: EVALUATION_SCHEMA,
            evaluator_identity: EVALUATOR_IDENTITY,
            evidence_class: EVIDENCE_CLASS,
            qualification: QUALIFICATION,
            configuration_sha256: fixture.configuration_sha256.clone(),
            input_result_sha256_by_run: result_hashes,
            required_runs_present: true,
            combined_station_order_schedule_equal: true,
            combined_station_order_decision_equal: true,
            station_equalities,
            all_registered_stage_one_invariants_pass: true,
            both_exact_stations_meet_floor: true,
            stage_two_authorized: true,
            scientific_gate_c1: "unchanged_insufficient_evidence_until_registered_stage_2",
            warning_capability: false,
            deterministic_summary_sha256: "9".repeat(64),
        };
        let evaluation_bytes = serde_json::to_vec_pretty(&evaluation)?;
        let evaluation_sha256 = sha256_hex(&evaluation_bytes);
        let evaluation_path = fixture._directory.path().join("stage-one-evaluation.json");
        fs::write(&evaluation_path, evaluation_bytes)?;
        let arguments = vec![
            fixture.object_root.display().to_string(),
            fixture.receipt_path.display().to_string(),
            fixture.configuration_path.display().to_string(),
            fixture.configuration_sha256.clone(),
            evaluation_path.display().to_string(),
            evaluation_sha256,
        ];
        let export = stage_two::build_export(arguments.clone().into_iter())?;
        assert!(export.len() < stage_two::MAX_STAGE_TWO_BYTES);
        let value: serde_json::Value = serde_json::from_slice(&export)?;
        assert_eq!(value["schema_version"], stage_two::EXPORT_SCHEMA);
        assert_eq!(value["stage_two_authorized"], true);
        assert_stage_two_hash_contract(&value)?;
        assert_stage_two_utc_contract(&value)?;
        assert_eq!(
            value["stream_designs"]
                .as_array()
                .ok_or("stream designs are not an array")?
                .len(),
            6
        );
        for design in value["stream_designs"]
            .as_array()
            .ok_or("stream designs are not an array")?
        {
            assert!(design.get("output_grid_phase_nanos").is_none());
            assert_eq!(design["resampling_config"]["target_sample_rate_hz"], 50);
            assert_eq!(design["resampling_config"]["max_decimation_factor"], 64);
            assert_eq!(design["resampling_config"]["max_tracked_streams"], 32);
            assert_eq!(design["resampling_design"]["input_sample_rate_hz"], 100.0);
            assert_eq!(design["resampling_design"]["target_sample_rate_hz"], 50);
            assert_eq!(design["resampling_design"]["filter_tap_count"], 65);
            assert_eq!(
                design["resampling_design"]["signal_group_delay_nanos"],
                320_000_000
            );
            let correction = &design["response_correction_basis"]["design"];
            assert_eq!(correction["sample_rate_hz"], 100.0);
            assert_eq!(correction["high_pass_hz"], 0.5);
            assert_eq!(correction["low_pass_hz"], 20.0);
            assert!(
                correction["sensitivity_frequency_hz"]
                    .as_f64()
                    .is_some_and(|frequency| frequency.is_finite() && frequency > 0.0)
            );
            assert_eq!(
                correction["constant_group_delay_samples"],
                serde_json::Value::Null
            );
            assert_eq!(
                correction["implementation"]["implementation"],
                "bounded_full"
            );
            let full = &correction["implementation"]["design"];
            assert_eq!(full["target_high_pass_order"], 4);
            assert_eq!(full["target_low_pass_order"], 4);
            assert_eq!(full["target_delay_samples"], 7);
        }
        let intervals = value["intervals"]
            .as_array()
            .ok_or("Stage-2 intervals are not an array")?;
        assert_eq!(intervals.len(), 2);
        for (interval, expected_phase_nanos) in intervals.iter().zip([0, 1]) {
            assert!(interval.get("stream_execution_bases").is_none());
            let frames = interval["frames"]
                .as_array()
                .ok_or("Stage-2 frames are not an array")?;
            let summary = interval["stage_one_summary"]
                .as_object()
                .ok_or("Stage-1 interval summary is not an object")?;
            let interval_start = summary["start_utc"]
                .as_i64()
                .ok_or("Stage-1 interval start is not Unix nanoseconds")?;
            let interval_end = summary["end_exclusive_utc"]
                .as_i64()
                .ok_or("Stage-1 interval end is not Unix nanoseconds")?;
            assert!(frames.iter().all(|frame| {
                frame["window_start_utc"]
                    .as_i64()
                    .is_some_and(|start| start >= interval_start)
                    && frame["window_end_exclusive_utc"]
                        .as_i64()
                        .is_some_and(|end| end <= interval_end)
            }));
            let expected_frame_count = summary["stations"]
                .as_object()
                .ok_or("Stage-1 station summaries are not an object")?
                .values()
                .try_fold(0_u64, |total, station| {
                    total
                        .checked_add(
                            station["frames"]
                                .as_u64()
                                .ok_or("Stage-1 station frame count is not unsigned")?,
                        )
                        .ok_or("Stage-1 station frame count overflow")
                })?;
            assert_eq!(u64::try_from(frames.len())?, expected_frame_count);
            let available_channels = frames
                .iter()
                .flat_map(|frame| frame["channels"].as_array().into_iter().flatten())
                .filter(|channel| channel["values"].is_array())
                .collect::<Vec<_>>();
            assert!(!available_channels.is_empty());
            assert!(available_channels.iter().all(|channel| {
                channel["output_grid_phase_nanos"].as_i64() == Some(expected_phase_nanos)
                    && channel["timing_precision_basis"] == "mini_seed3_nanosecond"
                    && channel["timing_quantum_nanos"] == 1
                    && channel.get("semantic_alignment_timing").is_none()
            }));
            assert_eq!(
                available_channels
                    .iter()
                    .filter_map(|channel| channel["fdsn"].as_str())
                    .collect::<BTreeSet<_>>()
                    .len(),
                6
            );
        }
        let frames = intervals[0]["frames"]
            .as_array()
            .ok_or("Stage-2 frames are not an array")?;
        assert!(!frames.is_empty());
        assert!(frames.iter().any(|frame| {
            frame["canonical"]["z_up"]
                .as_array()
                .is_some_and(|values| !values.is_empty())
        }));
        let semantic_export = stage_two::build_semantic_export(arguments.clone().into_iter())?;
        assert!(semantic_export.len() < stage_two::MAX_STAGE_TWO_BYTES);
        assert!(
            semantic_export.len().saturating_sub(export.len()) < 32 * 1_048_576,
            "semantic timing evidence exceeded its synthetic overhead bound"
        );
        let semantic: serde_json::Value = serde_json::from_slice(&semantic_export)?;
        assert_eq!(
            semantic["schema_version"],
            stage_two::SEMANTIC_EXPORT_SCHEMA
        );
        assert_ne!(
            semantic["deterministic_summary_sha256"],
            value["deterministic_summary_sha256"]
        );
        for frame in semantic["intervals"]
            .as_array()
            .ok_or("semantic Stage-2 intervals are not an array")?
            .iter()
            .flat_map(|interval| interval["frames"].as_array().into_iter().flatten())
        {
            let window_index = frame["window_index"]
                .as_i64()
                .ok_or("semantic frame window index is not signed")?;
            for channel in frame["channels"]
                .as_array()
                .ok_or("semantic frame channels are not an array")?
            {
                let timing = channel["semantic_alignment_timing"]
                    .as_object()
                    .ok_or("semantic timing evidence is absent")?;
                assert_eq!(
                    timing["schema_version"],
                    "eew.gate-a-semantic-alignment-timing/1"
                );
                assert_eq!(
                    timing["alignment_identity"],
                    "metadata-derived-semantic-sample-projection/1"
                );
                assert_eq!(timing["output_to_native_index_factor"], 2);
                assert_eq!(timing["native_sample_count"], 100);
                let basis = timing["input_timing_basis"]
                    .as_object()
                    .ok_or("semantic input timing basis is absent")?;
                assert_eq!(basis["window_index"].as_i64(), Some(window_index));
                assert_eq!(basis["sample_rate_hz"], 100);
                assert_eq!(basis["sample_period_nanos"], 10_000_000);
                let selected_quantum = basis["timing_quantum_nanos"]
                    .as_u64()
                    .ok_or("selected timing quantum is not unsigned")?;
                let selected_start = basis["window_start_utc"]
                    .as_i64()
                    .ok_or("selected window start is not signed")?;
                let observations = timing["input_slice_timing"]
                    .as_array()
                    .ok_or("semantic slice timing is not an array")?;
                assert!(!observations.is_empty());
                for observation in observations {
                    let observed_quantum = observation["timing_quantum_nanos"]
                        .as_u64()
                        .ok_or("observed timing quantum is not unsigned")?;
                    assert_eq!(
                        observation["allowed_residual_nanos"].as_u64(),
                        selected_quantum
                            .checked_add(observed_quantum)
                            .and_then(|value| value.checked_add(1))
                    );
                    assert_eq!(
                        observation["residual_nanos"].as_i64(),
                        observation["observed_window_start_utc"]
                            .as_i64()
                            .and_then(|observed| observed.checked_sub(selected_start))
                    );
                }
            }
        }
        let record_export = stage_two::build_record_sample_export(arguments.clone().into_iter())?;
        assert!(record_export.len() < stage_two::MAX_STAGE_TWO_BYTES);
        let record_sample: serde_json::Value = serde_json::from_slice(&record_export)?;
        assert_eq!(
            record_sample["schema_version"],
            stage_two::RECORD_SAMPLE_EXPORT_SCHEMA
        );
        assert_ne!(
            record_sample["deterministic_summary_sha256"],
            semantic["deterministic_summary_sha256"]
        );
        for frame in record_sample["intervals"]
            .as_array()
            .ok_or("record-sample Stage-2 intervals are not an array")?
            .iter()
            .flat_map(|interval| interval["frames"].as_array().into_iter().flatten())
        {
            for channel in frame["channels"]
                .as_array()
                .ok_or("record-sample frame channels are not an array")?
            {
                let timing = channel["semantic_alignment_timing"]
                    .as_object()
                    .ok_or("record-sample timing evidence is absent")?;
                assert_eq!(
                    timing["alignment_identity"],
                    "raw-record-content-sample-projection/1"
                );
                assert_eq!(timing["output_to_native_index_factor"], 2);
                assert_eq!(timing["native_sample_count"], 100);
            }
        }
        assert!(
            stage_two::build_export(
                arguments
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| if index == 5 { "0".repeat(64) } else { value })
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn exp0012_native_passband_export_matches_its_value_free_plan_and_stays_narrow()
    -> Result<(), Box<dyn Error>> {
        let fixture = synthetic_run_fixture()?;
        let plan_arguments = vec![
            fixture.object_root.display().to_string(),
            fixture.receipt_path.display().to_string(),
            fixture.configuration_path.display().to_string(),
            fixture.configuration_sha256.clone(),
        ];
        let plan =
            native_passband::build_project_authored_test_plan(plan_arguments.clone().into_iter())?;
        validate_value_free_json(&plan)?;
        let plan_value: serde_json::Value = serde_json::from_slice(&plan)?;
        assert_eq!(plan_value["schema_version"], native_passband::PLAN_SCHEMA);
        assert_eq!(
            plan_value["exp0012_registration_sha256"],
            native_passband::REGISTRATION_SHA256
        );
        assert!(plan_value.get("exp0013_registration_sha256").is_none());
        assert!(plan_value.get("physical_unit_by_stream").is_none());
        let plan_sha256 = sha256_hex(&plan);
        let plan_path = fixture._directory.path().join("exp0012-plan.json");
        fs::write(&plan_path, &plan)?;
        let arguments = vec![
            fixture.object_root.display().to_string(),
            fixture.receipt_path.display().to_string(),
            fixture.configuration_path.display().to_string(),
            fixture.configuration_sha256.clone(),
            plan_path.display().to_string(),
            plan_sha256.clone(),
            native_passband::REGISTRATION_SHA256.to_owned(),
        ];
        let export = native_passband::build_export(arguments.clone().into_iter())?;
        assert!(export.len() < native_passband::MAX_EXPORT_BYTES);
        let value: serde_json::Value = serde_json::from_slice(&export)?;
        assert_eq!(value["schema_version"], native_passband::EXPORT_SCHEMA);
        assert_eq!(
            value["exporter_identity"],
            native_passband::EXPORTER_IDENTITY
        );
        assert_eq!(value["plan_sha256"], plan_sha256);
        assert_eq!(value["response_removed"], false);
        assert_eq!(value["resampled"], false);
        assert_eq!(value["orientation_applied"], false);
        assert_eq!(value["warmup_samples"], 150);
        assert_eq!(value["lookahead_samples"], 0);
        assert_eq!(value["claim_limits"]["raw_provider_values_retained"], false);
        assert_eq!(value["claim_limits"]["detector_threshold_tuning"], false);
        assert_eq!(value["claim_limits"]["warning_capability"], false);
        let streams = value["streams"]
            .as_array()
            .ok_or("EXP-0012 streams are not an array")?;
        assert_eq!(streams.len(), 2);
        for stream in streams {
            assert!(
                stream["valid_samples"]
                    .as_u64()
                    .is_some_and(|count| count > 0)
            );
            let frames = stream["frames"]
                .as_array()
                .ok_or("EXP-0012 frames are not an array")?;
            assert!(!frames.is_empty());
            let mut retained_warmup_frame = false;
            for frame in frames {
                let owner_runs = frame["owner_runs"]
                    .as_array()
                    .ok_or("EXP-0012 owner runs are not an array")?;
                let scalar = frame["scalar_values"]
                    .as_array()
                    .ok_or("EXP-0012 scalar values are not an array")?;
                let filtered = frame["filtered_values"]
                    .as_array()
                    .ok_or("EXP-0012 filtered values are not an array")?;
                let owned_samples = owner_runs.iter().try_fold(0_u64, |total, run| {
                    total
                        .checked_add(
                            run["count"]
                                .as_u64()
                                .ok_or("EXP-0012 owner-run count is not an integer")?,
                        )
                        .ok_or("EXP-0012 owner-run count overflow")
                })?;
                assert_eq!(usize::try_from(owned_samples)?, scalar.len());
                assert_eq!(scalar.len(), filtered.len());
                assert!(owner_runs.iter().all(|run| {
                    run["record_sha256"]
                        .as_str()
                        .is_some_and(|hash| hash.len() == 64)
                        && run["source_first_timestamp_utc"].as_i64().is_some()
                }));
                let comparison_ranges = frame["comparison_ranges"]
                    .as_array()
                    .ok_or("EXP-0012 comparison ranges are not an array")?;
                retained_warmup_frame |= comparison_ranges.is_empty();
                assert_eq!(frame["passband_basis"]["response_removed"], false);
                assert_eq!(frame["passband_basis"]["causal"], true);
                assert_eq!(frame["passband_basis"]["lookahead_samples"], 0);
            }
            assert!(retained_warmup_frame);
        }
        assert_stage_two_hash_contract(&value)?;
        assert_stage_two_utc_contract(&value)?;

        let mut changed: serde_json::Value = serde_json::from_slice(&plan)?;
        changed["record_rows"][0]["sample_count"] = serde_json::json!(1);
        let mut changed_bytes = serde_json::to_vec_pretty(&changed)?;
        changed_bytes.push(b'\n');
        let changed_path = fixture._directory.path().join("changed-plan.json");
        fs::write(&changed_path, &changed_bytes)?;
        let mut changed_arguments = arguments;
        changed_arguments[4] = changed_path.display().to_string();
        changed_arguments[5] = sha256_hex(&changed_bytes);
        assert!(native_passband::build_export(changed_arguments.into_iter()).is_err());

        let mut wrong_registration = plan_arguments;
        wrong_registration.push("unused".to_owned());
        assert!(
            native_passband::build_project_authored_test_plan(wrong_registration.into_iter())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn exp0013_export_preserves_acceleration_and_velocity_and_refuses_same_unit_fixture()
    -> Result<(), Box<dyn Error>> {
        let fixture = synthetic_typed_run_fixture()?;
        let plan_arguments = vec![
            fixture.object_root.display().to_string(),
            fixture.receipt_path.display().to_string(),
            fixture.configuration_path.display().to_string(),
            fixture.configuration_sha256.clone(),
        ];
        let plan =
            native_passband::build_exp0013_project_authored_test_plan(plan_arguments.into_iter())?;
        validate_value_free_json(&plan)?;
        let plan_value: serde_json::Value = serde_json::from_slice(&plan)?;
        assert_eq!(
            plan_value["schema_version"],
            native_passband::EXP0013_PLAN_SCHEMA
        );
        assert_eq!(
            plan_value["exp0013_registration_sha256"],
            native_passband::EXP0013_REGISTRATION_SHA256
        );
        assert!(plan_value.get("exp0012_registration_sha256").is_none());
        assert_eq!(
            plan_value["physical_unit_by_stream"]["CI.AAA.--.HNZ"],
            "M/S**2"
        );
        assert_eq!(
            plan_value["physical_unit_by_stream"]["CI.BBB.00.HHZ"],
            "M/S"
        );
        let plan_sha256 = sha256_hex(&plan);
        let plan_path = fixture._directory.path().join("exp0013-plan.json");
        fs::write(&plan_path, &plan)?;
        let arguments = vec![
            fixture.object_root.display().to_string(),
            fixture.receipt_path.display().to_string(),
            fixture.configuration_path.display().to_string(),
            fixture.configuration_sha256.clone(),
            plan_path.display().to_string(),
            plan_sha256.clone(),
            native_passband::EXP0013_REGISTRATION_SHA256.to_owned(),
        ];
        let export = native_passband::build_exp0013_export(arguments.into_iter())?;
        let value: serde_json::Value = serde_json::from_slice(&export)?;
        assert_eq!(
            value["schema_version"],
            native_passband::EXP0013_EXPORT_SCHEMA
        );
        assert_eq!(
            value["exporter_identity"],
            native_passband::EXP0013_EXPORTER_IDENTITY
        );
        assert_eq!(
            value["exp0013_registration_sha256"],
            native_passband::EXP0013_REGISTRATION_SHA256
        );
        assert!(value.get("exp0012_registration_sha256").is_none());
        assert_eq!(value["plan_sha256"], plan_sha256);
        let streams = value["streams"]
            .as_array()
            .ok_or("EXP-0013 streams are not an array")?;
        assert_eq!(streams.len(), 2);
        let units = streams
            .iter()
            .map(|stream| {
                Ok((
                    stream["fdsn"]
                        .as_str()
                        .ok_or("EXP-0013 stream FDSN is not text")?,
                    stream["physical_unit"]
                        .as_str()
                        .ok_or("EXP-0013 physical unit is not text")?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()?;
        assert_eq!(units.get("CI.AAA.--.HNZ"), Some(&"M/S**2"));
        assert_eq!(units.get("CI.BBB.00.HHZ"), Some(&"M/S"));
        assert_eq!(
            value["claim_limits"]["acceleration_velocity_equivalence"],
            false
        );
        assert_eq!(
            value["claim_limits"]["cross_unit_amplitude_comparison"],
            false
        );
        assert!(streams.iter().all(|stream| {
            stream["frames"].as_array().is_some_and(|frames| {
                !frames.is_empty()
                    && frames.iter().all(|frame| {
                        frame["passband_basis"]["response_removed"] == false
                            && frame["passband_basis"]["lookahead_samples"] == 0
                    })
            })
        }));
        let mut partial_edge_frame_observed = false;
        let mut multi_record_frame_observed = false;
        let mut within_window_gap_split_observed = false;
        for stream in streams {
            let frames = stream["frames"]
                .as_array()
                .ok_or("EXP-0013 frames are not an array")?;
            let mut frame_counts = BTreeMap::<(String, i64), usize>::new();
            for frame in frames {
                let scalar = frame["scalar_values"]
                    .as_array()
                    .ok_or("EXP-0013 scalar values are not an array")?;
                let filtered = frame["filtered_values"]
                    .as_array()
                    .ok_or("EXP-0013 filtered values are not an array")?;
                let owner_runs = frame["owner_runs"]
                    .as_array()
                    .ok_or("EXP-0013 owner runs are not an array")?;
                let owned_samples = owner_runs.iter().try_fold(0_u64, |total, run| {
                    total
                        .checked_add(
                            run["count"]
                                .as_u64()
                                .ok_or("EXP-0013 owner-run count is not an integer")?,
                        )
                        .ok_or("EXP-0013 owner-run count overflow")
                })?;
                assert_eq!(usize::try_from(owned_samples)?, scalar.len());
                assert_eq!(scalar.len(), filtered.len());
                partial_edge_frame_observed |= scalar.len() < 100;
                multi_record_frame_observed |= owner_runs.len() > 1;
                let interval_id = frame["interval_id"]
                    .as_str()
                    .ok_or("EXP-0013 frame interval is not text")?
                    .to_owned();
                let window_index = frame["window_index"]
                    .as_i64()
                    .ok_or("EXP-0013 window index is not an integer")?;
                let count = frame_counts.entry((interval_id, window_index)).or_default();
                *count += 1;
                within_window_gap_split_observed |= *count > 1;
            }
        }
        assert!(partial_edge_frame_observed);
        assert!(multi_record_frame_observed);
        assert!(within_window_gap_split_observed);
        assert_stage_two_hash_contract(&value)?;
        assert_stage_two_utc_contract(&value)?;

        let mut changed_plan = plan_value;
        changed_plan["physical_unit_by_stream"]["CI.AAA.--.HNZ"] = serde_json::json!("M/S");
        let mut changed_plan_bytes = serde_json::to_vec_pretty(&changed_plan)?;
        changed_plan_bytes.push(b'\n');
        let changed_plan_path = fixture
            ._directory
            .path()
            .join("exp0013-changed-unit-plan.json");
        fs::write(&changed_plan_path, &changed_plan_bytes)?;
        let changed_arguments = vec![
            fixture.object_root.display().to_string(),
            fixture.receipt_path.display().to_string(),
            fixture.configuration_path.display().to_string(),
            fixture.configuration_sha256,
            changed_plan_path.display().to_string(),
            sha256_hex(&changed_plan_bytes),
            native_passband::EXP0013_REGISTRATION_SHA256.to_owned(),
        ];
        assert!(native_passband::build_exp0013_export(changed_arguments.into_iter()).is_err());

        let wrong = synthetic_run_fixture()?;
        let wrong_plan_arguments = vec![
            wrong.object_root.display().to_string(),
            wrong.receipt_path.display().to_string(),
            wrong.configuration_path.display().to_string(),
            wrong.configuration_sha256.clone(),
        ];
        let wrong_plan = native_passband::build_exp0013_project_authored_test_plan(
            wrong_plan_arguments.into_iter(),
        )?;
        let wrong_plan_path = wrong._directory.path().join("exp0013-wrong-plan.json");
        fs::write(&wrong_plan_path, &wrong_plan)?;
        let wrong_arguments = vec![
            wrong.object_root.display().to_string(),
            wrong.receipt_path.display().to_string(),
            wrong.configuration_path.display().to_string(),
            wrong.configuration_sha256,
            wrong_plan_path.display().to_string(),
            sha256_hex(&wrong_plan),
            native_passband::EXP0013_REGISTRATION_SHA256.to_owned(),
        ];
        assert!(native_passband::build_exp0013_export(wrong_arguments.into_iter()).is_err());
        Ok(())
    }
}
