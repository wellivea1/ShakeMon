//! Product-path composition tests for the detector-input boundary.
//!
//! Earlier whole-chain tests deliberately constructed the DSP stages by hand.
//! These tests exercise the product-owned `DetectorInputPipeline` so a future
//! runtime cannot silently diverge from the chain that receives Gate A evidence.
//! They remain class-5 synthetic engineering evidence and do not close Gate A.

use std::{collections::BTreeMap, error::Error, sync::Arc};

use eew_capture::{CaptureWriter, FilesystemCaptureStorage, verify_manifest_file};

use eew_domain::{
    DurationNanos, EndpointId, MonotonicTimestamp, ProviderId, RawTransportRecord,
    ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    AdmittedStationXmlSnapshot, MiniSeedLimits, SeedLinkProtocol, StationXmlLimits,
    StationXmlSnapshotProvenance, TimingPrecisionBasis, admit_stationxml,
};

use crate::{
    ArchiveOrigin, CanonicalOrientationConfig, CanonicalZneVector, CaptureHandoffRefusal,
    CausalArchiveReplayLimits, CausalResamplingConfig, Clock, ComponentAssemblyConfig,
    ComponentCoherenceConfig, ComponentCoherenceContinuity, ComponentInputDisposition,
    ComponentRole, DetectorInputFrame, DetectorInputPipeline, DetectorInputPipelineConfig,
    DetectorInputPipelineError, DetectorInputTimingError, ExpectedStream, ExpectedStreamIdentity,
    ExpectedStreamRegistry, HealthContinuity, HealthResetReason, ManualClock,
    NormalizedWaveformRecord, PhysicalUnit, ResamplingContinuity, ResamplingResetReason,
    ResponseCorrectionContinuity, ResponseCorrectionProfile, ResponseCorrectionResetReason,
    SampleContinuity, SessionContinuity, WaveformHealthConfig,
    chain_invariance_tests::{
        CHANNELS, filter_config, normalized_record, snapshot, source_waveform,
    },
    normalize_archive_record, normalize_verified_seedlink_capture, plan_causal_archive_replay,
    run_coverage_watermark_replay,
};

#[derive(Clone, Debug)]
struct CanonicalRun {
    values: Vec<CanonicalZneVector>,
    first_output_start_utc: UtcTimestamp,
    last_output_end_exclusive_utc: UtcTimestamp,
    unit: PhysicalUnit,
    target_sample_rate_hz: u32,
    signal_group_delay_target_samples: usize,
    signal_group_delay_nanos: u64,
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

fn manual_clock() -> Result<ManualClock, Box<dyn Error>> {
    Ok(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_669_324_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    ))
}

fn records_for_plan(
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    waveform: &[i32],
    plan: &[usize],
    session: &str,
    first_sequence: u64,
) -> Result<Vec<Arc<NormalizedWaveformRecord>>, Box<dyn Error>> {
    assert_eq!(
        plan.iter().sum::<usize>(),
        waveform.len(),
        "packetization plan must cover the waveform exactly"
    );
    let mut records = Vec::new();
    let mut sequence = first_sequence;
    let mut first_sample_index = 0usize;
    for length in plan {
        let end = first_sample_index + *length;
        let slice = &waveform[first_sample_index..end];
        for channel in CHANNELS {
            records.push(normalized_record(
                metadata,
                station,
                channel,
                first_sample_index,
                slice,
                sequence,
                session,
            )?);
            sequence = sequence.checked_add(1).ok_or("sequence overflow")?;
        }
        first_sample_index = end;
    }
    Ok(records)
}

fn records_at_spans(
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    waveform: &[i32],
    spans: &[(usize, usize)],
    session: &str,
    first_sequence: u64,
) -> Result<Vec<Arc<NormalizedWaveformRecord>>, Box<dyn Error>> {
    let mut records = Vec::new();
    let mut sequence = first_sequence;
    for (first_sample_index, length) in spans {
        let end = *first_sample_index + *length;
        let slice = &waveform[*first_sample_index..end];
        for channel in CHANNELS {
            records.push(normalized_record(
                metadata,
                station,
                channel,
                *first_sample_index,
                slice,
                sequence,
                session,
            )?);
            sequence = sequence.checked_add(1).ok_or("sequence overflow")?;
        }
    }
    Ok(records)
}

fn run_product(
    records: &[Arc<NormalizedWaveformRecord>],
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    run_product_configured(records, pipeline_config()?)
}

fn run_product_configured(
    records: &[Arc<NormalizedWaveformRecord>],
    config: DetectorInputPipelineConfig,
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    let clock = manual_clock()?;
    let mut pipeline = DetectorInputPipeline::new(config);
    let mut frames = Vec::new();
    for record in records {
        frames.extend(pipeline.ingest(record, &clock)?.into_frames());
        clock.advance(DurationNanos::from_nanos(1))?;
    }
    frames.extend(pipeline.finish(&clock)?);
    assert!(
        !pipeline.is_poisoned(),
        "product path unexpectedly poisoned"
    );
    Ok(frames)
}

fn station_frames<'a>(
    frames: &'a [DetectorInputFrame],
    station: &str,
) -> Vec<&'a DetectorInputFrame> {
    frames
        .iter()
        .filter(|frame| frame.component_window().summary().group.station() == station)
        .collect()
}

fn canonical_run(
    frames: &[DetectorInputFrame],
    station: &str,
) -> Result<CanonicalRun, Box<dyn Error>> {
    let station_frames = station_frames(frames, station);
    let mut values = Vec::new();
    let mut first_output_start_utc = None;
    let mut last_output_end_exclusive_utc = None;
    let mut unit = None;
    let mut target_sample_rate_hz = None;
    let mut signal_group_delay_target_samples = None;
    let mut signal_group_delay_nanos = None;
    let mut available_frames = 0usize;

    for frame in station_frames {
        let timing = frame.timing_breakdown()?;
        assert_eq!(
            timing.pre_processing_wait_nanos + timing.processing_duration_nanos,
            timing.arrival_to_output_nanos,
            "timing intervals must be disjoint and recomposable"
        );
        assert!(!frame.summary().warning_capability);
        assert!(frame.summary().causal);
        assert!(frame.summary().original_records_retained);
        assert!(!frame.summary().sample_values_displayed);
        assert_eq!(
            frame.response_correction().summary(),
            &frame.resampling().summary().correction_window
        );
        for channel in frame.response_correction().channels() {
            let resampled = frame
                .resampling()
                .channels()
                .iter()
                .find(|input| {
                    input.summary().canonical_source == channel.summary().canonical_source
                })
                .ok_or("missing retained corrected channel")?;
            assert_eq!(
                channel.summary().output_response_corrected_value_sha256,
                resampled.summary().input_response_corrected_value_sha256
            );
            assert_eq!(
                channel.corrected().map(|values| values.values().len()),
                channel
                    .summary()
                    .corrected_values_retained
                    .then_some(channel.summary().output_sample_count)
            );
        }

        let Some(canonical) = frame.canonical() else {
            continue;
        };
        available_frames += 1;
        let start = canonical
            .output_start_utc()
            .ok_or("available canonical frame had no output start")?;
        let end = canonical
            .output_end_exclusive_utc()
            .ok_or("available canonical frame had no output end")?;
        first_output_start_utc.get_or_insert(start);
        last_output_end_exclusive_utc = Some(end);

        let basis = canonical.basis();
        if let Some(expected) = unit {
            assert_eq!(
                expected,
                canonical.unit(),
                "unit changed within one station run"
            );
        } else {
            unit = Some(canonical.unit());
        }
        if let Some(expected) = target_sample_rate_hz {
            assert_eq!(expected, basis.target_sample_rate_hz);
        } else {
            target_sample_rate_hz = Some(basis.target_sample_rate_hz);
        }
        if let Some(expected) = signal_group_delay_target_samples {
            assert_eq!(expected, basis.signal_group_delay_target_samples);
        } else {
            signal_group_delay_target_samples = Some(basis.signal_group_delay_target_samples);
        }
        if let Some(expected) = signal_group_delay_nanos {
            assert_eq!(expected, basis.signal_group_delay_nanos);
        } else {
            signal_group_delay_nanos = Some(basis.signal_group_delay_nanos);
        }
        assert!(basis.response_removed);
        assert!(basis.passband_limited);
        assert!(basis.causal);
        values.extend_from_slice(canonical.values());
    }

    assert!(
        available_frames > 0,
        "station {station} emitted no available frame"
    );
    assert!(
        !values.is_empty(),
        "station {station} emitted no canonical samples"
    );
    Ok(CanonicalRun {
        values,
        first_output_start_utc: first_output_start_utc.ok_or("missing first output start")?,
        last_output_end_exclusive_utc: last_output_end_exclusive_utc
            .ok_or("missing last output end")?,
        unit: unit.ok_or("missing canonical unit")?,
        target_sample_rate_hz: target_sample_rate_hz.ok_or("missing target rate")?,
        signal_group_delay_target_samples: signal_group_delay_target_samples
            .ok_or("missing target-sample group delay")?,
        signal_group_delay_nanos: signal_group_delay_nanos.ok_or("missing group delay")?,
    })
}

fn assert_vectors_match(left: &[CanonicalZneVector], right: &[CanonicalZneVector], context: &str) {
    assert_eq!(
        left.len(),
        right.len(),
        "{context}: canonical vector count differs"
    );
    for (index, (left, right)) in left.iter().zip(right).enumerate() {
        for (axis, left_value, right_value) in [
            ("z_up", left.z_up, right.z_up),
            ("north", left.north, right.north),
            ("east", left.east, right.east),
        ] {
            assert!(
                (left_value - right_value).abs() <= f64::EPSILON * 16.0,
                "{context}: vector {index} axis {axis} differs: {left_value:.17e} versus {right_value:.17e}"
            );
        }
    }
}

fn assert_runs_match(left: &CanonicalRun, right: &CanonicalRun, context: &str) {
    assert_eq!(
        left.first_output_start_utc, right.first_output_start_utc,
        "{context}: first output start differs"
    );
    assert_eq!(
        left.last_output_end_exclusive_utc, right.last_output_end_exclusive_utc,
        "{context}: last output end differs"
    );
    assert_eq!(left.unit, right.unit, "{context}: physical unit differs");
    assert_eq!(
        left.target_sample_rate_hz, right.target_sample_rate_hz,
        "{context}: target rate differs"
    );
    assert_eq!(
        left.signal_group_delay_target_samples, right.signal_group_delay_target_samples,
        "{context}: target-sample delay differs"
    );
    assert_eq!(
        left.signal_group_delay_nanos, right.signal_group_delay_nanos,
        "{context}: nanosecond delay differs"
    );
    assert_vectors_match(&left.values, &right.values, context);
}

fn all_channels_have_gap_reset(frame: &DetectorInputFrame) -> bool {
    let resampling = &frame
        .summary()
        .component_coherence
        .orientation_window
        .resampling_window;
    let correction = &resampling.correction_window;
    let health = &correction.health_assessed_window;

    let component_gap = health
        .component_window
        .components
        .iter()
        .all(|component| matches!(&component.sample_continuity, SampleContinuity::Gap { .. }));
    let health_gap = health.channels.iter().all(|channel| {
        matches!(
            &channel.continuity,
            HealthContinuity::Reset { reasons }
                if reasons.iter().any(|reason| matches!(reason, HealthResetReason::Gap { .. }))
        )
    });
    let correction_gap = correction.channels.iter().all(|channel| {
        matches!(
            &channel.continuity,
            ResponseCorrectionContinuity::Reset { reasons }
                if reasons.iter().any(|reason| matches!(reason, ResponseCorrectionResetReason::Gap { .. }))
        )
    });
    let resampling_gap = resampling.channels.iter().all(|channel| {
        matches!(
            &channel.continuity,
            ResamplingContinuity::Reset { reasons }
                if reasons.iter().any(|reason| matches!(
                    reason,
                    ResamplingResetReason::InputCorrectionReset { reasons }
                        if reasons.iter().any(|reason| matches!(reason, ResponseCorrectionResetReason::Gap { .. }))
                ))
        )
    });
    let coherence_reset = matches!(
        &frame.summary().component_coherence.continuity,
        ComponentCoherenceContinuity::Reset { .. }
    );

    component_gap
        && health_gap
        && correction_gap
        && resampling_gap
        && coherence_reset
        && frame
            .summary()
            .component_coherence
            .orientation_window
            .upstream_reset_channels
            == CHANNELS.len()
}

fn all_channels_have_session_reset_without_timing_fault(frame: &DetectorInputFrame) -> bool {
    let resampling = &frame
        .summary()
        .component_coherence
        .orientation_window
        .resampling_window;
    let correction = &resampling.correction_window;
    let health = &correction.health_assessed_window;

    let session_changed = health.component_window.components.iter().all(|component| {
        matches!(
            &component.session_continuity,
            SessionContinuity::Changed { .. }
        ) && matches!(&component.sample_continuity, SampleContinuity::Contiguous)
    });
    let health_reset = health.channels.iter().all(|channel| {
        matches!(
            &channel.continuity,
            HealthContinuity::Reset { reasons }
                if reasons.iter().any(|reason| matches!(reason, HealthResetReason::TransportSessionChanged))
                    && !reasons.iter().any(|reason| matches!(
                        reason,
                        HealthResetReason::Gap { .. } | HealthResetReason::Overlap { .. }
                    ))
        )
    });
    let correction_reset = correction.channels.iter().all(|channel| {
        matches!(
            &channel.continuity,
            ResponseCorrectionContinuity::Reset { reasons }
                if reasons.iter().any(|reason| matches!(reason, ResponseCorrectionResetReason::TransportSessionChanged))
                    && !reasons.iter().any(|reason| matches!(
                        reason,
                        ResponseCorrectionResetReason::Gap { .. }
                            | ResponseCorrectionResetReason::Overlap { .. }
                    ))
        )
    });
    let resampling_reset = resampling.channels.iter().all(|channel| {
        matches!(
            &channel.continuity,
            ResamplingContinuity::Reset { reasons }
                if reasons.iter().any(|reason| matches!(
                    reason,
                    ResamplingResetReason::InputCorrectionReset { reasons }
                        if reasons.iter().any(|reason| matches!(
                            reason,
                            ResponseCorrectionResetReason::TransportSessionChanged
                        ))
                ))
        )
    });

    session_changed
        && health_reset
        && correction_reset
        && resampling_reset
        && matches!(
            &frame.summary().component_coherence.continuity,
            ComponentCoherenceContinuity::Reset { .. }
        )
}

