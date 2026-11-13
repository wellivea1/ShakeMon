//! Registered invariant evidence for ADR-0041/EXP-0005.
//!
//! EXP-0005's success criterion names the properties a coverage-watermark
//! successor has to hold before any private slice is run through it: exact
//! no-early-release and frontier arithmetic, explicit expected streams,
//! deterministic permutations, sample-packetization scientific invariance with
//! differing availability retained, gap/reset/missing/EOF behaviour and bounds,
//! station isolation, shared-downstream equivalence, and no payload in output.
//!
//! These are that evidence, on synthetic records whose coverage is known
//! exactly. They establish engineering behaviour and nothing about natural
//! signals — planning document 13's rule, and the reason none of this is a
//! Gate A result.

use std::{collections::BTreeSet, error::Error, sync::Arc};

use eew_capture::{CaptureWriter, FilesystemCaptureStorage};
use eew_domain::UtcTimestamp;
use eew_ingest::{AdmittedStationXmlSnapshot, MiniSeedLimits, TimingPrecisionBasis};
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};

use crate::{
    ArchiveOrigin, COVERAGE_WATERMARK_COMPONENT_WINDOW_IDENTITY, CanonicalOrientationConfig,
    CausalArchiveReplayLimits, CausalResamplingConfig, ComponentAssemblyConfig,
    ComponentCoherenceConfig, ComponentEmissionReason, ComponentRole, CoverageUnavailable,
    CoverageWatermarkError, CoverageWatermarkReplayResult, CoverageWindowDecision,
    CoverageWindowOutcome, DetectorInputPipeline, DetectorInputPipelineConfig, ExpectedStream,
    ExpectedStreamIdentity, ExpectedStreamRegistry, ManualClock, NormalizedWaveformRecord,
    WaveformHealthConfig,
    chain_invariance_tests::{CHANNELS, filter_config, snapshot},
    normalize_archive_record, plan_causal_archive_replay, run_causal_archive_detector_input_replay,
    run_coverage_watermark_replay,
};

// Engineering cancellation extensions; prior registered results stay unchanged.
#[test]
fn cooperative_cancellation_returns_no_partial_coverage_result() -> Result<(), Box<dyn Error>> {
    let archive = TestArchive::new()?;
    let metadata = snapshot("CNL01")?;
    let records = station_records(&archive, &metadata, "CNL01", 800, 100, 1)?;
    let limits = CausalArchiveReplayLimits::default();
    let plan = plan_causal_archive_replay(records, limits)?;
    let calls = std::cell::Cell::new(0);
    let result = crate::run_coverage_watermark_replay_cancellable(
        plan,
        registry_for(&metadata, &["CNL01"])?,
        pipeline_config()?,
        limits,
        &|| {
            let next = calls.get() + 1;
            calls.set(next);
            next >= 5
        },
    );
    assert!(matches!(result, Err(CoverageWatermarkError::Cancelled)));
    assert_eq!(calls.get(), 5);
    Ok(())
}

#[test]
fn cooperative_disabled_stop_preserves_original_coverage_and_frame_summaries()
-> Result<(), Box<dyn Error>> {
    let archive = TestArchive::new()?;
    let metadata = snapshot("NOSTP")?;
    let records = station_records(&archive, &metadata, "NOSTP", 800, 100, 1)?;
    let expected = run(records.clone(), registry_for(&metadata, &["NOSTP"])?)?;
    let limits = CausalArchiveReplayLimits::default();
    let actual = crate::run_coverage_watermark_replay_cancellable(
        plan_causal_archive_replay(records, limits)?,
        registry_for(&metadata, &["NOSTP"])?,
        pipeline_config()?,
        limits,
        &|| false,
    )?;
    assert_eq!(actual.summary(), expected.summary());
    assert_eq!(
        actual
            .frames()
            .iter()
            .map(|f| f.summary())
            .collect::<Vec<_>>(),
        expected
            .frames()
            .iter()
            .map(|f| f.summary())
            .collect::<Vec<_>>()
    );
    Ok(())
}

const SAMPLE_RATE_HZ: f64 = 100.0;
const SAMPLE_PERIOD_NANOS: u64 = 10_000_000;
const NETWORK: &str = "XF";
const LOCATION: &str = "00";

struct TestArchive {
    _directory: tempfile::TempDir,
    writer: CaptureWriter,
}

struct PhaseRecordSpec {
    first_sample_index: usize,
    sample_count: usize,
    phase_offset_nanos: u32,
    ordinal: u64,
}

impl TestArchive {
    fn new() -> Result<Self, Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let storage = FilesystemCaptureStorage::new(directory.path().to_path_buf())?;
        Ok(Self {
            writer: CaptureWriter::new(Arc::new(storage)),
            _directory: directory,
        })
    }

    fn record(
        &self,
        metadata: &AdmittedStationXmlSnapshot,
        station: &str,
        channel: &str,
        first_sample_index: usize,
        sample_count: usize,
        ordinal: u64,
    ) -> Result<NormalizedWaveformRecord, Box<dyn Error>> {
        let bytes = record_bytes(station, channel, first_sample_index, sample_count)?;
        let origin = ArchiveOrigin {
            provider: "test-archive".to_owned(),
            endpoint: "test-bucket".to_owned(),
            object_key: format!("{station}-{channel}-{first_sample_index}.ms"),
            receipt_sha256: "a".repeat(64),
        };
        Ok(normalize_archive_record(
            &self.writer,
            &origin,
            &bytes,
            ordinal,
            MiniSeedLimits::default(),
            &[metadata],
        )?)
    }

    fn record_with_phase_offset(
        &self,
        metadata: &AdmittedStationXmlSnapshot,
        station: &str,
        channel: &str,
        spec: PhaseRecordSpec,
    ) -> Result<NormalizedWaveformRecord, Box<dyn Error>> {
        let bytes = record_bytes_with_phase_offset(
            station,
            channel,
            spec.first_sample_index,
            spec.sample_count,
            spec.phase_offset_nanos,
        )?;
        let origin = ArchiveOrigin {
            provider: "test-archive".to_owned(),
            endpoint: "test-bucket".to_owned(),
            object_key: format!("{station}-{channel}-{}-phase.ms", spec.first_sample_index),
            receipt_sha256: "a".repeat(64),
        };
        Ok(normalize_archive_record(
            &self.writer,
            &origin,
            &bytes,
            spec.ordinal,
            MiniSeedLimits::default(),
            &[metadata],
        )?)
    }
}

