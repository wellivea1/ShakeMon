//! Whole-chain metamorphic invariance for the DSP Gate A consumed path.
//!
//! Existing module tests establish that individual stages match SciPy or an
//! analytical oracle for a chosen input. Document 10 section 3.1 records the
//! remaining risk directly: a module can be locally correct while the composed
//! chain is wrong. These tests exercise the properties that require no external
//! reference and that a per-module test cannot express, because they compare one
//! chain execution against another rather than against an expected value.
//!
//! Two depths of the representation a detector consumes are covered:
//!
//! ```text
//! miniSEED bytes -> admitted record -> StationXML epoch join -> typed physical
//!   -> component assembly -> causal health -> causal passband
//!   -> component assembly -> causal health -> response correction
//!        -> causal resampling -> canonical Z/N/E orientation
//! ```
//!
//! Each test varies exactly one thing that must not matter — record boundaries,
//! unrelated station traffic, or the presence of later data — and asserts the
//! resulting sample sequence is unchanged.
//!
//! Every test asserts its own premise before asserting invariance, because an
//! empty or station-independent result would satisfy an equality check for the
//! wrong reason. Both packetization tests were verified to fail against an
//! injected mid-stream state reset: the passband test localizes to the first
//! record boundary, and the oriented test to the corresponding decimated sample.

use std::{collections::BTreeMap, error::Error, sync::Arc};

use eew_capture::CaptureReceipt;
use eew_domain::{
    EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata, RecordIdentity,
    RecordSequence, ServerReceiptTimestamp, SourceIdentity, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    AdmittedStationXmlSnapshot, MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance,
    admit_miniseed, admit_stationxml,
};
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};

use crate::{
    CanonicalOrientationAnalyzer, CanonicalOrientationConfig, CanonicalZneVector,
    CausalPassbandAnalyzer, CausalPassbandConfig, CausalResamplingAnalyzer, CausalResamplingConfig,
    CausalResponseCorrectionAnalyzer, ComponentAssembler, ComponentAssemblyConfig,
    NormalizedWaveformRecord, WaveformHealthAnalyzer, WaveformHealthConfig,
    normalization::normalize_admitted_waveform,
};

const SAMPLE_RATE_HZ: f64 = 100.0;
const SAMPLE_PERIOD_NANOS: u64 = 10_000_000;
pub(crate) const CHANNELS: [&str; 3] = ["HHZ", "HHN", "HHE"];

/// One channel's complete chain output, keyed by canonical source identity.
///
/// Values are concatenated across every emitted window in emission order, so a
/// difference in how many windows a packetization produces does not by itself
/// register as a difference. Only the resulting sample sequence and its length
/// are compared.
pub(crate) type ChainOutput = BTreeMap<String, Vec<f64>>;

/// A deterministic waveform with a quiet lead-in and one impulsive onset.
///
/// The onset matters: a filter state defect is far more visible across a
/// transient than across stationary noise, and the onset is the feature a
/// detector is being built to find.
pub(crate) fn source_waveform(sample_count: usize) -> Vec<i32> {
    let onset = sample_count / 3;
    (0..sample_count)
        .map(|index| {
            let noise = match index % 7 {
                0 => 3,
                1 => -2,
                2 => 1,
                3 => -4,
                4 => 2,
                5 => -1,
                _ => 0,
            };
            if index < onset {
                noise
            } else {
                let decay = i32::try_from(sample_count - index)
                    .expect("test waveform length must fit in i32");
                noise + decay * 5 + 400
            }
        })
        .collect()
}

fn channel_xml(channel: &str) -> String {
    let (azimuth, dip) = match channel {
        "HHZ" => (0.0, -90.0),
        "HHN" => (0.0, 0.0),
        "HHE" => (90.0, 0.0),
        _ => (0.0, 0.0),
    };
    format!(
        r#"<Channel code="{channel}" locationCode="00" startDate="2026-08-14T01:02:03Z">
  <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip>
  <SampleRate>{SAMPLE_RATE_HZ}</SampleRate>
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
}

pub(crate) fn snapshot(station: &str) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    let channels = CHANNELS.map(channel_xml).join("");
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>chain-invariance</Source>
  <Created>2026-08-14T00:00:00Z</Created>
  <Network code="XF" startDate="2026-01-01T00:00:00Z">
    <Station code="{station}" startDate="2026-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>ChainInvariance</Name></Site>{channels}
    </Station>
  </Network>
</FDSNStationXML>"#
    );
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("chain-invariance-provider")?,
        EndpointId::new("chain-invariance-endpoint")?,
        TransportSessionId::new("chain-invariance-session")?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
        "https://example.invalid/stationxml",
    )?;
    Ok(admit_stationxml(
        document.as_bytes(),
        provenance,
        StationXmlLimits::default(),
    )?)
}