#[test]
fn product_path_is_packetization_invariant_in_values_and_time_grid() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);
    let plans: [&[usize]; 4] = [
        &[400],
        &[200, 200],
        &[100, 100, 100, 100],
        &[40, 60, 100, 100, 100],
    ];

    let mut baseline = None;
    for plan in plans {
        let records = records_for_plan(&metadata, "CHN01", &waveform, plan, "session-a", 1)?;
        let frames = run_product(&records)?;
        let run = canonical_run(&frames, "CHN01")?;
        match &baseline {
            None => baseline = Some(run),
            Some(expected) => assert_runs_match(
                expected,
                &run,
                &format!("product packetization {plan:?} against [400]"),
            ),
        }
    }
    Ok(())
}

#[test]
fn unrelated_station_interleaving_does_not_change_product_output() -> Result<(), Box<dyn Error>> {
    let metadata_one = snapshot("CHN01")?;
    let metadata_two = snapshot("CHN02")?;
    let waveform = source_waveform(300);
    let plan: &[usize] = &[100, 100, 100];

    let alone = records_for_plan(&metadata_one, "CHN01", &waveform, plan, "session-a", 1)?;
    let isolated_frames = run_product(&alone)?;
    let isolated = canonical_run(&isolated_frames, "CHN01")?;

    let other_waveform: Vec<i32> = waveform.iter().map(|value| -value).collect();
    let other = records_for_plan(
        &metadata_two,
        "CHN02",
        &other_waveform,
        plan,
        "session-b",
        1_000,
    )?;
    let mut interleaved = Vec::with_capacity(alone.len() + other.len());
    for (first, second) in alone.iter().zip(other.iter()) {
        interleaved.push(first.clone());
        interleaved.push(second.clone());
    }

    let mixed_frames = run_product(&interleaved)?;
    let mixed_one = canonical_run(&mixed_frames, "CHN01")?;
    let mixed_two = canonical_run(&mixed_frames, "CHN02")?;
    assert!(
        mixed_one
            .values
            .iter()
            .zip(&mixed_two.values)
            .any(|(first, second)| (first.z_up - second.z_up).abs() > 1.0),
        "the station-isolation premise was vacuous"
    );
    assert_runs_match(
        &isolated,
        &mixed_one,
        "CHN01 under interleaved CHN02 traffic",
    );
    Ok(())
}

#[test]
fn delayed_component_delivery_within_the_reorder_bound_is_invariant() -> Result<(), Box<dyn Error>>
{
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);
    let plan: &[usize] = &[100, 100, 100, 100];
    let grouped = records_for_plan(&metadata, "CHN01", &waveform, plan, "session-a", 1)?;
    let grouped_frames = run_product(&grouped)?;
    let grouped_run = canonical_run(&grouped_frames, "CHN01")?;

    let mut delayed = Vec::with_capacity(grouped.len());
    for channel_index in [0usize, 2, 1] {
        for span_index in 0..plan.len() {
            delayed.push(grouped[span_index * CHANNELS.len() + channel_index].clone());
        }
    }
    assert_ne!(
        delayed
            .iter()
            .map(|record| record.admitted_miniseed().source().channel())
            .collect::<Vec<_>>(),
        grouped
            .iter()
            .map(|record| record.admitted_miniseed().source().channel())
            .collect::<Vec<_>>(),
        "component-delivery premise was vacuous"
    );

    let delayed_frames = run_product(&delayed)?;
    let delayed_run = canonical_run(&delayed_frames, "CHN01")?;
    assert_runs_match(
        &grouped_run,
        &delayed_run,
        "component delivery order within the bounded reorder window",
    );
    Ok(())
}

#[test]
fn gap_reset_is_visible_on_every_product_stage_and_matches_fresh_state()
-> Result<(), Box<dyn Error>> {
    const GAP_SPANS: [(usize, usize); 4] = [(0, 100), (100, 100), (300, 100), (400, 100)];
    const TAIL_SPANS: [(usize, usize); 2] = [(300, 100), (400, 100)];
    const CONTROL_SPANS: [(usize, usize); 4] = [(100, 100), (200, 100), (300, 100), (400, 100)];

    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(500);
    let gap_frames = run_product(&records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &GAP_SPANS,
        "session-a",
        1,
    )?)?;
    let gap_station_frames = station_frames(&gap_frames, "CHN01");
    assert!(
        gap_station_frames.len() >= 4,
        "expected at least four product frames, got {}",
        gap_station_frames.len()
    );
    assert!(all_channels_have_gap_reset(gap_station_frames[2]));

    let fresh_frames = run_product(&records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &TAIL_SPANS,
        "session-fresh",
        1_000,
    )?)?;
    let control_frames = run_product(&records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &CONTROL_SPANS,
        "session-control",
        2_000,
    )?)?;

    let gap_tail = canonical_run(
        &gap_station_frames[2..]
            .iter()
            .copied()
            .cloned()
            .collect::<Vec<_>>(),
        "CHN01",
    )?;
    let fresh = canonical_run(&fresh_frames, "CHN01")?;
    let control_station_frames = station_frames(&control_frames, "CHN01");
    let control_tail = canonical_run(
        &control_station_frames[2..]
            .iter()
            .copied()
            .cloned()
            .collect::<Vec<_>>(),
        "CHN01",
    )?;

    assert_runs_match(&gap_tail, &fresh, "post-gap output against fresh state");
    assert_eq!(
        gap_tail.values.len(),
        control_tail.values.len(),
        "contiguous control and reset tail must cover the same canonical grid"
    );
    assert!(
        gap_tail
            .values
            .iter()
            .zip(&control_tail.values)
            .any(|(reset, continuous)| (reset.z_up - continuous.z_up).abs() > f64::EPSILON * 16.0),
        "contiguous control matched reset output; reset-equivalence premise was vacuous"
    );
    Ok(())
}

#[test]
fn transport_session_reset_is_provenance_only_and_explicit() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);
    let mut records = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &[(0, 100), (100, 100)],
        "session-a",
        1,
    )?;
    records.extend(records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &[(200, 100), (300, 100)],
        "session-b",
        1_000,
    )?);

    let frames = run_product(&records)?;
    let station_frames = station_frames(&frames, "CHN01");
    assert!(
        station_frames.len() >= 4,
        "expected at least four product frames, got {}",
        station_frames.len()
    );
    assert!(all_channels_have_session_reset_without_timing_fault(
        station_frames[2]
    ));
    Ok(())
}

fn verify_test_seedlink_inputs(
    metadata: &AdmittedStationXmlSnapshot,
    inputs: &[Arc<NormalizedWaveformRecord>],
) -> Result<Vec<Arc<NormalizedWaveformRecord>>, Box<dyn Error>> {
    let temporary = tempfile::tempdir()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(temporary.path())?);
    let writer = CaptureWriter::new(storage.clone());
    let mut verified_inputs = Vec::with_capacity(inputs.len());
    for input in inputs {
        let waveform = input.admitted_miniseed();
        let station = format!(
            "{}_{}",
            waveform.source().network(),
            waveform.source().station()
        );
        let mut bytes = b"SE3D".to_vec();
        bytes.extend_from_slice(&u32::try_from(waveform.raw_record().len())?.to_le_bytes());
        bytes.extend_from_slice(
            &input
                .raw_transport()
                .identity()
                .sequence()
                .get()
                .to_le_bytes(),
        );
        bytes.push(u8::try_from(station.len())?);
        bytes.extend_from_slice(station.as_bytes());
        bytes.extend_from_slice(waveform.raw_record());
        let raw = RawTransportRecord::new(input.raw_transport().clone(), bytes)?;
        let receipt = writer.capture(&raw)?;
        let verified = verify_manifest_file(storage.as_ref(), &receipt.manifest_file)?;
        verified_inputs.push(Arc::new(normalize_verified_seedlink_capture(
            &verified,
            SeedLinkProtocol::V4,
            &[metadata],
        )?));
    }
    Ok(verified_inputs)
}

#[test]
fn verified_capture_handoff_preserves_native_history_and_both_session_ids()
-> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(500);

    for (prior_spans, successor_spans) in [
        (
            &[(0, 100), (100, 100), (200, 100)][..],
            &[(300, 100), (400, 100)][..],
        ),
        (
            &[(0, 100), (100, 100), (200, 50)][..],
            &[(250, 50), (300, 100), (400, 100)][..],
        ),
    ] {
        let mut spans = prior_spans.to_vec();
        spans.extend_from_slice(successor_spans);
        let mut inputs =
            records_at_spans(&metadata, "CHN01", &waveform, prior_spans, "capture-a", 1)?;
        inputs.extend(records_at_spans(
            &metadata,
            "CHN01",
            &waveform,
            successor_spans,
            "capture-b",
            100,
        )?);
        let mut inputs = verify_test_seedlink_inputs(&metadata, &inputs)?;
        let first_successor = prior_spans.len() * CHANNELS.len();
        for index in first_successor..first_successor + CHANNELS.len() {
            let previous = inputs[index - CHANNELS.len()].clone();
            let current = Arc::make_mut(&mut inputs[index]);
            let prior_id = previous.input_record_id();
            let current_summary = current.summary();
            let proof = current.verify_capture_handoff(&previous)?;
            assert_eq!(proof.previous_capture_record_id(), prior_id);
            assert_eq!(current.summary(), current_summary);
        }
        let baseline_inputs =
            records_at_spans(&metadata, "CHN01", &waveform, &spans, "uninterrupted", 1)?;
        let baseline = run_product(&verify_test_seedlink_inputs(&metadata, &baseline_inputs)?)?;
        let frames = run_product(&inputs)?;
        let matched = canonical_run(&frames, "CHN01")?;
        let continuous = canonical_run(&baseline, "CHN01")?;
        assert_runs_match(&continuous, &matched, "verified handoff");
        for (left, right) in continuous.values.iter().zip(&matched.values) {
            assert_eq!(left.z_up.to_bits(), right.z_up.to_bits());
            assert_eq!(left.north.to_bits(), right.north.to_bits());
            assert_eq!(left.east.to_bits(), right.east.to_bits());
        }
        assert!(!matched.values.is_empty());

        let observed = station_frames(&frames, "CHN01");
        let observed_handoff = observed
            .iter()
            .flat_map(|frame| {
                frame
                    .response_correction()
                    .summary()
                    .health_assessed_window
                    .component_window
                    .components
                    .iter()
            })
            .filter(|component| {
                let cross_window = component.verified_capture_handoff.is_some()
                    && matches!(&component.session_continuity,
                        SessionContinuity::Changed { previous, current }
                            if previous == "capture-a" && current == "capture-b");
                let within_window =
                    component
                        .processing
                        .within_window_boundaries
                        .iter()
                        .any(|boundary| {
                            boundary.verified_capture_handoff.is_some()
                                && !boundary.processing_reset_required
                                && matches!(&boundary.session_continuity,
                            SessionContinuity::Changed { previous, current }
                                if previous == "capture-a" && current == "capture-b")
                        });
                cross_window || within_window
            })
            .count();
        assert_eq!(observed_handoff, CHANNELS.len());
    }
    Ok(())
}

#[test]
fn capture_handoff_refuses_unverified_or_discontinuous_predecessors() -> Result<(), Box<dyn Error>>
{
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);
    let fixtures = [
        (100, 100, "HHZ", "capture-a"),
        (0, 100, "HHZ", "capture-a"),
        (100, 150, "HHZ", "capture-a"),
        (100, 100, "HHN", "capture-a"),
        (100, 100, "HHZ", "capture-b"),
        (200, 100, "HHZ", "capture-b"),
    ];
    let mut inputs = Vec::new();
    for (index, (start, len, channel, session)) in fixtures.into_iter().enumerate() {
        inputs.push(normalized_record(
            &metadata,
            "CHN01",
            channel,
            start,
            &waveform[start..start + len],
            u64::try_from(index)? + 1,
            session,
        )?);
    }
    let actual = verify_test_seedlink_inputs(&metadata, &inputs)?;
    let mut current = actual[5].as_ref().clone();
    for (prior, expected) in [
        (&inputs[0], CaptureHandoffRefusal::UnverifiedCapture),
        (&actual[1], CaptureHandoffRefusal::SampleDiscontinuity),
        (&actual[2], CaptureHandoffRefusal::SampleDiscontinuity),
        (&actual[3], CaptureHandoffRefusal::SourceChanged),
        (&actual[4], CaptureHandoffRefusal::CaptureOrder),
    ] {
        assert_eq!(current.verify_capture_handoff(prior), Err(expected));
        assert!(current.verified_capture_handoff().is_none());
    }
    let altered = {
        let bytes = std::str::from_utf8(metadata.raw_document())?
            .replace("chain-invariance", "other-fixture");
        assert_ne!(bytes.as_bytes(), metadata.raw_document());
        admit_stationxml(
            bytes.as_bytes(),
            metadata.provenance().clone(),
            StationXmlLimits::default(),
        )?
    };
    let altered_previous = verify_test_seedlink_inputs(&altered, &[actual[0].clone()])?;
    assert_eq!(
        current.verify_capture_handoff(&altered_previous[0]),
        Err(CaptureHandoffRefusal::MetadataChanged),
    );
    current.verify_capture_handoff(&actual[0])?;

    // A transport identity with different verified manifest bytes cannot
    // satisfy a proof bound to the actual immutable predecessor.
    let mut changed_waveform = waveform[100..200].to_vec();
    changed_waveform[0] += 1;
    let replacement = normalized_record(
        &metadata,
        "CHN01",
        "HHZ",
        100,
        &changed_waveform,
        1,
        "capture-a",
    )?;
    let replacement = verify_test_seedlink_inputs(&metadata, &[replacement])?.remove(0);
    assert_eq!(replacement.input_record_id(), actual[0].input_record_id());
    assert_ne!(
        replacement.input_payload_sha256(),
        actual[0].input_payload_sha256()
    );
    let frames = run_product(&[replacement, Arc::new(current)])?;
    let components = &frames[1]
        .response_correction()
        .summary()
        .health_assessed_window
        .component_window
        .components;
    assert!(components[0].verified_capture_handoff.is_none());
    assert!(matches!(
        components[0].session_continuity,
        SessionContinuity::Changed { .. }
    ));
    Ok(())
}

