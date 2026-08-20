//! Registered synthetic and fault evidence for ADR-0040/EXP-0004.

use std::{error::Error, sync::Arc};

use eew_capture::{CaptureReceipt, CaptureWriter, FilesystemCaptureStorage};
use eew_domain::{
    EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata, RecordIdentity,
    RecordSequence, ServerReceiptTimestamp, SourceIdentity, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{AdmittedStationXmlSnapshot, MiniSeedLimits, admit_miniseed};
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};

use crate::{
    ArchiveOrigin, CanonicalOrientationConfig, CausalArchiveReplayError, CausalArchiveReplayLimits,
    CausalResamplingConfig, ComponentAssemblyConfig, ComponentCoherenceConfig, DetectorInputFrame,
    DetectorInputPipelineConfig, MAX_CAUSAL_ARCHIVE_REPLAY_OUTPUT_FRAMES,
    MAX_CAUSAL_ARCHIVE_REPLAY_RECORDS, MAX_CAUSAL_ARCHIVE_REPLAY_SPAN_NANOS,
    NormalizedWaveformRecord, WaveformHealthConfig,
    chain_invariance_tests::{CHANNELS, filter_config, snapshot},
    normalization::normalize_admitted_waveform,
    normalize_archive_record, plan_causal_archive_replay, run_causal_archive_detector_input_replay,
};

const SAMPLE_RATE_HZ: f64 = 100.0;
const SAMPLE_PERIOD_NANOS: u64 = 10_000_000;

struct TestArchive {
    _directory: tempfile::TempDir,
    writer: CaptureWriter,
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
            object_key: format!("{station}-{channel}.ms"),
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
}

fn start_time(sample_index: usize) -> Result<NanoTime, Box<dyn Error>> {
    let offset_nanos = u64::try_from(sample_index)?
        .checked_mul(SAMPLE_PERIOD_NANOS)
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
    let mut samples = Vec::with_capacity(sample_count);
    for index in 0..sample_count {
        let absolute = first_sample_index
            .checked_add(index)
            .ok_or("test sample index overflow")?;
        samples.push(i32::try_from(absolute)?);
    }
    let record = MseedRecord::new_v3()
        .with_nslc("XF", station, "00", channel)
        .with_start_time(start_time(first_sample_index)?)
        .with_sample_rate(SAMPLE_RATE_HZ)
        .with_encoding(EncodingFormat::Int32)
        .with_samples(Samples::Int(samples));
    Ok(encode(&record)?)
}

fn pipeline_config(deadline_nanos: u64) -> Result<DetectorInputPipelineConfig, Box<dyn Error>> {
    Ok(DetectorInputPipelineConfig::new(
        ComponentAssemblyConfig::new(deadline_nanos, 64, 256, 64, 32, 128, 512)?,
        WaveformHealthConfig::default(),
        filter_config()?,
        CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)?,
        CanonicalOrientationConfig::bounded(),
        ComponentCoherenceConfig::new(2, 32, 32, 4_096)?,
    ))
}