fn start_time_with_phase_offset(
    sample_index: usize,
    phase_offset_nanos: u32,
) -> Result<NanoTime, Box<dyn Error>> {
    let offset_nanos = u64::try_from(sample_index)?
        .checked_mul(SAMPLE_PERIOD_NANOS)
        .and_then(|value| value.checked_add(u64::from(phase_offset_nanos)))
        .ok_or("test start offset overflow")?;
    let absolute_second = 3_u64
        .checked_add(offset_nanos / 1_000_000_000)
        .ok_or("test second overflow")?;
    let minute = 2_u64
        .checked_add(absolute_second / 60)
        .ok_or("test minute overflow")?;
    if minute >= 60 {
        return Err("test record crossed an hour boundary".into());
    }
    Ok(NanoTime {
        year: 2026,
        day: 226,
        hour: 1,
        minute: u8::try_from(minute)?,
        second: u8::try_from(absolute_second % 60)?,
        nanosecond: u32::try_from(offset_nanos % 1_000_000_000)?,
    })
}

fn record_bytes(
    station: &str,
    channel: &str,
    first_sample_index: usize,
    sample_count: usize,
) -> Result<Vec<u8>, Box<dyn Error>> {
    record_bytes_with_phase_offset(station, channel, first_sample_index, sample_count, 0)
}

fn record_bytes_with_phase_offset(
    station: &str,
    channel: &str,
    first_sample_index: usize,
    sample_count: usize,
    phase_offset_nanos: u32,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut samples = Vec::with_capacity(sample_count);
    for index in 0..sample_count {
        let absolute = first_sample_index
            .checked_add(index)
            .ok_or("test sample index overflow")?;
        samples.push(i32::try_from(absolute)?);
    }
    let record = MseedRecord::new_v3()
        .with_nslc(NETWORK, station, LOCATION, channel)
        .with_start_time(start_time_with_phase_offset(
            first_sample_index,
            phase_offset_nanos,
        )?)
        .with_sample_rate(SAMPLE_RATE_HZ)
        .with_encoding(EncodingFormat::Int32)
        .with_samples(Samples::Int(samples));
    Ok(encode(&record)?)
}

fn pipeline_config() -> Result<DetectorInputPipelineConfig, Box<dyn Error>> {
    Ok(DetectorInputPipelineConfig::new(
        ComponentAssemblyConfig::new(250_000_000, 64, 256, 64, 32, 128, 512)?,
        WaveformHealthConfig::default(),
        filter_config()?,
        CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)?,
        CanonicalOrientationConfig::bounded(),
        ComponentCoherenceConfig::new(2, 32, 32, 4_096)?,
    ))
}

const fn roles() -> [ComponentRole; 3] {
    // Parallel to CHANNELS: HHZ, HHN, HHE.
    [
        ComponentRole::Vertical,
        ComponentRole::NorthHorizontal,
        ComponentRole::EastHorizontal,
    ]
}

fn epoch_sha256(
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    channel: &str,
) -> Result<String, Box<dyn Error>> {
    let canonical = format!(
        "FDSN:{NETWORK}_{station}_{LOCATION}_{}_{}_{}",
        &channel[0..1],
        &channel[1..2],
        &channel[2..3]
    );
    let epochs = metadata.catalog().epochs_for_source(&canonical);
    if epochs.len() != 1 {
        return Err(format!("{canonical} has {} metadata epochs", epochs.len()).into());
    }
    Ok(epochs[0].epoch_sha256().to_hex())
}

fn registry_for(
    metadata: &AdmittedStationXmlSnapshot,
    stations: &[&str],
) -> Result<ExpectedStreamRegistry, Box<dyn Error>> {
    let mut declared = Vec::new();
    for station in stations {
        for (channel, role) in CHANNELS.iter().zip(roles()) {
            declared.push(ExpectedStream {
                identity: ExpectedStreamIdentity::new(NETWORK, station, LOCATION, channel)?,
                role,
                metadata_snapshot_sha256: metadata.raw_sha256(),
                metadata_epoch_id: epoch_sha256(metadata, station, channel)?,
                sample_rate_hz: 100,
                phase_nanos: 0,
                timing_basis: TimingPrecisionBasis::MiniSeed3Nanosecond,
            });
        }
    }
    Ok(ExpectedStreamRegistry::new(declared)?)
}

fn run(
    records: Vec<NormalizedWaveformRecord>,
    registry: ExpectedStreamRegistry,
) -> Result<CoverageWatermarkReplayResult, Box<dyn Error>> {
    let limits = CausalArchiveReplayLimits::default();
    let plan = plan_causal_archive_replay(records, limits)?;
    Ok(run_coverage_watermark_replay(
        plan,
        registry,
        pipeline_config()?,
        limits,
    )?)
}

/// One station's three components, each packetized into `chunk` samples.
fn station_records(
    archive: &TestArchive,
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    total_samples: usize,
    chunk: usize,
    first_ordinal: u64,
) -> Result<Vec<NormalizedWaveformRecord>, Box<dyn Error>> {
    let mut records = Vec::new();
    let mut ordinal = first_ordinal;
    for channel in CHANNELS {
        let mut index = 0;
        while index < total_samples {
            let count = chunk.min(total_samples - index);
            records.push(archive.record(metadata, station, channel, index, count, ordinal)?);
            ordinal = ordinal.checked_add(1).ok_or("test ordinal overflow")?;
            index = index.checked_add(count).ok_or("test index overflow")?;
        }
    }
    Ok(records)
}