#[test]
fn timing_breakdown_separates_accumulation_from_processing() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(100);
    let clock = manual_clock()?;
    let mut pipeline = DetectorInputPipeline::new(pipeline_config()?);
    let record = normalized_record(&metadata, "CHN01", "HHZ", 0, &waveform, 1, "session-a")?;

    assert!(pipeline.ingest(&record, &clock)?.frames().is_empty());
    clock.advance(DurationNanos::from_nanos(250_000_000))?;
    let frames = pipeline.advance(&clock)?;
    assert_eq!(frames.len(), 1);
    let timing = frames[0].timing_breakdown()?;
    assert_eq!(timing.pre_processing_wait_nanos, 250_000_000);
    assert_eq!(timing.processing_duration_nanos, 0);
    assert_eq!(timing.arrival_to_output_nanos, 250_000_000);

    let mut nonzero_processing = frames[0].summary().clone();
    nonzero_processing.processing_completed_at_monotonic =
        MonotonicTimestamp::from_nanos(250_000_007);
    nonzero_processing.processing_completed_at_utc = UtcTimestamp::from_unix_nanos(
        nonzero_processing
            .processing_completed_at_utc
            .unix_nanos()
            .checked_add(7)
            .ok_or("UTC test timestamp overflow")?,
    )?;
    nonzero_processing.processing_duration_nanos = 7;
    nonzero_processing.observation_wait_nanos = 250_000_007;
    let nonzero_timing = nonzero_processing.timing_breakdown()?;
    assert_eq!(nonzero_timing.pre_processing_wait_nanos, 250_000_000);
    assert_eq!(nonzero_timing.processing_duration_nanos, 7);
    assert_eq!(nonzero_timing.arrival_to_output_nanos, 250_000_007);

    let mut inconsistent_arrival = frames[0].summary().clone();
    inconsistent_arrival.observation_wait_nanos = 249_999_999;
    assert!(matches!(
        inconsistent_arrival.timing_breakdown(),
        Err(DetectorInputTimingError::ArrivalToOutputMismatch { .. })
    ));

    let mut inconsistent_processing = frames[0].summary().clone();
    inconsistent_processing.processing_duration_nanos = 1;
    assert!(matches!(
        inconsistent_processing.timing_breakdown(),
        Err(DetectorInputTimingError::ProcessingDurationMismatch { .. })
    ));
    Ok(())
}

/// Run the product path, also returning every ingest disposition and whether the
/// pipeline ended poisoned.
///
/// Soft rejections are reported as a disposition rather than an error, so a test
/// that only inspected `Result` would not see them at all.
struct ObservedProductRun {
    frames: Vec<DetectorInputFrame>,
    dispositions: Vec<ComponentInputDisposition>,
    poisoned: bool,
}

fn run_product_observing(
    records: &[Arc<NormalizedWaveformRecord>],
) -> Result<ObservedProductRun, Box<dyn Error>> {
    let clock = manual_clock()?;
    let mut pipeline = DetectorInputPipeline::new(pipeline_config()?);
    let mut frames = Vec::new();
    let mut dispositions = Vec::new();
    for record in records {
        let result = pipeline.ingest(record, &clock)?;
        dispositions.push(result.observation().disposition.clone());
        frames.extend(result.into_frames());
        clock.advance(DurationNanos::from_nanos(1))?;
    }
    frames.extend(pipeline.finish(&clock)?);
    let poisoned = pipeline.is_poisoned();
    Ok(ObservedProductRun {
        frames,
        dispositions,
        poisoned,
    })
}

#[test]
fn a_duplicate_record_leaves_no_trace_on_composed_output() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);
    let plan: &[usize] = &[100, 100, 100, 100];

    let clean = records_for_plan(&metadata, "CHN01", &waveform, plan, "session-a", 1)?;
    let clean_run = canonical_run(&run_product(&clean)?, "CHN01")?;

    // Re-deliver the first record after its component group is already pending.
    let mut with_duplicate = clean.clone();
    with_duplicate.insert(CHANNELS.len(), clean[0].clone());

    let observed = run_product_observing(&with_duplicate)?;

    assert!(
        !observed.poisoned,
        "a duplicate is a soft rejection and must not poison the pipeline"
    );
    assert!(
        observed
            .dispositions
            .iter()
            .any(|disposition| matches!(disposition, ComponentInputDisposition::Duplicate)),
        "premise vacuous: no record was rejected as a duplicate"
    );

    // Doc 10 section 6.8: a rejected input must not partially update hidden
    // state. The composed output therefore has to be identical to the stream in
    // which the duplicate never arrived.
    let duplicate_run = canonical_run(&observed.frames, "CHN01")?;
    assert_runs_match(
        &clean_run,
        &duplicate_run,
        "a duplicate record delivered mid-stream",
    );
    Ok(())
}

#[test]
fn a_late_record_leaves_no_trace_on_composed_output() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);

    // Deliver spans 0, 1 and 3, leaving span 2 outstanding. Span 2 is then a
    // genuinely unseen interval rather than a repeat, so when it arrives after
    // the deadline it is late rather than duplicate.
    let delivered: [(usize, usize); 3] = [(0, 100), (100, 100), (300, 100)];
    let outstanding: [(usize, usize); 1] = [(200, 100)];

    let present = records_at_spans(&metadata, "CHN01", &waveform, &delivered, "session-a", 1)?;
    let late_records = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &outstanding,
        "session-a",
        900,
    )?;

    let finalize = |extra: Option<&[Arc<NormalizedWaveformRecord>]>| -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
        let clock = manual_clock()?;
        let mut pipeline = DetectorInputPipeline::new(pipeline_config()?);
        let mut frames = Vec::new();
        for record in &present {
            frames.extend(pipeline.ingest(record, &clock)?.into_frames());
            clock.advance(DurationNanos::from_nanos(1))?;
        }
        clock.advance(DurationNanos::from_nanos(500_000_000))?;
        frames.extend(pipeline.advance(&clock)?);
        if let Some(extra) = extra {
            for record in extra {
                let result = pipeline.ingest(record, &clock)?;
                assert!(
                    matches!(
                        result.observation().disposition,
                        ComponentInputDisposition::Late { .. }
                    ),
                    "premise vacuous: the outstanding record was not classified Late, it was {:?}",
                    result.observation().disposition
                );
                frames.extend(result.into_frames());
            }
        }
        frames.extend(pipeline.finish(&clock)?);
        assert!(
            !pipeline.is_poisoned(),
            "a late record is a soft rejection and must not poison the pipeline"
        );
        Ok(frames)
    };

    let baseline_run = canonical_run(&finalize(None)?, "CHN01")?;
    let late_run = canonical_run(&finalize(Some(&late_records))?, "CHN01")?;

    // Doc 10 section 6.8: a rejected input must not partially update hidden
    // state. A record arriving after its window finalized is dropped, and the
    // composed output must be identical to the run in which it never arrived.
    assert_runs_match(
        &baseline_run,
        &late_run,
        "a late record delivered after its window finalized",
    );
    Ok(())
}

/// Run the product path and force every pending window to finalize.
///
/// Component loss only becomes observable once a window closes at its deadline
/// with fewer components than expected, so these tests must push the deadline
/// rather than relying on the final flush alone.
fn run_product_finalized(
    records: &[Arc<NormalizedWaveformRecord>],
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    let clock = manual_clock()?;
    let mut pipeline = DetectorInputPipeline::new(pipeline_config()?);
    let mut frames = Vec::new();
    for record in records {
        frames.extend(pipeline.ingest(record, &clock)?.into_frames());
        clock.advance(DurationNanos::from_nanos(1))?;
    }
    clock.advance(DurationNanos::from_nanos(500_000_000))?;
    frames.extend(pipeline.advance(&clock)?);
    frames.extend(pipeline.finish(&clock)?);
    assert!(
        !pipeline.is_poisoned(),
        "component loss is a data condition and must not poison the pipeline"
    );
    Ok(frames)
}

/// Drop every record for one channel within one span.
fn without_channel_in_span(
    records: &[Arc<NormalizedWaveformRecord>],
    dropped_channel: &str,
    dropped_span_index: usize,
) -> Vec<Arc<NormalizedWaveformRecord>> {
    records
        .iter()
        .enumerate()
        .filter(|(index, record)| {
            let span_index = index / CHANNELS.len();
            let channel = record.admitted_miniseed().source().channel();
            !(span_index == dropped_span_index && channel == dropped_channel)
        })
        .map(|(_, record)| record.clone())
        .collect()
}

#[test]
fn losing_one_component_withholds_canonical_output_without_fabricating_an_axis()
-> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);
    let plan: &[usize] = &[100, 100, 100, 100];
    let complete = records_for_plan(&metadata, "CHN01", &waveform, plan, "session-a", 1)?;

    let complete_frames = run_product_finalized(&complete)?;
    let complete_available = station_frames(&complete_frames, "CHN01")
        .iter()
        .filter(|frame| frame.canonical().is_some())
        .count();
    assert_eq!(
        complete_available,
        plan.len(),
        "premise: every window should be available when all components arrive"
    );

    // Drop the east horizontal for the third span only.
    let degraded = without_channel_in_span(&complete, "HHE", 2);
    assert_eq!(
        degraded.len(),
        complete.len() - 1,
        "premise vacuous: no record was dropped"
    );

    let degraded_frames = run_product_finalized(&degraded)?;
    let degraded_station = station_frames(&degraded_frames, "CHN01");
    let available: Vec<_> = degraded_station
        .iter()
        .filter(|frame| frame.canonical().is_some())
        .collect();

    // The window missing a horizontal must withhold canonical output entirely.
    // Withholding is the guarantee that matters: a fabricated zero axis would
    // still produce a well-formed vector, and a detector consuming it could not
    // tell the difference.
    assert_eq!(
        available.len(),
        plan.len() - 1,
        "expected exactly one window to withhold canonical output"
    );

    let withheld: Vec<_> = degraded_station
        .iter()
        .filter(|frame| frame.canonical().is_none())
        .collect();
    assert_eq!(withheld.len(), 1, "expected exactly one withheld window");
    let reason = &withheld[0]
        .summary()
        .component_coherence
        .orientation_window
        .availability;
    assert!(
        matches!(
            reason,
            crate::CanonicalOrientationAvailability::Unavailable { .. }
        ),
        "the degraded window did not report an explicit unavailable reason: {reason:?}"
    );
    Ok(())
}

#[test]
fn component_loss_does_not_disturb_the_surviving_windows() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);
    let plan: &[usize] = &[100, 100, 100, 100];
    let complete = records_for_plan(&metadata, "CHN01", &waveform, plan, "session-a", 1)?;
    let degraded = without_channel_in_span(&complete, "HHE", 2);

    let complete_frames = run_product_finalized(&complete)?;
    let degraded_frames = run_product_finalized(&degraded)?;

    // The first two windows precede the loss. Their canonical output must be
    // identical, so the loss is contained rather than corrupting earlier state.
    let complete_station = station_frames(&complete_frames, "CHN01");
    let degraded_station = station_frames(&degraded_frames, "CHN01");

    let mut compared = 0usize;
    for (complete_frame, degraded_frame) in complete_station.iter().zip(degraded_station.iter()) {
        let (Some(expected), Some(actual)) =
            (complete_frame.canonical(), degraded_frame.canonical())
        else {
            break;
        };
        assert_vectors_match(
            expected.values(),
            actual.values(),
            "windows preceding a component loss",
        );
        compared += 1;
    }
    assert!(
        compared >= 2,
        "premise vacuous: fewer than two windows preceded the loss, compared {compared}"
    );
    Ok(())
}

#[test]
fn a_returning_component_restores_canonical_output() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);
    let plan: &[usize] = &[100, 100, 100, 100];
    let complete = records_for_plan(&metadata, "CHN01", &waveform, plan, "session-a", 1)?;
    let degraded = without_channel_in_span(&complete, "HHE", 2);

    let frames = run_product_finalized(&degraded)?;
    let station = station_frames(&frames, "CHN01");

    // Availability must recover after the component returns rather than latching
    // off for the rest of the stream.
    let availability: Vec<bool> = station
        .iter()
        .map(|frame| frame.canonical().is_some())
        .collect();
    assert!(
        availability.len() >= 4,
        "expected four windows, got {}",
        availability.len()
    );
    assert!(
        availability.iter().any(|available| !available),
        "premise vacuous: no window withheld output, so recovery is untestable"
    );
    assert!(
        *availability
            .last()
            .ok_or("no windows emitted for the station")?,
        "canonical output did not recover after the component returned: {availability:?}"
    );
    Ok(())
}

#[test]
fn consistent_count_and_sensitivity_scaling_preserves_physical_output() -> Result<(), Box<dyn Error>>
{
    use crate::chain_reset_tests::{FIRST_EPOCH_SENSITIVITY, single_epoch_snapshot};

    let plan: &[usize] = &[100, 100, 100, 100];
    let waveform = source_waveform(400);
    let scaled: Vec<i32> = waveform
        .iter()
        .map(|value| {
            value
                .checked_mul(2)
                .expect("scaled counts must not overflow")
        })
        .collect();

    let base_metadata = single_epoch_snapshot("CHN01", FIRST_EPOCH_SENSITIVITY)?;
    let scaled_metadata = single_epoch_snapshot("CHN01", FIRST_EPOCH_SENSITIVITY * 2.0)?;

    let base = records_for_plan(&base_metadata, "CHN01", &waveform, plan, "session-a", 1)?;
    let doubled = records_for_plan(&scaled_metadata, "CHN01", &scaled, plan, "session-b", 500)?;

    let base_run = canonical_run(&run_product(&base)?, "CHN01")?;
    let doubled_run = canonical_run(&run_product(&doubled)?, "CHN01")?;

    // Premise: the raw counts genuinely differ, so equality below reflects the
    // sensitivity path cancelling the scale rather than the inputs being equal.
    assert_ne!(
        waveform, scaled,
        "premise vacuous: the scaled counts equal the baseline counts"
    );

    // Doubling counts and sensitivity together is the same ground motion
    // recorded by a twice-as-sensitive instrument. The physical output must be
    // unchanged; if it scales, the sensitivity path is not being applied.
    assert_runs_match(
        &base_run,
        &doubled_run,
        "counts and sensitivity scaled together",
    );
    Ok(())
}

