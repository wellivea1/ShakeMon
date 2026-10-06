//! Private production-value exporter for the registered EXP-0008 Stage-2 tool.
//!
//! This is not an independent reference implementation. It reruns the exact
//! Rust production path only after the hash-bound Stage-1 evaluator authorizes
//! Stage 2, and gives the offline Python reference tool the production values
//! and coefficient lineage it must compare. The resulting artifact is private,
//! bounded, atomic, and never suitable for publication.

mod public_record_fixture;

use std::{collections::BTreeMap, error::Error, path::PathBuf};

use eew_core::{
    CanonicalOrientationValidity, CausalResamplingAvailability, CausalResamplingConfig,
    CausalResamplingDesignSummary, CausalResamplingValidity, CausalResponseCorrectionBasis,
    ComponentEligibility, ComponentSliceTimingObservation, ComponentWindowTimingBasis,
    PhysicalUnit, ResamplingContinuity,
};
use eew_domain::{ContentHash, UtcTimestamp};
use eew_ingest::TimingPrecisionBasis;
use serde::{Deserialize, Serialize, Serializer, ser::Error as _};

use super::{
    ARCHIVE_ENDPOINT_ID, AdmittedStationXmlSnapshot, BTreeSet, CONFIGURATION_SCHEMA,
    DetectorInputFrame, EDGE_RULE, EVALUATION_SCHEMA, EVALUATOR_IDENTITY, EVIDENCE_CLASS,
    EventRichConfiguration, EventRichIntervalResult, IntervalExecutionContext,
    MAX_INPUT_RESULT_BYTES, PROVIDER_ID, ResultCorpusIdentity, SOURCE_TERMS_ID,
    StationEqualityVerdict, admit_station_snapshots, build_comparison_contract, configured_station,
    event_hash, execute_interval, find_repository_root, load_configuration, parse_fdsn,
    read_bounded_file, refuse_file_in_git_worktree, sha256_hex, validate_sha256,
    validate_value_free_json, verify_event_rich_receipt, write_result_to_path,
};

pub(super) const EXPORT_SCHEMA: &str = "eew.gate-a-event-rich-stage-2-production/7";
const EXPORTER_IDENTITY: &str = "eew-core/event-rich-gate-a-stage-2-production-export/7";
pub(super) const SEMANTIC_EXPORT_SCHEMA: &str = "eew.gate-a-event-rich-stage-2-production/8";
const SEMANTIC_EXPORTER_IDENTITY: &str =
    "eew-core/exp0009-semantic-gate-a-stage-2-production-export/1";
pub(super) const RECORD_SAMPLE_EXPORT_SCHEMA: &str = "eew.gate-a-event-rich-stage-2-production/9";
const RECORD_SAMPLE_EXPORTER_IDENTITY: &str =
    "eew-core/exp0010-record-sample-gate-a-stage-2-production-export/1";
const SEMANTIC_TIMING_SCHEMA: &str = "eew.gate-a-semantic-alignment-timing/1";
const SEMANTIC_ALIGNMENT_IDENTITY: &str = "metadata-derived-semantic-sample-projection/1";
const RECORD_SAMPLE_ALIGNMENT_IDENTITY: &str = "raw-record-content-sample-projection/1";
pub(super) const MAX_STAGE_TWO_BYTES: usize = 256 * 1_048_576;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExportLineage {
    Exp0008ExactJoin,
    Exp0009SemanticIdentity,
    Exp0010RecordSampleIdentity,
}

