//! Composed reset semantics and discontinuity locality for the DSP Gate A
//! consumed path.
//!
//! Each stage has its own gap-reset test. None of them establishes that a
//! discontinuity resets the *composed* chain: a stage that silently reported
//! `Continuous` after an upstream discontinuity would carry stale state into the
//! first post-discontinuity output a detector sees, and a per-stage test cannot
//! observe that.
//!
//! Four reset causes are covered, and they are genuinely different conditions:
//!
//! - a **gap** loses time;
//! - an **overlap** repeats it;
//! - a **metadata epoch change** keeps time continuous but replaces the
//!   instrument model;
//! - a **transport session change** alters neither time nor instrument — only
//!   provenance.
//!
//! The assembler distinguishes the first two by comparing the incoming record's
//! start against the previous end, the third by metadata content hashes, and the
//! fourth by session identity. Every downstream stage maps each to its own reset
//! reason.
//!
//! The epoch case has the worst failure mode. A missed gap produces a visible
//! discontinuity; a missed epoch change produces samples that are finite,
//! ordinary-looking, and wrong by the sensitivity ratio. It is therefore tested
//! on values, not only on continuity.
//!
//! The session case is the most frequent. It fires on every reconnect, and the
//! project resets on it even though a resumed stream can be perfectly contiguous
//! — a fail-safe choice, since a new connection carries no guarantee that
//! nothing was lost or duplicated at the boundary. The cost is a warmup
//! transient in the detector's input at every reconnect, which is worth knowing
//! before detector thresholds are tuned. The test asserts both that the reset
//! occurs and that it carries *no* timing reason, since the sample grid is
//! intact across the boundary.
//!
//! Properties, applied to the discontinuity classes except where noted:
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

use std::{collections::BTreeMap, error::Error, sync::Arc};

use eew_domain::{
    EndpointId, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp, TransportSessionId,
    UtcTimestamp,
};
use eew_ingest::{
    AdmittedStationXmlSnapshot, StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
};

use crate::{
    CausalResamplingAnalyzer, CausalResamplingConfig, CausalResponseCorrectionAnalyzer,
    HealthContinuity, NormalizedWaveformRecord, ResamplingContinuity, ResponseCorrectionContinuity,
    ResponseCorrectionResetReason, WaveformHealthAnalyzer, WaveformHealthConfig,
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
) -> Result<Vec<Arc<NormalizedWaveformRecord>>, Box<dyn Error>> {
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
    records: &[Arc<NormalizedWaveformRecord>],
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
/// [`OVERLAP_SPANS`] with the duplicating record removed.
///
/// The overlapping record repeats time the previous record already carried,
/// and because the spans are cut from one waveform it repeats the same values
/// there too. So this covers exactly the instants [`OVERLAP_SPANS`] covers,
/// with the same samples, delivered without any duplication.
const OVERLAP_WITHOUT_DUPLICATE_SPANS: [(usize, usize); 3] = [(0, 100), (100, 100), (200, 100)];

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

/// An overlap inside the window sequence does not reset the chain.
///
/// This test used to assert the opposite, and under record-keyed windows it
/// was right: a record starting before the previous one ended was a
/// discontinuity, and every stage reset. ADR-0034 decision 9 moves overlap
/// from a relation between records to a relation between samples. Consecutive
/// windows tile the sample grid exactly, so two windows cannot overlap; two
/// records can both claim a sample of one window, and the first to arrive owns
/// it. Nothing about the window sequence is discontinuous, so nothing resets,
/// and the duplicated samples are not spliced into a detector's input twice.
#[test]
fn an_overlap_inside_the_window_sequence_does_not_reset_the_chain() -> Result<(), Box<dyn Error>> {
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
        continuity.len() >= 3,
        "expected three windows, got {}",
        continuity.len()
    );

    // The third window is the one the overlapping record reaches into. It is
    // contiguous with the second, because windows are contiguous by
    // construction, and every stage says so.
    for (index, window) in continuity.iter().enumerate().take(3).skip(1) {
        assert!(
            matches!(window.health, HealthContinuity::Continuous),
            "health reset at window {index}: {:?}",
            window.health
        );
        assert!(
            matches!(window.correction, ResponseCorrectionContinuity::Continuous),
            "response correction reset at window {index}: {:?}",
            window.correction
        );
        assert!(
            matches!(window.resampling, ResamplingContinuity::Continuous),
            "resampling reset at window {index}: {:?}",
            window.resampling
        );
    }
    Ok(())
}

