//! Composed reset semantics and discontinuity locality for the DSP Gate A
//! consumed path.
//!
//! Each stage has its own gap-reset test. None of them establishes that a
//! discontinuity resets the *composed* chain: a stage that silently reported
//! `Continuous` after an upstream discontinuity would carry stale state into the
//! first post-discontinuity output a detector sees, and a per-stage test cannot
//! observe that.
//!
//! Two discontinuity classes are covered, and they are genuinely different
//! conditions. A gap loses time; an overlap repeats it. The assembler
//! distinguishes them by comparing the incoming record's start against the
//! previous end, and every downstream stage maps each to its own reset reason.
//!
//! Properties, applied to both classes except where noted:
//!
//! 1. the discontinuity resets every composed stage, with an explicit reason;
//! 2. post-discontinuity output equals what a stream starting at that point
//!    produces, which is what "state was discarded" has to mean numerically;
//! 3. a discontinuity on one station does not disturb another station;
//! 4. a reset does not latch — later windows return to `Continuous` (asserted
//!    for the gap case as its own test, and inline for the overlap case).
//!
//! Property 2 carries a permanent contiguous control for both classes: a stream
//! reaching the same tail without any discontinuity must produce a *different*
//! tail. Without it the equality could hold because the chain is stateless or
//! because tail data alone determines the output, and would prove nothing about
//! the reset.
//!
//! Helpers are shared with [`crate::chain_invariance_tests`] so both modules
//! drive the identical chain construction.

use std::{collections::BTreeMap, error::Error};

use eew_domain::MonotonicTimestamp;
use eew_ingest::AdmittedStationXmlSnapshot;

use crate::{
    CausalResamplingAnalyzer, CausalResamplingConfig, CausalResponseCorrectionAnalyzer,
    HealthContinuity, NormalizedWaveformRecord, ResamplingContinuity, ResponseCorrectionContinuity,
    WaveformHealthAnalyzer, WaveformHealthConfig,
    chain_invariance_tests::{
        CHANNELS, ChainOutput, assembler, assert_chain_is_productive, assert_chain_outputs_match,
        filter_config, normalized_record, snapshot, source_waveform,
    },
};

/// Build records at explicit sample offsets so a span can be skipped.
///
/// `spans` gives `(first_sample_index, length)` pairs taken from `waveform`. A
/// discontinuity between consecutive spans is a gap in wall-clock time, which is
/// what every stage's continuity tracking must detect.
fn records_at_spans(
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    waveform: &[i32],
    spans: &[(usize, usize)],
    session: &str,
    first_sequence: u64,
) -> Result<Vec<NormalizedWaveformRecord>, Box<dyn Error>> {
    let mut records = Vec::new();
    let mut sequence = first_sequence;
    for (first_sample_index, length) in spans {
        let slice = &waveform[*first_sample_index..*first_sample_index + *length];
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
            sequence += 1;
        }
    }
    Ok(records)
}

/// Continuity reported by each composed stage for one emitted window.
#[derive(Debug)]
struct StageContinuity {
    health: HealthContinuity,
    correction: ResponseCorrectionContinuity,
    resampling: ResamplingContinuity,
}

