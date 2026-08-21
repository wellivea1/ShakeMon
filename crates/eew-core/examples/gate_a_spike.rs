//! Runs finite private archive records through the causal detector-input path.
//!
//! Every archive record is admitted and normalized through the production
//! seams, then delivered by the ADR-0040 runner no earlier than its decoded
//! complete-record end. The runner owns one fresh detector-input pipeline,
//! preserves the configured component deadline, and performs one explicit
//! final flush. Its JSON is value-free historical replay evidence, not a
//! transport-latency or warning result.
//!
//! Usage:
//!
//! ```text
//! cargo run -p eew-core --example gate_a_spike -- \
//!   <corpus-root> <channel-pattern-with-@> <stationxml-object> \
//!   [<channel-pattern-with-@> <stationxml-object> ...]
//! ```
//!
//! Supplying more than one pattern/XML pair runs the combined-station slice.
//! Reversing those pairs must produce the same canonical schedule and output
//! hashes. `EEW_COMPONENT_DEADLINE_NANOS` remains a diagnostic override; the
//! registered EXP-0004 execution uses its 250,000,000 ns default.

#![allow(
    clippy::print_stdout,
    reason = "a diagnostic example writes one bounded JSON result to stdout"
)]

use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use eew_capture::{CaptureWriter, FilesystemCaptureStorage};
use eew_core::{
    ArchiveOrigin, ArchiveRecordWalker, CanonicalOrientationConfig,
    CausalArchiveDetectorInputReplaySummary, CausalArchiveReplayLimits, CausalPassbandConfig,
    CausalResamplingConfig, ComponentAssemblyConfig, ComponentCoherenceConfig,
    DetectorInputPipelineConfig, WaveformHealthConfig, find_repository_root,
    normalize_archive_record, plan_causal_archive_replay, run_causal_archive_detector_input_replay,
};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
};
use serde::Serialize;

const MAX_RECORDS_PER_CHANNEL: u64 = 400;
const MAX_RESULT_BYTES: usize = 16 * 1024 * 1024;
const RESULT_SCHEMA: &str = "eew.gate-a-causal-archive-spike/3";

#[derive(Debug)]
struct StationInput {
    channel_pattern: String,
    stationxml_object: String,
}

