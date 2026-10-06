//! Product-path composition tests for the detector-input boundary.
//!
//! Earlier whole-chain tests deliberately constructed the DSP stages by hand.
//! These tests exercise the product-owned `DetectorInputPipeline` so a future
//! runtime cannot silently diverge from the chain that receives Gate A evidence.
//! They remain class-5 synthetic engineering evidence and do not close Gate A.

use std::{error::Error, sync::Arc};

use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_ingest::AdmittedStationXmlSnapshot;

use crate::{
    CanonicalOrientationConfig, CanonicalZneVector, CausalResamplingConfig,
    ComponentAssemblyConfig, ComponentCoherenceConfig, ComponentCoherenceContinuity,
    ComponentInputDisposition, DetectorInputFrame, DetectorInputPipeline,
    DetectorInputPipelineConfig, DetectorInputTimingError, HealthContinuity, HealthResetReason,
    ManualClock, NormalizedWaveformRecord, PhysicalUnit, ResamplingContinuity,
    ResamplingResetReason, ResponseCorrectionContinuity, ResponseCorrectionResetReason,
    SampleContinuity, SessionContinuity, WaveformHealthConfig,
    chain_invariance_tests::{
        CHANNELS, filter_config, normalized_record, snapshot, source_waveform,
    },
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
    let clock = manual_clock()?;
    let mut pipeline = DetectorInputPipeline::new(pipeline_config()?);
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