/// Run the corrected and resampled chain, returning per-window continuity and
/// the concatenated resampled values keyed by canonical source.
fn run_chain_with_continuity(
    records: &[NormalizedWaveformRecord],
) -> Result<(Vec<StageContinuity>, ChainOutput), Box<dyn Error>> {
    let mut assembler = assembler()?;
    let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
    let mut correction = CausalResponseCorrectionAnalyzer::new(filter_config()?);
    let mut resampler =
        CausalResamplingAnalyzer::new(CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)?);

    let mut emitted = Vec::new();
    for (index, record) in records.iter().enumerate() {
        emitted.extend(
            assembler
                .ingest(
                    record,
                    MonotonicTimestamp::from_nanos(u64::try_from(index)?),
                )?
                .into_emitted(),
        );
    }
    emitted.extend(assembler.finish()?);

    let mut continuity = Vec::new();
    let mut output: ChainOutput = BTreeMap::new();
    for window in &emitted {
        let health_summary = health.assess_window(window)?;
        let corrected = correction.process_window(window, &health_summary)?;
        let resampled = resampler.process_window(&corrected)?;
        continuity.push(StageContinuity {
            health: health_summary
                .channels
                .first()
                .ok_or("health summary had no channel")?
                .continuity
                .clone(),
            correction: corrected
                .channels()
                .first()
                .ok_or("response correction produced no channel")?
                .summary()
                .continuity
                .clone(),
            resampling: resampled
                .channels()
                .first()
                .ok_or("resampling produced no channel")?
                .summary()
                .continuity
                .clone(),
        });
        for channel in resampled.channels() {
            let source = channel.summary().canonical_source.clone();
            let values = channel
                .resampled()
                .map(|samples| samples.values().to_vec())
                .unwrap_or_default();
            output.entry(source).or_default().extend(values);
        }
    }
    Ok((continuity, output))
}

/// Two contiguous 100-sample spans, a one-second gap, then two more.
const GAP_SPANS: [(usize, usize); 4] = [(0, 100), (100, 100), (300, 100), (400, 100)];
/// The post-gap spans alone, used as a fresh stream.
const TAIL_SPANS: [(usize, usize); 2] = [(300, 100), (400, 100)];
/// A contiguous run covering the same number of windows, for the second station.
const CONTIGUOUS_SPANS: [(usize, usize); 4] = [(0, 100), (100, 100), (200, 100), (300, 100)];
/// Contiguous, but ending on the same two spans as [`GAP_SPANS`].
///
/// This is the control for the gap-reset comparison: identical tail data and
/// identical window count, differing only in that no gap precedes the tail.
const CONTROL_SPANS: [(usize, usize); 4] = [(100, 100), (200, 100), (300, 100), (400, 100)];

/// Two contiguous spans, then a span that starts half a second early, then a
/// span contiguous with that one.
///
/// The third span covers samples 150..250 while the second ended at sample 200,
/// so its start precedes the previous end by 500 ms. The assembler classifies
/// `current_start < previous_end` as `SampleContinuity::Overlap`, which every
/// downstream stage maps to a reset reason exactly as it does a gap.
const OVERLAP_SPANS: [(usize, usize); 4] = [(0, 100), (100, 100), (150, 100), (250, 100)];
/// The post-overlap spans alone, used as a fresh stream.
const OVERLAP_TAIL_SPANS: [(usize, usize); 2] = [(150, 100), (250, 100)];
/// Contiguous, ending on the same two spans as [`OVERLAP_SPANS`].
const OVERLAP_CONTROL_SPANS: [(usize, usize); 3] = [(50, 100), (150, 100), (250, 100)];

#[test]
fn a_gap_resets_every_composed_stage_with_an_explicit_reason() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(500);
    let records = records_at_spans(&metadata, "CHN01", &waveform, &GAP_SPANS, "session-a", 1)?;
    let (continuity, output) = run_chain_with_continuity(&records)?;

    assert_chain_is_productive(&output, CHANNELS.len());
    assert!(
        continuity.len() >= 4,
        "expected four windows, got {}",
        continuity.len()
    );

    // Establish the premise: the second window is contiguous with the first, so
    // a Reset on the third is attributable to the gap and not to every window.
    assert!(
        matches!(continuity[1].health, HealthContinuity::Continuous),
        "second window was not continuous: {:?}",
        continuity[1].health
    );
    assert!(
        matches!(
            continuity[1].correction,
            ResponseCorrectionContinuity::Continuous
        ),
        "second window correction was not continuous: {:?}",
        continuity[1].correction
    );

    // The third window follows a one-second gap. Every stage must say so.
    let after_gap = &continuity[2];
    assert!(
        matches!(after_gap.health, HealthContinuity::Reset { .. }),
        "health did not reset after the gap: {:?}",
        after_gap.health
    );
    assert!(
        matches!(
            after_gap.correction,
            ResponseCorrectionContinuity::Reset { .. }
        ),
        "response correction did not reset after the gap: {:?}",
        after_gap.correction
    );
    assert!(
        matches!(after_gap.resampling, ResamplingContinuity::Reset { .. }),
        "resampling did not reset after the gap: {:?}",
        after_gap.resampling
    );
    Ok(())
}