impl ExportLineage {
    const fn schema(self) -> &'static str {
        match self {
            Self::Exp0008ExactJoin => EXPORT_SCHEMA,
            Self::Exp0009SemanticIdentity => SEMANTIC_EXPORT_SCHEMA,
            Self::Exp0010RecordSampleIdentity => RECORD_SAMPLE_EXPORT_SCHEMA,
        }
    }

    const fn exporter_identity(self) -> &'static str {
        match self {
            Self::Exp0008ExactJoin => EXPORTER_IDENTITY,
            Self::Exp0009SemanticIdentity => SEMANTIC_EXPORTER_IDENTITY,
            Self::Exp0010RecordSampleIdentity => RECORD_SAMPLE_EXPORTER_IDENTITY,
        }
    }

    const fn deterministic_hash_domain(self) -> &'static [u8] {
        match self {
            Self::Exp0008ExactJoin => b"eew-gate-a-event-rich-stage-2-production-v7\0",
            Self::Exp0009SemanticIdentity => b"eew-gate-a-exp0009-semantic-stage-2-production-v1\0",
            Self::Exp0010RecordSampleIdentity => {
                b"eew-gate-a-exp0010-record-sample-stage-2-production-v1\0"
            }
        }
    }

    const fn includes_semantic_timing(self) -> bool {
        matches!(
            self,
            Self::Exp0009SemanticIdentity | Self::Exp0010RecordSampleIdentity
        )
    }

    const fn alignment_identity(self) -> &'static str {
        match self {
            Self::Exp0008ExactJoin | Self::Exp0009SemanticIdentity => SEMANTIC_ALIGNMENT_IDENTITY,
            Self::Exp0010RecordSampleIdentity => RECORD_SAMPLE_ALIGNMENT_IDENTITY,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct StageTwoStreamDesign {
    fdsn: String,
    unit: PhysicalUnit,
    #[serde(serialize_with = "serialize_stage_two_hashes")]
    response_correction_basis: CausalResponseCorrectionBasis,
    resampling_config: CausalResamplingConfig,
    #[serde(serialize_with = "serialize_stage_two_hashes")]
    resampling_design: CausalResamplingDesignSummary,
}

fn serialize_stage_two_hashes<T, S>(value: &T, serializer: S) -> Result<S::Ok, S::Error>
where
    T: Serialize,
    S: Serializer,
{
    let mut encoded = serde_json::to_value(value).map_err(S::Error::custom)?;
    canonicalize_sha256_fields(&mut encoded).map_err(S::Error::custom)?;
    encoded.serialize(serializer)
}

pub(super) fn canonicalize_sha256_fields(value: &mut serde_json::Value) -> Result<(), String> {
    canonicalize_fields_scoped(value, false)
}

/// Archive normalization carries an empty transport-capture manifest marker.
/// Preserve that exact unavailable value; all other hash fields stay strict.
pub(super) fn canonicalize_archive_sha256_fields(
    value: &mut serde_json::Value,
) -> Result<(), String> {
    canonicalize_fields_scoped(value, true)
}

fn canonicalize_fields_scoped(value: &mut serde_json::Value, archive: bool) -> Result<(), String> {
    match value {
        serde_json::Value::Object(fields) => {
            for (name, value) in fields {
                if name.ends_with("_sha256") {
                    if !(archive && name == "capture_manifest_sha256" && value.as_str() == Some(""))
                    {
                        canonicalize_sha256_value(value)?;
                    }
                } else {
                    canonicalize_fields_scoped(value, archive)?;
                }
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                canonicalize_fields_scoped(value, archive)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn canonicalize_sha256_value(value: &mut serde_json::Value) -> Result<(), String> {
    match value {
        serde_json::Value::String(text) => validate_sha256(text).map_err(|error| error.to_string()),
        serde_json::Value::Null => Ok(()),
        serde_json::Value::Array(values) if values.len() == 32 => {
            let bytes = values
                .iter()
                .map(|value| {
                    value
                        .as_u64()
                        .and_then(|value| u8::try_from(value).ok())
                        .ok_or("SHA-256 byte array contains a non-byte value")
                })
                .collect::<Result<Vec<_>, _>>()?;
            let bytes: [u8; 32] = bytes
                .try_into()
                .map_err(|_| "SHA-256 byte array has the wrong length")?;
            *value = serde_json::Value::String(ContentHash::from_bytes(bytes).to_hex());
            Ok(())
        }
        _ => Err("Stage-2 SHA-256 field is not canonical hexadecimal or 32 bytes".to_owned()),
    }
}

#[derive(Debug, Serialize)]
struct StageTwoInstrumentResponseGrid {
    fdsn: String,
    magnitude: Vec<f64>,
    phase_radians: Vec<f64>,
}

#[derive(Debug, Serialize)]
struct StageTwoChannelValues {
    fdsn: String,
    continuity: ResamplingContinuity,
    availability: CausalResamplingAvailability,
    validity: Option<CausalResamplingValidity>,
    output_start_utc: Option<UtcTimestamp>,
    output_end_exclusive_utc: Option<UtcTimestamp>,
    output_grid_phase_nanos: Option<i64>,
    timing_precision_basis: TimingPrecisionBasis,
    timing_quantum_nanos: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    semantic_alignment_timing: Option<StageTwoSemanticAlignmentTiming>,
    values: Option<Vec<f64>>,
}

#[derive(Debug, Serialize)]
struct StageTwoSemanticAlignmentTiming {
    schema_version: &'static str,
    alignment_identity: &'static str,
    output_to_native_index_factor: u32,
    native_sample_count: u32,
    input_timing_basis: ComponentWindowTimingBasis,
    input_slice_timing: Vec<ComponentSliceTimingObservation>,
}

#[derive(Debug, Serialize)]
struct StageTwoCanonicalValues {
    unit: PhysicalUnit,
    output_start_utc: UtcTimestamp,
    output_end_exclusive_utc: UtcTimestamp,
    validity: CanonicalOrientationValidity,
    z_up: Vec<f64>,
    north: Vec<f64>,
    east: Vec<f64>,
}

#[derive(Debug, Serialize)]
struct StageTwoProductionFrame {
    group: String,
    window_index: i64,
    window_start_utc: UtcTimestamp,
    window_end_exclusive_utc: UtcTimestamp,
    eligibility: ComponentEligibility,
    first_observed: bool,
    reset: bool,
    instrument_residual_delay_nanos: Option<i64>,
    channels: Vec<StageTwoChannelValues>,
    canonical: Option<StageTwoCanonicalValues>,
}

#[derive(Debug, Serialize)]
struct StageTwoIntervalProduction {
    interval_id: String,
    stage_one_summary: EventRichIntervalResult,
    frames: Vec<StageTwoProductionFrame>,
}

#[derive(Debug, Serialize)]
struct StageTwoPrivateClaimLimits {
    derived_production_values_retained: bool,
    raw_provider_values_retained: bool,
    public_redistribution_authorized: bool,
    detector_threshold_tuning: bool,
    detector_or_picker_selection: bool,
    protected_comparison: bool,
    captured_or_modeled_latency: bool,
    warning_time: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Debug, Serialize)]
struct StageTwoProductionExport {
    schema_version: &'static str,
    exporter_identity: &'static str,
    evidence_class: &'static str,
    qualification: &'static str,
    configuration_schema: &'static str,
    configuration_sha256: String,
    stage_one_evaluation_schema: &'static str,
    stage_one_evaluator_identity: &'static str,
    stage_one_evaluation_sha256: String,
    stage_one_evaluation_deterministic_summary_sha256: String,
    stage_two_authorized: bool,
    run_id: String,
    run_station_order: Vec<String>,
    corpus: ResultCorpusIdentity,
    native_sample_rate_hz: u32,
    target_sample_rate_hz: u32,
    frozen_edge_rule: &'static str,
    response_frequency_hz: Vec<f64>,
    instrument_response_grids: Vec<StageTwoInstrumentResponseGrid>,
    stream_designs: Vec<StageTwoStreamDesign>,
    intervals: Vec<StageTwoIntervalProduction>,
    claim_limits: StageTwoPrivateClaimLimits,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Deserialize)]
struct ComparableStageOneEvaluation {
    schema_version: String,
    evaluator_identity: String,
    evidence_class: String,
    configuration_sha256: String,
    input_result_sha256_by_run: BTreeMap<String, String>,
    required_runs_present: bool,
    combined_station_order_schedule_equal: bool,
    combined_station_order_decision_equal: bool,
    station_equalities: BTreeMap<String, StationEqualityVerdict>,
    all_registered_stage_one_invariants_pass: bool,
    both_exact_stations_meet_floor: bool,
    stage_two_authorized: bool,
    scientific_gate_c1: String,
    warning_capability: bool,
    deterministic_summary_sha256: String,
}

pub(super) fn export(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let json = build_export(arguments)?;
    let configured_path = std::env::var_os("EEW_GATE_A_STAGE_2_PRODUCTION_PATH")
        .map(PathBuf::from)
        .ok_or("EEW_GATE_A_STAGE_2_PRODUCTION_PATH is required")?;
    write_result_to_path(&configured_path, &json)
}

pub(super) fn export_semantic(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    let json = build_semantic_export(arguments)?;
    let configured_path = std::env::var_os("EEW_GATE_A_EXP0009_PRODUCTION_PATH")
        .map(PathBuf::from)
        .ok_or("EEW_GATE_A_EXP0009_PRODUCTION_PATH is required")?;
    write_result_to_path(&configured_path, &json)
}

pub(super) fn export_record_sample(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    let json = build_record_sample_export(arguments)?;
    let configured_path = std::env::var_os("EEW_GATE_A_EXP0010_PRODUCTION_PATH")
        .map(PathBuf::from)
        .ok_or("EEW_GATE_A_EXP0010_PRODUCTION_PATH is required")?;
    write_result_to_path(&configured_path, &json)
}

pub(super) fn export_public_record_fixture(
    arguments: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    public_record_fixture::export(arguments)
}

pub(super) fn build_export(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    build_export_for(arguments, ExportLineage::Exp0008ExactJoin)
}

pub(super) fn build_semantic_export(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    build_export_for(arguments, ExportLineage::Exp0009SemanticIdentity)
}

pub(super) fn build_record_sample_export(
    arguments: impl Iterator<Item = String>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    build_export_for(arguments, ExportLineage::Exp0010RecordSampleIdentity)
}

fn build_export_for(
    arguments: impl Iterator<Item = String>,
    lineage: ExportLineage,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 6 {
        return Err(usage().into());
    }
    let corpus_root = PathBuf::from(&fields[0]);
    let receipt_path = PathBuf::from(&fields[1]);
    let configuration_path = PathBuf::from(&fields[2]);
    let expected_configuration_sha256 = &fields[3];
    let evaluation_path = PathBuf::from(&fields[4]);
    let expected_evaluation_sha256 = &fields[5];

    let (configuration, configuration_sha256) =
        load_configuration(&configuration_path, expected_configuration_sha256)?;
    let evaluation = verify_stage_one_authorization(
        &evaluation_path,
        expected_evaluation_sha256,
        &configuration,
        &configuration_sha256,
    )?;
    let root = corpus_root.canonicalize()?;
    if !root.is_dir() {
        return Err("the corpus object root is not a directory".into());
    }
    if find_repository_root(&root).is_some() {
        return Err("refusing to read provider payloads from a Git worktree".into());
    }
    let receipt = verify_event_rich_receipt(&receipt_path, &configuration)?;

    let first_station = configuration
        .stations
        .first()
        .ok_or("event-rich configuration has no first station")?;
    let second_station = configuration
        .stations
        .get(1)
        .ok_or("event-rich configuration has no second station")?;
    let combined_run_id = format!(
        "{}_then_{}",
        first_station.station_id, second_station.station_id
    );
    let selected_run = configuration
        .required_runs
        .iter()
        .find(|run| run.run_id == combined_run_id)
        .ok_or("configuration has no registered first-then-second combined run")?
        .clone();
    if selected_run.station_order
        != [
            first_station.station_id.clone(),
            second_station.station_id.clone(),
        ]
    {
        return Err("registered Stage-2 production run has the wrong station order".into());
    }

    let selected_stations = selected_run
        .station_order
        .iter()
        .map(|station_id| configured_station(&configuration, station_id))
        .collect::<Result<Vec<_>, _>>()?;
    let snapshots = admit_station_snapshots(&root, &receipt, &configuration, &selected_stations)?;
    let execution_context = IntervalExecutionContext {
        root: &root,
        receipt: &receipt,
        configuration: &configuration,
        selected_run: &selected_run,
        snapshots: &snapshots,
    };
    let mut stable_registrations = BTreeMap::new();
    let mut stream_designs = BTreeMap::new();
    let mut intervals = Vec::with_capacity(configuration.intervals.len());
    for interval in &configuration.intervals {
        let executed = execute_interval(&execution_context, interval, &mut stable_registrations)?;
        let frames = executed
            .frames
            .iter()
            .filter(|frame| {
                let timing = &frame.component_window().summary().window_timing_basis;
                timing.window_start_utc.unix_nanos() >= interval.start_unix_nanos
                    && timing.window_end_exclusive_utc.unix_nanos()
                        <= interval.end_exclusive_unix_nanos
            })
            .map(|frame| export_frame(frame, &mut stream_designs, lineage))
            .collect::<Result<Vec<_>, _>>()?;
        let mut frame_count_by_group = BTreeMap::<String, u64>::new();
        for frame in &frames {
            let count = frame_count_by_group.entry(frame.group.clone()).or_default();
            *count = count
                .checked_add(1)
                .ok_or("Stage-2 production frame counter overflow")?;
        }
        for (group, station) in &executed.result.stations {
            let count = frame_count_by_group.remove(group).unwrap_or_default();
            if count != station.frames {
                return Err(format!(
                    "Stage-2 production frame count for {group} is {count}, expected {}",
                    station.frames
                )
                .into());
            }
        }
        if !frame_count_by_group.is_empty() {
            return Err(
                "Stage-2 production contains a group absent from its Stage-1 summary".into(),
            );
        }
        intervals.push(StageTwoIntervalProduction {
            interval_id: interval.interval_id.clone(),
            stage_one_summary: executed.result,
            frames,
        });
    }
    let response_frequency_hz = (0_u32..=16_384)
        .map(|index| 0.5 + 19.5 * f64::from(index) / 16_384.0)
        .collect::<Vec<_>>();
    let instrument_response_grids = build_instrument_response_grids(
        &configuration,
        &snapshots,
        &stream_designs,
        &response_frequency_hz,
    )?;
    let stream_designs = stream_designs.into_values().collect::<Vec<_>>();
    let comparison_summaries = intervals
        .iter()
        .map(|interval| interval.stage_one_summary.clone())
        .collect::<Vec<_>>();
    let comparison =
        build_comparison_contract(&configuration, &selected_run, &comparison_summaries)?;
    if comparison
        .stations
        .values()
        .any(|station| !station.meets_station_sample_floor)
    {
        return Err("Stage-2 production rerun no longer meets the frozen sample floor".into());
    }
    let deterministic_summary_sha256 = event_hash(
        lineage.deterministic_hash_domain(),
        &(
            &configuration_sha256,
            expected_evaluation_sha256,
            &selected_run.run_id,
            &selected_run.station_order,
            &response_frequency_hz,
            &instrument_response_grids,
            &stream_designs,
            &intervals,
            &comparison,
        ),
    )?;
    let result = StageTwoProductionExport {
        schema_version: lineage.schema(),
        exporter_identity: lineage.exporter_identity(),
        evidence_class: EVIDENCE_CLASS,
        qualification: concat!(
            "private Stage-2 production values for offline registered comparison only; ",
            "not a reference, detector result, latency result, warning, or qualification"
        ),
        configuration_schema: CONFIGURATION_SCHEMA,
        configuration_sha256,
        stage_one_evaluation_schema: EVALUATION_SCHEMA,
        stage_one_evaluator_identity: EVALUATOR_IDENTITY,
        stage_one_evaluation_sha256: expected_evaluation_sha256.clone(),
        stage_one_evaluation_deterministic_summary_sha256: evaluation.deterministic_summary_sha256,
        stage_two_authorized: true,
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
        response_frequency_hz,
        instrument_response_grids,
        stream_designs,
        intervals,
        claim_limits: StageTwoPrivateClaimLimits {
            derived_production_values_retained: true,
            raw_provider_values_retained: false,
            public_redistribution_authorized: false,
            detector_threshold_tuning: false,
            detector_or_picker_selection: false,
            protected_comparison: false,
            captured_or_modeled_latency: false,
            warning_time: false,
            warning_capability: false,
            operational_qualification: false,
        },
        deterministic_summary_sha256,
    };
    let json = serde_json::to_vec_pretty(&result)?;
    if json.len() > MAX_STAGE_TWO_BYTES {
        return Err(format!(
            "private Stage-2 production export is {} bytes; maximum is {}",
            json.len(),
            MAX_STAGE_TWO_BYTES
        )
        .into());
    }
    Ok(json)
}

fn build_instrument_response_grids(
    configuration: &EventRichConfiguration,
    snapshots: &BTreeMap<String, AdmittedStationXmlSnapshot>,
    stream_designs: &BTreeMap<String, StageTwoStreamDesign>,
    frequencies_hz: &[f64],
) -> Result<Vec<StageTwoInstrumentResponseGrid>, Box<dyn Error>> {
    let observation_utc = UtcTimestamp::from_unix_nanos(
        configuration
            .intervals
            .first()
            .ok_or("Stage-2 configuration has no interval")?
            .start_unix_nanos,
    )?;
    let mut grids = Vec::new();
    for station in &configuration.stations {
        let snapshot = snapshots
            .get(&station.station_id)
            .ok_or("Stage-2 station snapshot is unavailable")?;
        for stream in &station.streams {
            let design = stream_designs
                .get(&stream.fdsn)
                .ok_or("Stage-2 stream emitted no stable production design")?;
            let epoch = snapshot
                .catalog()
                .resolve(
                    &canonical_source_from_registered_fdsn(&stream.fdsn)?,
                    observation_utc,
                )
                .ok_or("Stage-2 stream has no covering StationXML epoch")?;
            let response = epoch
                .instrument_response()
                .ok_or("Stage-2 stream has no retained instrument response")?;
            let values = design
                .response_correction_basis
                .design
                .normalized_instrument_response_grid(response, 1.0, frequencies_hz)?;
            if values.len() != frequencies_hz.len()
                || values
                    .iter()
                    .any(|value| !value.magnitude.is_finite() || !value.phase_radians.is_finite())
            {
                return Err("Stage-2 production response grid is incomplete".into());
            }
            grids.push(StageTwoInstrumentResponseGrid {
                fdsn: stream.fdsn.clone(),
                magnitude: values.iter().map(|value| value.magnitude).collect(),
                phase_radians: values.iter().map(|value| value.phase_radians).collect(),
            });
        }
    }
    grids.sort_by(|left, right| left.fdsn.cmp(&right.fdsn));
    Ok(grids)
}

fn verify_stage_one_authorization(
    path: &std::path::Path,
    expected_sha256: &str,
    configuration: &EventRichConfiguration,
    configuration_sha256: &str,
) -> Result<ComparableStageOneEvaluation, Box<dyn Error>> {
    validate_sha256(expected_sha256)?;
    let canonical_path = path.canonicalize()?;
    refuse_file_in_git_worktree(&canonical_path, "Stage-1 evaluation")?;
    let bytes = read_bounded_file(
        &canonical_path,
        MAX_INPUT_RESULT_BYTES,
        "Stage-1 evaluation",
    )?;
    validate_value_free_json(&bytes)?;
    if sha256_hex(&bytes) != expected_sha256 {
        return Err("Stage-1 evaluation hash disagrees with the bound hash".into());
    }
    let evaluation: ComparableStageOneEvaluation = serde_json::from_slice(&bytes)?;
    if evaluation.schema_version != EVALUATION_SCHEMA
        || evaluation.evaluator_identity != EVALUATOR_IDENTITY
        || evaluation.evidence_class != EVIDENCE_CLASS
        || evaluation.configuration_sha256 != configuration_sha256
        || !evaluation.required_runs_present
        || !evaluation.combined_station_order_schedule_equal
        || !evaluation.combined_station_order_decision_equal
        || !evaluation.all_registered_stage_one_invariants_pass
        || !evaluation.both_exact_stations_meet_floor
        || !evaluation.stage_two_authorized
        || evaluation.warning_capability
        || evaluation.scientific_gate_c1
            != "unchanged_insufficient_evidence_until_registered_stage_2"
    {
        return Err("Stage-1 evaluation does not authorize the frozen Stage 2".into());
    }
    let expected_runs = configuration
        .required_runs
        .iter()
        .map(|run| run.run_id.clone())
        .collect::<BTreeSet<_>>();
    if evaluation
        .input_result_sha256_by_run
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>()
        != expected_runs
        || evaluation
            .input_result_sha256_by_run
            .values()
            .any(|hash| validate_sha256(hash).is_err())
    {
        return Err("Stage-1 evaluation result lineage is incomplete".into());
    }
    let expected_stations = configuration
        .stations
        .iter()
        .map(|station| station.station_id.clone())
        .collect::<BTreeSet<_>>();
    if evaluation
        .station_equalities
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>()
        != expected_stations
        || evaluation.station_equalities.values().any(|verdict| {
            !verdict.isolated_and_first_combined_station_summary_equal
                || !verdict.isolated_and_second_combined_station_summary_equal
                || !verdict.isolated_and_first_combined_replay_group_equal
                || !verdict.isolated_and_second_combined_replay_group_equal
                || !verdict.isolated_and_first_combined_scientific_output_equal
                || !verdict.isolated_and_second_combined_scientific_output_equal
                || !verdict.candidate_floor_met
                || !verdict.all_required_equalities_pass
        })
    {
        return Err("Stage-1 evaluation station equalities are incomplete".into());
    }
    validate_sha256(&evaluation.deterministic_summary_sha256)?;
    Ok(evaluation)
}

fn export_frame(
    frame: &DetectorInputFrame,
    stream_designs: &mut BTreeMap<String, StageTwoStreamDesign>,
    lineage: ExportLineage,
) -> Result<StageTwoProductionFrame, Box<dyn Error>> {
    let component = frame.component_window().summary();
    let group = group_label(&component.group);
    let channels = frame
        .resampling()
        .channels()
        .iter()
        .map(|channel| {
            let summary = channel.summary();
            let fdsn = registered_fdsn(&summary.canonical_source)?;
            let values = channel.resampled().map(|samples| {
                if samples.values().iter().any(|value| !value.is_finite()) {
                    return Err("Stage-2 production channel contains a non-finite value");
                }
                let basis = samples.basis();
                let design = StageTwoStreamDesign {
                    fdsn: fdsn.clone(),
                    unit: samples.unit(),
                    response_correction_basis: basis.input_basis.clone(),
                    resampling_config: basis.config,
                    resampling_design: basis.design.clone(),
                };
                if let Some(existing) = stream_designs.get(&fdsn) {
                    if existing != &design {
                        return Err("Stage-2 production stream design changed between frames");
                    }
                } else {
                    stream_designs.insert(fdsn.clone(), design);
                }
                Ok(samples.values().to_vec())
            });
            let values = match values {
                Some(values) => Some(values?),
                None => None,
            };
            let semantic_alignment_timing = lineage
                .includes_semantic_timing()
                .then(|| semantic_alignment_timing(frame, &summary.canonical_source, lineage))
                .transpose()?;
            Ok(StageTwoChannelValues {
                fdsn,
                continuity: summary.continuity.clone(),
                availability: summary.availability.clone(),
                validity: summary.validity.clone(),
                output_start_utc: summary.output_start_utc,
                output_end_exclusive_utc: summary.output_end_exclusive_utc,
                output_grid_phase_nanos: summary.output_grid_phase_nanos,
                timing_precision_basis: summary.timing_precision_basis,
                timing_quantum_nanos: summary.timing_quantum_nanos,
                semantic_alignment_timing,
                values,
            })
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let first_observed = channels
        .iter()
        .any(|channel| matches!(channel.continuity, ResamplingContinuity::FirstObserved));
    let reset = channels
        .iter()
        .any(|channel| matches!(channel.continuity, ResamplingContinuity::Reset { .. }));
    let canonical = frame
        .canonical()
        .map(
            |samples| -> Result<StageTwoCanonicalValues, Box<dyn Error>> {
                let output_start_utc = samples
                    .output_start_utc()
                    .ok_or("canonical Stage-2 values have no output start")?;
                let output_end_exclusive_utc = samples
                    .output_end_exclusive_utc()
                    .ok_or("canonical Stage-2 values have no output end")?;
                let mut z_up = Vec::with_capacity(samples.values().len());
                let mut north = Vec::with_capacity(samples.values().len());
                let mut east = Vec::with_capacity(samples.values().len());
                for value in samples.values() {
                    if !value.z_up.is_finite()
                        || !value.north.is_finite()
                        || !value.east.is_finite()
                    {
                        return Err(
                            "Stage-2 canonical production contains a non-finite value".into()
                        );
                    }
                    z_up.push(value.z_up);
                    north.push(value.north);
                    east.push(value.east);
                }
                Ok(StageTwoCanonicalValues {
                    unit: samples.unit(),
                    output_start_utc,
                    output_end_exclusive_utc,
                    validity: samples.validity().clone(),
                    z_up,
                    north,
                    east,
                })
            },
        )
        .transpose()?;
    Ok(StageTwoProductionFrame {
        group,
        window_index: component.window_timing_basis.window_index,
        window_start_utc: component.window_timing_basis.window_start_utc,
        window_end_exclusive_utc: component.window_timing_basis.window_end_exclusive_utc,
        eligibility: component.eligibility,
        first_observed,
        reset,
        instrument_residual_delay_nanos: frame.summary().instrument_residual_delay_nanos,
        channels,
        canonical,
    })
}

fn semantic_alignment_timing(
    frame: &DetectorInputFrame,
    canonical_source: &str,
    lineage: ExportLineage,
) -> Result<StageTwoSemanticAlignmentTiming, Box<dyn Error>> {
    let channel = frame
        .component_window()
        .channels()
        .iter()
        .find(|channel| channel.canonical_source() == canonical_source)
        .ok_or("semantic Stage-2 timing has no matching component channel")?;
    let processing = channel.processing();
    if processing.timing_basis.window_index
        != frame
            .component_window()
            .summary()
            .window_timing_basis
            .window_index
        || processing.timing_basis.sample_rate_hz != 100
        || processing.timing_basis.sample_period_nanos != 10_000_000
        || channel.expected_samples() != 100
        || processing.slice_timing.is_empty()
    {
        return Err("semantic Stage-2 timing evidence has an unsupported native grid".into());
    }
    Ok(StageTwoSemanticAlignmentTiming {
        schema_version: SEMANTIC_TIMING_SCHEMA,
        alignment_identity: lineage.alignment_identity(),
        output_to_native_index_factor: 2,
        native_sample_count: channel.expected_samples(),
        input_timing_basis: processing.timing_basis.clone(),
        input_slice_timing: processing.slice_timing.clone(),
    })
}

pub(super) fn registered_fdsn(canonical_source: &str) -> Result<String, Box<dyn Error>> {
    let source = canonical_source
        .strip_prefix("FDSN:")
        .ok_or("Stage-2 production stream identity has no FDSN prefix")?;
    let fields = source.split('_').collect::<Vec<_>>();
    if fields.len() != 6 {
        return Err("Stage-2 production stream identity is not a six-part FDSN SID".into());
    }
    let location = if fields[2].is_empty() {
        "--"
    } else {
        fields[2]
    };
    let value = format!(
        "{}.{}.{}.{}{}{}",
        fields[0], fields[1], location, fields[3], fields[4], fields[5]
    );
    parse_fdsn(&value)?;
    Ok(value)
}

fn canonical_source_from_registered_fdsn(value: &str) -> Result<String, Box<dyn Error>> {
    let identity = parse_fdsn(value)?;
    let location = if identity.location() == "--" {
        ""
    } else {
        identity.location()
    };
    let channel = identity.channel().as_bytes();
    if channel.len() != 3 {
        return Err("registered Stage-2 channel is not three characters".into());
    }
    Ok(format!(
        "FDSN:{}_{}_{}_{}_{}_{}",
        identity.network(),
        identity.station(),
        location,
        char::from(channel[0]),
        char::from(channel[1]),
        char::from(channel[2])
    ))
}

fn group_label(group: &eew_core::ComponentGroupKey) -> String {
    let location = if group.location().is_empty() {
        "--"
    } else {
        group.location()
    };
    format!(
        "{}.{}.{}.{}",
        group.network(),
        group.station(),
        location,
        group.channel_family()
    )
}

fn usage() -> &'static str {
    concat!(
        "usage: gate_a_coverage <event-rich-stage-2-export|",
        "event-rich-stage-2-semantic-export> <private-object-root> ",
        "<private-acquisition-receipt> <run-configuration-json> ",
        "<run-configuration-sha256> <stage-1-evaluation-json> ",
        "<stage-1-evaluation-sha256>"
    )
}