fn bad_record(
    metadata: &AdmittedStationXmlSnapshot,
    evidence_class: EvidenceClass,
    arrival_delta_nanos: i64,
    monotonic_nanos: u64,
    sequence: u64,
    capture_seed: u64,
) -> Result<NormalizedWaveformRecord, Box<dyn Error>> {
    let bytes = record_bytes("BAD", "HHZ", 0, 100)?;
    let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())?;
    let source = admitted.source().source();
    let end_nanos = admitted.expected_next_sample_time_utc().unix_nanos();
    let arrival_nanos = end_nanos
        .checked_add(arrival_delta_nanos)
        .ok_or("test arrival overflow")?;
    let raw_transport = RawRecordMetadata::new(
        RecordIdentity::new(
            ProviderId::new("test-archive")?,
            EndpointId::new("ARCHIVE:test-bucket")?,
            TransportSessionId::new(format!("RECEIPT:{}", "b".repeat(64)))?,
            SourceIdentity::new(source.original(), source.canonical())?,
            RecordSequence::new(sequence)?,
        ),
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(arrival_nanos)?),
        MonotonicTimestamp::from_nanos(monotonic_nanos),
        evidence_class,
    );
    let evidence_class_name = match evidence_class {
        EvidenceClass::HistoricalScientificReplay => "historical_scientific_replay",
        EvidenceClass::SyntheticFaultInjection => "synthetic_fault_injection",
        _ => "component_only",
    };
    let capture = CaptureReceipt {
        result_schema_version: "eew.capture.result/1",
        evidence_class: evidence_class_name,
        record_id: format!("{capture_seed:064x}"),
        chunk_id: format!("{:064x}", capture_seed + 1_000),
        payload_sha256: format!("{:064x}", capture_seed + 2_000),
        manifest_sha256: format!("{:064x}", capture_seed + 3_000),
        chunk_file: format!("{capture_seed}.eewc"),
        manifest_file: format!("{capture_seed}.eewm.json"),
        payload_size_bytes: u64::try_from(bytes.len())?,
    };
    Ok(normalize_admitted_waveform(
        admitted,
        raw_transport,
        capture,
        &[metadata],
    )?)
}

fn three_component_records(
    archive: &TestArchive,
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    first_sample_index: usize,
    sample_counts: [usize; 3],
    first_ordinal: u64,
) -> Result<Vec<NormalizedWaveformRecord>, Box<dyn Error>> {
    let mut records = Vec::new();
    for (index, (channel, sample_count)) in CHANNELS.iter().zip(sample_counts).enumerate() {
        records.push(
            archive.record(
                metadata,
                station,
                channel,
                first_sample_index,
                sample_count,
                first_ordinal
                    .checked_add(u64::try_from(index)?)
                    .ok_or("test ordinal overflow")?,
            )?,
        );
    }
    Ok(records)
}

#[test]
fn complete_record_end_and_identity_define_one_permutation_invariant_schedule()
-> Result<(), Box<dyn Error>> {
    let archive = TestArchive::new()?;
    let metadata = snapshot("ORDER")?;
    let records = vec![
        archive.record(&metadata, "ORDER", "HHZ", 0, 100, 7)?,
        archive.record(&metadata, "ORDER", "HHE", 0, 100, 5)?,
        archive.record(&metadata, "ORDER", "HHE", 0, 100, 9)?,
        archive.record(&metadata, "ORDER", "HHN", 0, 90, 3)?,
    ];
    let mut reversed = records.clone();
    reversed.reverse();
    let shuffled = vec![
        records[2].clone(),
        records[0].clone(),
        records[3].clone(),
        records[1].clone(),
    ];

    let forward = plan_causal_archive_replay(records, CausalArchiveReplayLimits::default())?;
    let reverse = plan_causal_archive_replay(reversed, CausalArchiveReplayLimits::default())?;
    let shuffled = plan_causal_archive_replay(shuffled, CausalArchiveReplayLimits::default())?;
    assert_eq!(forward.summary(), reverse.summary());
    assert_eq!(forward.summary(), shuffled.summary());
    assert_eq!(
        forward.schedule()[0].canonical_source,
        "FDSN:XF_ORDER_00_H_H_N"
    );
    assert_eq!(forward.schedule()[0].scheduled_monotonic.nanos(), 0);
    assert_eq!(
        forward.schedule()[1].scheduled_monotonic.nanos(),
        100_000_000
    );
    assert_eq!(
        forward.schedule()[2].scheduled_monotonic.nanos(),
        100_000_000
    );
    assert_eq!(
        forward.schedule()[3].scheduled_monotonic.nanos(),
        100_000_000
    );
    assert!(
        forward.schedule()[1].archive_record_ordinal < forward.schedule()[2].archive_record_ordinal,
        "equal source and availability must use archive ordinal"
    );
    assert!(
        forward.schedule()[2].canonical_source < forward.schedule()[3].canonical_source,
        "equal availability must use canonical source before ordinal"
    );
    assert_eq!(forward.summary().equal_availability_groups, 1);
    assert_eq!(forward.summary().maximum_equal_availability_group_size, 3);
    Ok(())
}