#[test]
fn polarity_inversion_negates_canonical_output_and_preserves_the_grid() -> Result<(), Box<dyn Error>>
{
    let metadata = snapshot("CHN01")?;
    let plan: &[usize] = &[100, 100, 100, 100];
    let waveform = source_waveform(400);
    let inverted: Vec<i32> = waveform
        .iter()
        .map(|value| value.checked_neg().expect("counts must be negatable"))
        .collect();

    let base = records_for_plan(&metadata, "CHN01", &waveform, plan, "session-a", 1)?;
    let flipped = records_for_plan(&metadata, "CHN01", &inverted, plan, "session-b", 500)?;

    let base_run = canonical_run(&run_product(&base)?, "CHN01")?;
    let flipped_run = canonical_run(&run_product(&flipped)?, "CHN01")?;

    assert_eq!(
        base_run.values.len(),
        flipped_run.values.len(),
        "polarity inversion changed the canonical sample count"
    );
    assert!(
        base_run.values.iter().any(|vector| vector.z_up.abs() > 0.0),
        "premise vacuous: the baseline canonical output is entirely zero"
    );

    // The chain from counts through orientation is linear, so inverting the
    // input must invert every canonical axis exactly. A sign error anywhere in
    // response correction, resampling, or the orientation solve would break this
    // while leaving amplitudes plausible — and first-motion polarity is a real
    // downstream consumer of the sign.
    for (index, (base_vector, flipped_vector)) in base_run
        .values
        .iter()
        .zip(flipped_run.values.iter())
        .enumerate()
    {
        for (axis, base_value, flipped_value) in [
            ("z_up", base_vector.z_up, flipped_vector.z_up),
            ("north", base_vector.north, flipped_vector.north),
            ("east", base_vector.east, flipped_vector.east),
        ] {
            assert!(
                (base_value + flipped_value).abs() <= f64::EPSILON * 16.0,
                "vector {index} axis {axis} is not the exact negation: \
                 {base_value:.17e} against {flipped_value:.17e}"
            );
        }
    }

    // Polarity is a sign property only. The time grid, units, rate, and delay
    // describe when and in what the samples are expressed, and must not move.
    assert_eq!(
        base_run.first_output_start_utc, flipped_run.first_output_start_utc,
        "polarity inversion moved the output start"
    );
    assert_eq!(
        base_run.last_output_end_exclusive_utc, flipped_run.last_output_end_exclusive_utc,
        "polarity inversion moved the output end"
    );
    assert_eq!(base_run.unit, flipped_run.unit);
    assert_eq!(
        base_run.target_sample_rate_hz,
        flipped_run.target_sample_rate_hz
    );
    assert_eq!(
        base_run.signal_group_delay_nanos,
        flipped_run.signal_group_delay_nanos
    );
    Ok(())
}

/// Run records through one pipeline, then continue on a second cold instance.
///
/// No state persistence exists, so a restart is a cold start by construction.
/// The documented behavior is that the new instance begins from zero state.
fn run_product_with_restart(
    before: &[Arc<NormalizedWaveformRecord>],
    after: &[Arc<NormalizedWaveformRecord>],
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    let clock = manual_clock()?;
    let mut frames = Vec::new();

    let mut first = DetectorInputPipeline::new(pipeline_config()?);
    for record in before {
        frames.extend(first.ingest(record, &clock)?.into_frames());
        clock.advance(DurationNanos::from_nanos(1))?;
    }
    frames.extend(first.finish(&clock)?);
    assert!(!first.is_poisoned(), "pre-restart pipeline poisoned");

    // The restart. Nothing is carried across; the previous instance is dropped.
    let mut second = DetectorInputPipeline::new(pipeline_config()?);
    for record in after {
        frames.extend(second.ingest(record, &clock)?.into_frames());
        clock.advance(DurationNanos::from_nanos(1))?;
    }
    frames.extend(second.finish(&clock)?);
    assert!(!second.is_poisoned(), "post-restart pipeline poisoned");
    Ok(frames)
}

#[test]
fn a_cold_restart_resumes_from_zero_state_and_does_not_silently_continue()
-> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);
    let first_half: [(usize, usize); 2] = [(0, 100), (100, 100)];
    let second_half: [(usize, usize); 2] = [(200, 100), (300, 100)];

    let before = records_at_spans(&metadata, "CHN01", &waveform, &first_half, "session-a", 1)?;
    let after = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &second_half,
        "session-a",
        500,
    )?;

    // The second half delivered to a pipeline that never saw the first.
    let fresh_run = canonical_run(&run_product(&after)?, "CHN01")?;

    // The same second half delivered to a new instance after a restart.
    let restart_frames = run_product_with_restart(&before, &after)?;
    let restart_run = canonical_run(&restart_frames, "CHN01")?;

    // Control: one uninterrupted pipeline over the whole stream. Its tail must
    // differ from the fresh run, because state legitimately carries across a
    // continuous boundary. Without this the equality below would not
    // distinguish a genuine cold start from a chain that never carries state.
    let mut whole = before.clone();
    whole.extend(after.iter().cloned());
    let continuous_run = canonical_run(&run_product(&whole)?, "CHN01")?;

    let tail_len = fresh_run.values.len();
    assert!(
        continuous_run.values.len() > tail_len,
        "premise: the continuous run should contain both halves"
    );
    let continuous_tail = &continuous_run.values[continuous_run.values.len() - tail_len..];
    assert!(
        continuous_tail
            .iter()
            .zip(fresh_run.values.iter())
            .any(|(carried, fresh)| (carried.z_up - fresh.z_up).abs() > f64::EPSILON * 16.0),
        "an uninterrupted run produced the same tail as a fresh start; the \
         restart comparison below cannot demonstrate that state was discarded"
    );

    // A cold restart must reproduce the fresh stream exactly. Anything else
    // would mean state survived a boundary across which nothing was persisted.
    let restart_tail = &restart_run.values[restart_run.values.len() - tail_len..];
    assert_vectors_match(
        restart_tail,
        &fresh_run.values,
        "output after a cold pipeline restart",
    );
    Ok(())
}

fn complete_anchor_metadata(station: &str) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    // Reuse the already checked two-zero/five-pole + digital-FIR fixture,
    // adding only the three explicitly declared orthogonal channel directions.
    three_component_response_metadata(
        station,
        crate::response_correction::odd_response_test_fixture(),
    )
}

fn three_component_response_metadata(
    station: &str,
    mut document: String,
) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    let start = document
        .find("<Channel code=\"HHZ\"")
        .ok_or("fixture channel")?;
    let end = document.find("</Channel>").ok_or("fixture channel end")? + "</Channel>".len();
    let original = document[start..end].to_owned();
    let channels = [("HHZ", "0", "-90"), ("HHN", "0", "0"), ("HHE", "90", "0")]
        .map(|(channel, azimuth, dip)| {
            original
                .replace("code=\"HHZ\"", &format!("code=\"{channel}\""))
                .replace(
                    "<Azimuth>0</Azimuth>",
                    &format!("<Azimuth>{azimuth}</Azimuth>"),
                )
                .replace("<Dip>-90</Dip>", &format!("<Dip>{dip}</Dip>"))
        })
        .join("");
    document.replace_range(start..end, &channels);
    document = document.replace("code=\"DIF01\"", &format!("code=\"{station}\""));
    Ok(admit_stationxml(
        document.as_bytes(),
        StationXmlSnapshotProvenance::new(
            ProviderId::new("complete-anchor-product-fixture")?,
            EndpointId::new("complete-anchor-product-fixture")?,
            TransportSessionId::new("complete-anchor-product-fixture")?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            "https://example.invalid/complete-anchor-product-fixture",
        )?,
        StationXmlLimits::default(),
    )?)
}

fn complete_anchor_config(
    profile: ResponseCorrectionProfile,
) -> Result<DetectorInputPipelineConfig, Box<dyn Error>> {
    Ok(pipeline_config()?.with_response_correction_profile(profile))
}

#[test]
fn nyquist_v6_actual_product_composition_reaches_valid_canonical_frames()
-> Result<(), Box<dyn Error>> {
    let metadata = three_component_response_metadata(
        "REG01",
        crate::response_correction::nyquist_response_test_fixture(),
    )?;
    let waveform = source_waveform(4_000);
    let records = records_for_plan(
        &metadata,
        "REG01",
        &waveform,
        &[100; 40],
        "regularized-product",
        1,
    )?;
    let frames = run_complete_anchor_watermark_with_snapshots(
        &records,
        ResponseCorrectionProfile::NyquistRegularizedV6,
        BTreeMap::from([("REG01".to_owned(), metadata)]),
    )?;
    assert_complete_anchor_has_valid_output(
        &frames,
        ResponseCorrectionProfile::NyquistRegularizedV6,
    );
    assert!(frames.iter().any(|frame| {
        frame
            .canonical()
            .is_some_and(|values| values.validity().valid_from_output_sample_index.is_some())
    }));
    let mut old = crate::StationMotionObserver::new(1)?;
    let mut selected = crate::StationMotionObserver::for_nyquist_regularized_response(1)?;
    let mut native_windows = 0;
    let mut converted_windows = 0;
    for frame in &frames {
        let held = old.observe(frame)?;
        assert!(held.pgv.peaks.is_none() && held.pga.peaks.is_none());
        let state = selected.observe(frame)?;
        native_windows += usize::from(state.pgv.peaks.is_some());
        converted_windows += usize::from(state.pga.peaks.is_some());
    }
    assert!(native_windows > 0 && converted_windows > 0);
    selected.reset_all();
    let again = selected.observe(frames.last().ok_or("missing last physical frame")?)?;
    assert!(again.pgv.peaks.is_some());
    assert_eq!(
        again.pga.valid_sample_count,
        again
            .pgv
            .valid_sample_count
            .saturating_sub(again.pga.conversion_history_samples.saturating_sub(1))
    );
    assert!(again.pga.valid_sample_count < again.pgv.valid_sample_count);
    assert_eq!(frames.len(), 40);
    let mut legacy_magnitude = crate::WoodAndersonObserver::new(1)?;
    let mut regional_magnitude = crate::WoodAndersonObserver::for_nyquist_regularized_response(1)?;
    let mut observed_waveform = false;
    for frame in &frames {
        assert!(legacy_magnitude.observe(frame)?.samples.is_empty());
        observed_waveform |= !regional_magnitude.observe(frame)?.samples.is_empty();
    }
    assert!(observed_waveform);
    let last = frames.last().ok_or("missing last physical frame")?;
    let group = &last.component_window().summary().group;
    regional_magnitude.reset(group);
    let after_retirement = regional_magnitude.observe(last)?;
    assert!(after_retirement.samples.is_empty());
    assert_eq!(after_retirement.reset, Some(crate::MotionReset::Initial));
    Ok(())
}

#[test]
fn delay_search_v7_recovers_a_station_the_fixed_delay_refuses() -> Result<(), Box<dyn Error>> {
    let metadata = three_component_response_metadata(
        "DLY01",
        crate::response_correction::delay_search_response_test_fixture(),
    )?;
    let waveform = source_waveform(4_000);
    let records = records_for_plan(&metadata, "DLY01", &waveform, &[100; 40], "delay-search", 1)?;
    let snapshots = || BTreeMap::from([("DLY01".to_owned(), metadata.clone())]);

    let fixed = run_complete_anchor_watermark_with_snapshots(
        &records,
        ResponseCorrectionProfile::CompensatedAnchorV5,
        snapshots(),
    )?;
    assert!(fixed.iter().all(|frame| frame.canonical().is_none()));
    assert!(fixed.iter().all(|frame| {
        frame
            .response_correction()
            .channels()
            .iter()
            .all(|channel| channel.corrected().is_none())
    }));

    let profile = ResponseCorrectionProfile::CompensatedDelaySearchV7;
    let frames = run_complete_anchor_watermark_with_snapshots(&records, profile, snapshots())?;
    assert_eq!(frames.len(), 40);
    assert_complete_anchor_has_valid_output(&frames, profile);
    for frame in &frames {
        let summary = frame.response_correction().summary();
        assert_eq!(
            summary.schema_version,
            "eew.causal-response-correction-component-window.summary/8"
        );
        for channel in frame.response_correction().channels() {
            let corrected = channel.corrected().expect("delay-search corrected samples");
            let crate::ResponseCorrectionImplementation::BoundedFull { design } =
                &corrected.basis().design.implementation
            else {
                return Err("expected bounded full correction".into());
            };
            assert_eq!(design.target_delay_samples, 8);
            assert!(
                corrected
                    .basis()
                    .phase_semantics
                    .contains("declared_seven_to_fifty_sample_equalization_delay")
            );
        }
        if frame.canonical().is_some() {
            // 8 samples at 100 Hz less the declared 0.02 s stage correction.
            assert_eq!(
                frame.summary().instrument_residual_delay_nanos,
                Some(60_000_000)
            );
        }
    }

    let mut fixed_motion = crate::StationMotionObserver::new(1)?;
    let mut motion = crate::StationMotionObserver::for_delay_search_response(1)?;
    let mut magnitude = crate::WoodAndersonObserver::for_delay_search_response(1)?;
    let (mut pgv, mut pga, mut waveform_samples) = (0, 0, 0);
    for frame in &frames {
        let wrong = fixed_motion.observe(frame)?;
        if frame.canonical().is_some() {
            assert_eq!(
                wrong.pgv.unavailable,
                Some(crate::MotionUnavailable::UnsupportedBasis)
            );
        }
        let state = motion.observe(frame)?;
        pgv += usize::from(state.pgv.peaks.is_some());
        pga += usize::from(state.pga.peaks.is_some());
        waveform_samples += magnitude.observe(frame)?.samples.len();
    }
    assert!(pgv > 0 && pga > 0 && waveform_samples > 0);
    Ok(())
}