fn phase_shifted_station_records(
    archive: &TestArchive,
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    later_phase_offset_nanos: u32,
) -> Result<Vec<NormalizedWaveformRecord>, Box<dyn Error>> {
    let mut records = Vec::new();
    let mut ordinal = 0_u64;
    for channel in CHANNELS {
        records.push(archive.record_with_phase_offset(
            metadata,
            station,
            channel,
            PhaseRecordSpec {
                first_sample_index: 0,
                sample_count: 200,
                phase_offset_nanos: 0,
                ordinal,
            },
        )?);
        ordinal = ordinal.checked_add(1).ok_or("test ordinal overflow")?;
        records.push(archive.record_with_phase_offset(
            metadata,
            station,
            channel,
            PhaseRecordSpec {
                first_sample_index: 200,
                sample_count: 200,
                phase_offset_nanos: later_phase_offset_nanos,
                ordinal,
            },
        )?);
        ordinal = ordinal.checked_add(1).ok_or("test ordinal overflow")?;
    }
    Ok(records)
}

fn ready_windows(decisions: &[CoverageWindowDecision]) -> Vec<i64> {
    decisions
        .iter()
        .filter(|decision| decision.outcome == CoverageWindowOutcome::CoverageReady)
        .map(|decision| decision.window_index)
        .collect()
}

#[test]
fn coverage_produces_the_frames_the_deadline_path_could_not() -> Result<(), Box<dyn Error>> {
    // The result this successor exists for, on synthetic records shaped like the
    // real ones: three components whose complete-record ends fall at different
    // instants. Under the 250 ms deadline nothing survives; under a coverage
    // watermark the common interval does.
    let archive = TestArchive::new()?;
    let metadata = snapshot("COVER")?;
    // Deliberately unequal packetization, so no two components ever end
    // together: 250, 300 and 400 samples per record at 100 Hz.
    let mut records = Vec::new();
    let mut ordinal = 0;
    for (channel, chunk) in CHANNELS.iter().zip([250_usize, 300, 400]) {
        let mut index = 0;
        while index < 800 {
            let count = chunk.min(800 - index);
            records.push(archive.record(&metadata, "COVER", channel, index, count, ordinal)?);
            ordinal += 1;
            index += count;
        }
    }

    let limits = CausalArchiveReplayLimits::default();
    let deadline = run_causal_archive_detector_input_replay(
        plan_causal_archive_replay(records.clone(), limits)?,
        pipeline_config()?,
    )?;
    let deadline_available = deadline
        .frames()
        .iter()
        .filter(|frame| frame.canonical().is_some())
        .count();

    let coverage = run(records, registry_for(&metadata, &["COVER"])?)?;
    let coverage_available: usize = coverage
        .summary()
        .groups
        .iter()
        .map(|group| usize::try_from(group.available_frames).unwrap_or(0))
        .sum();

    assert_eq!(
        deadline_available, 0,
        "the deadline path was expected to produce nothing on unaligned records"
    );
    assert!(
        coverage_available > 0,
        "the coverage path produced no available frames either"
    );
    Ok(())
}

#[test]
fn no_window_is_released_before_the_watermark_that_decided_it() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 7. The runner checks this itself and refuses, so the
    // test's job is to confirm the check is reachable and that every decision a
    // successful run produced satisfies it.
    let archive = TestArchive::new()?;
    let metadata = snapshot("EARLY")?;
    let records = station_records(&archive, &metadata, "EARLY", 600, 150, 0)?;
    let result = run(records, registry_for(&metadata, &["EARLY"])?)?;

    assert!(!result.decisions().is_empty());
    for decision in result.decisions() {
        assert!(
            decision.decision_watermark_utc.unix_nanos()
                >= decision.window_end_exclusive_utc.unix_nanos(),
            "window {} was decided at a watermark inside itself",
            decision.window_index
        );
        assert!(
            decision.release_availability_utc.unix_nanos()
                >= decision.decision_watermark_utc.unix_nanos(),
            "window {} was released before its watermark",
            decision.window_index
        );
        // Every contributing record existed before the release.
        for contribution in &decision.contributions {
            assert!(
                contribution.complete_record_availability_utc.unix_nanos()
                    <= decision.release_availability_utc.unix_nanos(),
                "window {} used a record that did not yet exist",
                decision.window_index
            );
        }
    }
    Ok(())
}

#[test]
fn equivalent_packetizations_agree_scientifically_and_differ_in_availability()
-> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 10, and the property that separates a coverage rule
    // from a record-boundary rule. The same samples cut into different records
    // are the same signal; only when they became available differs, and that
    // difference must stay visible rather than being averaged away.
    let archive = TestArchive::new()?;
    let metadata = snapshot("CUTS")?;
    let coarse = run(
        station_records(&archive, &metadata, "CUTS", 600, 300, 0)?,
        registry_for(&metadata, &["CUTS"])?,
    )?;
    let fine = run(
        station_records(&archive, &metadata, "CUTS", 600, 100, 100)?,
        registry_for(&metadata, &["CUTS"])?,
    )?;

    let coarse_group = coarse
        .summary()
        .groups
        .first()
        .ok_or("the coarse run decided no group")?;
    let fine_group = fine
        .summary()
        .groups
        .first()
        .ok_or("the fine run decided no group")?;
    assert!(
        coarse_group.available_frames > 0,
        "the coarse packetization produced no available frames to compare"
    );
    assert_eq!(
        coarse_group.scientific_output_sha256, fine_group.scientific_output_sha256,
        "two legal packetizations of the same samples disagreed scientifically"
    );
    assert_eq!(
        ready_windows(coarse.decisions()),
        ready_windows(fine.decisions())
    );

    // And the availability metrics are not the same, which is the half that
    // must not be hidden: finer records end sooner, so the wait is shorter.
    assert!(
        fine_group.maximum_recordization_wait_nanos < coarse_group.maximum_recordization_wait_nanos,
        "finer packetization did not reduce the recordization wait: {} vs {}",
        fine_group.maximum_recordization_wait_nanos,
        coarse_group.maximum_recordization_wait_nanos
    );
    Ok(())
}

