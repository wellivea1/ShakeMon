//! What an incomplete station window must do to hidden state.
//!
//! Every stage of the product path carries streaming state: health baselines,
//! passband and response-correction filter memory, resampling history,
//! orientation and coherence continuity. Continuous samples are supposed to
//! advance that state; a discontinuity is supposed to reset it. Existing tests
//! in [`crate::chain_reset_tests`] establish that for four *discontinuity*
//! classes — gap, overlap, metadata epoch change, transport session change.
//!
//! None of them covers a window that is merely **incomplete**. A channel that
//! supplies sixty of a window's hundred samples has no gap the assembler can
//! see: the sixty samples are contiguous, no metadata changed, no session
//! changed. The window is withheld as unavailable, correctly — and the sixty
//! samples still flow into every stateful stage, because the gate downstream is
//! `continuous_processing_eligible`, which asks whether a *reset* lies inside
//! the window, not whether the window is *whole*.
//!
//! The consequence is a filter whose memory was advanced across a hole it never
//! saw. The next complete window is then filtered as though the stream had been
//! continuous, and the frame a detector eventually consumes is wrong in a way
//! nothing downstream can detect.
//!
//! The required invariant is not "an incomplete window changes nothing":
//! carrying state across a missing interval is the failure, so a reset is the
//! *correct* mutation. It is:
//!
//! > Partial samples do not train or advance hidden history that influences a
//! > later detector-ready frame. An incomplete station window produces explicit
//! > unavailability and a station-local barrier. The next usable output equals
//! > an equivalent fresh or explicitly reset stream.
//!
//! Every test here carries an uninterrupted control that must *differ* from the
//! fresh run. Without it, equality could hold because the chain is stateless or
//! because the tail data alone determines the output, and would prove nothing.

use std::{collections::BTreeMap, error::Error, sync::Arc};

use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_ingest::AdmittedStationXmlSnapshot;

use crate::{
    CanonicalOrientationConfig, CausalResamplingConfig, ComponentAssemblyConfig,
    ComponentCoherenceConfig, DetectorInputFrame, DetectorInputPipeline,
    DetectorInputPipelineConfig, ManualClock, NormalizedWaveformRecord, WaveformHealthConfig,
    chain_invariance_tests::{
        CHANNELS, filter_config, normalized_record, snapshot, source_waveform,
    },
};

const SAMPLES_PER_WINDOW: usize = 100;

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
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    ))
}

/// How much of one window each channel supplies.
///
/// `[100, 100, 100]` is a whole window; `[60, 100, 100]` is one whose vertical
/// stops sixty samples in; `[0, 100, 100]` is one whose vertical never arrives.
type WindowShape = [usize; 3];

/// Records for a run of windows on one station.
fn station_records(
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    waveform: &[i32],
    windows: &[(usize, WindowShape)],
    session: &str,
    first_sequence: u64,
) -> Result<Vec<Arc<NormalizedWaveformRecord>>, Box<dyn Error>> {
    let mut records = Vec::new();
    let mut sequence = first_sequence;
    for (window_index, shape) in windows {
        let first_sample = window_index
            .checked_mul(SAMPLES_PER_WINDOW)
            .ok_or("window offset overflow")?;
        for (channel, count) in CHANNELS.iter().zip(shape) {
            if *count == 0 {
                continue;
            }
            let end = first_sample.checked_add(*count).ok_or("span overflow")?;
            records.push(normalized_record(
                metadata,
                station,
                channel,
                first_sample,
                &waveform[first_sample..end],
                sequence,
                session,
            )?);
            sequence = sequence.checked_add(1).ok_or("sequence overflow")?;
        }
    }
    Ok(records)
}

/// One run's frames, in emission order.
fn run(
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
        "an incomplete window is a soft outcome and must not poison the pipeline"
    );
    Ok(frames)
}

/// The canonical samples each frame carries, keyed by window start.
///
/// Windows with no canonical output are present with `None`, so a run that
/// withheld a window and a run that never reached it are distinguishable.
fn canonical_by_window(frames: &[DetectorInputFrame]) -> BTreeMap<i64, Option<Vec<f64>>> {
    let mut output = BTreeMap::new();
    for frame in frames {
        let key = frame
            .component_window()
            .summary()
            .window_timing_basis
            .window_index;
        let values = frame.canonical().map(|canonical| {
            canonical
                .values()
                .iter()
                .flat_map(|vector| [vector.z_up, vector.north, vector.east])
                .collect::<Vec<f64>>()
        });
        output.insert(key, values);
    }
    output
}