#[test]
fn station_motion_uses_actual_compensated_frames_without_picks_and_recovers_locally()
-> Result<(), Box<dyn Error>> {
    let metadata = complete_anchor_metadata("ODD01")?;
    let waveform = source_waveform(4_000);
    let records = records_for_plan(&metadata, "ODD01", &waveform, &[100; 40], "motion-a", 1)?;
    let frames =
        run_complete_anchor_watermark(&records, ResponseCorrectionProfile::CompensatedAnchorV5)?;
    let mut observer = crate::StationMotionObserver::new(1)?;
    let mut regularized = crate::StationMotionObserver::for_nyquist_regularized_response(1)?;
    let mut published = Vec::new();
    for frame in &frames {
        let wrong_profile = regularized.observe(frame)?;
        if frame.canonical().is_some() {
            assert_eq!(
                wrong_profile.pgv.unavailable,
                Some(crate::MotionUnavailable::UnsupportedBasis)
            );
            assert_eq!(
                wrong_profile.pga.unavailable,
                Some(crate::MotionUnavailable::UnsupportedBasis)
            );
        }
        published.push(observer.observe(frame)?);
    }
    assert!(
        published
            .iter()
            .any(|output| output.pga.peaks.is_some() && output.pgv.peaks.is_some())
    );
    let available = frames
        .iter()
        .filter(|frame| {
            frame
                .canonical()
                .is_some_and(|samples| samples.validity().valid_sample_count > 0)
        })
        .collect::<Vec<_>>();
    assert!(available.len() > 4);
    let mut one = crate::StationMotionObserver::new(1)?;
    let _first = one.observe(available[0])?;
    let mut expected = one.clone();
    assert!(matches!(
        one.observe(available[0]),
        Err(crate::StationMotionError::Backwards { .. })
    ));
    assert_eq!(one.observe(available[1])?, expected.observe(available[1])?);
    let gap = one.observe(available[3])?;
    let fresh = crate::StationMotionObserver::new(1)?.observe(available[3])?;
    assert_eq!(gap.reset, Some(crate::MotionReset::Gap));
    assert_eq!((gap.pga, gap.pgv), (fresh.pga, fresh.pgv));
    let mut packetized = crate::StationMotionObserver::new(1)?;
    let records = records_for_plan(&metadata, "ODD01", &waveform, &[1_000; 4], "motion-b", 1)?;
    let alternate =
        run_complete_anchor_watermark(&records, ResponseCorrectionProfile::CompensatedAnchorV5)?;
    let alternate = alternate
        .iter()
        .map(|frame| packetized.observe(frame))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(published, alternate);
    Ok(())
}

/// Runs only one channel's records through a declared vertical-only pipeline.
fn run_declared_vertical(
    records: &[Arc<NormalizedWaveformRecord>],
    channel: &str,
    profile: ResponseCorrectionProfile,
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    let selected = records
        .iter()
        .filter(|record| record.admitted_miniseed().source().channel() == channel)
        .cloned()
        .collect::<Vec<_>>();
    let first = selected
        .first()
        .ok_or("no records for the declared channel")?;
    let declared = crate::DeclaredVerticalChannel::new(
        first
            .admitted_miniseed()
            .source()
            .source()
            .canonical()
            .to_owned(),
    )?;
    let origin = selected
        .iter()
        .map(|record| record.admitted_miniseed().start_time_utc())
        .min()
        .ok_or("empty declared vertical stream")?;
    let clock = manual_clock()?;
    let mut pipeline = DetectorInputPipeline::with_declared_vertical_wait(
        complete_anchor_config(profile)?,
        &declared,
        crate::VerticalRelease::CompleteChannelOrDeadline,
        crate::ComponentAssembler::MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS,
    )?;
    let mut frames = drive_complete_anchor(&mut pipeline, &selected, &clock, origin)?;
    frames.extend(pipeline.finish(&clock)?);
    assert!(!pipeline.is_poisoned());
    Ok(frames)
}

fn vertical_valid_from(frame: &DetectorInputFrame) -> Option<usize> {
    frame
        .resampling()
        .summary()
        .channels
        .first()?
        .validity
        .as_ref()?
        .valid_from_output_sample_index
}

#[test]
fn declared_vertical_motion_matches_the_canonical_vertical_axis_without_horizontals()
-> Result<(), Box<dyn Error>> {
    for (station, profile) in [
        ("ODD01", ResponseCorrectionProfile::CompensatedAnchorV5),
        ("REG01", ResponseCorrectionProfile::NyquistRegularizedV6),
    ] {
        let metadata = if profile == ResponseCorrectionProfile::NyquistRegularizedV6 {
            three_component_response_metadata(
                station,
                crate::response_correction::nyquist_response_test_fixture(),
            )?
        } else {
            complete_anchor_metadata(station)?
        };
        let observers = || -> Result<_, crate::StationMotionError> {
            Ok(
                if profile == ResponseCorrectionProfile::NyquistRegularizedV6 {
                    (
                        crate::StationMotionObserver::for_nyquist_regularized_response(1)?,
                        crate::VerticalMotionObserver::for_nyquist_regularized_response(1)?,
                    )
                } else {
                    (
                        crate::StationMotionObserver::new(1)?,
                        crate::VerticalMotionObserver::new(1)?,
                    )
                },
            )
        };
        let waveform = source_waveform(4_000);
        let records = records_for_plan(&metadata, station, &waveform, &[100; 40], "vertical", 1)?;
        let mut reference = BTreeMap::new();
        let (mut three, _) = observers()?;
        for frame in &run_complete_anchor(&records, profile)? {
            let index = frame
                .component_window()
                .summary()
                .window_timing_basis
                .window_index;
            reference.insert(index, three.observe(frame)?);
        }
        let (mut blind, mut vertical) = observers()?;
        let (mut native, mut converted, mut compared) = (0, 0, 0);
        for frame in &run_declared_vertical(&records, "HHZ", profile)? {
            assert!(
                frame.canonical().is_none(),
                "one channel has no canonical axes"
            );
            assert_eq!(
                blind.observe(frame)?.pgv.unavailable,
                Some(crate::MotionUnavailable::CanonicalInputUnavailable)
            );
            let motion = vertical.observe(frame)?;
            assert_eq!(motion.component_basis, crate::ComponentBasis::VerticalOnly);
            assert_eq!(motion.declared_dip_degrees, Some(-90.0));
            let encoded = serde_json::to_string(&motion)?;
            assert!(encoded.contains("\"component_basis\":\"vertical_only\""));
            for absent in ["north", "east", "horizontal", "three_component", "peaks"] {
                assert!(!encoded.contains(absent), "{absent} in {encoded}");
            }
            native += usize::from(motion.pgv.vertical_peak.is_some());
            converted += usize::from(motion.pga.vertical_peak.is_some());
            let index = frame
                .component_window()
                .summary()
                .window_timing_basis
                .window_index;
            let expected = reference.get(&index).ok_or("missing triplet window")?;
            for (actual, expected) in [(&motion.pga, &expected.pga), (&motion.pgv, &expected.pgv)] {
                assert_eq!(actual.unit, expected.unit);
                if actual.conversion_history_samples != 1 {
                    assert_eq!(actual.method, expected.method);
                }
                match (actual.vertical_peak, expected.peaks.as_ref()) {
                    (Some(actual_peak), Some(expected_peaks)) => {
                        compared += 1;
                        assert_eq!(actual.valid_sample_count, expected.valid_sample_count);
                        assert_eq!(actual.valid_grid_start_utc, expected.valid_grid_start_utc);
                        let tolerance = 1e-9 * expected_peaks.z_up.abs().max(f64::MIN_POSITIVE);
                        assert!(
                            (actual_peak - expected_peaks.z_up).abs() <= tolerance,
                            "{station} window {index}: {actual_peak} != {}",
                            expected_peaks.z_up
                        );
                    }
                    (None, None) => {
                        assert_eq!(actual.unavailable.is_some(), expected.unavailable.is_some())
                    }
                    other => {
                        return Err(format!(
                            "{station} window {index} availability differs: {other:?}"
                        )
                        .into());
                    }
                }
            }
        }
        assert!(native > 0 && converted > 0);
        assert_eq!(compared, native + converted);
    }
    Ok(())
}

#[test]
fn declared_vertical_motion_requires_vertical_geometry_one_channel_and_its_profile()
-> Result<(), Box<dyn Error>> {
    let metadata = complete_anchor_metadata("ODD01")?;
    let waveform = source_waveform(2_000);
    let records = records_for_plan(&metadata, "ODD01", &waveform, &[100; 20], "vertical", 1)?;
    let profile = ResponseCorrectionProfile::CompensatedAnchorV5;
    assert!(crate::DeclaredVerticalChannel::new("not-a-source".to_owned()).is_err());

    // A declaration never establishes direction: the admitted north dip is horizontal.
    let mut observer = crate::VerticalMotionObserver::new(2)?;
    let north = run_declared_vertical(&records, "HHN", profile)?;
    assert!(!north.is_empty());
    for frame in &north {
        let motion = observer.observe(frame)?;
        assert_eq!(motion.declared_dip_degrees, Some(0.0));
        for window in [&motion.pga, &motion.pgv] {
            assert_eq!(
                window.unavailable,
                Some(crate::VerticalMotionUnavailable::OrientationNotVertical)
            );
            assert!(window.vertical_peak.is_none());
        }
    }
    for frame in &run_complete_anchor(&records, profile)? {
        let motion = observer.observe(frame)?;
        assert_eq!(
            motion.pgv.unavailable,
            Some(crate::VerticalMotionUnavailable::NotSingleChannel)
        );
        assert!(motion.canonical_source.is_none());
    }
    let vertical = run_declared_vertical(&records, "HHZ", profile)?;
    for frame in &vertical {
        let window = frame.component_window().summary();
        assert_eq!(
            window.component_basis,
            Some(crate::ComponentBasis::VerticalOnly)
        );
        assert_eq!(
            window.assembler_identity,
            "eew-core/bounded-declared-vertical-window/1"
        );
        assert_eq!(window.eligibility, crate::ComponentEligibility::Eligible);
        assert!(!window.coverage_is_incomplete());
    }
    // The undeclared single-channel release keeps its triplet requirement and
    // its summary bytes: no basis field, ineligible, and a station barrier.
    let source = vertical[0].component_window().summary().components[0]
        .normalization
        .canonical_source
        .clone();
    let mut pipeline = DetectorInputPipeline::with_release_policy(
        complete_anchor_config(profile)?,
        crate::ComponentReleasePolicy::CompleteChannelOrDeadline {
            canonical_source: source,
        },
    );
    let selected = records
        .iter()
        .filter(|record| record.admitted_miniseed().source().channel() == "HHZ")
        .cloned()
        .collect::<Vec<_>>();
    let origin = selected[0].admitted_miniseed().start_time_utc();
    let clock = manual_clock()?;
    let mut undeclared = drive_complete_anchor(&mut pipeline, &selected, &clock, origin)?;
    undeclared.extend(pipeline.finish(&clock)?);
    assert!(!undeclared.is_empty());
    for frame in &undeclared {
        let window = frame.component_window().summary();
        assert_eq!(window.component_basis, None);
        assert!(!serde_json::to_string(window)?.contains("component_basis"));
        assert_eq!(window.eligibility, crate::ComponentEligibility::Ineligible);
        assert!(window.coverage_is_incomplete());
    }
    let mut regularized = crate::VerticalMotionObserver::for_nyquist_regularized_response(1)?;
    let mut refused = 0;
    for frame in &vertical {
        let motion = regularized.observe(frame)?;
        if frame.resampling().channels()[0].resampled().is_some() {
            refused += 1;
            assert_eq!(
                motion.pga.unavailable,
                Some(crate::VerticalMotionUnavailable::UnsupportedBasis)
            );
        }
    }
    assert!(refused > 0);
    Ok(())
}

#[test]
fn declared_vertical_motion_recovers_locally_and_is_packetization_invariant()
-> Result<(), Box<dyn Error>> {
    let metadata = complete_anchor_metadata("ODD01")?;
    let waveform = source_waveform(4_000);
    let profile = ResponseCorrectionProfile::CompensatedAnchorV5;
    let records = records_for_plan(&metadata, "ODD01", &waveform, &[100; 40], "vertical-a", 1)?;
    let frames = run_declared_vertical(&records, "HHZ", profile)?;
    let available = frames
        .iter()
        .filter(|frame| vertical_valid_from(frame).is_some())
        .collect::<Vec<_>>();
    assert!(available.len() > 4);
    let mut one = crate::VerticalMotionObserver::new(1)?;
    let _first = one.observe(available[0])?;
    let mut expected = one.clone();
    assert!(matches!(
        one.observe(available[0]),
        Err(crate::StationMotionError::Backwards { .. })
    ));
    assert_eq!(one.observe(available[1])?, expected.observe(available[1])?);
    let gap = one.observe(available[3])?;
    let fresh = crate::VerticalMotionObserver::new(1)?.observe(available[3])?;
    assert_eq!(gap.reset, Some(crate::MotionReset::Gap));
    assert_eq!((gap.pga, gap.pgv), (fresh.pga, fresh.pgv));

    let mut published = crate::VerticalMotionObserver::new(1)?;
    let published = frames
        .iter()
        .map(|frame| published.observe(frame))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(
        published
            .iter()
            .any(|motion| motion.pga.vertical_peak.is_some())
    );
    let records = records_for_plan(&metadata, "ODD01", &waveform, &[1_000; 4], "vertical-b", 1)?;
    let mut packetized = crate::VerticalMotionObserver::new(1)?;
    let alternate = run_declared_vertical(&records, "HHZ", profile)?
        .iter()
        .map(|frame| packetized.observe(frame))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(published, alternate);
    Ok(())
}