/// A duplicated record changes nothing about the output.
///
/// The companion to the test above, and the reason first-owner ownership is
/// worth having: the stream carrying the duplicate produces the same numbers,
/// sample for sample, as the stream without it. It used to be compared against
/// a *fresh* stream, because the overlap discarded state; now it is compared
/// against the contiguous stream covering the same instants, and the fresh
/// stream is kept as the control that shows history still matters.
#[test]
fn output_after_an_overlap_matches_a_stream_without_the_duplicate() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(500);

    let with_duplicate = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &OVERLAP_SPANS,
        "session-a",
        1,
    )?;
    let without_duplicate = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &OVERLAP_WITHOUT_DUPLICATE_SPANS,
        "session-b",
        500,
    )?;
    let fresh = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &OVERLAP_TAIL_SPANS,
        "session-c",
        900,
    )?;

    let (_, duplicated_output) = run_chain_with_continuity(&with_duplicate)?;
    let (_, plain_output) = run_chain_with_continuity(&without_duplicate)?;
    let (_, fresh_output) = run_chain_with_continuity(&fresh)?;
    assert_chain_is_productive(&duplicated_output, CHANNELS.len());
    assert_chain_is_productive(&plain_output, CHANNELS.len());
    assert_chain_is_productive(&fresh_output, CHANNELS.len());

    // Control: a stream that starts later reaches the same tail with different
    // state, so the equality below is not something any two runs would satisfy.
    let mut fresh_differs = false;
    for (source, fresh_values) in &fresh_output {
        let combined = &plain_output[source];
        let tail = &combined[combined.len() - fresh_values.len()..];
        if tail
            .iter()
            .zip(fresh_values.iter())
            .any(|(carried, fresh)| (carried - fresh).abs() > f64::EPSILON * 16.0)
        {
            fresh_differs = true;
            break;
        }
    }
    assert!(
        fresh_differs,
        "a stream with history produced the same tail as a fresh stream; the \
         equality below cannot demonstrate that the duplicate was absorbed"
    );

    for (source, expected_values) in &plain_output {
        let actual = &duplicated_output[source];
        assert_eq!(
            actual.len(),
            expected_values.len(),
            "{source}: the duplicate changed how many samples reached the output"
        );
        for (index, (actual, expected)) in actual.iter().zip(expected_values.iter()).enumerate() {
            assert!(
                (actual - expected).abs() <= f64::EPSILON * 16.0,
                "{source}: sample {index} differs from the stream without the \
                 duplicate: {actual:.17e} against {expected:.17e}"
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

/// One channel epoch with an explicit validity window and total sensitivity.
///
/// Stage gains are kept consistent with the reported total: stage one is fixed
/// at 2 and stage two carries the remainder, so a changed sensitivity is a
/// coherent instrument change rather than a contradiction the admission
/// boundary would reject for an unrelated reason.
fn epoch_xml(channel: &str, start: &str, end: Option<&str>, sensitivity: f64) -> String {
    let (azimuth, dip) = match channel {
        "HHZ" => (0.0, -90.0),
        "HHN" => (0.0, 0.0),
        "HHE" => (90.0, 0.0),
        _ => (0.0, 0.0),
    };
    let end_attribute = end.map_or_else(String::new, |value| format!(r#" endDate="{value}""#));
    let second_stage_gain = sensitivity / 2.0;
    format!(
        r#"<Channel code="{channel}" locationCode="00" startDate="{start}"{end_attribute}>
  <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip>
  <SampleRate>100</SampleRate>
  <Response>
    <InstrumentSensitivity><Value>{sensitivity}</Value><Frequency>10</Frequency>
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
    </PolesZeros><StageGain><Value>{second_stage_gain}</Value><Frequency>10</Frequency></StageGain></Stage>
  </Response>
</Channel>"#
    )
}

pub(crate) fn admit_test_document(
    document: &str,
    session: &str,
) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("chain-metadata-provider")?,
        EndpointId::new("chain-metadata-endpoint")?,
        TransportSessionId::new(session)?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
        "https://example.invalid/stationxml",
    )?;
    Ok(admit_stationxml(
        document.as_bytes(),
        provenance,
        StationXmlLimits::default(),
    )?)
}

fn document_for(channels: String, station: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>chain-metadata</Source>
  <Created>2026-08-14T00:00:00Z</Created>
  <Network code="XF" startDate="2026-01-01T00:00:00Z">
    <Station code="{station}" startDate="2026-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>ChainMetadata</Name></Site>{channels}
    </Station>
  </Network>
</FDSNStationXML>"#
    )
}

/// The wall-clock instant where the second epoch begins.
///
/// [`crate::chain_invariance_tests`] places sample 0 at 01:02:03 on a 100 Hz
/// grid, so sample index 200 is exactly 01:02:05.
const EPOCH_BOUNDARY: &str = "2026-08-14T01:02:05Z";
pub(crate) const FIRST_EPOCH_SENSITIVITY: f64 = 2000.0;
const SECOND_EPOCH_SENSITIVITY: f64 = 4000.0;

/// Two epochs per channel, differing only in total sensitivity.
fn two_epoch_snapshot(station: &str) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    let channels = CHANNELS
        .iter()
        .map(|channel| {
            format!(
                "{}{}",
                epoch_xml(
                    channel,
                    "2026-08-14T01:02:03Z",
                    Some(EPOCH_BOUNDARY),
                    FIRST_EPOCH_SENSITIVITY
                ),
                epoch_xml(channel, EPOCH_BOUNDARY, None, SECOND_EPOCH_SENSITIVITY)
            )
        })
        .collect::<Vec<_>>()
        .join("");
    admit_test_document(&document_for(channels, station), "two-epoch-session")
}

/// One open-ended epoch at the given sensitivity, covering the whole test span.
pub(crate) fn single_epoch_snapshot(
    station: &str,
    sensitivity: f64,
) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    let channels = CHANNELS
        .iter()
        .map(|channel| epoch_xml(channel, "2026-08-14T01:02:03Z", None, sensitivity))
        .collect::<Vec<_>>()
        .join("");
    admit_test_document(&document_for(channels, station), "single-epoch-session")
}