/// Windows both runs reached, compared on samples alone.
fn shared_windows(
    left: &BTreeMap<i64, Option<Vec<f64>>>,
    right: &BTreeMap<i64, Option<Vec<f64>>>,
) -> Vec<i64> {
    left.keys()
        .filter(|key| right.contains_key(*key))
        .copied()
        .collect()
}

fn assert_tail_matches(
    left: &BTreeMap<i64, Option<Vec<f64>>>,
    right: &BTreeMap<i64, Option<Vec<f64>>>,
    context: &str,
) {
    let shared = shared_windows(left, right);
    assert!(!shared.is_empty(), "{context}: the runs share no window");
    for key in shared {
        assert_eq!(
            left.get(&key),
            right.get(&key),
            "{context}: window {key} differs"
        );
    }
}

fn assert_tail_differs(
    left: &BTreeMap<i64, Option<Vec<f64>>>,
    right: &BTreeMap<i64, Option<Vec<f64>>>,
    context: &str,
) {
    let shared = shared_windows(left, right);
    assert!(!shared.is_empty(), "{context}: the runs share no window");
    let differs = shared.iter().any(|key| left.get(key) != right.get(key));
    assert!(
        differs,
        "{context}: the control matched the fresh run, so the comparison proves nothing"
    );
}

/// Frames belonging to one station.
fn station_frames(frames: &[DetectorInputFrame], station: &str) -> Vec<DetectorInputFrame> {
    frames
        .iter()
        .filter(|frame| frame.component_window().summary().group.station() == station)
        .cloned()
        .collect()
}

/// One run of records: interrupted, fresh tail, and uninterrupted control.
type Scenario = (
    Vec<Arc<NormalizedWaveformRecord>>,
    Vec<Arc<NormalizedWaveformRecord>>,
    Vec<Arc<NormalizedWaveformRecord>>,
);

/// The scenario every test in this module varies: six windows, with the third
/// shaped by the caller.
fn scenario(
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    waveform: &[i32],
    interrupted_shape: WindowShape,
) -> Result<Scenario, Box<dyn Error>> {
    let whole: WindowShape = [SAMPLES_PER_WINDOW; 3];
    let interrupted = station_records(
        metadata,
        station,
        waveform,
        &[
            (0, whole),
            (1, whole),
            (2, interrupted_shape),
            (3, whole),
            (4, whole),
            (5, whole),
        ],
        "session-a",
        1,
    )?;
    // The same tail, delivered to a pipeline that never saw the first windows.
    let fresh = station_records(
        metadata,
        station,
        waveform,
        &[(3, whole), (4, whole), (5, whole)],
        "session-a",
        1,
    )?;
    // The control: the same six windows with nothing missing.
    let control = station_records(
        metadata,
        station,
        waveform,
        &[
            (0, whole),
            (1, whole),
            (2, whole),
            (3, whole),
            (4, whole),
            (5, whole),
        ],
        "session-a",
        1,
    )?;
    Ok((interrupted, fresh, control))
}

/// The control run must differ from the fresh run, or nothing below is a proof.
fn assert_carryover_is_nontrivial(
    control: &BTreeMap<i64, Option<Vec<f64>>>,
    fresh: &BTreeMap<i64, Option<Vec<f64>>>,
) {
    assert_tail_differs(
        control,
        fresh,
        "premise: an uninterrupted run must reach the tail with state a fresh run lacks",
    );
}

#[test]
fn a_partial_component_span_does_not_train_the_chain() -> Result<(), Box<dyn Error>> {
    // The case with no discontinuity for the assembler to see. The vertical
    // supplies sixty of the window's hundred samples, contiguously, with no
    // metadata or session change -- so every existing reset rule stays silent
    // and the sixty samples reach the filters anyway.
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(700);
    let (interrupted, fresh, control) = scenario(&metadata, "CHN01", &waveform, [60, 100, 100])?;

    let interrupted_frames = run(&interrupted)?;
    let fresh_frames = run(&fresh)?;
    let control_frames = run(&control)?;

    let interrupted_windows = canonical_by_window(&interrupted_frames);
    let fresh_windows = canonical_by_window(&fresh_frames);
    let control_windows = canonical_by_window(&control_frames);

    assert_carryover_is_nontrivial(&control_windows, &fresh_windows);

    // The incomplete window itself is withheld, explicitly.
    let incomplete = interrupted_windows
        .iter()
        .find(|(key, _)| {
            fresh_windows.keys().min().is_some_and(|first| *key < first)
                && interrupted_windows.get(key).is_some_and(Option::is_none)
        })
        .map(|(key, _)| *key);
    assert!(
        incomplete.is_some(),
        "no window was withheld for incomplete coverage"
    );

    assert_tail_matches(
        &interrupted_windows,
        &fresh_windows,
        "a partial component span trained the chain",
    );
    Ok(())
}