fn run_complete_anchor(
    records: &[Arc<NormalizedWaveformRecord>],
    profile: ResponseCorrectionProfile,
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    let clock = manual_clock()?;
    let origin = records
        .iter()
        .map(|r| r.admitted_miniseed().start_time_utc())
        .min()
        .ok_or("empty complete-anchor stream")?;
    let mut pipeline = DetectorInputPipeline::new(complete_anchor_config(profile)?);
    let mut frames = drive_complete_anchor(&mut pipeline, records, &clock, origin)?;
    frames.extend(pipeline.finish(&clock)?);
    assert!(!pipeline.is_poisoned());
    Ok(frames)
}

fn drive_complete_anchor(
    pipeline: &mut DetectorInputPipeline,
    records: &[Arc<NormalizedWaveformRecord>],
    clock: &ManualClock,
    origin: UtcTimestamp,
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    let mut frames = Vec::new();
    for record in records {
        // Synthetic record-end availability makes the longer fixture causal
        // without inflating pending bounds or expiring incomplete split windows.
        let available = u64::try_from(
            record
                .admitted_miniseed()
                .expected_next_sample_time_utc()
                .unix_nanos()
                .checked_sub(origin.unix_nanos())
                .ok_or("availability overflow")?,
        )?;
        let now = clock.now()?.monotonic.nanos();
        if available > now {
            clock.advance(DurationNanos::from_nanos(available - now))?;
        }
        frames.extend(pipeline.ingest(record, clock)?.into_frames());
        clock.advance(DurationNanos::from_nanos(1))?;
    }
    Ok(frames)
}

fn assert_complete_anchor_has_valid_output(
    frames: &[DetectorInputFrame],
    profile: ResponseCorrectionProfile,
) {
    assert!(!profile.is_legacy(), "complete-anchor fixture profile");
    assert!(!frames.is_empty());
    let mut valid = 0;
    for frame in frames {
        for channel in frame.response_correction().channels() {
            let samples = channel
                .corrected()
                .expect("complete-anchor corrected samples");
            assert_eq!(
                samples.basis().method_identity,
                match profile {
                    ResponseCorrectionProfile::CompleteAnchorV4 =>
                        crate::CAUSAL_RESPONSE_CORRECTION_COMPLETE_ANCHOR_IDENTITY,
                    ResponseCorrectionProfile::CompensatedAnchorV5 =>
                        crate::CAUSAL_RESPONSE_CORRECTION_COMPENSATED_IDENTITY,
                    ResponseCorrectionProfile::NyquistRegularizedV6 =>
                        crate::CAUSAL_RESPONSE_CORRECTION_NYQUIST_REGULARIZED_IDENTITY,
                    ResponseCorrectionProfile::CompensatedDelaySearchV7 =>
                        crate::CAUSAL_RESPONSE_CORRECTION_DELAY_SEARCH_IDENTITY,
                    ResponseCorrectionProfile::LegacyV3 =>
                        crate::CAUSAL_RESPONSE_CORRECTION_IDENTITY,
                    ResponseCorrectionProfile::RpvPhaseSlopeDevelopment =>
                        unreachable!("the authored fixture is outside the registered RPV response"),
                    ResponseCorrectionProfile::PdrFixedDevelopment =>
                        unreachable!("the authored fixture is outside the registered PDR response"),
                }
            );
            let design = match &samples.basis().design.implementation {
                crate::ResponseCorrectionImplementation::BoundedFull { design } => Some(design),
                _ => None,
            }
            .expect("complete-anchor fixture must use bounded full correction");
            assert_eq!(
                design.identity,
                match profile {
                    ResponseCorrectionProfile::CompleteAnchorV4 =>
                        "eew-core/bounded-rational-fir-full-response-correction/2",
                    ResponseCorrectionProfile::CompensatedAnchorV5 =>
                        "eew-core/bounded-rational-fir-full-response-correction/3",
                    ResponseCorrectionProfile::NyquistRegularizedV6 =>
                        "eew-core/bounded-rational-fir-full-response-correction/4",
                    ResponseCorrectionProfile::CompensatedDelaySearchV7 =>
                        "eew-core/bounded-rational-fir-full-response-correction/5",
                    ResponseCorrectionProfile::LegacyV3 =>
                        "eew-core/bounded-rational-fir-full-response-correction/1",
                    ResponseCorrectionProfile::RpvPhaseSlopeDevelopment =>
                        unreachable!("the authored fixture is outside the registered RPV response"),
                    ResponseCorrectionProfile::PdrFixedDevelopment =>
                        unreachable!("the authored fixture is outside the registered PDR response"),
                }
            );
            assert_eq!(
                channel
                    .summary()
                    .validity
                    .as_ref()
                    .expect("correction validity")
                    .required_warmup_samples,
                3_000
            );
        }
        if let Some(samples) = frame.canonical() {
            valid += samples.validity().valid_sample_count;
            assert!(
                samples
                    .values()
                    .iter()
                    .all(|v| v.z_up.is_finite() && v.north.is_finite() && v.east.is_finite())
            );
        }
    }
    assert!(
        valid > 0,
        "complete-anchor comparison never reached valid post-warmup output"
    );
}

fn run_complete_anchor_watermark(
    records: &[Arc<NormalizedWaveformRecord>],
    profile: ResponseCorrectionProfile,
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    run_complete_anchor_watermark_with_snapshots(records, profile, BTreeMap::new())
}

fn run_complete_anchor_watermark_with_snapshots(
    records: &[Arc<NormalizedWaveformRecord>],
    profile: ResponseCorrectionProfile,
    mut snapshots: BTreeMap<String, AdmittedStationXmlSnapshot>,
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let writer = CaptureWriter::new(Arc::new(FilesystemCaptureStorage::new(
        directory.path().to_path_buf(),
    )?));
    let mut declared = BTreeMap::new();
    let mut archived = Vec::new();
    for record in records {
        let source = record.admitted_miniseed().source();
        let station = source.station();
        if !snapshots.contains_key(station) {
            snapshots.insert(station.to_owned(), complete_anchor_metadata(station)?);
        }
        let metadata = snapshots.get(station).expect("fixture snapshot");
        assert_eq!(
            metadata.raw_sha256(),
            record.metadata().snapshot().raw_sha256()
        );
        let identity = ExpectedStreamIdentity::new(
            source.network(),
            station,
            source.location(),
            source.channel(),
        )?;
        let role = match source.channel() {
            "HHZ" => ComponentRole::Vertical,
            "HHN" => ComponentRole::NorthHorizontal,
            "HHE" => ComponentRole::EastHorizontal,
            _ => return Err("unsupported fixture channel".into()),
        };
        declared.entry(identity.clone()).or_insert(ExpectedStream {
            identity,
            role,
            metadata_snapshot_sha256: metadata.raw_sha256(),
            metadata_epoch_id: record.metadata().epoch().epoch_sha256().to_hex(),
            sample_rate_hz: 100,
            phase_nanos: 0,
            timing_basis: TimingPrecisionBasis::MiniSeed3Nanosecond,
        });
        let ordinal = record.raw_transport().identity().sequence().get();
        // Capture the unchanged authored bytes through the existing archive
        // adapter; no natural evidence or observed arrival is claimed here.
        archived.push(normalize_archive_record(
            &writer,
            &ArchiveOrigin {
                provider: "complete-anchor-product-fixture".to_owned(),
                endpoint: "complete-anchor-product-fixture".to_owned(),
                object_key: format!("{station}-{}-{ordinal}.ms", source.channel()),
                receipt_sha256: "a".repeat(64),
            },
            record.admitted_miniseed().raw_record(),
            ordinal,
            MiniSeedLimits::default(),
            &[metadata],
        )?);
    }
    let limits = CausalArchiveReplayLimits::default();
    let result = run_coverage_watermark_replay(
        plan_causal_archive_replay(archived, limits)?,
        ExpectedStreamRegistry::new(declared.into_values().collect())?,
        complete_anchor_config(profile)?,
        limits,
    )?;
    assert_eq!(result.summary().unregistered_records, 0);
    Ok(result.into_frames())
}

fn assert_complete_anchor_products_match(
    left: &[&DetectorInputFrame],
    right: &[&DetectorInputFrame],
) {
    assert_eq!(left.len(), right.len());
    for (left, right) in left.iter().zip(right) {
        assert_eq!(
            left.response_correction().channels().len(),
            right.response_correction().channels().len()
        );
        for (a, b) in left
            .response_correction()
            .channels()
            .iter()
            .zip(right.response_correction().channels())
        {
            assert_eq!(a.summary().canonical_source, b.summary().canonical_source);
            assert_eq!(a.summary().validity, b.summary().validity);
            assert_eq!(a.summary().availability, b.summary().availability);
            assert_eq!(
                a.corrected().map(|s| (
                    s.unit(),
                    s.values().iter().map(|v| v.to_bits()).collect::<Vec<_>>()
                )),
                b.corrected().map(|s| (
                    s.unit(),
                    s.values().iter().map(|v| v.to_bits()).collect::<Vec<_>>()
                ))
            );
        }
        for (a, b) in left
            .resampling()
            .channels()
            .iter()
            .zip(right.resampling().channels())
        {
            assert_eq!(a.summary().canonical_source, b.summary().canonical_source);
            assert_eq!(a.summary().validity, b.summary().validity);
            assert_eq!(a.summary().availability, b.summary().availability);
            assert_eq!(
                a.resampled().map(|s| (
                    s.output_start_utc(),
                    s.output_end_exclusive_utc(),
                    s.unit(),
                    s.values().iter().map(|v| v.to_bits()).collect::<Vec<_>>()
                )),
                b.resampled().map(|s| (
                    s.output_start_utc(),
                    s.output_end_exclusive_utc(),
                    s.unit(),
                    s.values().iter().map(|v| v.to_bits()).collect::<Vec<_>>()
                ))
            );
        }
        assert_eq!(
            left.orientation().summary().availability,
            right.orientation().summary().availability
        );
        if left.canonical().is_none() && right.canonical().is_none() {
            continue;
        }
        let a = left.canonical().expect("left canonical");
        let b = right.canonical().expect("right canonical");
        assert_eq!(
            (a.output_start_utc(), a.output_end_exclusive_utc(), a.unit()),
            (b.output_start_utc(), b.output_end_exclusive_utc(), b.unit())
        );
        assert_eq!(a.validity(), b.validity());
        for (a, b) in a.values().iter().zip(b.values()) {
            assert_eq!(
                [a.z_up.to_bits(), a.north.to_bits(), a.east.to_bits()],
                [b.z_up.to_bits(), b.north.to_bits(), b.east.to_bits()]
            );
        }
        assert_eq!(a.values().len(), b.values().len());
    }
}

fn check_complete_anchor_packetization(
    profile: ResponseCorrectionProfile,
) -> Result<(), Box<dyn Error>> {
    let metadata = complete_anchor_metadata("ODD01")?;
    let waveform = source_waveform(4_000);
    let plans = [
        vec![4_000],
        vec![1_000; 4],
        vec![100; 40],
        [40, 60, 300, 600].repeat(4),
    ];
    let mut baseline: Option<Vec<DetectorInputFrame>> = None;
    for plan in plans {
        let records = records_for_plan(&metadata, "ODD01", &waveform, &plan, "session-a", 1)?;
        let frames = run_complete_anchor_watermark(&records, profile)?;
        assert_complete_anchor_has_valid_output(&frames, profile);
        if let Some(expected) = &baseline {
            assert_complete_anchor_products_match(
                &station_frames(expected, "ODD01"),
                &station_frames(&frames, "ODD01"),
            );
        } else {
            let legacy = run_product(&records)?;
            assert!(
                legacy.iter().all(|frame| frame.canonical().is_none()),
                "legacy unexpectedly accepted an out-of-band odd-root anchor"
            );
            baseline = Some(frames);
        }
    }
    Ok(())
}

fn check_complete_anchor_station_order(
    profile: ResponseCorrectionProfile,
) -> Result<(), Box<dyn Error>> {
    let a = complete_anchor_metadata("ODD01")?;
    let b = complete_anchor_metadata("ODD02")?;
    let waveform = source_waveform(4_000);
    let opposite = waveform.iter().map(|v| -*v).collect::<Vec<_>>();
    let plan = vec![100; 40];
    let one = records_for_plan(&a, "ODD01", &waveform, &plan, "session-a", 1)?;
    let two = records_for_plan(&b, "ODD02", &opposite, &plan, "session-b", 1_000)?;
    let alone_one = run_complete_anchor(&one, profile)?;
    let alone_two = run_complete_anchor(&two, profile)?;
    assert_complete_anchor_has_valid_output(&alone_one, profile);
    assert_complete_anchor_has_valid_output(&alone_two, profile);
    assert!(
        canonical_run(&alone_one, "ODD01")?
            .values
            .iter()
            .zip(&canonical_run(&alone_two, "ODD02")?.values)
            .any(|(a, b)| a.z_up.to_bits() != b.z_up.to_bits())
    );
    for reverse in [false, true] {
        let mut mixed = Vec::new();
        for (a, b) in one.iter().zip(&two) {
            mixed.extend(if reverse {
                [b.clone(), a.clone()]
            } else {
                [a.clone(), b.clone()]
            });
        }
        let frames = run_complete_anchor(&mixed, profile)?;
        assert_complete_anchor_products_match(
            &station_frames(&alone_one, "ODD01"),
            &station_frames(&frames, "ODD01"),
        );
        assert_complete_anchor_products_match(
            &station_frames(&alone_two, "ODD02"),
            &station_frames(&frames, "ODD02"),
        );
    }
    Ok(())
}

fn check_complete_anchor_prefix(profile: ResponseCorrectionProfile) -> Result<(), Box<dyn Error>> {
    let metadata = complete_anchor_metadata("ODD01")?;
    let waveform = source_waveform(8_000);
    let records = records_for_plan(
        &metadata,
        "ODD01",
        &waveform,
        &vec![100; 80],
        "session-a",
        1,
    )?;
    let prefix = run_complete_anchor(&records[..40 * CHANNELS.len()], profile)?;
    let whole = run_complete_anchor(&records, profile)?;
    assert_complete_anchor_has_valid_output(&prefix, profile);
    assert!(whole.len() > prefix.len());
    assert_complete_anchor_products_match(
        &station_frames(&prefix, "ODD01"),
        &station_frames(&whole[..prefix.len()], "ODD01"),
    );
    Ok(())
}