#[test]
fn wrong_evidence_arrival_and_monotonic_semantics_fail_before_execution()
-> Result<(), Box<dyn Error>> {
    let metadata = snapshot("BAD")?;
    let synthetic = bad_record(
        &metadata,
        EvidenceClass::SyntheticFaultInjection,
        0,
        0,
        1,
        1,
    )?;
    assert!(matches!(
        plan_causal_archive_replay(vec![synthetic], CausalArchiveReplayLimits::default()),
        Err(CausalArchiveReplayError::UnsupportedEvidenceClass { .. })
    ));

    let wrong_arrival = bad_record(
        &metadata,
        EvidenceClass::HistoricalScientificReplay,
        -1,
        0,
        2,
        2,
    )?;
    assert!(matches!(
        plan_causal_archive_replay(vec![wrong_arrival], CausalArchiveReplayLimits::default()),
        Err(CausalArchiveReplayError::CompleteRecordAvailabilityMismatch { .. })
    ));

    let false_monotonic = bad_record(
        &metadata,
        EvidenceClass::HistoricalScientificReplay,
        0,
        1,
        3,
        3,
    )?;
    assert!(matches!(
        plan_causal_archive_replay(vec![false_monotonic], CausalArchiveReplayLimits::default()),
        Err(CausalArchiveReplayError::HistoricalMonotonicReceiptPresent { .. })
    ));

    let first_identity = bad_record(
        &metadata,
        EvidenceClass::HistoricalScientificReplay,
        0,
        0,
        9,
        9,
    )?;
    let repeated_identity = bad_record(
        &metadata,
        EvidenceClass::HistoricalScientificReplay,
        0,
        0,
        9,
        10,
    )?;
    assert!(matches!(
        plan_causal_archive_replay(
            vec![first_identity, repeated_identity],
            CausalArchiveReplayLimits::default()
        ),
        Err(CausalArchiveReplayError::DuplicateRecordIdentity { .. })
    ));
    Ok(())
}

#[test]
fn empty_duplicate_count_span_and_output_limits_are_typed() -> Result<(), Box<dyn Error>> {
    assert!(matches!(
        CausalArchiveReplayLimits::new(0, 1, 1),
        Err(CausalArchiveReplayError::InvalidRecordLimit { .. })
    ));
    assert!(matches!(
        CausalArchiveReplayLimits::new(MAX_CAUSAL_ARCHIVE_REPLAY_RECORDS + 1, 1, 1),
        Err(CausalArchiveReplayError::InvalidRecordLimit { .. })
    ));
    assert!(matches!(
        CausalArchiveReplayLimits::new(1, MAX_CAUSAL_ARCHIVE_REPLAY_SPAN_NANOS + 1, 1),
        Err(CausalArchiveReplayError::InvalidSpanLimit { .. })
    ));
    assert!(matches!(
        CausalArchiveReplayLimits::new(1, 1, MAX_CAUSAL_ARCHIVE_REPLAY_OUTPUT_FRAMES + 1),
        Err(CausalArchiveReplayError::InvalidOutputFrameLimit { .. })
    ));
    assert!(matches!(
        plan_causal_archive_replay(Vec::new(), CausalArchiveReplayLimits::default()),
        Err(CausalArchiveReplayError::EmptyInput)
    ));
    let archive = TestArchive::new()?;
    let metadata = snapshot("LIMIT")?;
    let first = archive.record(&metadata, "LIMIT", "HHZ", 0, 100, 0)?;
    assert!(matches!(
        plan_causal_archive_replay(
            vec![first.clone(), first.clone()],
            CausalArchiveReplayLimits::default()
        ),
        Err(CausalArchiveReplayError::DuplicateCaptureRecord { .. })
    ));

    let second = archive.record(&metadata, "LIMIT", "HHZ", 100, 100, 1)?;
    let one_record = CausalArchiveReplayLimits::new(1, 2_000_000_000, 10)?;
    assert!(matches!(
        plan_causal_archive_replay(vec![first.clone(), second.clone()], one_record),
        Err(CausalArchiveReplayError::RecordLimitExceeded { .. })
    ));

    let tiny_span = CausalArchiveReplayLimits::new(2, 1, 10)?;
    assert!(matches!(
        plan_causal_archive_replay(vec![first, second], tiny_span),
        Err(CausalArchiveReplayError::AvailabilitySpanExceeded { .. })
    ));

    let two_window_record = archive.record(&metadata, "LIMIT", "HHE", 0, 200, 2)?;
    let one_output = CausalArchiveReplayLimits::new(2, 2_000_000_000, 1)?;
    let plan = plan_causal_archive_replay(vec![two_window_record], one_output)?;
    assert!(matches!(
        run_causal_archive_detector_input_replay(plan, pipeline_config(250_000_000)?),
        Err(CausalArchiveReplayError::OutputFrameCapacityExceeded { maximum: 1 })
    ));
    Ok(())
}