#[test]
fn a_lost_component_does_not_train_the_chain() -> Result<(), Box<dyn Error>> {
    // The vertical never arrives for one window. The horizontals are whole, so
    // their samples are legitimate -- but the window they belong to is not, and
    // the interval is missing from the station's canonical output.
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(700);
    let (interrupted, fresh, control) = scenario(&metadata, "CHN01", &waveform, [0, 100, 100])?;

    let interrupted_windows = canonical_by_window(&run(&interrupted)?);
    let fresh_windows = canonical_by_window(&run(&fresh)?);
    let control_windows = canonical_by_window(&run(&control)?);

    assert_carryover_is_nontrivial(&control_windows, &fresh_windows);
    assert_tail_matches(
        &interrupted_windows,
        &fresh_windows,
        "a lost component trained the chain",
    );
    Ok(())
}

#[test]
fn a_within_window_gap_does_not_train_the_chain() -> Result<(), Box<dyn Error>> {
    // A hole inside one window on every channel: forty samples, then a
    // forty-sample hole, then twenty. Each fragment is contiguous with itself,
    // so this is incomplete coverage rather than a record-to-record gap.
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(700);
    let whole: WindowShape = [SAMPLES_PER_WINDOW; 3];

    let mut interrupted = station_records(
        &metadata,
        "CHN01",
        &waveform,
        &[(0, whole), (1, whole)],
        "session-a",
        1,
    )?;
    // Window 2, in two fragments with a hole between them.
    let mut sequence = 100;
    for (offset, count) in [(0_usize, 40_usize), (80, 20)] {
        let first = 200 + offset;
        for channel in CHANNELS {
            interrupted.push(normalized_record(
                &metadata,
                "CHN01",
                channel,
                first,
                &waveform[first..first + count],
                sequence,
                "session-a",
            )?);
            sequence += 1;
        }
    }
    interrupted.extend(station_records(
        &metadata,
        "CHN01",
        &waveform,
        &[(3, whole), (4, whole), (5, whole)],
        "session-a",
        200,
    )?);

    let fresh = station_records(
        &metadata,
        "CHN01",
        &waveform,
        &[(3, whole), (4, whole), (5, whole)],
        "session-a",
        1,
    )?;
    let control = station_records(
        &metadata,
        "CHN01",
        &waveform,
        &[
            (0, whole),
            (1, whole),
            (2, whole),
            (3, whole),
            (4, whole),
            (5, whole),
        ],
        "session-a",
        1,
    )?;

    let interrupted_windows = canonical_by_window(&run(&interrupted)?);
    let fresh_windows = canonical_by_window(&run(&fresh)?);
    let control_windows = canonical_by_window(&run(&control)?);

    assert_carryover_is_nontrivial(&control_windows, &fresh_windows);
    assert_tail_matches(
        &interrupted_windows,
        &fresh_windows,
        "a within-window gap trained the chain",
    );
    Ok(())
}

#[test]
fn an_incomplete_window_on_one_station_leaves_another_untouched() -> Result<(), Box<dyn Error>> {
    // The barrier must be station-local. A global reset would make every
    // station's science depend on the least reliable station in the network.
    let first = snapshot("CHN01")?;
    let second = snapshot("CHN02")?;
    let waveform = source_waveform(700);
    let whole: WindowShape = [SAMPLES_PER_WINDOW; 3];
    let windows = [
        (0, whole),
        (1, whole),
        (2, whole),
        (3, whole),
        (4, whole),
        (5, whole),
    ];

    let neighbour = station_records(&second, "CHN02", &waveform, &windows, "session-b", 500)?;

    let (interrupted, _, control) = scenario(&first, "CHN01", &waveform, [60, 100, 100])?;
    let mut with_fault = interrupted;
    with_fault.extend(neighbour.iter().cloned());
    let mut without_fault = control;
    without_fault.extend(neighbour);

    let faulted = canonical_by_window(&station_frames(&run(&with_fault)?, "CHN02"));
    let clean = canonical_by_window(&station_frames(&run(&without_fault)?, "CHN02"));

    assert!(!faulted.is_empty(), "the neighbour produced no windows");
    assert_eq!(
        faulted, clean,
        "an incomplete window on one station changed another station's output"
    );
    Ok(())
}