#[test]
fn input_order_does_not_change_any_decision() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 10. The plan is sorted by complete-record end and
    // identity, so the order a caller happens to hold records in cannot reach
    // the frontier arithmetic at all.
    let archive = TestArchive::new()?;
    let metadata = snapshot("ORDER")?;
    let records = station_records(&archive, &metadata, "ORDER", 500, 125, 0)?;
    let forward = run(records.clone(), registry_for(&metadata, &["ORDER"])?)?;

    let mut reversed = records.clone();
    reversed.reverse();
    let backward = run(reversed, registry_for(&metadata, &["ORDER"])?)?;

    let mut interleaved = Vec::new();
    let (head, tail) = records.split_at(records.len() / 2);
    for index in 0..head.len().max(tail.len()) {
        if let Some(record) = tail.get(index) {
            interleaved.push(record.clone());
        }
        if let Some(record) = head.get(index) {
            interleaved.push(record.clone());
        }
    }
    let shuffled = run(interleaved, registry_for(&metadata, &["ORDER"])?)?;

    assert_eq!(
        forward.summary().decision_summary_sha256,
        backward.summary().decision_summary_sha256
    );
    assert_eq!(
        forward.summary().decision_summary_sha256,
        shuffled.summary().decision_summary_sha256
    );
    assert_eq!(forward.decisions(), backward.decisions());
    Ok(())
}

#[test]
fn a_stalled_station_cannot_hold_back_a_healthy_one() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 5 makes the watermark a property of one station. A
    // single global watermark would let the slowest instrument in a network
    // decide when every other instrument's science is allowed to exist.
    let archive = TestArchive::new()?;
    let metadata = snapshot("FAST")?;
    let stalled = snapshot("SLOW")?;
    let mut records = station_records(&archive, &metadata, "FAST", 600, 150, 0)?;
    // SLOW has only one component, so its watermark never rises at all.
    records.push(archive.record(&stalled, "SLOW", "HHZ", 0, 600, 900)?);

    let mut declared = Vec::new();
    for (channel, role) in CHANNELS.iter().zip(roles()) {
        declared.push(ExpectedStream {
            identity: ExpectedStreamIdentity::new(NETWORK, "FAST", LOCATION, channel)?,
            role,
            metadata_snapshot_sha256: metadata.raw_sha256(),
            metadata_epoch_id: epoch_sha256(&metadata, "FAST", channel)?,
            sample_rate_hz: 100,
            phase_nanos: 0,
            timing_basis: TimingPrecisionBasis::MiniSeed3Nanosecond,
        });
        declared.push(ExpectedStream {
            identity: ExpectedStreamIdentity::new(NETWORK, "SLOW", LOCATION, channel)?,
            role,
            metadata_snapshot_sha256: stalled.raw_sha256(),
            metadata_epoch_id: epoch_sha256(&stalled, "SLOW", channel)?,
            sample_rate_hz: 100,
            phase_nanos: 0,
            timing_basis: TimingPrecisionBasis::MiniSeed3Nanosecond,
        });
    }
    let result = run(records, ExpectedStreamRegistry::new(declared)?)?;

    let fast = result
        .summary()
        .groups
        .iter()
        .find(|group| group.group.contains("FAST"))
        .ok_or("the healthy station was not decided")?;
    let slow = result
        .summary()
        .groups
        .iter()
        .find(|group| group.group.contains("SLOW"))
        .ok_or("the stalled station was not summarized")?;
    assert!(
        fast.coverage_ready_windows > 0,
        "a stalled neighbour suppressed a healthy station"
    );
    assert_eq!(
        slow.coverage_ready_windows, 0,
        "a station missing two components produced coverage-ready windows"
    );
    // And the stalled station is decided at end of input rather than silently
    // dropped, so it still appears in the denominator.
    assert!(slow.unavailable_windows > 0);
    Ok(())
}

#[test]
fn a_longer_station_cannot_extend_a_shorter_stations_eof_denominator() -> Result<(), Box<dyn Error>>
{
    let archive = TestArchive::new()?;
    let short_metadata = snapshot("SHORT")?;
    let long_metadata = snapshot("LONG")?;
    let short_records = station_records(&archive, &short_metadata, "SHORT", 350, 100, 0)?;
    let long_records = station_records(&archive, &long_metadata, "LONG", 950, 100, 1_000)?;

    let isolated = run(
        short_records.clone(),
        registry_for(&short_metadata, &["SHORT"])?,
    )?;

    let mut declared = Vec::new();
    for (metadata, station) in [(&short_metadata, "SHORT"), (&long_metadata, "LONG")] {
        for (channel, role) in CHANNELS.iter().zip(roles()) {
            declared.push(ExpectedStream {
                identity: ExpectedStreamIdentity::new(NETWORK, station, LOCATION, channel)?,
                role,
                metadata_snapshot_sha256: metadata.raw_sha256(),
                metadata_epoch_id: epoch_sha256(metadata, station, channel)?,
                sample_rate_hz: 100,
                phase_nanos: 0,
                timing_basis: TimingPrecisionBasis::MiniSeed3Nanosecond,
            });
        }
    }
    let mut combined_records = short_records;
    combined_records.extend(long_records);
    let combined = run(combined_records, ExpectedStreamRegistry::new(declared)?)?;

    let short_group = ExpectedStreamIdentity::new(NETWORK, "SHORT", LOCATION, "HHZ")?
        .group()
        .label();
    let station_decisions = |result: &CoverageWatermarkReplayResult| {
        result
            .decisions()
            .iter()
            .filter(|decision| decision.group == short_group)
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(station_decisions(&isolated), station_decisions(&combined));

    let isolated_group = isolated
        .summary()
        .groups
        .iter()
        .find(|group| group.group == short_group)
        .ok_or("isolated run omitted the short station")?;
    let combined_group = combined
        .summary()
        .groups
        .iter()
        .find(|group| group.group == short_group)
        .ok_or("combined run omitted the short station")?;
    assert_eq!(isolated_group, combined_group);
    Ok(())
}

#[test]
fn a_prefix_of_the_input_decides_a_prefix_of_the_windows() -> Result<(), Box<dyn Error>> {
    // The causal property. Nothing a later record carries may change a decision
    // an earlier state already took, so the decisions of a shorter run must be
    // the leading part of the longer run's -- outcome, timing and all.
    let archive = TestArchive::new()?;
    let metadata = snapshot("PREFX")?;
    // The same record objects in both runs. Building them twice would give the
    // two runs different capture receipts for identical bytes, and the test
    // would then be comparing the capture writer rather than the stager.
    let all = station_records(&archive, &metadata, "PREFX", 600, 100, 0)?;
    // A causal prefix: every record available within two seconds of the first.
    // After the plan's sort by complete-record end that is a prefix of the
    // schedule, which is what makes this a test of causality rather than of
    // list slicing.
    let first_availability = all
        .iter()
        .map(|record| record.admitted_miniseed().expected_next_sample_time_utc())
        .min()
        .ok_or("no records were built")?;
    let cut = UtcTimestamp::from_unix_nanos(
        first_availability
            .unix_nanos()
            .saturating_add(2_000_000_000),
    )?;
    let head: Vec<_> = all
        .iter()
        .filter(|record| record.admitted_miniseed().expected_next_sample_time_utc() <= cut)
        .cloned()
        .collect();
    assert!(
        head.len() < all.len() && !head.is_empty(),
        "the prefix was not a proper prefix: {} of {}",
        head.len(),
        all.len()
    );

    let short = run(head, registry_for(&metadata, &["PREFX"])?)?;
    let long = run(all, registry_for(&metadata, &["PREFX"])?)?;

    assert!(
        !short.decisions().is_empty(),
        "the short run decided nothing to compare"
    );
    for (index, decision) in short.decisions().iter().enumerate() {
        assert_eq!(
            Some(decision),
            long.decisions().get(index),
            "decision {index} changed when later input was added"
        );
    }
    Ok(())
}

#[test]
fn a_gap_inside_a_window_is_reported_and_does_not_stop_the_run() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 5's typed unavailability, and decision 4's rule that a
    // gap is not bridged. The window holding the hole is incomplete; the ones
    // after it are decided normally.
    let archive = TestArchive::new()?;
    let metadata = snapshot("GAP")?;
    let mut records = Vec::new();
    let mut ordinal = 0;
    for channel in CHANNELS {
        // Samples 0..100 and 200..500: the whole of window 1 is missing on
        // every component.
        records.push(archive.record(&metadata, "GAP", channel, 0, 100, ordinal)?);
        ordinal += 1;
        records.push(archive.record(&metadata, "GAP", channel, 200, 300, ordinal)?);
        ordinal += 1;
    }
    let result = run(records, registry_for(&metadata, &["GAP"])?)?;

    let incomplete = result
        .decisions()
        .iter()
        .filter(|decision| {
            matches!(
                decision.outcome,
                CoverageWindowOutcome::Unavailable(CoverageUnavailable::IncompleteCoverage { .. })
                    | CoverageWindowOutcome::Unavailable(CoverageUnavailable::NoContribution)
            )
        })
        .count();
    assert!(incomplete > 0, "the gap produced no unavailable window");
    assert!(
        !ready_windows(result.decisions()).is_empty(),
        "the gap stopped every later window from being decided"
    );

    // The frontier proved the gap rather than stretching over it.
    let proven: u64 = result
        .summary()
        .frontiers
        .streams
        .iter()
        .map(|stream| stream.proven_gaps)
        .sum();
    assert!(proven > 0, "no stream recorded the gap it observed");
    Ok(())
}