#[test]
fn exact_deadline_boundary_and_final_flush_remain_visible() -> Result<(), Box<dyn Error>> {
    let archive = TestArchive::new()?;
    let metadata = snapshot("DEADLINE")?;

    let before_records =
        three_component_records(&archive, &metadata, "DEADLINE", 0, [100, 124, 124], 0)?;
    let before_plan =
        plan_causal_archive_replay(before_records, CausalArchiveReplayLimits::default())?;
    let before =
        run_causal_archive_detector_input_replay(before_plan, pipeline_config(250_000_000)?)?;
    assert!(before.summary().final_flush_performed);
    assert_eq!(before.summary().component_deadline_nanos, 250_000_000);
    assert_eq!(
        before.summary().final_clock_utc.utc(),
        before.summary().plan.last_availability_utc
    );
    assert_eq!(
        before.summary().final_clock_monotonic.nanos(),
        before.summary().plan.availability_span_nanos
    );
    assert_eq!(
        before
            .summary()
            .pipeline_statistics
            .component_assembly
            .eligible_windows,
        1,
        "all components available 240 ms after the first must complete the first window"
    );

    let at_records =
        three_component_records(&archive, &metadata, "DEADLINE", 200, [100, 125, 125], 10)?;
    let at_plan = plan_causal_archive_replay(at_records, CausalArchiveReplayLimits::default())?;
    let at = run_causal_archive_detector_input_replay(at_plan, pipeline_config(250_000_000)?)?;
    assert_eq!(
        at.summary()
            .pipeline_statistics
            .component_assembly
            .eligible_windows,
        0,
        "a component arriving at exactly the deadline observes deadline <= now expiry"
    );
    assert!(at.summary().pipeline_statistics.unavailable_frames > 0);
    Ok(())
}

#[test]
fn incomplete_eof_is_emitted_once_without_advancing_the_clock() -> Result<(), Box<dyn Error>> {
    let archive = TestArchive::new()?;
    let metadata = snapshot("TAIL")?;
    let record = archive.record(&metadata, "TAIL", "HHZ", 0, 100, 0)?;
    let plan = plan_causal_archive_replay(vec![record], CausalArchiveReplayLimits::default())?;
    let result = run_causal_archive_detector_input_replay(plan, pipeline_config(250_000_000)?)?;
    assert_eq!(result.summary().frames_before_final_flush, 0);
    assert_eq!(result.summary().frames_from_final_flush, 1);
    assert_eq!(result.frames().len(), 1);
    assert_eq!(result.summary().pipeline_statistics.unavailable_frames, 1);
    assert_eq!(result.summary().final_clock_monotonic.nanos(), 0);
    let summary_json = serde_json::to_string(result.summary())?;
    assert!(!summary_json.contains("TAIL-HHZ.ms"));
    assert!(!summary_json.contains("chunk_file"));
    assert!(!summary_json.contains("manifest_file"));
    assert_eq!(result.summary().output_frame_summary_sha256.len(), 64);
    assert_eq!(result.summary().group_scientific_outputs.len(), 1);
    assert_eq!(
        result.summary().group_scientific_outputs[0]
            .scientific_output_sha256
            .len(),
        64
    );
    Ok(())
}