/// Wall-clock start for a sample index on the fixed 100 Hz grid.
fn start_time(sample_index: usize) -> Result<NanoTime, Box<dyn Error>> {
    let offset_nanos = u64::try_from(sample_index)? * SAMPLE_PERIOD_NANOS;
    let nanosecond = u32::try_from(offset_nanos % 1_000_000_000)?;
    let absolute_second = 3 + offset_nanos / 1_000_000_000;
    let minute = 2 + absolute_second / 60;
    assert!(
        minute < 60,
        "test waveform must not cross an hour boundary; got minute {minute}"
    );
    Ok(NanoTime {
        year: 2026,
        day: 226,
        hour: 1,
        minute: u8::try_from(minute)?,
        second: u8::try_from(absolute_second % 60)?,
        nanosecond,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn normalized_record(
    metadata: &AdmittedStationXmlSnapshot,
    station: &str,
    channel: &str,
    first_sample_index: usize,
    samples: &[i32],
    sequence: u64,
    session: &str,
) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
    let record = MseedRecord::new_v3()
        .with_nslc("XF", station, "00", channel)
        .with_start_time(start_time(first_sample_index)?)
        .with_sample_rate(SAMPLE_RATE_HZ)
        .with_encoding(EncodingFormat::Int32)
        .with_samples(Samples::Int(samples.to_vec()));
    let bytes = encode(&record)?;
    let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())?;
    let subscription = format!("SEEDLINK:XF_{station}:00HH?.D");
    let raw_transport = RawRecordMetadata::new(
        RecordIdentity::new(
            ProviderId::new("waveform-provider")?,
            EndpointId::new("waveform-endpoint")?,
            TransportSessionId::new(session)?,
            SourceIdentity::new(&subscription, &subscription)?,
            RecordSequence::new(sequence)?,
        ),
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            1_786_669_324_000_000_000 + i64::try_from(sequence)?,
        )?),
        MonotonicTimestamp::from_nanos(sequence),
        EvidenceClass::SyntheticFaultInjection,
    );
    let receipt = CaptureReceipt {
        result_schema_version: "eew.capture.result/1",
        evidence_class: "synthetic_fault_injection",
        record_id: format!("{sequence:064x}"),
        chunk_id: format!("{:064x}", sequence + 10_000),
        payload_sha256: format!("{:064x}", sequence + 20_000),
        manifest_sha256: format!("{:064x}", sequence + 30_000),
        chunk_file: format!("{sequence}.eewc"),
        manifest_file: format!("{sequence}.eewm.json"),
        payload_size_bytes: u64::try_from(bytes.len())?,
    };
    Ok(Arc::new(normalize_admitted_waveform(
        admitted,
        raw_transport,
        receipt,
        &[metadata],
    )?))
}

/// Split a waveform into records according to a packetization plan.
///
/// Returns one record per channel per plan entry, ordered so that all three
/// components of a time span arrive before the next span begins — the ordering a
/// real SeedLink subscription produces.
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
        let slice = &waveform[first_sample_index..first_sample_index + length];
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
            sequence += 1;
        }
        first_sample_index += length;
    }
    Ok(records)
}

/// The shortest warmup the configuration permits, isolating streaming state
/// continuity from warmup accounting.
///
/// Warmup is a separate declared behavior with its own module tests. A long
/// warmup here would let a warmup difference mask or mimic a state-continuity
/// defect, which is the property these tests exist to detect. The floor is 1 ms,
/// a tenth of one sample at 100 Hz.
pub(crate) fn filter_config() -> Result<CausalPassbandConfig, Box<dyn Error>> {
    Ok(CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 64, 4_096)?)
}

pub(crate) fn assembler() -> Result<ComponentAssembler, Box<dyn Error>> {
    Ok(ComponentAssembler::new(ComponentAssemblyConfig::new(
        250_000_000,
        64,
        256,
        64,
        32,
        128,
        512,
    )?))
}

/// Run the consumed chain over an already-ordered record stream.
fn run_chain(records: &[Arc<NormalizedWaveformRecord>]) -> Result<ChainOutput, Box<dyn Error>> {
    let mut assembler = assembler()?;
    let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
    let mut filter = CausalPassbandAnalyzer::new(filter_config()?);
    let mut output: ChainOutput = BTreeMap::new();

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

    for window in &emitted {
        let health_summary = health.assess_window(window)?;
        let filtered = filter.process_window(window, &health_summary)?;
        for channel in filtered.channels() {
            let source = channel.summary().canonical_source.clone();
            let values = channel
                .filtered()
                .map(|samples| samples.values().to_vec())
                .unwrap_or_default();
            output.entry(source).or_default().extend(values);
        }
    }
    Ok(output)
}