#[test]
fn output_after_a_gap_matches_a_fresh_stream() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(500);

    let with_history = records_at_spans(&metadata, "CHN01", &waveform, &GAP_SPANS, "session-a", 1)?;
    let fresh = records_at_spans(&metadata, "CHN01", &waveform, &TAIL_SPANS, "session-b", 500)?;

    let (_, after_gap_output) = run_chain_with_continuity(&with_history)?;
    let (_, fresh_output) = run_chain_with_continuity(&fresh)?;
    assert_chain_is_productive(&fresh_output, CHANNELS.len());
    assert_chain_is_productive(&after_gap_output, CHANNELS.len());

    // The control: the same tail spans reached contiguously, with no gap. Its
    // tail must NOT match the fresh stream, because state legitimately carries
    // across a continuous boundary. Without this the equality below could hold
    // for a trivial reason — for example if the chain were stateless, or if the
    // tail data alone determined the output — and the test would prove nothing
    // about the reset.
    let control = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &CONTROL_SPANS,
        "session-c",
        900,
    )?;
    let (_, control_output) = run_chain_with_continuity(&control)?;
    assert_chain_is_productive(&control_output, CHANNELS.len());

    let mut control_differs = false;
    for (source, fresh_values) in &fresh_output {
        let combined = &control_output[source];
        let tail = &combined[combined.len() - fresh_values.len()..];
        if tail
            .iter()
            .zip(fresh_values.iter())
            .any(|(carried, fresh)| (carried - fresh).abs() > f64::EPSILON * 16.0)
        {
            control_differs = true;
            break;
        }
    }
    assert!(
        control_differs,
        "a contiguous stream produced the same tail as a fresh stream; the chain \
         carries no state across a continuous boundary, so the gap comparison \
         below cannot demonstrate that a reset occurred"
    );

    // A documented gap reset discards state, so the post-gap samples must equal
    // those a stream starting at the same point produces. Only the tail is
    // compared; the gapped run also carries its pre-gap output.
    for (source, fresh_values) in &fresh_output {
        let combined = &after_gap_output[source];
        assert!(
            combined.len() > fresh_values.len(),
            "{source}: gapped run should contain pre-gap output as well as the tail"
        );
        let tail = &combined[combined.len() - fresh_values.len()..];
        for (index, (gapped, expected)) in tail.iter().zip(fresh_values.iter()).enumerate() {
            assert!(
                (gapped - expected).abs() <= f64::EPSILON * 16.0,
                "{source}: post-gap sample {index} carried state across the gap: \
                 {gapped:.17e} against a fresh stream's {expected:.17e}"
            );
        }
    }
    Ok(())
}