#[test]
fn station_order_permutation_and_later_prefix_do_not_change_existing_frames()
-> Result<(), Box<dyn Error>> {
    let archive = TestArchive::new()?;
    let metadata_a = snapshot("STA")?;
    let metadata_b = snapshot("STB")?;
    let mut first_window =
        three_component_records(&archive, &metadata_a, "STA", 0, [100, 100, 100], 0)?;
    first_window.extend(three_component_records(
        &archive,
        &metadata_b,
        "STB",
        0,
        [100, 100, 100],
        10,
    )?);
    let mut second_window =
        three_component_records(&archive, &metadata_a, "STA", 100, [100, 100, 100], 20)?;
    second_window.extend(three_component_records(
        &archive,
        &metadata_b,
        "STB",
        100,
        [100, 100, 100],
        30,
    )?);
    let mut prefix_records = first_window;
    prefix_records.extend(second_window);
    let isolated_a_records = prefix_records
        .iter()
        .filter(|record| record.admitted_miniseed().source().station() == "STA")
        .cloned()
        .collect::<Vec<_>>();
    let mut reversed = prefix_records.clone();
    reversed.reverse();

    let forward = run_causal_archive_detector_input_replay(
        plan_causal_archive_replay(prefix_records.clone(), CausalArchiveReplayLimits::default())?,
        pipeline_config(250_000_000)?,
    )?;
    let reverse = run_causal_archive_detector_input_replay(
        plan_causal_archive_replay(reversed, CausalArchiveReplayLimits::default())?,
        pipeline_config(250_000_000)?,
    )?;
    assert_eq!(forward.summary(), reverse.summary());
    let isolated_a = run_causal_archive_detector_input_replay(
        plan_causal_archive_replay(isolated_a_records, CausalArchiveReplayLimits::default())?,
        pipeline_config(250_000_000)?,
    )?;
    let forward_a = forward
        .summary()
        .group_scientific_outputs
        .iter()
        .find(|group| group.group.station() == "STA")
        .ok_or("combined run must retain STA scientific output")?;
    let isolated_a = isolated_a
        .summary()
        .group_scientific_outputs
        .first()
        .ok_or("isolated run must retain STA scientific output")?;
    assert_eq!(forward_a, isolated_a);

    let later = three_component_records(&archive, &metadata_a, "STA", 200, [100, 100, 100], 40)?;
    let mut extended_records = prefix_records;
    extended_records.extend(later);
    let extended = run_causal_archive_detector_input_replay(
        plan_causal_archive_replay(extended_records, CausalArchiveReplayLimits::default())?,
        pipeline_config(250_000_000)?,
    )?;
    let first_window_index = forward
        .frames()
        .iter()
        .map(|frame| {
            frame
                .component_window()
                .summary()
                .window_timing_basis
                .window_index
        })
        .min()
        .ok_or("the prefix run must emit at least one frame")?;
    let stable_prefix_frames = summaries_for_window(forward.frames(), first_window_index);
    let extended_prefix_frames = summaries_for_window(extended.frames(), first_window_index);
    assert!(!stable_prefix_frames.is_empty());
    assert_eq!(stable_prefix_frames, extended_prefix_frames);
    Ok(())
}

fn summaries_for_window(
    frames: &[DetectorInputFrame],
    window_index: i64,
) -> Vec<crate::DetectorInputFrameSummary> {
    frames
        .iter()
        .filter(|frame| {
            frame
                .component_window()
                .summary()
                .window_timing_basis
                .window_index
                == window_index
        })
        .map(|frame| frame.summary().clone())
        .collect()
}