pub(crate) fn assert_chain_outputs_match(left: &ChainOutput, right: &ChainOutput, context: &str) {
    assert_eq!(
        left.keys().collect::<Vec<_>>(),
        right.keys().collect::<Vec<_>>(),
        "{context}: canonical source set differs"
    );
    for (source, left_values) in left {
        let right_values = &right[source];
        assert_eq!(
            left_values.len(),
            right_values.len(),
            "{context}: {source} produced {} samples versus {}",
            left_values.len(),
            right_values.len()
        );
        for (index, (left_value, right_value)) in
            left_values.iter().zip(right_values.iter()).enumerate()
        {
            assert!(
                (left_value - right_value).abs() <= f64::EPSILON * 16.0,
                "{context}: {source} sample {index} differs: {left_value:.17e} versus {right_value:.17e}"
            );
        }
    }
}

/// The chain must produce output. A silently empty result would let every
/// invariance assertion below pass vacuously.
pub(crate) fn assert_chain_is_productive(output: &ChainOutput, expected_sources: usize) {
    assert_eq!(
        output.len(),
        expected_sources,
        "chain produced {} canonical sources, expected {expected_sources}",
        output.len()
    );
    for (source, values) in output {
        assert!(
            !values.is_empty(),
            "{source} produced no filtered samples; the invariance tests would be vacuous"
        );
    }
}

#[test]
fn record_boundaries_do_not_change_filtered_output() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(300);

    let plans: [&[usize]; 4] = [
        &[300],
        &[100, 100, 100],
        &[50, 150, 100],
        &[25, 25, 50, 100, 100],
    ];

    let mut baseline: Option<ChainOutput> = None;
    for plan in plans {
        let records = records_for_plan(&metadata, "CHN01", &waveform, plan, "session-a", 1)?;
        let output = run_chain(&records)?;
        assert_chain_is_productive(&output, CHANNELS.len());
        match &baseline {
            None => baseline = Some(output),
            Some(expected) => assert_chain_outputs_match(
                expected,
                &output,
                &format!("packetization {plan:?} against baseline [300]"),
            ),
        }
    }
    Ok(())
}

#[test]
fn unrelated_station_traffic_does_not_change_filtered_output() -> Result<(), Box<dyn Error>> {
    let metadata_one = snapshot("CHN01")?;
    let metadata_two = snapshot("CHN02")?;
    let waveform = source_waveform(200);
    let plan: &[usize] = &[50, 50, 50, 50];

    let alone = records_for_plan(&metadata_one, "CHN01", &waveform, plan, "session-a", 1)?;
    let isolated = run_chain(&alone)?;
    assert_chain_is_productive(&isolated, CHANNELS.len());

    // A second station with a different waveform, interleaved record by record.
    let other_waveform: Vec<i32> = source_waveform(200).iter().map(|value| -value).collect();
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
    let mixed = run_chain(&interleaved)?;
    assert_chain_is_productive(&mixed, CHANNELS.len() * 2);

    let mixed_first_station: ChainOutput = mixed
        .iter()
        .filter(|(source, _)| source.contains("CHN01"))
        .map(|(source, values)| (source.clone(), values.clone()))
        .collect();
    let mixed_second_station: ChainOutput = mixed
        .iter()
        .filter(|(source, _)| source.contains("CHN02"))
        .map(|(source, values)| (source.clone(), values.clone()))
        .collect();

    // Prove the test's own premise before relying on it: the two stations must
    // actually produce different output. If the chain were station-independent,
    // or if CHN02 were silently dropped, the invariance assertion below would
    // hold for the wrong reason.
    assert_eq!(mixed_first_station.len(), CHANNELS.len());
    assert_eq!(mixed_second_station.len(), CHANNELS.len());
    let first_values = mixed_first_station.values().next().expect("CHN01 channel");
    let second_values = mixed_second_station.values().next().expect("CHN02 channel");
    assert_eq!(
        first_values.len(),
        second_values.len(),
        "stations were fed equal-length waveforms"
    );
    assert!(
        first_values
            .iter()
            .zip(second_values.iter())
            .any(|(first, second)| (first - second).abs() > 1.0),
        "CHN01 and CHN02 produced indistinguishable output; the isolation \
         assertion would pass vacuously"
    );

    assert_chain_outputs_match(
        &isolated,
        &mixed_first_station,
        "station CHN01 with interleaved CHN02 traffic",
    );
    Ok(())
}