#[test]
fn a_gap_in_one_station_does_not_disturb_another() -> Result<(), Box<dyn Error>> {
    let metadata_one = snapshot("CHN01")?;
    let metadata_two = snapshot("CHN02")?;
    let waveform = source_waveform(500);

    let alone = records_at_spans(
        &metadata_two,
        "CHN02",
        &waveform,
        &CONTIGUOUS_SPANS,
        "session-b",
        1_000,
    )?;
    let (isolated_continuity, isolated) = run_chain_with_continuity(&alone)?;
    assert_chain_is_productive(&isolated, CHANNELS.len());

    // Premise: the undisturbed station never resets on its own, so a reset
    // appearing under interleaving would be attributable to the other station.
    assert!(
        isolated_continuity
            .iter()
            .skip(1)
            .all(|stage| matches!(stage.health, HealthContinuity::Continuous)),
        "the contiguous station reset without any gap of its own"
    );

    let gapped = records_at_spans(
        &metadata_one,
        "CHN01",
        &waveform,
        &GAP_SPANS,
        "session-a",
        1,
    )?;
    let mut interleaved = Vec::with_capacity(gapped.len() + alone.len());
    for (first, second) in gapped.iter().zip(alone.iter()) {
        interleaved.push(first.clone());
        interleaved.push(second.clone());
    }
    let (_, mixed) = run_chain_with_continuity(&interleaved)?;

    let mixed_second_station: ChainOutput = mixed
        .iter()
        .filter(|(source, _)| source.contains("CHN02"))
        .map(|(source, values)| (source.clone(), values.clone()))
        .collect();
    assert_eq!(
        mixed_second_station.len(),
        CHANNELS.len(),
        "the undisturbed station lost channels under interleaving"
    );
    assert_chain_outputs_match(
        &isolated,
        &mixed_second_station,
        "station CHN02 alongside a gapped CHN01",
    );
    Ok(())
}

#[test]
fn a_gap_does_not_latch_or_poison_later_windows() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(500);
    let records = records_at_spans(&metadata, "CHN01", &waveform, &GAP_SPANS, "session-a", 1)?;
    let (continuity, output) = run_chain_with_continuity(&records)?;

    // The window after the post-gap reset is contiguous again. A latched reset
    // would suppress or invalidate every later window a detector consumes.
    let recovered = continuity
        .get(3)
        .ok_or("expected a fourth window after the gap")?;
    assert!(
        matches!(recovered.health, HealthContinuity::Continuous),
        "health stayed reset after recovery: {:?}",
        recovered.health
    );
    assert!(
        matches!(
            recovered.correction,
            ResponseCorrectionContinuity::Continuous
        ),
        "response correction stayed reset after recovery: {:?}",
        recovered.correction
    );
    assert!(
        matches!(recovered.resampling, ResamplingContinuity::Continuous),
        "resampling stayed reset after recovery: {:?}",
        recovered.resampling
    );

    assert_chain_is_productive(&output, CHANNELS.len());
    Ok(())
}

#[test]
fn an_overlap_resets_every_composed_stage_with_an_explicit_reason() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(500);
    let records = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &OVERLAP_SPANS,
        "session-a",
        1,
    )?;
    let (continuity, output) = run_chain_with_continuity(&records)?;

    assert_chain_is_productive(&output, CHANNELS.len());
    assert!(
        continuity.len() >= 4,
        "expected four windows, got {}",
        continuity.len()
    );

    // Premise: the second window is contiguous, so a reset on the third is
    // attributable to the overlap rather than to every window resetting.
    assert!(
        matches!(continuity[1].health, HealthContinuity::Continuous),
        "second window was not continuous: {:?}",
        continuity[1].health
    );

    // The third window starts before the second ended. An overlap is a distinct
    // condition from a gap — samples are repeated rather than missing — and a
    // stage that treated it as ordinary continuation would splice duplicated
    // time into a detector's input without saying so.
    let after_overlap = &continuity[2];
    assert!(
        matches!(after_overlap.health, HealthContinuity::Reset { .. }),
        "health did not reset after the overlap: {:?}",
        after_overlap.health
    );
    assert!(
        matches!(
            after_overlap.correction,
            ResponseCorrectionContinuity::Reset { .. }
        ),
        "response correction did not reset after the overlap: {:?}",
        after_overlap.correction
    );
    assert!(
        matches!(after_overlap.resampling, ResamplingContinuity::Reset { .. }),
        "resampling did not reset after the overlap: {:?}",
        after_overlap.resampling
    );

    // Recovery: the window after the overlap is contiguous again.
    let recovered = continuity
        .get(3)
        .ok_or("expected a fourth window after the overlap")?;
    assert!(
        matches!(recovered.health, HealthContinuity::Continuous),
        "health stayed reset after overlap recovery: {:?}",
        recovered.health
    );
    Ok(())
}