#[test]
fn the_barrier_is_counted_and_the_reason_is_on_the_window() -> Result<(), Box<dyn Error>> {
    // A reset that leaves no trace is indistinguishable from data that was
    // never there. The count says how often the chain refused to carry state,
    // and the window says why it refused.
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(700);
    let (interrupted, _, control) = scenario(&metadata, "CHN01", &waveform, [60, 100, 100])?;

    let clock = manual_clock()?;
    let mut pipeline = DetectorInputPipeline::new(pipeline_config()?);
    let mut frames = Vec::new();
    for record in &interrupted {
        frames.extend(pipeline.ingest(record, &clock)?.into_frames());
        clock.advance(DurationNanos::from_nanos(1))?;
    }
    clock.advance(DurationNanos::from_nanos(500_000_000))?;
    frames.extend(pipeline.advance(&clock)?);
    frames.extend(pipeline.finish(&clock)?);
    assert_eq!(
        pipeline.statistics().station_barriers,
        1,
        "the incomplete window did not raise exactly one barrier"
    );

    let incomplete: Vec<_> = frames
        .iter()
        .filter(|frame| frame.component_window().summary().coverage_is_incomplete())
        .collect();
    assert_eq!(incomplete.len(), 1);
    let reasons = &incomplete
        .first()
        .ok_or("no incomplete window")?
        .component_window()
        .summary()
        .quality_reasons;
    assert!(
        reasons.iter().any(|reason| matches!(
            reason,
            crate::ComponentQualityReason::IncompleteSampleCoverage { .. }
        )),
        "the incomplete window did not say what was missing: {reasons:?}"
    );

    // And a run with nothing missing raises none, so the count means something.
    let clean_clock = manual_clock()?;
    let mut clean = DetectorInputPipeline::new(pipeline_config()?);
    for record in &control {
        clean.ingest(record, &clean_clock)?;
        clean_clock.advance(DurationNanos::from_nanos(1))?;
    }
    clean.finish(&clean_clock)?;
    assert_eq!(clean.statistics().station_barriers, 0);
    Ok(())
}

#[test]
fn a_window_whose_samples_are_all_present_raises_no_barrier() -> Result<(), Box<dyn Error>> {
    // The over-firing failure mode. A window can be unusable for reasons that
    // have nothing to do with missing samples -- oblique geometry, a unit
    // disagreement, a rate conflict -- and the causal history built from those
    // samples is intact. Resetting on them would discard good state and add a
    // warmup transient for no reason, and on a marginal station it would do it
    // every second.
    //
    // The chain's existing reset rules still handle genuine discontinuities;
    // this asserts only that the new barrier stays out of their way.
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(700);
    let whole: WindowShape = [SAMPLES_PER_WINDOW; 3];
    let records = station_records(
        &metadata,
        "CHN01",
        &waveform,
        &[(0, whole), (1, whole), (2, whole)],
        "session-a",
        1,
    )?;

    let clock = manual_clock()?;
    let mut pipeline = DetectorInputPipeline::new(pipeline_config()?);
    for record in &records {
        pipeline.ingest(record, &clock)?;
        clock.advance(DurationNanos::from_nanos(1))?;
    }
    let frames = pipeline.finish(&clock)?;
    assert!(!frames.is_empty(), "the run produced no windows");
    assert_eq!(
        pipeline.statistics().station_barriers,
        0,
        "a complete run raised a barrier"
    );
    Ok(())
}

#[test]
fn the_component_returns_and_the_station_recovers() -> Result<(), Box<dyn Error>> {
    // A barrier that latched would silence a station permanently after one bad
    // second. The run above already ends with three whole windows; this asserts
    // the station actually produced canonical output in them.
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(700);
    let (interrupted, _, _) = scenario(&metadata, "CHN01", &waveform, [0, 100, 100])?;

    let windows = canonical_by_window(&run(&interrupted)?);
    let available = windows.values().filter(|values| values.is_some()).count();
    assert!(
        available >= 2,
        "the station never recovered: {available} available windows"
    );
    Ok(())
}