#[derive(Clone, Debug, Serialize)]
struct ObjectInputSummary {
    canonical_source: String,
    admitted_records: u64,
    earliest_record_start_utc: UtcTimestamp,
    earliest_complete_record_availability_utc: UtcTimestamp,
    latest_complete_record_availability_utc: UtcTimestamp,
    minimum_record_duration_nanos: u64,
    median_record_duration_nanos: u64,
    maximum_record_duration_nanos: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
struct StationFrameSummary {
    emitted_frames: u64,
    available_frames: u64,
    unavailable_frames: u64,
}

#[derive(Clone, Debug, Serialize)]
struct GateAArchiveResult {
    schema_version: &'static str,
    evidence_class: &'static str,
    qualification: &'static str,
    records_per_channel_limit: u64,
    object_inputs: Vec<ObjectInputSummary>,
    station_frames: BTreeMap<String, StationFrameSummary>,
    unavailable_reasons: BTreeMap<String, u64>,
    replay: CausalArchiveDetectorInputReplaySummary,
}

fn main() -> Result<(), Box<dyn Error>> {
    let (root, station_inputs) = parse_arguments()?;
    let scratch = tempfile::tempdir()?;
    let writer = CaptureWriter::new(Arc::new(FilesystemCaptureStorage::new(
        scratch.path().to_path_buf(),
    )?));

    let mut all_records = Vec::new();
    let mut object_inputs = Vec::new();
    for station_input in &station_inputs {
        let xml_bytes = fs::read(root.join(&station_input.stationxml_object))?;
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("scedc-pds")?,
            EndpointId::new("ARCHIVE:stationxml")?,
            TransportSessionId::new("gate-a-spike")?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_483_920_000_000_000_000)?),
            "https://scedc-pds.s3.us-west-2.amazonaws.com/FDSNstationXML",
        )?;
        let snapshot = admit_stationxml(&xml_bytes, provenance, StationXmlLimits::default())?;

        for suffix in ["Z", "N", "E"] {
            let key = station_input.channel_pattern.replace('@', suffix);
            let object = fs::read(root.join("continuous_waveforms").join(format!("{key}.ms")))?;
            let origin = ArchiveOrigin {
                provider: "scedc-pds".to_owned(),
                endpoint: "scedc-pds".to_owned(),
                object_key: key,
                receipt_sha256: "0".repeat(64),
            };
            let mut walker = ArchiveRecordWalker::new(&object);
            let mut object_records = Vec::new();
            while let Some(next) = walker.next_record() {
                let (ordinal, bytes) = next?;
                if ordinal >= MAX_RECORDS_PER_CHANNEL {
                    break;
                }
                object_records.push(normalize_archive_record(
                    &writer,
                    &origin,
                    bytes,
                    ordinal,
                    MiniSeedLimits::default(),
                    &[&snapshot],
                )?);
            }
            object_inputs.push(summarize_object(&object_records)?);
            all_records.extend(object_records);
        }
    }

    let component_deadline_nanos = std::env::var("EEW_COMPONENT_DEADLINE_NANOS")
        .ok()
        .map(|value| value.parse())
        .transpose()?
        .unwrap_or(250_000_000);
    let pipeline_config = DetectorInputPipelineConfig::new(
        ComponentAssemblyConfig::new(component_deadline_nanos, 512, 2_048, 64, 32, 128, 512)?,
        WaveformHealthConfig::default(),
        CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 64, 4_096)?,
        CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)?,
        CanonicalOrientationConfig::bounded(),
        ComponentCoherenceConfig::new(2, 32, 32, 4_096)?,
    );
    let plan = plan_causal_archive_replay(all_records, CausalArchiveReplayLimits::default())?;
    let execution = run_causal_archive_detector_input_replay(plan, pipeline_config)?;

    let mut station_frames = BTreeMap::new();
    let mut unavailable_reasons = BTreeMap::new();
    for frame in execution.frames() {
        let station = frame
            .component_window()
            .summary()
            .group
            .station()
            .to_owned();
        let station_summary: &mut StationFrameSummary = station_frames.entry(station).or_default();
        station_summary.emitted_frames = station_summary
            .emitted_frames
            .checked_add(1)
            .ok_or("station frame counter overflow")?;
        if frame.orientation().canonical().is_some() {
            station_summary.available_frames = station_summary
                .available_frames
                .checked_add(1)
                .ok_or("available frame counter overflow")?;
        } else {
            station_summary.unavailable_frames = station_summary
                .unavailable_frames
                .checked_add(1)
                .ok_or("unavailable frame counter overflow")?;
            let reason = serde_json::to_string(&frame.orientation().summary().availability)?;
            let count = unavailable_reasons.entry(reason).or_insert(0_u64);
            *count = count
                .checked_add(1)
                .ok_or("unavailable reason counter overflow")?;
        }
    }

    let result = GateAArchiveResult {
        schema_version: RESULT_SCHEMA,
        evidence_class: "historical_scientific_replay",
        qualification: "causal archive reachability only; no transport latency, detector accuracy, warning, or operational qualification",
        records_per_channel_limit: MAX_RECORDS_PER_CHANNEL,
        object_inputs,
        station_frames,
        unavailable_reasons,
        replay: execution.summary().clone(),
    };
    let json = serde_json::to_vec_pretty(&result)?;
    if json.len() > MAX_RESULT_BYTES {
        return Err(format!(
            "value-free result is {} bytes; configured maximum is {MAX_RESULT_BYTES}",
            json.len()
        )
        .into());
    }
    emit_result(&json)?;
    Ok(())
}