#[test]
fn output_after_an_overlap_matches_a_fresh_stream() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(500);

    let with_history = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &OVERLAP_SPANS,
        "session-a",
        1,
    )?;
    let fresh = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &OVERLAP_TAIL_SPANS,
        "session-b",
        500,
    )?;

    let (_, after_overlap_output) = run_chain_with_continuity(&with_history)?;
    let (_, fresh_output) = run_chain_with_continuity(&fresh)?;
    assert_chain_is_productive(&fresh_output, CHANNELS.len());
    assert_chain_is_productive(&after_overlap_output, CHANNELS.len());

    // The same control the gap test uses: a contiguous stream reaching the same
    // tail must differ from a fresh stream, or the equality below would prove
    // nothing about the overlap reset.
    let control = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &OVERLAP_CONTROL_SPANS,
        "session-c",
        900,
    )?;
    let (_, control_output) = run_chain_with_continuity(&control)?;
    assert_chain_is_productive(&control_output, CHANNELS.len());

    let mut control_differs = false;
    for (source, fresh_values) in &fresh_output {
        let combined = &control_output[source];
        let tail = &combined[combined.len() - fresh_values.len()..];
        if tail
            .iter()
            .zip(fresh_values.iter())
            .any(|(carried, fresh)| (carried - fresh).abs() > f64::EPSILON * 16.0)
        {
            control_differs = true;
            break;
        }
    }
    assert!(
        control_differs,
        "a contiguous stream produced the same tail as a fresh stream; the \
         overlap comparison below cannot demonstrate that a reset occurred"
    );

    for (source, fresh_values) in &fresh_output {
        let combined = &after_overlap_output[source];
        assert!(
            combined.len() > fresh_values.len(),
            "{source}: overlapped run should contain pre-overlap output as well as the tail"
        );
        let tail = &combined[combined.len() - fresh_values.len()..];
        for (index, (overlapped, expected)) in tail.iter().zip(fresh_values.iter()).enumerate() {
            assert!(
                (overlapped - expected).abs() <= f64::EPSILON * 16.0,
                "{source}: post-overlap sample {index} carried state across the overlap: \
                 {overlapped:.17e} against a fresh stream's {expected:.17e}"
            );
        }
    }
    Ok(())
}

#[test]
fn an_overlap_in_one_station_does_not_disturb_another() -> Result<(), Box<dyn Error>> {
    let metadata_one = snapshot("CHN01")?;
    let metadata_two = snapshot("CHN02")?;
    let waveform = source_waveform(500);

    let alone = records_at_spans(
        &metadata_two,
        "CHN02",
        &waveform,
        &CONTIGUOUS_SPANS,
        "session-b",
        1_000,
    )?;
    let (isolated_continuity, isolated) = run_chain_with_continuity(&alone)?;
    assert_chain_is_productive(&isolated, CHANNELS.len());
    assert!(
        isolated_continuity
            .iter()
            .skip(1)
            .all(|stage| matches!(stage.health, HealthContinuity::Continuous)),
        "the contiguous station reset without any discontinuity of its own"
    );

    let overlapped = records_at_spans(
        &metadata_one,
        "CHN01",
        &waveform,
        &OVERLAP_SPANS,
        "session-a",
        1,
    )?;
    let mut interleaved = Vec::with_capacity(overlapped.len() + alone.len());
    for (first, second) in overlapped.iter().zip(alone.iter()) {
        interleaved.push(first.clone());
        interleaved.push(second.clone());
    }
    let (_, mixed) = run_chain_with_continuity(&interleaved)?;

    let mixed_second_station: ChainOutput = mixed
        .iter()
        .filter(|(source, _)| source.contains("CHN02"))
        .map(|(source, values)| (source.clone(), values.clone()))
        .collect();
    assert_eq!(
        mixed_second_station.len(),
        CHANNELS.len(),
        "the undisturbed station lost channels under interleaving"
    );
    assert_chain_outputs_match(
        &isolated,
        &mixed_second_station,
        "station CHN02 alongside an overlapped CHN01",
    );
    Ok(())
}