#[test]
fn a_missing_component_is_named_with_its_role_rather_than_counted() -> Result<(), Box<dyn Error>> {
    // The case a registry exists for. Two components arrive, the third never
    // does, and without a declaration the station looks complete.
    let archive = TestArchive::new()?;
    let metadata = snapshot("PARTL")?;
    let mut records = Vec::new();
    for (ordinal, channel) in CHANNELS.iter().take(2).enumerate() {
        records.push(archive.record(
            &metadata,
            "PARTL",
            channel,
            0,
            400,
            u64::try_from(ordinal)?,
        )?);
    }
    let result = run(records, registry_for(&metadata, &["PARTL"])?)?;

    assert!(ready_windows(result.decisions()).is_empty());
    let named = result
        .decisions()
        .iter()
        .find_map(|decision| match &decision.outcome {
            CoverageWindowOutcome::Unavailable(CoverageUnavailable::IncompleteCoverage {
                missing,
            }) => Some(missing.clone()),
            _ => None,
        });
    let missing = named.ok_or("no decision named the missing component")?;
    assert_eq!(missing.len(), 1);
    let entry = missing.first().ok_or("an empty missing list")?;
    assert_eq!(entry.role, ComponentRole::EastHorizontal);
    assert!(entry.fdsn.ends_with("HHE"));
    Ok(())
}

#[test]
fn overlapping_records_still_produce_a_coverage_ready_window() -> Result<(), Box<dyn Error>> {
    // Overlap is ordinary in an archive. It must extend the frontier without
    // being mistaken for a second, conflicting observation of the same samples.
    let archive = TestArchive::new()?;
    let metadata = snapshot("OVLAP")?;
    let mut records = Vec::new();
    let mut ordinal = 0;
    for channel in CHANNELS {
        records.push(archive.record(&metadata, "OVLAP", channel, 0, 250, ordinal)?);
        ordinal += 1;
        // Starts 50 samples inside the previous record.
        records.push(archive.record(&metadata, "OVLAP", channel, 200, 300, ordinal)?);
        ordinal += 1;
    }
    let result = run(records, registry_for(&metadata, &["OVLAP"])?)?;
    assert!(
        !ready_windows(result.decisions()).is_empty(),
        "overlapping coverage produced no complete window"
    );
    Ok(())
}

#[test]
fn end_of_input_decides_every_retained_window_exactly_once() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 5. A finite run cannot leave windows pending, and it
    // equally cannot decide one twice -- the second would be a revision of an
    // emitted window, which decision 7 forbids outright.
    let archive = TestArchive::new()?;
    let metadata = snapshot("FLUSH")?;
    let result = run(
        station_records(&archive, &metadata, "FLUSH", 450, 150, 0)?,
        registry_for(&metadata, &["FLUSH"])?,
    )?;

    let mut seen = BTreeSet::new();
    for decision in result.decisions() {
        assert!(
            seen.insert((decision.group.clone(), decision.window_index)),
            "window {} of {} was decided twice",
            decision.window_index,
            decision.group
        );
    }
    // Contiguous in event time, with no window skipped.
    let indices: Vec<i64> = result
        .decisions()
        .iter()
        .map(|decision| decision.window_index)
        .collect();
    for pair in indices.windows(2) {
        if let [previous, current] = pair {
            assert_eq!(
                current.saturating_sub(*previous),
                1,
                "decisions skipped from window {previous} to {current}"
            );
        }
    }
    assert_eq!(
        result.summary().decided_windows,
        u64::try_from(result.decisions().len())?
    );
    assert_eq!(result.summary().undecidable_eof_frames, 1);
    assert_eq!(
        u64::try_from(result.frames().len())?,
        result
            .summary()
            .groups
            .iter()
            .map(|group| group.frames)
            .sum::<u64>()
    );
    assert_eq!(
        result.summary().pipeline_statistics.emitted_frames,
        u64::try_from(result.frames().len())? + result.summary().undecidable_eof_frames
    );
    Ok(())
}