/// Spans crossing the epoch boundary at sample index 200.
const EPOCH_SPANS: [(usize, usize); 4] = [(0, 100), (100, 100), (200, 100), (300, 100)];
/// The post-boundary spans alone.
const EPOCH_TAIL_SPANS: [(usize, usize); 2] = [(200, 100), (300, 100)];

#[test]
fn a_metadata_epoch_change_resets_every_composed_stage() -> Result<(), Box<dyn Error>> {
    let metadata = two_epoch_snapshot("CHN01")?;
    let waveform = source_waveform(500);
    let records = records_at_spans(&metadata, "CHN01", &waveform, &EPOCH_SPANS, "session-a", 1)?;
    let (continuity, output) = run_chain_with_continuity(&records)?;

    assert_chain_is_productive(&output, CHANNELS.len());
    assert!(
        continuity.len() >= 4,
        "expected four windows, got {}",
        continuity.len()
    );

    // Premise: the records are contiguous in time, so any reset at window two is
    // attributable to the metadata epoch rather than to a gap or overlap.
    assert!(
        matches!(continuity[1].health, HealthContinuity::Continuous),
        "second window was not continuous: {:?}",
        continuity[1].health
    );

    // Window three is the first to fall in the second epoch. Response correction
    // is the stage that matters most: it holds the instrument model, and a stage
    // that silently continued would apply the previous epoch's sensitivity to
    // the new epoch's counts.
    let after_epoch = &continuity[2];
    // Assert the reason, not merely that something reset. A reset attributed to
    // a gap, a rate change, or a session change would satisfy `Reset { .. }`
    // while meaning the epoch transition itself went unnoticed.
    let correction_reasons = match &after_epoch.correction {
        ResponseCorrectionContinuity::Reset { reasons } => Some(reasons),
        _ => None,
    };
    assert!(
        correction_reasons.is_some_and(|reasons| {
            reasons.contains(&ResponseCorrectionResetReason::MetadataEpochChanged)
        }),
        "response correction did not reset with MetadataEpochChanged: {:?}",
        after_epoch.correction
    );
    assert!(
        matches!(after_epoch.health, HealthContinuity::Reset { .. }),
        "health did not reset at the epoch change: {:?}",
        after_epoch.health
    );
    assert!(
        matches!(after_epoch.resampling, ResamplingContinuity::Reset { .. }),
        "resampling did not reset at the epoch change: {:?}",
        after_epoch.resampling
    );

    // Recovery: the window after the transition is continuous again.
    let recovered = continuity
        .get(3)
        .ok_or("expected a fourth window after the epoch change")?;
    assert!(
        matches!(recovered.health, HealthContinuity::Continuous),
        "health stayed reset after the epoch change: {:?}",
        recovered.health
    );
    Ok(())
}