fn emit_result(json: &[u8]) -> Result<(), Box<dyn Error>> {
    let Some(configured_path) = std::env::var_os("EEW_GATE_A_RESULT_PATH") else {
        println!("{}", String::from_utf8(json.to_vec())?);
        return Ok(());
    };
    let configured_path = PathBuf::from(configured_path);
    if !configured_path.is_absolute() {
        return Err("EEW_GATE_A_RESULT_PATH must be an absolute path".into());
    }
    let parent = configured_path
        .parent()
        .ok_or("EEW_GATE_A_RESULT_PATH has no parent directory")?;
    let file_name = configured_path
        .file_name()
        .ok_or("EEW_GATE_A_RESULT_PATH has no file name")?;
    let canonical_parent = parent.canonicalize()?;
    refuse_git_worktree(&canonical_parent)?;
    let target = canonical_parent.join(file_name);
    if target.exists() {
        return Err(format!("refusing to overwrite existing result {}", target.display()).into());
    }
    let mut temporary = tempfile::NamedTempFile::new_in(&canonical_parent)?;
    temporary.as_file_mut().write_all(json)?;
    temporary.as_file_mut().flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist_noclobber(&target)?;
    Ok(())
}

fn refuse_git_worktree(parent: &Path) -> Result<(), Box<dyn Error>> {
    if let Some(repository) = find_repository_root(parent) {
        return Err(format!(
            "refusing to write private result beneath Git worktree {}",
            repository.display()
        )
        .into());
    }
    Ok(())
}

fn parse_arguments() -> Result<(PathBuf, Vec<StationInput>), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let root = arguments
        .next()
        .ok_or("usage: gate_a_spike <corpus-root> <channel-pattern-with-@> <stationxml-object> [<channel-pattern-with-@> <stationxml-object> ...]")?;
    let remaining = arguments.collect::<Vec<_>>();
    if remaining.len() < 2 || remaining.len() % 2 != 0 {
        return Err("usage: gate_a_spike <corpus-root> <channel-pattern-with-@> <stationxml-object> [<channel-pattern-with-@> <stationxml-object> ...]".into());
    }
    let station_inputs = remaining
        .chunks_exact(2)
        .map(|pair| StationInput {
            channel_pattern: pair[0].clone(),
            stationxml_object: pair[1].clone(),
        })
        .collect();
    Ok((PathBuf::from(root), station_inputs))
}

fn summarize_object(
    records: &[eew_core::NormalizedWaveformRecord],
) -> Result<ObjectInputSummary, Box<dyn Error>> {
    let first = records
        .first()
        .ok_or("archive object contained no admitted records")?;
    let mut starts = Vec::with_capacity(records.len());
    let mut ends = Vec::with_capacity(records.len());
    let mut durations = Vec::with_capacity(records.len());
    for record in records {
        let admitted = record.admitted_miniseed();
        let start = admitted.start_time_utc();
        let end = admitted.expected_next_sample_time_utc();
        let duration = end
            .unix_nanos()
            .checked_sub(start.unix_nanos())
            .ok_or("archive record end preceded its start")?;
        starts.push(start);
        ends.push(end);
        durations.push(u64::try_from(duration)?);
    }
    starts.sort_unstable();
    ends.sort_unstable();
    durations.sort_unstable();
    Ok(ObjectInputSummary {
        canonical_source: first
            .admitted_miniseed()
            .source()
            .source()
            .canonical()
            .to_owned(),
        admitted_records: u64::try_from(records.len())?,
        earliest_record_start_utc: starts[0],
        earliest_complete_record_availability_utc: ends[0],
        latest_complete_record_availability_utc: ends[ends.len() - 1],
        minimum_record_duration_nanos: durations[0],
        median_record_duration_nanos: durations[durations.len() / 2],
        maximum_record_duration_nanos: durations[durations.len() - 1],
    })
}