#[test]
fn the_decision_bound_is_a_refusal_rather_than_a_truncation() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 11. Silently emitting fewer decisions than the input
    // implies would remove windows from a denominator without saying so.
    let archive = TestArchive::new()?;
    let metadata = snapshot("BOUND")?;
    let records = station_records(&archive, &metadata, "BOUND", 600, 150, 0)?;
    let limits = CausalArchiveReplayLimits::new(10_000, 60_000_000_000, 2)?;
    let plan = plan_causal_archive_replay(records, limits)?;
    let error = run_coverage_watermark_replay(
        plan,
        registry_for(&metadata, &["BOUND"])?,
        pipeline_config()?,
        limits,
    )
    .expect_err("a run past its decision bound must refuse");
    assert!(matches!(
        error,
        CoverageWatermarkError::DecisionCapacityExceeded { maximum: 2, .. }
    ));
    Ok(())
}

#[test]
fn a_group_whose_streams_declare_two_grids_is_refused_before_it_runs() -> Result<(), Box<dyn Error>>
{
    // ADR-0041 decision 5 requires an exact simultaneous component grid. A
    // declaration that already disagrees could never produce one, so it is a
    // configuration fault rather than a run that quietly emits nothing.
    let metadata = snapshot("GRID")?;
    let mut declared = Vec::new();
    for (index, (channel, role)) in CHANNELS.iter().zip(roles()).enumerate() {
        declared.push(ExpectedStream {
            identity: ExpectedStreamIdentity::new(NETWORK, "GRID", LOCATION, channel)?,
            role,
            metadata_snapshot_sha256: metadata.raw_sha256(),
            metadata_epoch_id: epoch_sha256(&metadata, "GRID", channel)?,
            sample_rate_hz: if index == 2 { 50 } else { 100 },
            phase_nanos: 0,
            timing_basis: TimingPrecisionBasis::MiniSeed3Nanosecond,
        });
    }
    let error = run(Vec::new(), ExpectedStreamRegistry::new(declared)?)
        .err()
        .ok_or("a disagreeing grid declaration was accepted")?;
    assert!(
        error.to_string().contains("one grid is required")
            || error.to_string().contains("at least one complete record"),
        "unexpected refusal: {error}"
    );
    Ok(())
}

#[test]
fn the_two_release_rules_cannot_be_mixed_in_one_pipeline() -> Result<(), Box<dyn Error>> {
    // The rollback guard. A pipeline emitting some windows on a wall clock and
    // some on coverage would produce a mixture nothing downstream could
    // separate, and both ADR-0040's baseline and ADR-0041's successor would
    // stop meaning what their reports say.
    let mut deadline = DetectorInputPipeline::new(pipeline_config()?);
    let archive = TestArchive::new()?;
    let metadata = snapshot("MIX")?;
    let record = archive.record(&metadata, "MIX", "HHZ", 0, 100, 0)?;
    let group = crate::ComponentGroupKey::for_record(&record)?;
    let clock = ManualClock::new(
        eew_domain::ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(0)?),
        eew_domain::MonotonicTimestamp::from_nanos(0),
    );
    let error = deadline
        .release_through(&group, crate::WindowIndex::from_index(0), &clock)
        .expect_err("a deadline pipeline must refuse a watermark release");
    assert!(error.to_string().contains("coverage-watermark release"));
    Ok(())
}

#[test]
fn each_release_rule_stamps_its_own_window_identity() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 8's provenance requirement, and the reason the deadline
    // path's outputs are unchanged: the two rules produce differently
    // identified windows from the same records, so no consumer can average a
    // coverage-decided window into a deadline-finalized denominator.
    let archive = TestArchive::new()?;
    let metadata = snapshot("STAMP")?;
    let records = station_records(&archive, &metadata, "STAMP", 400, 100, 0)?;
    let limits = CausalArchiveReplayLimits::default();

    let deadline = run_causal_archive_detector_input_replay(
        plan_causal_archive_replay(records.clone(), limits)?,
        pipeline_config()?,
    )?;
    for frame in deadline.frames() {
        let summary = frame.component_window().summary();
        assert_eq!(summary.assembler_identity, "eew-core/component-assembler/2");
        assert!(matches!(
            summary.emission_reason,
            ComponentEmissionReason::Deadline | ComponentEmissionReason::FinalFlush
        ));
        assert!(
            summary.deadline.is_some(),
            "a deadline-released window carried no deadline"
        );
    }

    let coverage = run(records, registry_for(&metadata, &["STAMP"])?)?;
    let mut watermarked = 0;
    for frame in coverage.frames() {
        let summary = frame.component_window().summary();
        if summary.emission_reason == ComponentEmissionReason::CoverageWatermark {
            watermarked += 1;
            assert_eq!(
                summary.assembler_identity,
                COVERAGE_WATERMARK_COMPONENT_WINDOW_IDENTITY
            );
            assert_eq!(
                summary.deadline, None,
                "a coverage-decided window reported a deadline that never applied"
            );
        }
    }
    assert!(watermarked > 0, "no window was released by the watermark");
    assert_eq!(
        coverage.summary().window_identity,
        COVERAGE_WATERMARK_COMPONENT_WINDOW_IDENTITY
    );
    Ok(())
}