#[test]
fn a_changed_epoch_applies_the_new_sensitivity_and_not_the_old() -> Result<(), Box<dyn Error>> {
    let waveform = source_waveform(500);

    // The stream that crosses the boundary.
    let crossing_metadata = two_epoch_snapshot("CHN01")?;
    let crossing = records_at_spans(
        &crossing_metadata,
        "CHN01",
        &waveform,
        &EPOCH_SPANS,
        "session-a",
        1,
    )?;
    let (_, crossing_output) = run_chain_with_continuity(&crossing)?;
    assert_chain_is_productive(&crossing_output, CHANNELS.len());

    // What the post-boundary samples should look like: the same counts under a
    // stream that only ever knew the second epoch's sensitivity.
    let new_metadata = single_epoch_snapshot("CHN01", SECOND_EPOCH_SENSITIVITY)?;
    let under_new = records_at_spans(
        &new_metadata,
        "CHN01",
        &waveform,
        &EPOCH_TAIL_SPANS,
        "session-b",
        500,
    )?;
    let (_, new_output) = run_chain_with_continuity(&under_new)?;
    assert_chain_is_productive(&new_output, CHANNELS.len());

    // What they would look like if the stale epoch were carried across the
    // boundary. This is the failure this test exists to catch: the values stay
    // finite, ordinary, and plausible, and are wrong by the sensitivity ratio.
    let stale_metadata = single_epoch_snapshot("CHN01", FIRST_EPOCH_SENSITIVITY)?;
    let under_stale = records_at_spans(
        &stale_metadata,
        "CHN01",
        &waveform,
        &EPOCH_TAIL_SPANS,
        "session-c",
        900,
    )?;
    let (_, stale_output) = run_chain_with_continuity(&under_stale)?;
    assert_chain_is_productive(&stale_output, CHANNELS.len());

    // Premise: the two sensitivities must actually produce different physical
    // values, or neither comparison below distinguishes anything.
    let mut sensitivities_differ = false;
    for (source, new_values) in &new_output {
        let stale_values = &stale_output[source];
        if new_values
            .iter()
            .zip(stale_values.iter())
            .any(|(new, stale)| (new - stale).abs() > f64::EPSILON * 16.0)
        {
            sensitivities_differ = true;
            break;
        }
    }
    assert!(
        sensitivities_differ,
        "the two epoch sensitivities produced identical physical values; this \
         test cannot distinguish a correct epoch switch from a stale one"
    );

    for (source, new_values) in &new_output {
        let combined = &crossing_output[source];
        assert!(
            combined.len() > new_values.len(),
            "{source}: crossing run should contain pre-boundary output as well as the tail"
        );
        let tail = &combined[combined.len() - new_values.len()..];
        let stale_values = &stale_output[source];

        for (index, (actual, expected)) in tail.iter().zip(new_values.iter()).enumerate() {
            assert!(
                (actual - expected).abs() <= f64::EPSILON * 16.0,
                "{source}: post-boundary sample {index} does not match the new epoch: \
                 {actual:.17e} against {expected:.17e}"
            );
        }

        // And explicitly not the stale model, so a failure names the defect.
        let matches_stale = tail
            .iter()
            .zip(stale_values.iter())
            .all(|(actual, stale)| (actual - stale).abs() <= f64::EPSILON * 16.0);
        assert!(
            !matches_stale,
            "{source}: post-boundary output matches the previous epoch's \
             sensitivity; the superseded instrument model was carried across the \
             epoch boundary"
        );
    }
    Ok(())
}

/// Spans delivered under the first transport session.
const SESSION_FIRST_SPANS: [(usize, usize); 2] = [(0, 100), (100, 100)];
/// Spans delivered under the second session, contiguous in time with the first.
const SESSION_SECOND_SPANS: [(usize, usize); 2] = [(200, 100), (300, 100)];