fn check_complete_anchor_gap(profile: ResponseCorrectionProfile) -> Result<(), Box<dyn Error>> {
    let metadata = complete_anchor_metadata("ODD01")?;
    let waveform = source_waveform(9_000);
    let mut records =
        records_at_spans(&metadata, "ODD01", &waveform, &[(0, 4_000)], "session-a", 1)?;
    let tail = records_at_spans(
        &metadata,
        "ODD01",
        &waveform,
        &[(5_000, 4_000)],
        "session-a",
        1_000,
    )?;
    records.extend(tail.iter().cloned());
    let gap = run_complete_anchor(&records, profile)?;
    let fresh = run_complete_anchor(&tail, profile)?;
    let fresh_frames = station_frames(&fresh, "ODD01");
    let start = fresh_frames[0]
        .component_window()
        .summary()
        .window_timing_basis
        .window_start_utc;
    let gap_tail = station_frames(&gap, "ODD01")
        .into_iter()
        .filter(|f| {
            f.component_window()
                .summary()
                .window_timing_basis
                .window_start_utc
                >= start
        })
        .collect::<Vec<_>>();
    assert!(all_channels_have_gap_reset(gap_tail[0]));
    assert_complete_anchor_has_valid_output(&fresh, profile);
    assert_complete_anchor_products_match(&gap_tail, &fresh_frames);
    let control = run_complete_anchor(
        &records_for_plan(
            &metadata,
            "ODD01",
            &waveform,
            &vec![100; 90],
            "session-a",
            2_000,
        )?,
        profile,
    )?;
    let control_tail = station_frames(&control, "ODD01")
        .into_iter()
        .filter(|f| {
            f.component_window()
                .summary()
                .window_timing_basis
                .window_start_utc
                >= start
        })
        .collect::<Vec<_>>();
    assert!(
        gap_tail.iter().zip(control_tail).any(|(a, b)| a
            .canonical()
            .expect("reset canonical")
            .values()
            .iter()
            .zip(b.canonical().expect("continuous canonical").values())
            .any(|(a, b)| a.z_up.to_bits() != b.z_up.to_bits())),
        "gap/fresh equality was vacuous: continuous history had no effect"
    );
    Ok(())
}

fn check_complete_anchor_cold_restart(
    profile: ResponseCorrectionProfile,
) -> Result<(), Box<dyn Error>> {
    let metadata = complete_anchor_metadata("ODD01")?;
    let waveform = source_waveform(8_000);
    let records = records_for_plan(
        &metadata,
        "ODD01",
        &waveform,
        &vec![100; 80],
        "session-a",
        1,
    )?;
    let split = 40 * CHANNELS.len();
    let before = run_complete_anchor(&records[..split], profile)?;
    assert_complete_anchor_has_valid_output(&before, profile);
    let clock = manual_clock()?;
    let origin = records[0].admitted_miniseed().start_time_utc();
    let mut first = DetectorInputPipeline::new(complete_anchor_config(profile)?);
    let mut restarted_frames =
        drive_complete_anchor(&mut first, &records[..split], &clock, origin)?;
    restarted_frames.extend(first.finish(&clock)?);
    assert!(!first.is_poisoned());
    drop(first);
    let mut second = DetectorInputPipeline::new(complete_anchor_config(profile)?);
    restarted_frames.extend(drive_complete_anchor(
        &mut second,
        &records[split..],
        &clock,
        origin,
    )?);
    restarted_frames.extend(second.finish(&clock)?);
    assert!(!second.is_poisoned());
    let restarted = &restarted_frames[before.len()..];
    let fresh = run_complete_anchor(&records[split..], profile)?;
    assert_complete_anchor_has_valid_output(restarted, profile);
    assert_complete_anchor_products_match(
        &station_frames(restarted, "ODD01"),
        &station_frames(&fresh, "ODD01"),
    );
    assert!(
        restarted[0]
            .canonical()
            .expect("startup canonical")
            .validity()
            .valid_from_output_sample_index
            .is_none()
    );
    let whole = run_complete_anchor(&records, profile)?;
    let whole_tail = station_frames(&whole[before.len()..], "ODD01");
    assert!(
        station_frames(restarted, "ODD01")
            .iter()
            .zip(whole_tail)
            .any(|(a, b)| a
                .canonical()
                .expect("restart canonical")
                .values()
                .iter()
                .zip(b.canonical().expect("continuous canonical").values())
                .any(|(a, b)| a.z_up.to_bits() != b.z_up.to_bits())),
        "restart/fresh equality was vacuous: continuous history had no effect"
    );
    Ok(())
}

fn check_complete_anchor_duplicate(
    profile: ResponseCorrectionProfile,
) -> Result<(), Box<dyn Error>> {
    let metadata = complete_anchor_metadata("ODD01")?;
    let records = records_for_plan(
        &metadata,
        "ODD01",
        &source_waveform(4_000),
        &vec![100; 40],
        "session-a",
        1,
    )?;
    let clean = run_complete_anchor(&records, profile)?;
    assert_complete_anchor_has_valid_output(&clean, profile);
    let clock = manual_clock()?;
    let origin = records[0].admitted_miniseed().start_time_utc();
    let mut pipeline = DetectorInputPipeline::new(complete_anchor_config(profile)?);
    let split = 35 * CHANNELS.len() + 1;
    let mut frames = drive_complete_anchor(&mut pipeline, &records[..split], &clock, origin)?;
    let result = pipeline.ingest(&records[split - 1], &clock)?;
    assert_eq!(
        result.observation().disposition,
        ComponentInputDisposition::Duplicate
    );
    frames.extend(result.into_frames());
    frames.extend(drive_complete_anchor(
        &mut pipeline,
        &records[split..],
        &clock,
        origin,
    )?);
    frames.extend(pipeline.finish(&clock)?);
    assert!(!pipeline.is_poisoned());
    assert_eq!(pipeline.statistics().hard_failures, 0);
    assert_complete_anchor_products_match(
        &clean.iter().collect::<Vec<_>>(),
        &frames.iter().collect::<Vec<_>>(),
    );
    Ok(())
}

fn check_complete_anchor_late_record(
    profile: ResponseCorrectionProfile,
) -> Result<(), Box<dyn Error>> {
    let metadata = complete_anchor_metadata("ODD01")?;
    let all = records_for_plan(
        &metadata,
        "ODD01",
        &source_waveform(4_000),
        &vec![100; 40],
        "session-a",
        1,
    )?;
    // Keep one complete, unseen interval outstanding until its gap has closed.
    let missing = 3 * CHANNELS.len();
    let present = all[..missing]
        .iter()
        .chain(&all[missing + CHANNELS.len()..])
        .cloned()
        .collect::<Vec<_>>();
    let clean = run_complete_anchor(&present, profile)?;
    // An entirely absent interval creates no pending window in the deadline
    // owner. Its next observed interval must expose a reset, never bridge it.
    assert!(clean.iter().any(
        |f| f.response_correction().channels().iter().any(|c| matches!(
            c.summary().continuity,
            ResponseCorrectionContinuity::Reset { .. }
        ))
    ));
    assert_complete_anchor_has_valid_output(
        &clean
            .iter()
            .filter(|f| f.canonical().is_some())
            .cloned()
            .collect::<Vec<_>>(),
        profile,
    );
    let clock = manual_clock()?;
    let origin = all[0].admitted_miniseed().start_time_utc();
    let mut pipeline = DetectorInputPipeline::new(complete_anchor_config(profile)?);
    let split = 35 * CHANNELS.len();
    let mut frames = drive_complete_anchor(&mut pipeline, &present[..split], &clock, origin)?;
    for record in &all[missing..missing + CHANNELS.len()] {
        let result = pipeline.ingest(record, &clock)?;
        assert!(matches!(
            result.observation().disposition,
            ComponentInputDisposition::Late { .. }
        ));
        frames.extend(result.into_frames());
    }
    frames.extend(drive_complete_anchor(
        &mut pipeline,
        &present[split..],
        &clock,
        origin,
    )?);
    frames.extend(pipeline.finish(&clock)?);
    assert!(!pipeline.is_poisoned());
    assert_eq!(pipeline.statistics().hard_failures, 0);
    assert_complete_anchor_products_match(
        &clean.iter().collect::<Vec<_>>(),
        &frames.iter().collect::<Vec<_>>(),
    );
    Ok(())
}