#[test]
fn both_rules_run_the_same_downstream_chain_over_the_same_window() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 8. When the two rules happen to decide the same
    // interval from the same records, the science they produce must be
    // identical -- that is what "one shared implementation" has to mean in
    // order to be checkable at all.
    let archive = TestArchive::new()?;
    let metadata = snapshot("SHARE")?;
    // Aligned records, so the deadline path also completes its windows.
    let records = station_records(&archive, &metadata, "SHARE", 400, 100, 0)?;
    let limits = CausalArchiveReplayLimits::default();

    let deadline = run_causal_archive_detector_input_replay(
        plan_causal_archive_replay(records.clone(), limits)?,
        pipeline_config()?,
    )?;
    let coverage = run(records, registry_for(&metadata, &["SHARE"])?)?;

    // Compare the science, not the provenance. The two rules stamp different
    // window identities and different emission reasons on purpose, and a
    // comparison that included those could never pass -- so it would prove
    // nothing about whether the chain in between is shared.
    let mut compared = 0;
    for coverage_frame in coverage.frames() {
        let index = coverage_frame
            .component_window()
            .summary()
            .window_timing_basis
            .window_index;
        let Some(deadline_frame) = deadline.frames().iter().find(|frame| {
            frame
                .component_window()
                .summary()
                .window_timing_basis
                .window_index
                == index
        }) else {
            continue;
        };
        if coverage_frame.canonical().is_none() || deadline_frame.canonical().is_none() {
            continue;
        }
        assert_eq!(
            coverage_frame.canonical(),
            deadline_frame.canonical(),
            "the two release rules produced different samples for window {index}"
        );
        assert_eq!(coverage_frame.basis(), deadline_frame.basis());
        assert_eq!(coverage_frame.validity(), deadline_frame.validity());
        assert_eq!(coverage_frame.unit(), deadline_frame.unit());
        assert_eq!(
            coverage_frame.output_start_utc(),
            deadline_frame.output_start_utc()
        );
        assert_eq!(
            coverage_frame.output_end_exclusive_utc(),
            deadline_frame.output_end_exclusive_utc()
        );
        assert_eq!(
            coverage_frame.summary().instrument_residual_delay_nanos,
            deadline_frame.summary().instrument_residual_delay_nanos
        );
        // And the provenance does differ, which is the point of stamping it.
        assert_ne!(
            coverage_frame
                .component_window()
                .summary()
                .assembler_identity,
            deadline_frame
                .component_window()
                .summary()
                .assembler_identity
        );
        compared += 1;
    }
    assert!(
        compared > 0,
        "no window was decided by both rules, so nothing was compared"
    );
    Ok(())
}

#[test]
fn a_record_that_disagrees_with_its_declaration_becomes_a_barrier() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 3. Adopting the record's own metadata snapshot would
    // let a stream change basis mid run and record the change as normal.
    let archive = TestArchive::new()?;
    let metadata = snapshot("DECL")?;
    let records = station_records(&archive, &metadata, "DECL", 400, 100, 0)?;

    let mut declared = Vec::new();
    for (channel, role) in CHANNELS.iter().zip(roles()) {
        declared.push(ExpectedStream {
            identity: ExpectedStreamIdentity::new(NETWORK, "DECL", LOCATION, channel)?,
            role,
            // A snapshot no record carries.
            metadata_snapshot_sha256: eew_domain::ContentHash::from_bytes([9_u8; 32]),
            metadata_epoch_id: epoch_sha256(&metadata, "DECL", channel)?,
            sample_rate_hz: 100,
            phase_nanos: 0,
            timing_basis: TimingPrecisionBasis::MiniSeed3Nanosecond,
        });
    }
    let result = run(records, ExpectedStreamRegistry::new(declared)?)?;

    assert!(ready_windows(result.decisions()).is_empty());
    let barriers: u64 = result
        .summary()
        .frontiers
        .streams
        .iter()
        .map(|stream| stream.barriers)
        .sum();
    assert!(barriers > 0, "a disagreeing record raised no barrier");
    Ok(())
}

#[test]
fn a_record_with_the_wrong_declared_metadata_epoch_becomes_a_typed_barrier()
-> Result<(), Box<dyn Error>> {
    // The snapshot can be correct while the declared covering epoch is not.
    // ADR-0041 requires both, so comparing only the snapshot would leave the
    // epoch field as provenance theatre rather than an enforced basis.
    let archive = TestArchive::new()?;
    let metadata = snapshot("EPOCH")?;
    let records = station_records(&archive, &metadata, "EPOCH", 400, 100, 0)?;
    let mut declared = Vec::new();
    for (channel, role) in CHANNELS.iter().zip(roles()) {
        declared.push(ExpectedStream {
            identity: ExpectedStreamIdentity::new(NETWORK, "EPOCH", LOCATION, channel)?,
            role,
            metadata_snapshot_sha256: metadata.raw_sha256(),
            metadata_epoch_id: eew_domain::ContentHash::from_bytes([9_u8; 32]).to_hex(),
            sample_rate_hz: 100,
            phase_nanos: 0,
            timing_basis: TimingPrecisionBasis::MiniSeed3Nanosecond,
        });
    }
    let result = run(records, ExpectedStreamRegistry::new(declared)?)?;

    assert!(ready_windows(result.decisions()).is_empty());
    assert!(
        result
            .summary()
            .barrier_reasons
            .iter()
            .any(|reason| reason.reason == "metadata_epoch_changed" && reason.count > 0)
    );
    Ok(())
}

#[test]
fn a_phase_change_inside_declared_precision_advances_the_declared_grid()
-> Result<(), Box<dyn Error>> {
    let archive = TestArchive::new()?;
    let metadata = snapshot("PHASE")?;
    let records = phase_shifted_station_records(&archive, &metadata, "PHASE", 1)?;
    let result = run(records, registry_for(&metadata, &["PHASE"])?)?;

    assert_eq!(result.summary().coverage_ready_windows, 4);
    assert!(
        !result
            .summary()
            .barrier_reasons
            .iter()
            .any(|reason| reason.reason == "phase_mismatch")
    );
    assert!(result.frames().iter().any(|frame| {
        frame
            .component_window()
            .summary()
            .window_timing_basis
            .phase_nanos
            == 1
    }));
    Ok(())
}

#[test]
fn a_phase_change_outside_declared_precision_remains_a_typed_barrier() -> Result<(), Box<dyn Error>>
{
    let archive = TestArchive::new()?;
    let metadata = snapshot("PHBAD")?;
    let records = phase_shifted_station_records(&archive, &metadata, "PHBAD", 4)?;
    let result = run(records, registry_for(&metadata, &["PHBAD"])?)?;

    assert!(
        result
            .summary()
            .barrier_reasons
            .iter()
            .any(|reason| reason.reason == "phase_mismatch" && reason.count == 3)
    );
    assert!(result.summary().unavailable_windows > 0);
    Ok(())
}