#[test]
fn appending_later_records_does_not_change_earlier_output() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(300);

    let prefix_plan: &[usize] = &[100];
    let prefix_records = records_for_plan(
        &metadata,
        "CHN01",
        &waveform[..100],
        prefix_plan,
        "session-a",
        1,
    )?;
    let prefix_output = run_chain(&prefix_records)?;
    assert_chain_is_productive(&prefix_output, CHANNELS.len());

    let full_plan: &[usize] = &[100, 100, 100];
    let full_records = records_for_plan(&metadata, "CHN01", &waveform, full_plan, "session-a", 1)?;
    let full_output = run_chain(&full_records)?;
    assert_chain_is_productive(&full_output, CHANNELS.len());

    // Every sample emitted for the prefix must still hold, unchanged, once later
    // records exist. A causal chain may add samples; it may not revise them.
    for (source, prefix_values) in &prefix_output {
        let full_values = &full_output[source];
        assert!(
            full_values.len() >= prefix_values.len(),
            "{source}: continued stream produced fewer samples than its own prefix"
        );
        for (index, prefix_value) in prefix_values.iter().enumerate() {
            let full_value = full_values[index];
            assert!(
                (prefix_value - full_value).abs() <= f64::EPSILON * 16.0,
                "{source}: sample {index} changed when later records arrived: \
                 {prefix_value:.17e} became {full_value:.17e}"
            );
        }
    }
    Ok(())
}

/// The deeper consumed path: response correction, causal resampling to 50 Hz,
/// and canonical Z/N/E orientation.
///
/// Gate A names this representation explicitly when a candidate uses
/// three-component evidence. The resampler is the stage most exposed to a
/// packetization defect, because a decimation grid that anchors to record
/// starts rather than to absolute time would still look correct in any
/// single-record test.
fn run_oriented_chain(
    records: &[Arc<NormalizedWaveformRecord>],
) -> Result<Vec<CanonicalZneVector>, Box<dyn Error>> {
    let mut assembler = assembler()?;
    let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
    let mut correction = CausalResponseCorrectionAnalyzer::new(filter_config()?);
    let mut resampler =
        CausalResamplingAnalyzer::new(CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)?);
    let mut orientation = CanonicalOrientationAnalyzer::new(CanonicalOrientationConfig::bounded());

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

    let mut canonical = Vec::new();
    for window in &emitted {
        let health_summary = health.assess_window(window)?;
        let corrected = correction.process_window(window, &health_summary)?;
        let resampled = resampler.process_window(&corrected)?;
        let oriented = orientation.process_window(&resampled)?;
        if let Some(samples) = oriented.canonical() {
            canonical.extend_from_slice(samples.values());
        }
    }
    Ok(canonical)
}

#[test]
fn record_boundaries_do_not_change_canonical_three_component_output() -> Result<(), Box<dyn Error>>
{
    let metadata = snapshot("CHN01")?;
    let waveform = source_waveform(400);

    let plans: [&[usize]; 4] = [
        &[400],
        &[200, 200],
        &[100, 100, 100, 100],
        &[40, 60, 100, 100, 100],
    ];

    let mut baseline: Option<Vec<CanonicalZneVector>> = None;
    for plan in plans {
        let records = records_for_plan(&metadata, "CHN01", &waveform, plan, "session-a", 1)?;
        let canonical = run_oriented_chain(&records)?;
        assert!(
            !canonical.is_empty(),
            "packetization {plan:?} produced no canonical vectors; \
             the comparison below would be vacuous"
        );
        match &baseline {
            None => baseline = Some(canonical),
            Some(expected) => {
                assert_eq!(
                    expected.len(),
                    canonical.len(),
                    "packetization {plan:?} produced {} canonical vectors against baseline {}",
                    canonical.len(),
                    expected.len()
                );
                for (index, (left, right)) in expected.iter().zip(canonical.iter()).enumerate() {
                    for (axis, left_value, right_value) in [
                        ("z_up", left.z_up, right.z_up),
                        ("north", left.north, right.north),
                        ("east", left.east, right.east),
                    ] {
                        assert!(
                            (left_value - right_value).abs() <= f64::EPSILON * 16.0,
                            "packetization {plan:?}: canonical vector {index} axis {axis} \
                             differs: {left_value:.17e} versus {right_value:.17e}"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}