#[test]
fn complete_anchor_v4_product_assembly_capacity_failure_and_recovery() -> Result<(), Box<dyn Error>>
{
    complete_anchor_capacity_recovery("assembly", ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v4_product_health_capacity_failure_and_recovery() -> Result<(), Box<dyn Error>> {
    complete_anchor_capacity_recovery("health", ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v4_product_correction_capacity_failure_and_recovery()
-> Result<(), Box<dyn Error>> {
    complete_anchor_capacity_recovery("correction", ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v4_product_resampling_capacity_failure_and_recovery()
-> Result<(), Box<dyn Error>> {
    complete_anchor_capacity_recovery("resampling", ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v4_product_coherence_capacity_failure_and_recovery() -> Result<(), Box<dyn Error>>
{
    complete_anchor_capacity_recovery("coherence", ResponseCorrectionProfile::CompleteAnchorV4)
}

fn complete_anchor_capacity_recovery(
    stage: &str,
    profile: ResponseCorrectionProfile,
) -> Result<(), Box<dyn Error>> {
    let metadata_a = complete_anchor_metadata("ODD01")?;
    let metadata_b = complete_anchor_metadata("ODD02")?;
    let waveform = source_waveform(8_000);
    let one = records_for_plan(
        &metadata_a,
        "ODD01",
        &waveform[..4_000],
        &vec![100; 40],
        "session-a",
        1,
    )?;
    let spans = (40..80)
        .map(|second| (second * 100, 100))
        .collect::<Vec<_>>();
    let two = records_at_spans(&metadata_b, "ODD02", &waveform, &spans, "session-b", 10_000)?;
    let fresh = run_complete_anchor(&two, profile)?;
    assert_complete_anchor_has_valid_output(&fresh, profile);
    let base = complete_anchor_config(profile)?;
    let h = base.waveform_health();
    let constrained_health = WaveformHealthConfig::new(
        4,
        h.clipping_min_duration_nanos(),
        h.stuck_min_duration_nanos(),
        h.spike_window_duration_nanos(),
        h.spike_max_duration_nanos(),
        h.spike_mad_multiplier(),
        h.noise_baseline_min_records(),
        h.noise_baseline_max_records(),
        h.noise_warmup_duration_nanos(),
        h.noise_elevated_ratio(),
        h.noise_quiet_ratio(),
        h.noise_adaptation_limit_ratio(),
    )?;
    {
        // Constrain one test resource, preserving the production passband,
        // anchor profile, warmup, deadlines and all other stage bounds.
        let config = DetectorInputPipelineConfig::new(
            if stage == "assembly" {
                ComponentAssemblyConfig::new(250_000_000, 64, 256, 64, 1, 128, 512)?
            } else {
                base.component_assembly()
            },
            if stage == "health" {
                constrained_health
            } else {
                h
            },
            if stage == "correction" {
                crate::CausalPassbandConfig::new(0.5, 20.0, 100_000_000, 4, 4_096)?
            } else {
                base.response_correction()
            },
            if stage == "resampling" {
                CausalResamplingConfig::new(50, 64, 4, 4_096, 4_096)?
            } else {
                base.resampling()
            },
            base.orientation(),
            if stage == "coherence" {
                ComponentCoherenceConfig::new(2, 32, 1, 4_096)?
            } else {
                base.component_coherence()
            },
        )
        .with_response_correction_profile(profile);
        let clock = manual_clock()?;
        let origin = one[0].admitted_miniseed().start_time_utc();
        let mut pipeline = DetectorInputPipeline::new(config);
        let prior = drive_complete_anchor(&mut pipeline, &one, &clock, origin)?;
        assert_complete_anchor_has_valid_output(&prior, profile);
        let error = drive_complete_anchor(&mut pipeline, &two, &clock, origin)
            .expect_err("constrained stage must reject the second station");
        let error = error
            .downcast_ref::<DetectorInputPipelineError>()
            .ok_or("failure was not a pipeline error")?;
        let matched = matches!(
            (stage, error),
            (
                "assembly",
                DetectorInputPipelineError::ComponentAssembly(
                    crate::ComponentAssemblyError::TrackedGroupCapacityExceeded { capacity: 1 },
                ),
            ) | (
                "health",
                DetectorInputPipelineError::WaveformHealth(
                    crate::WaveformHealthError::TrackedStreamCapacityExceeded { capacity: 4 },
                ),
            ) | (
                "correction",
                DetectorInputPipelineError::ResponseCorrection(
                    crate::CausalResponseCorrectionError::TrackedStreamCapacityExceeded {
                        capacity: 4,
                    },
                ),
            ) | (
                "resampling",
                DetectorInputPipelineError::Resampling(
                    crate::CausalResamplingError::TrackedStreamCapacityExceeded { capacity: 4 },
                ),
            ) | (
                "coherence",
                DetectorInputPipelineError::ComponentCoherence(
                    crate::ComponentCoherenceError::TrackedGroupCapacityExceeded { capacity: 1 },
                ),
            )
        );
        assert!(matched, "{stage}: unexpected failure {error:?}");
        let statistics = pipeline.statistics();
        assert!(statistics.poisoned);
        assert_eq!(statistics.hard_failures, 1);
        // The failing stage rolls back its own partial insertion; the composed
        // owner fails closed rather than exposing advanced upstream history.
        match stage {
            "health" => assert_eq!(statistics.waveform_health.tracked_streams, 3),
            "correction" => assert_eq!(statistics.response_correction.tracked_streams, 3),
            "resampling" => assert_eq!(statistics.resampling.tracked_streams, 3),
            "coherence" => assert_eq!(statistics.component_coherence.tracked_groups, 1),
            _ => {}
        }
        let frozen = serde_json::to_value(statistics)?;
        assert!(matches!(
            pipeline.ingest(&two[0], &clock),
            Err(DetectorInputPipelineError::Poisoned)
        ));
        assert!(matches!(
            pipeline.advance(&clock),
            Err(DetectorInputPipelineError::Poisoned)
        ));
        assert!(matches!(
            pipeline.finish(&clock),
            Err(DetectorInputPipelineError::Poisoned)
        ));
        assert_eq!(serde_json::to_value(pipeline.statistics())?, frozen);
        drop(pipeline);
        // Restore the original declared bounded fixture configuration and replay
        // the retained records in a newly constructed owner, as required.
        let replay = run_complete_anchor(&two, profile)?;
        assert_complete_anchor_has_valid_output(&replay, profile);
        assert_complete_anchor_products_match(
            &fresh.iter().collect::<Vec<_>>(),
            &replay.iter().collect::<Vec<_>>(),
        );
    }
    Ok(())
}

/// StationXML where each channel's azimuth and dip are supplied explicitly.
///
/// The shared fixtures derive geometry from the channel code, which makes it
/// impossible to tell whether the orientation solve reads metadata or trusts the
/// name. This builder decouples the two.
fn snapshot_with_geometry(
    station: &str,
    channels: &[(&str, f64, f64)],
) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    let body = channels
        .iter()
        .map(|(channel, azimuth, dip)| {
            format!(
                r#"<Channel code="{channel}" locationCode="00" startDate="2026-08-14T01:02:03Z">
  <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip>
  <SampleRate>100</SampleRate>
  <Response>
    <InstrumentSensitivity><Value>2000</Value><Frequency>10</Frequency>
      <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
    </InstrumentSensitivity>
    <Stage number="1"><PolesZeros>
      <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits>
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
</Channel>"#
            )
        })
        .collect::<Vec<_>>()
        .join("");
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>chain-permutation</Source>
  <Created>2026-08-14T00:00:00Z</Created>
  <Network code="XF" startDate="2026-01-01T00:00:00Z">
    <Station code="{station}" startDate="2026-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>ChainPermutation</Name></Site>{body}
    </Station>
  </Network>
</FDSNStationXML>"#
    );
    crate::chain_reset_tests::admit_test_document(&document, "permutation-session")
}

/// Records where each channel carries its own distinct sample series.
fn records_per_component(
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    components: &[(&str, &[i32])],
    spans: &[(usize, usize)],
    session: &str,
    first_sequence: u64,
) -> Result<Vec<Arc<NormalizedWaveformRecord>>, Box<dyn Error>> {
    let mut records = Vec::new();
    let mut sequence = first_sequence;
    for (first_sample_index, length) in spans {
        let end = *first_sample_index + *length;
        for (channel, series) in components {
            records.push(normalized_record(
                metadata,
                station,
                channel,
                *first_sample_index,
                &series[*first_sample_index..end],
                sequence,
                session,
            )?);
            sequence = sequence.checked_add(1).ok_or("sequence overflow")?;
        }
    }
    Ok(records)
}

#[test]
fn canonical_orientation_follows_metadata_geometry_not_the_channel_code()
-> Result<(), Box<dyn Error>> {
    let spans: [(usize, usize); 2] = [(0, 100), (100, 100)];

    // Three genuinely distinct component series. Identical series would make the
    // permutation below undetectable regardless of how orientation is solved.
    let base = source_waveform(600);
    let vertical: Vec<i32> = base[0..200].to_vec();
    let north: Vec<i32> = base[200..400].iter().map(|value| value / 2).collect();
    let east: Vec<i32> = base[400..600].iter().map(|value| -value / 3).collect();
    assert_ne!(vertical, north, "premise: component series must differ");
    assert_ne!(north, east, "premise: component series must differ");

    // Conventional layout: the Z code carries the vertical and is dipped -90.
    let conventional = snapshot_with_geometry(
        "CHN01",
        &[("HHZ", 0.0, -90.0), ("HHN", 0.0, 0.0), ("HHE", 90.0, 0.0)],
    )?;
    let conventional_records = records_per_component(
        &conventional,
        "CHN01",
        &[("HHZ", &vertical), ("HHN", &north), ("HHE", &east)],
        &spans,
        "session-a",
        1,
    )?;

    // Permuted layout: the Z and N codes swap both their geometry and the series
    // they carry, so the physical ground motion is unchanged. Only the labelling
    // moved. A solve that assumed "the code ending in Z is vertical" would now
    // rotate the wrong axis.
    let permuted = snapshot_with_geometry(
        "CHN01",
        &[("HHZ", 0.0, 0.0), ("HHN", 0.0, -90.0), ("HHE", 90.0, 0.0)],
    )?;
    let permuted_records = records_per_component(
        &permuted,
        "CHN01",
        &[("HHZ", &north), ("HHN", &vertical), ("HHE", &east)],
        &spans,
        "session-b",
        500,
    )?;

    let conventional_run = canonical_run(&run_product(&conventional_records)?, "CHN01")?;
    let permuted_run = canonical_run(&run_product(&permuted_records)?, "CHN01")?;

    assert_vectors_match(
        &conventional_run.values,
        &permuted_run.values,
        "canonical orientation under a metadata-consistent component permutation",
    );
    Ok(())
}

#[test]
fn complete_anchor_v4_product_packetization_preserves_values_times_and_validity()
-> Result<(), Box<dyn Error>> {
    check_complete_anchor_packetization(ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v5_product_packetization_preserves_values_times_and_validity()
-> Result<(), Box<dyn Error>> {
    check_complete_anchor_packetization(ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v4_product_station_order_and_interleaving_are_invariant()
-> Result<(), Box<dyn Error>> {
    check_complete_anchor_station_order(ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v5_product_station_order_and_interleaving_are_invariant()
-> Result<(), Box<dyn Error>> {
    check_complete_anchor_station_order(ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v4_product_prefix_is_unchanged_by_later_input() -> Result<(), Box<dyn Error>> {
    check_complete_anchor_prefix(ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v5_product_prefix_is_unchanged_by_later_input() -> Result<(), Box<dyn Error>> {
    check_complete_anchor_prefix(ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v4_product_gap_restarts_all_stages_and_matches_fresh_state()
-> Result<(), Box<dyn Error>> {
    check_complete_anchor_gap(ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v5_product_gap_restarts_all_stages_and_matches_fresh_state()
-> Result<(), Box<dyn Error>> {
    check_complete_anchor_gap(ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v4_product_cold_restart_discards_state_and_warmup() -> Result<(), Box<dyn Error>>
{
    check_complete_anchor_cold_restart(ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v5_product_cold_restart_discards_state_and_warmup() -> Result<(), Box<dyn Error>>
{
    check_complete_anchor_cold_restart(ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v4_product_duplicate_does_not_advance_running_state()
-> Result<(), Box<dyn Error>> {
    check_complete_anchor_duplicate(ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v5_product_duplicate_does_not_advance_running_state()
-> Result<(), Box<dyn Error>> {
    check_complete_anchor_duplicate(ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v4_product_late_record_preserves_gap_and_recovered_state()
-> Result<(), Box<dyn Error>> {
    check_complete_anchor_late_record(ResponseCorrectionProfile::CompleteAnchorV4)
}

#[test]
fn complete_anchor_v5_product_late_record_preserves_gap_and_recovered_state()
-> Result<(), Box<dyn Error>> {
    check_complete_anchor_late_record(ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v5_product_assembly_capacity_failure_and_recovery() -> Result<(), Box<dyn Error>>
{
    complete_anchor_capacity_recovery("assembly", ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v5_product_health_capacity_failure_and_recovery() -> Result<(), Box<dyn Error>> {
    complete_anchor_capacity_recovery("health", ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v5_product_correction_capacity_failure_and_recovery()
-> Result<(), Box<dyn Error>> {
    complete_anchor_capacity_recovery("correction", ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v5_product_resampling_capacity_failure_and_recovery()
-> Result<(), Box<dyn Error>> {
    complete_anchor_capacity_recovery("resampling", ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn complete_anchor_v5_product_coherence_capacity_failure_and_recovery() -> Result<(), Box<dyn Error>>
{
    complete_anchor_capacity_recovery("coherence", ResponseCorrectionProfile::CompensatedAnchorV5)
}

#[test]
fn wood_anderson_uses_actual_frames_and_preserves_packetization_and_local_recovery()
-> Result<(), Box<dyn Error>> {
    let metadata = complete_anchor_metadata("ODD01")?;
    let waveform = source_waveform(4_000);
    let mut outputs = Vec::new();
    for (plan, label) in [(&[100; 40][..], "wa-small"), (&[1_000; 4][..], "wa-large")] {
        let records = records_for_plan(&metadata, "ODD01", &waveform, plan, label, 1)?;
        let frames = run_complete_anchor_watermark(
            &records,
            ResponseCorrectionProfile::CompensatedAnchorV5,
        )?;
        let mut observer = crate::WoodAndersonObserver::new(1)?;
        let result = frames
            .iter()
            .map(|frame| observer.observe(frame))
            .collect::<Result<Vec<_>, _>>()?;
        assert!(result.iter().any(|output| !output.samples.is_empty()));
        let valid = frames
            .iter()
            .filter(|f| {
                f.canonical()
                    .is_some_and(|v| v.validity().valid_sample_count > 0)
            })
            .collect::<Vec<_>>();
        let mut one = crate::WoodAndersonObserver::new(1)?;
        let _first = one.observe(valid[0])?;
        let mut expected = one.clone();
        assert!(matches!(
            one.observe(valid[0]),
            Err(crate::StationMotionError::Backwards { .. })
        ));
        assert_eq!(one.observe(valid[1])?, expected.observe(valid[1])?);
        let gap = one.observe(valid[3])?;
        let fresh = crate::WoodAndersonObserver::new(1)?.observe(valid[3])?;
        assert_eq!(gap.reset, Some(crate::MotionReset::Gap));
        assert_eq!(gap.samples, fresh.samples);
        assert_eq!(gap.output_start_utc, fresh.output_start_utc);
        outputs.push(result);
    }
    assert_eq!(outputs[0], outputs[1]);
    Ok(())
}

#[test]
fn vertical_lane_reproduces_the_observer_and_counts_other_sources() -> Result<(), Box<dyn Error>> {
    let profile = ResponseCorrectionProfile::CompensatedAnchorV5;
    let metadata = complete_anchor_metadata("ODD01")?;
    let waveform = source_waveform(4_000);
    let records = records_for_plan(&metadata, "ODD01", &waveform, &[100; 40], "vertical", 1)?;
    let mut direct = crate::VerticalMotionObserver::new(1)?;
    let expected = run_declared_vertical(&records, "HHZ", profile)?
        .iter()
        .map(|frame| direct.observe(frame))
        .collect::<Result<Vec<_>, _>>()?;
    let is_vertical = |record: &Arc<NormalizedWaveformRecord>| {
        record.admitted_miniseed().source().channel() == "HHZ"
    };
    let first = records
        .iter()
        .find(|r| is_vertical(r))
        .ok_or("no vertical record")?;
    let declared = crate::DeclaredVerticalChannel::new(
        first
            .admitted_miniseed()
            .source()
            .source()
            .canonical()
            .to_owned(),
    )?;
    let origin = records
        .iter()
        .filter(|r| is_vertical(r))
        .map(|record| record.admitted_miniseed().start_time_utc())
        .min()
        .ok_or("empty vertical stream")?;
    let mut lane = crate::VerticalMotionLane::new(
        complete_anchor_config(profile)?,
        declared,
        crate::VerticalRelease::CompleteChannelOrDeadline,
        crate::ComponentAssembler::MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS,
    )?;
    assert_eq!(lane.response(), profile);
    // Interleave the horizontals without moving the clock, so the declared
    // records see the same clock sequence as the direct pipeline.
    let clock = manual_clock()?;
    let mut observed = Vec::new();
    for record in &records {
        if !is_vertical(record) {
            assert!(lane.ingest(record, &clock)?.is_empty());
            continue;
        }
        let available = u64::try_from(
            record
                .admitted_miniseed()
                .expected_next_sample_time_utc()
                .unix_nanos()
                .checked_sub(origin.unix_nanos())
                .ok_or("availability overflow")?,
        )?;
        let now = clock.now()?.monotonic.nanos();
        if available > now {
            clock.advance(DurationNanos::from_nanos(available - now))?;
        }
        observed.extend(lane.ingest(record, &clock)?);
        clock.advance(DurationNanos::from_nanos(1))?;
    }
    observed.extend(lane.finish(&clock)?);
    let motions = observed
        .iter()
        .map(|w| w.motion.clone())
        .collect::<Vec<_>>();
    assert_eq!(motions, expected);
    assert!(
        observed
            .windows(2)
            .all(|pair| pair[0].window_index < pair[1].window_index)
    );

    let counters = lane.counters();
    let vertical_count = records.iter().filter(|r| is_vertical(r)).count();
    assert_eq!(counters.records_admitted, u64::try_from(vertical_count)?);
    assert_eq!(
        counters.records_other_source,
        u64::try_from(records.len() - vertical_count)?
    );
    assert_eq!(counters.windows, u64::try_from(expected.len())?);
    assert!(counters.pga_available > 0 && counters.pgv_available > 0);
    let recent = lane.recent().collect::<Vec<_>>();
    assert_eq!(
        recent.len(),
        expected.len().min(crate::MAX_RECENT_VERTICAL_WINDOWS)
    );
    assert_eq!(recent.last().map(|w| &w.motion), expected.last());

    let refused = crate::VerticalMotionLane::new(
        complete_anchor_config(ResponseCorrectionProfile::LegacyV3)?,
        crate::DeclaredVerticalChannel::new(
            first
                .admitted_miniseed()
                .source()
                .source()
                .canonical()
                .to_owned(),
        )?,
        crate::VerticalRelease::CompleteChannelOrDeadline,
        crate::ComponentAssembler::MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS,
    );
    assert!(matches!(
        refused,
        Err(crate::VerticalLaneError::UnsupportedResponse)
    ));
    Ok(())
}