#[test]
fn an_unregistered_station_decides_nothing_and_is_counted() -> Result<(), Box<dyn Error>> {
    // Runtime cannot create a dependency, and it cannot hide one either.
    let archive = TestArchive::new()?;
    let metadata = snapshot("KNOWN")?;
    let other = snapshot("UNSEEN")?;
    let mut records = station_records(&archive, &metadata, "KNOWN", 400, 100, 0)?;
    records.push(archive.record(&other, "UNSEEN", "HHZ", 0, 400, 900)?);

    let result = run(records, registry_for(&metadata, &["KNOWN"])?)?;
    assert_eq!(result.summary().unregistered_records, 1);
    assert_eq!(result.summary().groups.len(), 1);
    assert!(
        result
            .decisions()
            .iter()
            .all(|decision| decision.group.contains("KNOWN"))
    );
    Ok(())
}

#[test]
fn the_station_barrier_applies_on_the_coverage_path_too() -> Result<(), Box<dyn Error>> {
    // Package 0B's barrier has to hold here as well, and "it uses the same
    // pipeline" is a reason to expect it rather than evidence that it happens.
    // The coverage path is where it matters most: this stager retains windows
    // until a watermark decides them, so an incomplete one sits in the chain
    // longer than the deadline path ever let it.
    let archive = TestArchive::new()?;
    let metadata = snapshot("BARR")?;
    let mut records = Vec::new();
    let mut ordinal = 0;
    for channel in CHANNELS {
        records.push(archive.record(&metadata, "BARR", channel, 0, 200, ordinal)?);
        ordinal += 1;
    }
    // The vertical stops sixty samples into the third second; the horizontals
    // continue. The third window is incomplete without any gap in the records.
    for (index, channel) in CHANNELS.iter().enumerate() {
        let count = if index == 0 { 60 } else { 200 };
        records.push(archive.record(&metadata, "BARR", channel, 200, count, ordinal)?);
        ordinal += 1;
    }
    let result = run(records, registry_for(&metadata, &["BARR"])?)?;

    assert!(
        result.summary().pipeline_statistics.station_barriers > 0,
        "an incomplete coverage-decided window raised no station barrier"
    );
    // And the incomplete interval is reported rather than quietly absent.
    assert!(
        result
            .decisions()
            .iter()
            .any(|decision| matches!(decision.outcome, CoverageWindowOutcome::Unavailable(_))),
        "no decision reported the incomplete interval"
    );
    Ok(())
}

#[test]
fn the_result_summary_carries_no_sample_values() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 6, and the rule that lets a private run publish its
    // result at all: the summary is value-free, so nothing derived from a
    // licensed waveform can leave with it.
    let archive = TestArchive::new()?;
    let metadata = snapshot("QUIET")?;
    let result = run(
        station_records(&archive, &metadata, "QUIET", 400, 100, 0)?,
        registry_for(&metadata, &["QUIET"])?,
    )?;
    let rendered = serde_json::to_string(result.summary())?;

    for forbidden in ["\"values\"", "\"samples\"", "physical_values"] {
        assert!(
            !rendered.contains(forbidden),
            "the replay summary mentions {forbidden}"
        );
    }
    assert!(!result.summary().warning_capability);
    assert!(
        result
            .summary()
            .evidence_class_note
            .contains("no warning time")
    );

    let decisions = serde_json::to_string(result.decisions())?;
    for forbidden in ["\"values\"", "\"samples\""] {
        assert!(
            !decisions.contains(forbidden),
            "the decision record mentions {forbidden}"
        );
    }
    Ok(())
}

#[test]
fn every_decision_reports_the_wait_it_imposed() -> Result<(), Box<dyn Error>> {
    // ADR-0041 decision 6 and 9 together. The wait is what makes a
    // coverage-decided window scientifically usable and operationally useless,
    // so it travels with every decision rather than being summarized away.
    let archive = TestArchive::new()?;
    let metadata = snapshot("WAIT")?;
    let result = run(
        station_records(&archive, &metadata, "WAIT", 600, 200, 0)?,
        registry_for(&metadata, &["WAIT"])?,
    )?;

    let ready: Vec<_> = result
        .decisions()
        .iter()
        .filter(|decision| decision.outcome == CoverageWindowOutcome::CoverageReady)
        .collect();
    assert!(!ready.is_empty());
    for decision in &ready {
        // Zero is a real answer, not a missing one: a record whose end fell
        // exactly on the window boundary imposed no wait at all. Negative is
        // not, because it would mean the window was released before it existed.
        assert!(
            decision.recordization_wait_nanos >= 0,
            "window {} claimed to be released before it ended",
            decision.window_index
        );
        assert!(
            decision.component_availability_spread_nanos.is_some(),
            "window {} reported no component spread",
            decision.window_index
        );
    }
    let group = result
        .summary()
        .groups
        .first()
        .ok_or("no group was summarized")?;
    assert!(
        group.maximum_recordization_wait_nanos > 0,
        "no window reported the wait this replay imposes"
    );
    // And the wait varies with where the record boundaries fell, so it is being
    // measured rather than reported as a constant.
    let distinct: BTreeSet<i64> = ready
        .iter()
        .map(|decision| decision.recordization_wait_nanos)
        .collect();
    assert!(
        distinct.len() > 1,
        "every window reported the same wait, which no real packetization does"
    );
    Ok(())
}

#[test]
fn the_reported_window_span_is_exactly_one_second_on_the_declared_grid()
-> Result<(), Box<dyn Error>> {
    let archive = TestArchive::new()?;
    let metadata = snapshot("SPAN")?;
    let result = run(
        station_records(&archive, &metadata, "SPAN", 400, 100, 0)?,
        registry_for(&metadata, &["SPAN"])?,
    )?;
    for decision in result.decisions() {
        let span = decision
            .window_end_exclusive_utc
            .unix_nanos()
            .saturating_sub(decision.window_start_utc.unix_nanos());
        assert_eq!(span, 1_000_000_000, "a decided window was not one second");
    }
    Ok(())
}