/// Records spanning a transport session change with no break in the sample grid.
///
/// This is what a reconnect-and-resume produces: the provider hands back a
/// stream that continues exactly where the previous connection stopped, under a
/// new session identity.
fn session_change_records(
    metadata: &AdmittedStationXmlSnapshot,
) -> Result<Vec<Arc<NormalizedWaveformRecord>>, Box<dyn Error>> {
    let waveform = source_waveform(500);
    let mut records = records_at_spans(
        metadata,
        "CHN01",
        &waveform,
        &SESSION_FIRST_SPANS,
        "session-a",
        1,
    )?;
    records.extend(records_at_spans(
        metadata,
        "CHN01",
        &waveform,
        &SESSION_SECOND_SPANS,
        "session-b",
        500,
    )?);
    Ok(records)
}

#[test]
fn a_session_change_resets_on_provenance_alone_with_the_time_grid_intact()
-> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let records = session_change_records(&metadata)?;
    let (continuity, output) = run_chain_with_continuity(&records)?;

    assert_chain_is_productive(&output, CHANNELS.len());
    assert!(
        continuity.len() >= 4,
        "expected four windows, got {}",
        continuity.len()
    );

    // Premise: the second window shares the first window's session, so a reset
    // at the third is attributable to the session identity alone.
    assert!(
        matches!(continuity[1].health, HealthContinuity::Continuous),
        "second window was not continuous: {:?}",
        continuity[1].health
    );

    let after_session = &continuity[2];
    let reasons = match &after_session.correction {
        ResponseCorrectionContinuity::Reset { reasons } => Some(reasons),
        _ => None,
    };
    assert!(
        reasons.is_some_and(|reasons| {
            reasons.contains(&ResponseCorrectionResetReason::TransportSessionChanged)
        }),
        "response correction did not reset with TransportSessionChanged: {:?}",
        after_session.correction
    );

    // The records are contiguous across the session boundary, so no timing
    // reason may appear. A spurious gap or overlap here would mean the session
    // change had corrupted the time accounting rather than only the provenance.
    let timing_reason = reasons.and_then(|reasons| {
        reasons
            .iter()
            .find(|reason| {
                matches!(
                    reason,
                    ResponseCorrectionResetReason::Gap { .. }
                        | ResponseCorrectionResetReason::Overlap { .. }
                )
            })
            .cloned()
    });
    assert!(
        timing_reason.is_none(),
        "a session change produced a spurious timing reason {timing_reason:?}; \
         the sample grid was contiguous across the boundary"
    );
    Ok(())
}

#[test]
fn output_after_a_session_change_matches_a_fresh_stream() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(500);

    let crossing = session_change_records(&metadata)?;
    let (_, crossing_output) = run_chain_with_continuity(&crossing)?;
    assert_chain_is_productive(&crossing_output, CHANNELS.len());

    let fresh = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &SESSION_SECOND_SPANS,
        "session-b",
        500,
    )?;
    let (_, fresh_output) = run_chain_with_continuity(&fresh)?;
    assert_chain_is_productive(&fresh_output, CHANNELS.len());

    // Control: the identical spans delivered under one unbroken session. State
    // carries there, so its tail must differ from the fresh stream. Without this
    // the equality below would not distinguish a session reset from a chain that
    // simply never carries state.
    let single_session = records_at_spans(
        &metadata,
        "CHN01",
        &waveform,
        &[
            SESSION_FIRST_SPANS[0],
            SESSION_FIRST_SPANS[1],
            SESSION_SECOND_SPANS[0],
            SESSION_SECOND_SPANS[1],
        ],
        "session-a",
        900,
    )?;
    let (_, control_output) = run_chain_with_continuity(&single_session)?;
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
        "an unbroken session produced the same tail as a fresh stream; the \
         session comparison below cannot demonstrate that a reset occurred"
    );

    for (source, fresh_values) in &fresh_output {
        let combined = &crossing_output[source];
        assert!(
            combined.len() > fresh_values.len(),
            "{source}: crossing run should contain pre-change output as well as the tail"
        );
        let tail = &combined[combined.len() - fresh_values.len()..];
        for (index, (actual, expected)) in tail.iter().zip(fresh_values.iter()).enumerate() {
            assert!(
                (actual - expected).abs() <= f64::EPSILON * 16.0,
                "{source}: post-session sample {index} carried state across the \
                 session change: {actual:.17e} against a fresh stream's {expected:.17e}"
            );
        }
    }
    Ok(())
}
