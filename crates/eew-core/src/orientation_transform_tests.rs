use std::{error::Error, f64::consts::PI, sync::Arc};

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
    AssembledComponentWindow, CanonicalOrientationAnalyzer, CanonicalOrientationAvailability,
    CanonicalOrientationConfig, CanonicalOrientationDesign, CanonicalOrientationError,
    CanonicalOrientationUnavailableReason, CausalPassbandConfig, CausalResamplingAnalyzer,
    CausalResamplingComponentWindow, CausalResamplingConfig, CausalResponseCorrectionAnalyzer,
    CommonModeCauseAttribution, ComponentAssembler, ComponentAssemblyConfig,
    ComponentCoherenceAnalyzer, ComponentCoherenceAvailability, ComponentCoherenceAxis,
    ComponentCoherenceConfig, ComponentCoherenceContinuity, ComponentCoherenceError,
    ComponentCoherenceResetReason, ComponentCoherenceUnavailableReason,
    ComponentCoherenceUseRecommendation, HealthDependencyIdentity,
    InfrastructureIndependenceAssessment, OrientationInputRowHandedness,
    OrientationMetadataUncertainty, OrientationMetadataUncertaintyReason,
    RegisteredStationPathExposure, ResamplingContinuity, SharedInfrastructureDependency,
    SharedInfrastructureDependencyKind, StationHealthRegistration,
    StationProviderHealthAggregationAnalyzer, StationProviderHealthAggregationConfig,
    StationProviderHealthAggregationError, WaveformHealthAnalyzer, WaveformHealthConfig,
    WaveformHealthLevel, normalization::normalize_admitted_waveform,
};

#[derive(Clone, Copy)]
struct AxisSpec {
    channel: &'static str,
    azimuth_degrees: f64,
    dip_degrees: f64,
}

struct RecordSpec {
    channel: &'static str,
    second: u8,
    nanosecond: u32,
    samples: Vec<f64>,
    sequence: u64,
}

const IDENTITY_AXES: [AxisSpec; 3] = [
    AxisSpec {
        channel: "HH1",
        azimuth_degrees: 0.0,
        dip_degrees: -90.0,
    },
    AxisSpec {
        channel: "HH2",
        azimuth_degrees: 0.0,
        dip_degrees: 0.0,
    },
    AxisSpec {
        channel: "HH3",
        azimuth_degrees: 90.0,
        dip_degrees: 0.0,
    },
];

const HORIZONTAL_ROTATION_AXES: [AxisSpec; 3] = [
    AxisSpec {
        channel: "HH1",
        azimuth_degrees: 0.0,
        dip_degrees: -90.0,
    },
    AxisSpec {
        channel: "HH2",
        azimuth_degrees: 30.0,
        dip_degrees: 0.0,
    },
    AxisSpec {
        channel: "HH3",
        azimuth_degrees: 120.0,
        dip_degrees: 0.0,
    },
];

const OBLIQUE_AXES: [AxisSpec; 3] = [
    AxisSpec {
        channel: "HH1",
        azimuth_degrees: 45.0,
        dip_degrees: -35.264_389_682_754_654,
    },
    AxisSpec {
        channel: "HH2",
        azimuth_degrees: 0.0,
        dip_degrees: 45.0,
    },
    AxisSpec {
        channel: "HH3",
        azimuth_degrees: 116.565_051_177_077_99,
        dip_degrees: 24.094_842_552_110_702,
    },
];

fn orientation_pairs(specs: &[AxisSpec; 3]) -> [(f64, f64); 3] {
    specs.map(|spec| (spec.azimuth_degrees, spec.dip_degrees))
}

fn assert_close(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "actual {actual:.17e}, expected {expected:.17e}, tolerance {tolerance:.3e}"
    );
}

fn apply_rows(rows: [[f64; 3]; 3], canonical: [f64; 3]) -> [f64; 3] {
    rows.map(|row| row[0] * canonical[0] + row[1] * canonical[1] + row[2] * canonical[2])
}

#[test]
fn configuration_geometry_and_nonfinite_contracts_fail_closed() -> Result<(), Box<dyn Error>> {
    assert!(matches!(
        CanonicalOrientationConfig::new(0.0, 10.0, 10),
        Err(CanonicalOrientationError::InvalidConfig { .. })
    ));
    assert!(matches!(
        CanonicalOrientationConfig::new(0.1, 0.9, 10),
        Err(CanonicalOrientationError::InvalidConfig { .. })
    ));
    assert!(matches!(
        CanonicalOrientationConfig::new(0.1, 10.0, 0),
        Err(CanonicalOrientationError::InvalidConfig { .. })
    ));

    let config = CanonicalOrientationConfig::bounded();
    assert!(matches!(
        CanonicalOrientationDesign::for_stationxml(
            config,
            [(360.0, 0.0), (0.0, -90.0), (90.0, 0.0)]
        ),
        Err(CanonicalOrientationUnavailableReason::InvalidAzimuth { .. })
    ));
    assert!(matches!(
        CanonicalOrientationDesign::for_stationxml(config, [(0.0, -91.0), (0.0, 0.0), (90.0, 0.0)]),
        Err(CanonicalOrientationUnavailableReason::InvalidDip { .. })
    ));
    assert!(matches!(
        CanonicalOrientationDesign::for_stationxml(
            config,
            [(0.0, 0.0), (0.001, 0.0), (0.0, -90.0)]
        ),
        Err(CanonicalOrientationUnavailableReason::SingularGeometry { .. })
    ));

    let strict_condition = CanonicalOrientationConfig::new(0.1, 1.1, 32)?;
    assert!(matches!(
        CanonicalOrientationDesign::for_stationxml(
            strict_condition,
            orientation_pairs(&HORIZONTAL_ROTATION_AXES)
        ),
        Err(CanonicalOrientationUnavailableReason::IllConditionedGeometry { .. })
    ));

    let identity =
        CanonicalOrientationDesign::for_stationxml(config, orientation_pairs(&IDENTITY_AXES))?;
    assert!(matches!(
        identity.transform_vector([f64::NAN, 0.0, 0.0]),
        Err(CanonicalOrientationError::NonFiniteInput { row_index: 0, .. })
    ));
    Ok(())
}

#[test]
fn identity_rotation_oblique_permutation_sign_and_norm_are_analytical() -> Result<(), Box<dyn Error>>
{
    let config = CanonicalOrientationConfig::bounded();
    let identity =
        CanonicalOrientationDesign::for_stationxml(config, orientation_pairs(&IDENTITY_AXES))?;
    assert_eq!(
        identity.summary().direction_cosine_rows_zne,
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
    );
    let expected = [2.0, -3.0, 4.0];
    let transformed = identity.transform_vector(expected)?;
    assert_eq!(transformed.z_up, expected[0]);
    assert_eq!(transformed.north, expected[1]);
    assert_eq!(transformed.east, expected[2]);

    for specs in [&HORIZONTAL_ROTATION_AXES, &OBLIQUE_AXES] {
        let design = CanonicalOrientationDesign::for_stationxml(config, orientation_pairs(specs))?;
        let sensor = apply_rows(design.summary().direction_cosine_rows_zne, expected);
        let actual = design.transform_vector(sensor)?;
        assert_close(actual.z_up, expected[0], 2.0e-14);
        assert_close(actual.north, expected[1], 2.0e-14);
        assert_close(actual.east, expected[2], 2.0e-14);
        let input_norm = sensor.into_iter().map(|value| value * value).sum::<f64>();
        let output_norm =
            actual.z_up * actual.z_up + actual.north * actual.north + actual.east * actual.east;
        assert_close(output_norm, input_norm, 5.0e-14);
        assert_eq!(
            design.summary().metadata_orientation_uncertainty,
            OrientationMetadataUncertainty::Unavailable {
                reason: OrientationMetadataUncertaintyReason::CurrentAdmissionDoesNotRetainAzimuthDipErrorAttributes
            }
        );
        assert!(!design.summary().channel_labels_used_for_direction);
    }

    let permuted_and_signed =
        CanonicalOrientationDesign::for_stationxml(config, [(90.0, 0.0), (0.0, 90.0), (0.0, 0.0)])?;
    let actual = permuted_and_signed.transform_vector([expected[2], -expected[0], expected[1]])?;
    assert_eq!(actual.z_up, expected[0]);
    assert_eq!(actual.north, expected[1]);
    assert_eq!(actual.east, expected[2]);
    assert_eq!(
        permuted_and_signed.summary().input_row_handedness,
        OrientationInputRowHandedness::Negative
    );

    let impulse = identity.transform_vector([1.0, 0.0, 0.0])?;
    assert_eq!(impulse.z_up, 1.0);
    assert_eq!(impulse.north, 0.0);
    assert_eq!(impulse.east, 0.0);
    Ok(())
}

fn metadata_provenance() -> Result<StationXmlSnapshotProvenance, Box<dyn Error>> {
    Ok(StationXmlSnapshotProvenance::new(
        ProviderId::new("metadata-provider")?,
        EndpointId::new("metadata-endpoint")?,
        TransportSessionId::new("metadata-session")?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
        "https://metadata.invalid/orientation.xml",
    )?)
}

fn response_xml() -> &'static str {
    r#"<Response>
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
    </Response>"#
}

fn stationxml_for_station(specs: &[AxisSpec], station: &str) -> String {
    let channels = specs
        .iter()
        .map(|spec| {
            format!(
                r#"<Channel code="{}" locationCode="00" startDate="2026-08-14T01:02:00Z">
        <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation><Depth>1</Depth>
        <Azimuth>{:.15}</Azimuth><Dip>{:.15}</Dip><SampleRate>100</SampleRate>{}
      </Channel>"#,
                spec.channel,
                spec.azimuth_degrees,
                spec.dip_degrees,
                response_xml()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>canonical-orientation-fixture</Source><Created>2026-08-14T02:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="{station}" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>{channels}
    </Station>
  </Network>
</FDSNStationXML>"#
    )
}

fn snapshot(specs: &[AxisSpec]) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    snapshot_for_station(specs, "DIF01")
}

fn snapshot_for_station(
    specs: &[AxisSpec],
    station: &str,
) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    Ok(admit_stationxml(
        stationxml_for_station(specs, station).as_bytes(),
        metadata_provenance()?,
        StationXmlLimits::default(),
    )?)
}

fn normalized_record(
    metadata: &AdmittedStationXmlSnapshot,
    spec: &RecordSpec,
) -> Result<Arc<crate::NormalizedWaveformRecord>, Box<dyn Error>> {
    normalized_record_for_station(metadata, spec, "DIF01")
}

fn normalized_record_for_station(
    metadata: &AdmittedStationXmlSnapshot,
    spec: &RecordSpec,
    station: &str,
) -> Result<Arc<crate::NormalizedWaveformRecord>, Box<dyn Error>> {
    let record = MseedRecord::new_v3()
        .with_nslc("XF", station, "00", spec.channel)
        .with_start_time(NanoTime {
            year: 2026,
            day: 226,
            hour: 1,
            minute: 2,
            second: spec.second,
            nanosecond: spec.nanosecond,
        })
        .with_sample_rate(100.0)
        .with_encoding(EncodingFormat::Float64)
        .with_samples(Samples::Double(spec.samples.clone()));
    let bytes = encode(&record)?;
    let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())?;
    let subscription = format!("SEEDLINK:XF_{station}:00HH?.D");
    let raw_transport = RawRecordMetadata::new(
        RecordIdentity::new(
            ProviderId::new("waveform-provider")?,
            EndpointId::new("waveform-endpoint")?,
            TransportSessionId::new("waveform-session")?,
            SourceIdentity::new(&subscription, &subscription)?,
            RecordSequence::new(spec.sequence)?,
        ),
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            1_786_669_324_000_000_000 + i64::try_from(spec.sequence)?,
        )?),
        MonotonicTimestamp::from_nanos(spec.sequence),
        EvidenceClass::SyntheticFaultInjection,
    );
    let receipt = CaptureReceipt {
        result_schema_version: "eew.capture.result/1",
        evidence_class: "synthetic_fault_injection",
        record_id: format!("{:064x}", spec.sequence),
        chunk_id: format!("{:064x}", spec.sequence + 10_000),
        payload_sha256: format!("{:064x}", spec.sequence + 20_000),
        manifest_sha256: format!("{:064x}", spec.sequence + 30_000),
        chunk_file: format!("{}.eewc", spec.sequence),
        manifest_file: format!("{}.eewm.json", spec.sequence),
        payload_size_bytes: u64::try_from(bytes.len())?,
    };
    Ok(Arc::new(normalize_admitted_waveform(
        admitted,
        raw_transport,
        receipt,
        &[metadata],
    )?))
}

fn process_assembled_window(
    window: &AssembledComponentWindow,
    health: &mut WaveformHealthAnalyzer,
    correction: &mut CausalResponseCorrectionAnalyzer,
    resampler: &mut CausalResamplingAnalyzer,
) -> Result<CausalResamplingComponentWindow, Box<dyn Error>> {
    let health_summary = health.assess_window(window)?;
    let corrected = correction.process_window(window, &health_summary)?;
    Ok(resampler.process_window(&corrected)?)
}

fn standard_processors() -> Result<
    (
        WaveformHealthAnalyzer,
        CausalResponseCorrectionAnalyzer,
        CausalResamplingAnalyzer,
    ),
    Box<dyn Error>,
> {
    let correction_config = CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 16, 512)?;
    Ok((
        WaveformHealthAnalyzer::new(WaveformHealthConfig::default()),
        CausalResponseCorrectionAnalyzer::new(correction_config),
        CausalResamplingAnalyzer::new(CausalResamplingConfig::new(50, 16, 16, 512, 512)?),
    ))
}

fn resampled_window(
    metadata_specs: &[AxisSpec],
    records: Vec<RecordSpec>,
) -> Result<CausalResamplingComponentWindow, Box<dyn Error>> {
    resampled_window_for_station(metadata_specs, records, "DIF01")
}

fn resampled_window_for_station(
    metadata_specs: &[AxisSpec],
    records: Vec<RecordSpec>,
    station: &str,
) -> Result<CausalResamplingComponentWindow, Box<dyn Error>> {
    let metadata = snapshot_for_station(metadata_specs, station)?;
    let records = records
        .iter()
        .map(|record| normalized_record_for_station(&metadata, record, station))
        .collect::<Result<Vec<_>, _>>()?;
    let mut assembler = ComponentAssembler::new(ComponentAssemblyConfig::new(
        250_000_000,
        24,
        64,
        16,
        16,
        48,
        128,
    )?);
    let mut emitted = Vec::new();
    for record in &records {
        emitted.extend(
            assembler
                .ingest(record, MonotonicTimestamp::from_nanos(0))?
                .into_emitted(),
        );
    }
    emitted.extend(assembler.finish()?);
    assert_eq!(emitted.len(), 1);
    let (mut health, mut correction, mut resampler) = standard_processors()?;
    process_assembled_window(
        &emitted.remove(0),
        &mut health,
        &mut correction,
        &mut resampler,
    )
}

fn canonical_series(sample_count: usize) -> [Vec<f64>; 3] {
    let mut z = Vec::with_capacity(sample_count);
    let mut north = Vec::with_capacity(sample_count);
    let mut east = Vec::with_capacity(sample_count);
    for index in 0..sample_count {
        let index = u32::try_from(index).expect("bounded fixture index fits u32");
        let time = f64::from(index) / 100.0;
        z.push(if index == 7 {
            500.0
        } else {
            f64::from(index) * 0.25
        });
        north.push(120.0 * (2.0 * PI * 3.0 * time).sin());
        east.push(80.0 * (2.0 * PI * 5.0 * time).cos() + if index >= 73 { 20.0 } else { 0.0 });
    }
    [z, north, east]
}

fn sensor_series(
    specs: &[AxisSpec; 3],
    canonical: &[Vec<f64>; 3],
) -> Result<[Vec<f64>; 3], Box<dyn Error>> {
    let design = CanonicalOrientationDesign::for_stationxml(
        CanonicalOrientationConfig::bounded(),
        orientation_pairs(specs),
    )?;
    let rows = design.summary().direction_cosine_rows_zne;
    let mut sensors = [Vec::new(), Vec::new(), Vec::new()];
    for ((z_up, north), east) in canonical[0].iter().zip(&canonical[1]).zip(&canonical[2]) {
        let values = apply_rows(rows, [*z_up, *north, *east]);
        for row in 0..3 {
            sensors[row].push(values[row]);
        }
    }
    Ok(sensors)
}

fn records_for_series(specs: &[AxisSpec; 3], series: [Vec<f64>; 3]) -> Vec<RecordSpec> {
    records_for_series_at(specs, series, 0, 0, 100)
}

fn records_for_series_at(
    specs: &[AxisSpec; 3],
    series: [Vec<f64>; 3],
    second: u8,
    nanosecond: u32,
    sequence_base: u64,
) -> Vec<RecordSpec> {
    specs
        .iter()
        .zip(series)
        .enumerate()
        .map(|(index, (spec, samples))| RecordSpec {
            channel: spec.channel,
            second,
            nanosecond,
            samples,
            sequence: sequence_base + u64::try_from(index).expect("three indexes fit u64"),
        })
        .collect()
}

fn oriented_sequence(
    specs: &[AxisSpec; 3],
    record_windows: Vec<Vec<RecordSpec>>,
) -> Result<Vec<crate::CanonicalOrientationComponentWindow>, Box<dyn Error>> {
    oriented_sequence_for_station(specs, record_windows, "DIF01")
}

/// Consecutive windows for one station through one set of stage state.
///
/// The per-window helpers build fresh processors each call, which is right for
/// a single window and wrong for a sequence: a second window built that way
/// looks like a new stream to every stage. Downstream stages need history, so
/// anything asserting on a settled analyzer has to come through here.
fn oriented_sequence_for_station(
    specs: &[AxisSpec; 3],
    record_windows: Vec<Vec<RecordSpec>>,
    station: &str,
) -> Result<Vec<crate::CanonicalOrientationComponentWindow>, Box<dyn Error>> {
    let metadata = snapshot_for_station(specs, station)?;
    let mut assembler = ComponentAssembler::new(ComponentAssemblyConfig::new(
        250_000_000,
        64,
        256,
        64,
        16,
        48,
        256,
    )?);
    let (mut health, mut correction, mut resampler) = standard_processors()?;
    let mut orientation = CanonicalOrientationAnalyzer::new(CanonicalOrientationConfig::bounded());
    let mut outputs = Vec::with_capacity(record_windows.len());
    for (window_index, records) in record_windows.into_iter().enumerate() {
        let records = records
            .iter()
            .map(|record| normalized_record_for_station(&metadata, record, station))
            .collect::<Result<Vec<_>, _>>()?;
        let mut emitted = Vec::new();
        for record in &records {
            emitted.extend(
                assembler
                    .ingest(
                        record,
                        MonotonicTimestamp::from_nanos(
                            100 + u64::try_from(window_index).expect("fixture index fits u64"),
                        ),
                    )?
                    .into_emitted(),
            );
        }
        emitted.extend(assembler.finish()?);
        // A group of records covers however many windows its samples reach,
        // which is one for a window-sized group and more for a longer one. Each
        // is oriented in order.
        for window in &emitted {
            let resampled =
                process_assembled_window(window, &mut health, &mut correction, &mut resampler)?;
            outputs.push(orientation.process_window(&resampled)?);
        }
    }
    Ok(outputs)
}

fn proportional_series(sample_count: usize) -> [Vec<f64>; 3] {
    let mut z_up = Vec::with_capacity(sample_count);
    let mut north = Vec::with_capacity(sample_count);
    let mut east = Vec::with_capacity(sample_count);
    for index in 0..sample_count {
        let index = u32::try_from(index).expect("bounded fixture index fits u32");
        let time = f64::from(index) / 100.0;
        let value = 20.0 * (2.0 * PI * 3.0 * time).sin() + 7.0 * (2.0 * PI * 7.0 * time).cos();
        z_up.push(value);
        north.push(3.0 * value);
        east.push(-2.0 * value);
    }
    [z_up, north, east]
}

fn coherence_coefficients(
    summary: &crate::ComponentCoherenceWindowSummary,
) -> Result<[f64; 3], Box<dyn Error>> {
    match &summary.availability {
        ComponentCoherenceAvailability::Available {
            pairwise_centered_zero_lag_correlations,
            ..
        } => {
            Ok(pairwise_centered_zero_lag_correlations
                .map(|pair| pair.centered_zero_lag_correlation))
        }
        ComponentCoherenceAvailability::Unavailable { reason } => {
            Err(format!("coherence unexpectedly unavailable: {reason:?}").into())
        }
    }
}

fn coherence_product_for_station(
    station: &str,
    canonical: &[Vec<f64>; 3],
) -> Result<crate::ComponentCoherenceWindow, Box<dyn Error>> {
    // Six consecutive windows, not one. Under ADR-0034 a window is one second
    // of signal, and the health stage's own thresholds are stated in seconds:
    // a flat run is only "stuck" after two of them, and the noise baseline
    // wants four records and five seconds of warmup. A single-window station
    // would report Unknown whatever its signal, and this fixture is about
    // telling a dead station from a live one.
    let sensors = sensor_series(&IDENTITY_AXES, canonical)?;
    let oriented = oriented_sequence_for_station(
        &IDENTITY_AXES,
        (0..6)
            .map(|second| {
                records_for_series_at(
                    &IDENTITY_AXES,
                    sensors.clone(),
                    second,
                    0,
                    600 + u64::from(second) * 10,
                )
            })
            .collect(),
        station,
    )?;
    let mut analyzer =
        ComponentCoherenceAnalyzer::new(ComponentCoherenceConfig::new(16, 32, 8, 512)?);
    let mut last = None;
    for window in &oriented {
        last = Some(analyzer.process_window(window)?);
    }
    Ok(last.ok_or("two windows were oriented")?)
}

fn aggregation_health(
    coherence: &crate::ComponentCoherenceWindowSummary,
) -> &crate::HealthAssessedComponentWindowSummary {
    &coherence
        .orientation_window
        .resampling_window
        .correction_window
        .health_assessed_window
}

#[test]
fn complete_numeric_label_product_is_exact_value_free_and_repeatable() -> Result<(), Box<dyn Error>>
{
    let canonical = canonical_series(100);
    let window = resampled_window(
        &IDENTITY_AXES,
        records_for_series(&IDENTITY_AXES, canonical),
    )?;
    let mut first_analyzer =
        CanonicalOrientationAnalyzer::new(CanonicalOrientationConfig::bounded());
    let first = first_analyzer.process_window(&window)?;
    let mut second_analyzer =
        CanonicalOrientationAnalyzer::new(CanonicalOrientationConfig::bounded());
    let second = second_analyzer.process_window(&window)?;
    assert_eq!(first, second);
    assert_eq!(first_analyzer.statistics(), second_analyzer.statistics());
    assert!(matches!(
        first.summary().availability,
        CanonicalOrientationAvailability::Available {
            target_sample_rate_hz: 50,
            ..
        }
    ));
    let output = first.canonical().expect("complete identity triad");
    assert_eq!(output.values().len(), 50);
    assert_eq!(
        output.output_start_utc(),
        window.channels()[0]
            .resampled()
            .and_then(|v| v.output_start_utc())
    );
    assert_eq!(
        output.output_end_exclusive_utc(),
        window.channels()[0]
            .resampled()
            .and_then(|value| value.output_end_exclusive_utc())
    );
    for component in &first.summary().input_components {
        assert!(matches!(
            component
                .channel_label_retained_not_used_for_direction
                .as_str(),
            "HH1" | "HH2" | "HH3"
        ));
    }
    let mut z = None;
    let mut north = None;
    let mut east = None;
    for (component, channel) in first
        .summary()
        .input_components
        .iter()
        .zip(window.channels())
    {
        let values = channel.resampled().expect("supported resampling").values();
        match (component.azimuth_degrees, component.dip_degrees) {
            (0.0, -90.0) => z = Some(values),
            (0.0, 0.0) => north = Some(values),
            (90.0, 0.0) => east = Some(values),
            other => return Err(format!("unexpected identity orientation {other:?}").into()),
        }
    }
    for (index, value) in output.values().iter().enumerate() {
        assert_eq!(value.z_up, z.expect("vertical")[index]);
        assert_eq!(value.north, north.expect("north")[index]);
        assert_eq!(value.east, east.expect("east")[index]);
    }
    assert_eq!(
        output.validity().valid_from_output_sample_index,
        output
            .validity()
            .input_valid_from_output_sample_indices
            .into_iter()
            .flatten()
            .max()
    );
    assert!(first.summary().input_component_set_sha256.is_some());
    assert!(first.summary().output_z_up_value_sha256.is_some());
    assert!(first.summary().output_north_value_sha256.is_some());
    assert!(first.summary().output_east_value_sha256.is_some());
    assert!(!first.summary().sample_values_displayed);
    assert!(first.summary().response_removed);
    assert!(first.summary().canonical_zne_values_retained);
    let serialized = serde_json::to_string(first.summary())?;
    assert!(!serialized.contains("\"values\""));
    assert!(!serialized.contains("500.0"));
    Ok(())
}

fn oriented_product(
    specs: &[AxisSpec; 3],
    canonical: &[Vec<f64>; 3],
) -> Result<crate::CanonicalOrientationComponentWindow, Box<dyn Error>> {
    oriented_product_for_station(specs, canonical, "DIF01")
}

fn oriented_product_for_station(
    specs: &[AxisSpec; 3],
    canonical: &[Vec<f64>; 3],
    station: &str,
) -> Result<crate::CanonicalOrientationComponentWindow, Box<dyn Error>> {
    let sensors = sensor_series(specs, canonical)?;
    let window = resampled_window_for_station(specs, records_for_series(specs, sensors), station)?;
    let mut analyzer = CanonicalOrientationAnalyzer::new(CanonicalOrientationConfig::bounded());
    Ok(analyzer.process_window(&window)?)
}

#[test]
fn horizontal_and_oblique_pipeline_products_match_identity_baseline() -> Result<(), Box<dyn Error>>
{
    let canonical = canonical_series(100);
    let baseline = oriented_product(&IDENTITY_AXES, &canonical)?;
    let baseline = baseline.canonical().expect("identity product");
    for specs in [&HORIZONTAL_ROTATION_AXES, &OBLIQUE_AXES] {
        let candidate = oriented_product(specs, &canonical)?;
        let candidate = candidate.canonical().expect("invertible product");
        assert_eq!(candidate.values().len(), baseline.values().len());
        assert_eq!(candidate.output_start_utc(), baseline.output_start_utc());
        assert_eq!(
            candidate.output_end_exclusive_utc(),
            baseline.output_end_exclusive_utc()
        );
        assert_eq!(candidate.validity(), baseline.validity());
        for (actual, expected) in candidate.values().iter().zip(baseline.values()) {
            assert_close(actual.z_up, expected.z_up, 2.0e-12);
            assert_close(actual.north, expected.north, 2.0e-12);
            assert_close(actual.east, expected.east, 2.0e-12);
        }
    }
    Ok(())
}

#[test]
fn incomplete_duplicate_singular_and_recovery_are_explicit() -> Result<(), Box<dyn Error>> {
    let canonical = canonical_series(100);
    let incomplete = resampled_window(
        &IDENTITY_AXES[..1],
        vec![RecordSpec {
            channel: "HH1",
            second: 0,
            nanosecond: 0,
            samples: canonical[0].clone(),
            sequence: 200,
        }],
    )?;
    let near_singular_axes = [
        AxisSpec {
            channel: "HH1",
            azimuth_degrees: 0.0,
            dip_degrees: 0.0,
        },
        AxisSpec {
            channel: "HH2",
            azimuth_degrees: 0.001,
            dip_degrees: 0.0,
        },
        AxisSpec {
            channel: "HH3",
            azimuth_degrees: 0.0,
            dip_degrees: -90.0,
        },
    ];
    let singular = resampled_window(
        &near_singular_axes,
        records_for_series(&near_singular_axes, canonical.clone()),
    )?;
    let valid = resampled_window(
        &IDENTITY_AXES,
        records_for_series(&IDENTITY_AXES, canonical),
    )?;
    let mut analyzer = CanonicalOrientationAnalyzer::new(CanonicalOrientationConfig::bounded());

    let unavailable = analyzer.process_window(&incomplete)?;
    assert!(matches!(
        unavailable.summary().availability,
        CanonicalOrientationAvailability::Unavailable {
            reason: CanonicalOrientationUnavailableReason::IncompleteComponentCount {
                observed: 1,
                required: 3
            }
        }
    ));
    assert!(unavailable.canonical().is_none());
    assert!(!unavailable.summary().response_removed);

    // No duplicate sub-case: component assembly groups slices into channels by
    // canonical source, so a source cannot reach orientation twice. Two records
    // of one channel in a window are a record boundary inside it, and where
    // they claim the same samples that is an overlap the first owns --
    // `components::an_overlap_inside_a_window_is_owned_by_the_first_record`
    // holds that.

    let unavailable = analyzer.process_window(&singular)?;
    assert!(matches!(
        unavailable.summary().availability,
        CanonicalOrientationAvailability::Unavailable {
            reason: CanonicalOrientationUnavailableReason::SingularGeometry { .. }
        }
    ));

    let recovered = analyzer.process_window(&valid)?;
    assert!(recovered.canonical().is_some());
    let statistics = analyzer.statistics();
    // Three windows: incomplete, singular, and the recovery. The duplicate
    // case is gone because assembly makes it unrepresentable.
    assert_eq!(statistics.input_windows, 3);
    assert_eq!(statistics.unavailable_windows, 2);
    assert_eq!(statistics.available_windows, 1);
    assert_eq!(statistics.retained_cross_window_states, 0);
    Ok(())
}

#[test]
fn capacity_failure_is_atomic_and_the_stateless_transform_recovers() -> Result<(), Box<dyn Error>> {
    // ADR-0034: every available window carries the same number of resampled
    // vectors -- the target rate times the window duration -- so there is no
    // longer a "small" window to recover onto. A two-sample record now covers
    // two samples of a hundred-sample window and is refused for incomplete
    // coverage long before it reaches here. The capacity bound is therefore a
    // configuration bound, and recovery means the refusal left the analyzer
    // clean and the window itself sound.
    let window = canonical_series(100);
    let window = resampled_window(&IDENTITY_AXES, records_for_series(&IDENTITY_AXES, window))?;
    let config = CanonicalOrientationConfig::new(0.1, 10.0, 1)?;
    let mut analyzer = CanonicalOrientationAnalyzer::new(config);
    assert!(matches!(
        analyzer.process_window(&window),
        Err(CanonicalOrientationError::SampleCapacityExceeded {
            actual: 50,
            maximum: 1
        })
    ));
    let after_failure = analyzer.statistics();
    assert_eq!(after_failure.input_windows, 0);
    assert_eq!(after_failure.available_windows, 0);
    assert_eq!(after_failure.input_component_samples, 0);
    assert_eq!(after_failure.overload_rejections, 1);

    // Repeating the refusal only counts it again: nothing was retained to
    // change the second decision.
    assert!(matches!(
        analyzer.process_window(&window),
        Err(CanonicalOrientationError::SampleCapacityExceeded { .. })
    ));
    let after_repeat = analyzer.statistics();
    assert_eq!(after_repeat.input_windows, 0);
    assert_eq!(after_repeat.input_component_samples, 0);
    assert_eq!(after_repeat.overload_rejections, 2);

    let mut sized =
        CanonicalOrientationAnalyzer::new(CanonicalOrientationConfig::new(0.1, 10.0, 64)?);
    let recovered = sized.process_window(&window)?;
    assert_eq!(
        recovered.canonical().expect("one output").values().len(),
        50
    );
    let after_recovery = sized.statistics();
    assert_eq!(after_recovery.input_windows, 1);
    assert_eq!(after_recovery.available_windows, 1);
    assert_eq!(after_recovery.overload_rejections, 0);
    Ok(())
}

#[test]
fn validity_is_the_exact_intersection_after_asymmetric_history() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot(&IDENTITY_AXES)?;
    let old = normalized_record(
        &metadata,
        &RecordSpec {
            // HH1 alone in an earlier window: that prior history is what makes
            // the histories asymmetric when all three arrive in the next one.
            channel: "HH1",
            second: 0,
            nanosecond: 0,
            samples: canonical_series(100)[0].clone(),
            sequence: 300,
        },
    )?;
    let current_series = canonical_series(100);
    let current = IDENTITY_AXES
        .iter()
        .zip(current_series)
        .enumerate()
        .map(|(index, (axis, samples))| {
            normalized_record(
                &metadata,
                &RecordSpec {
                    channel: axis.channel,
                    second: 1,
                    nanosecond: 0,
                    samples,
                    sequence: 301 + u64::try_from(index).expect("three indexes"),
                },
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut assembler =
        ComponentAssembler::new(ComponentAssemblyConfig::new(100, 24, 64, 16, 16, 48, 128)?);
    assert!(
        assembler
            .ingest(&old, MonotonicTimestamp::from_nanos(0))?
            .emitted()
            .is_empty()
    );
    let mut old_emitted = assembler
        .ingest(&current[0], MonotonicTimestamp::from_nanos(101))?
        .into_emitted();
    assert_eq!(old_emitted.len(), 1);
    assert!(
        assembler
            .ingest(&current[1], MonotonicTimestamp::from_nanos(101))?
            .emitted()
            .is_empty()
    );
    assert!(
        assembler
            .ingest(&current[2], MonotonicTimestamp::from_nanos(101))?
            .emitted()
            .is_empty()
    );
    let mut current_emitted = assembler.finish()?;
    assert_eq!(current_emitted.len(), 1);

    let (mut health, mut correction, mut resampler) = standard_processors()?;
    let _priming = process_assembled_window(
        &old_emitted.remove(0),
        &mut health,
        &mut correction,
        &mut resampler,
    )?;
    let current = process_assembled_window(
        &current_emitted.remove(0),
        &mut health,
        &mut correction,
        &mut resampler,
    )?;
    let mut analyzer = CanonicalOrientationAnalyzer::new(CanonicalOrientationConfig::bounded());
    let oriented = analyzer.process_window(&current)?;
    let validity = oriented
        .canonical()
        .expect("complete current triad")
        .validity();
    let indices = validity.input_valid_from_output_sample_indices;
    assert!(indices.iter().all(Option::is_some));
    assert!(indices[0] < indices[1] || indices[0] < indices[2]);
    assert_eq!(
        validity.valid_from_output_sample_index,
        indices.into_iter().flatten().max()
    );
    assert_eq!(
        validity.valid_sample_count,
        oriented.summary().output_vector_count
            - validity
                .valid_from_output_sample_index
                .expect("all inputs become valid")
    );
    assert!(
        oriented
            .summary()
            .input_components
            .iter()
            .any(|component| matches!(component.continuity, ResamplingContinuity::Continuous))
    );

    let gap_series = canonical_series(100);
    let gap_records = IDENTITY_AXES
        .iter()
        .zip(gap_series)
        .enumerate()
        .map(|(index, (axis, samples))| {
            normalized_record(
                &metadata,
                &RecordSpec {
                    // Second 2 is undelivered, which is the gap.
                    channel: axis.channel,
                    second: 3,
                    nanosecond: 0,
                    samples,
                    sequence: 310 + u64::try_from(index).expect("three indexes"),
                },
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    for record in &gap_records {
        assert!(
            assembler
                .ingest(record, MonotonicTimestamp::from_nanos(202))?
                .emitted()
                .is_empty()
        );
    }
    let mut gap_emitted = assembler.finish()?;
    assert_eq!(gap_emitted.len(), 1);
    let gap = process_assembled_window(
        &gap_emitted.remove(0),
        &mut health,
        &mut correction,
        &mut resampler,
    )?;
    let recovered_after_reset = analyzer.process_window(&gap)?;
    assert!(recovered_after_reset.canonical().is_some());
    assert_eq!(recovered_after_reset.summary().upstream_reset_channels, 3);
    assert!(
        recovered_after_reset
            .summary()
            .input_components
            .iter()
            .all(|component| matches!(component.continuity, ResamplingContinuity::Reset { .. }))
    );
    assert_eq!(analyzer.statistics().input_windows, 2);
    assert_eq!(analyzer.statistics().available_windows, 2);
    Ok(())
}

#[test]
fn component_coherence_product_is_analytical_repeatable_and_value_free()
-> Result<(), Box<dyn Error>> {
    let oriented = oriented_product(&IDENTITY_AXES, &proportional_series(100))?;
    let config = ComponentCoherenceConfig::new(16, 32, 4, 512)?;
    let mut first_analyzer = ComponentCoherenceAnalyzer::new(config);
    let first = first_analyzer.process_window(&oriented)?;
    let mut second_analyzer = ComponentCoherenceAnalyzer::new(config);
    let second = second_analyzer.process_window(&oriented)?;
    assert_eq!(first, second);
    assert_eq!(first_analyzer.statistics(), second_analyzer.statistics());
    assert!(matches!(
        first.summary().continuity,
        ComponentCoherenceContinuity::FirstObserved
    ));
    let coefficients = coherence_coefficients(first.summary())?;
    assert_close(coefficients[0], 1.0, 5.0e-13);
    assert_close(coefficients[1], -1.0, 5.0e-13);
    assert_close(coefficients[2], -1.0, 5.0e-13);
    let ComponentCoherenceAvailability::Available {
        pairwise_centered_zero_lag_correlations,
        maximum_absolute_correlation,
        ..
    } = first.summary().availability
    else {
        return Err("coherence product unavailable".into());
    };
    assert_eq!(
        pairwise_centered_zero_lag_correlations[0].first_axis,
        ComponentCoherenceAxis::ZUp
    );
    assert_eq!(
        pairwise_centered_zero_lag_correlations[0].second_axis,
        ComponentCoherenceAxis::North
    );
    assert_close(maximum_absolute_correlation, 1.0, 5.0e-13);
    assert_eq!(
        first.summary().recommendation,
        ComponentCoherenceUseRecommendation::ObservationOnlyNoAutomaticWeightChange
    );
    assert!(!first.summary().conceptual_reference_equivalent);
    assert!(!first.summary().spectral_coherence);
    assert!(!first.summary().health_classification_calibrated);
    assert!(!first.summary().numeric_station_weight_emitted);
    // A hundred input samples become fifty at the 50 Hz target, and the
    // correction design's settling leaves validity beginning at output index
    // thirty-three, so seventeen vectors are usable -- below the configured
    // retention cap rather than clipped by it.
    assert_eq!(first.summary().retained_vectors_after_input, 17);
    assert_eq!(first.summary().analysis_input_segments.len(), 1);
    assert!(first.summary().analysis_basis_sha256.is_some());
    assert!(first.summary().analysis_input_lineage_sha256.is_some());
    assert!(first.summary().observation_sha256.is_some());
    let statistics = first_analyzer.statistics();
    assert_eq!(statistics.input_windows, 1);
    assert_eq!(statistics.available_windows, 1);
    assert_eq!(statistics.analyzed_vectors, 17);
    assert_eq!(statistics.tracked_groups, 1);
    let serialized = serde_json::to_string(first.summary())?;
    assert!(!serialized.contains(r#""values""#));
    assert!(serialized.contains("observation_only_no_automatic_weight_change"));
    Ok(())
}

#[test]
fn component_coherence_rolls_across_packet_windows_and_matches_one_shot()
-> Result<(), Box<dyn Error>> {
    let first_series = canonical_series(100);
    let second_series = canonical_series(100);
    let mut combined = [Vec::new(), Vec::new(), Vec::new()];
    for axis in 0..3 {
        combined[axis].extend_from_slice(&first_series[axis]);
        combined[axis].extend_from_slice(&second_series[axis]);
    }
    let mut split = oriented_sequence(
        &IDENTITY_AXES,
        vec![
            records_for_series_at(&IDENTITY_AXES, first_series, 0, 0, 400),
            records_for_series_at(&IDENTITY_AXES, second_series, 1, 0, 410),
        ],
    )?;
    let config = ComponentCoherenceConfig::new(32, 55, 4, 512)?;
    let mut split_analyzer = ComponentCoherenceAnalyzer::new(config);
    let first = split_analyzer.process_window(&split.remove(0))?;
    assert!(matches!(
        first.summary().availability,
        ComponentCoherenceAvailability::Unavailable {
            reason: ComponentCoherenceUnavailableReason::InsufficientValidSamples {
                required: 32,
                ..
            }
        }
    ));
    let retained_after_first = first.summary().retained_vectors_after_input;
    assert!(retained_after_first < 32);
    let second = split_analyzer.process_window(&split.remove(0))?;
    assert!(matches!(
        second.summary().continuity,
        ComponentCoherenceContinuity::Continuous
    ));
    assert_eq!(
        second.summary().retained_vectors_before_input,
        retained_after_first
    );
    assert_eq!(second.summary().analysis_input_segments.len(), 2);

    // The one-shot form is a single two-hundred-sample record, which covers the
    // same two windows the split form delivered in two records. That is the
    // point: under ADR-0034 the packetization no longer decides the windows, so
    // "one shot versus rolling" became "one record versus two", and the two
    // must agree window for window.
    let mut one_shot_windows = oriented_sequence(
        &IDENTITY_AXES,
        vec![records_for_series_at(&IDENTITY_AXES, combined, 0, 0, 420)],
    )?;
    assert_eq!(
        one_shot_windows.len(),
        2,
        "two hundred samples cover two windows however they were packetized"
    );
    let mut one_shot_analyzer = ComponentCoherenceAnalyzer::new(config);
    let _first_one_shot = one_shot_analyzer.process_window(&one_shot_windows.remove(0))?;
    let one_shot = one_shot_analyzer.process_window(&one_shot_windows.remove(0))?;
    assert_eq!(
        second.summary().retained_vectors_after_input,
        one_shot.summary().retained_vectors_after_input
    );
    assert_eq!(second.summary().retained_vectors_after_input, 55);
    for (actual, expected) in coherence_coefficients(second.summary())?
        .into_iter()
        .zip(coherence_coefficients(one_shot.summary())?)
    {
        assert_close(actual, expected, 2.0e-12);
    }
    // The lineage is *identical*, not merely close. It used to differ, because
    // the analysis input was the record and two packetizations meant two
    // different inputs. Under ADR-0034 the analysis input is the window, and
    // the same signal cut into different records yields the same windows, so
    // the hash that binds what was analyzed is the same hash.
    assert_eq!(
        second.summary().analysis_input_lineage_sha256,
        one_shot.summary().analysis_input_lineage_sha256
    );
    Ok(())
}

#[test]
fn component_coherence_gap_and_explicit_reset_are_visible_and_recover() -> Result<(), Box<dyn Error>>
{
    let mut oriented = oriented_sequence(
        &IDENTITY_AXES,
        vec![
            records_for_series_at(&IDENTITY_AXES, proportional_series(100), 0, 0, 500),
            records_for_series_at(&IDENTITY_AXES, proportional_series(100), 1, 0, 510),
            records_for_series_at(&IDENTITY_AXES, proportional_series(100), 4, 0, 520),
            records_for_series_at(&IDENTITY_AXES, proportional_series(100), 5, 0, 530),
            records_for_series_at(&IDENTITY_AXES, proportional_series(100), 7, 0, 540),
            records_for_series_at(&IDENTITY_AXES, proportional_series(100), 8, 0, 550),
        ],
    )?;
    let config = ComponentCoherenceConfig::new(64, 96, 4, 512)?;
    let mut analyzer = ComponentCoherenceAnalyzer::new(config);
    let first = analyzer.process_window(&oriented.remove(0))?;
    assert!(matches!(
        first.summary().availability,
        ComponentCoherenceAvailability::Unavailable {
            reason: ComponentCoherenceUnavailableReason::InsufficientValidSamples { .. }
        }
    ));
    let second = analyzer.process_window(&oriented.remove(0))?;
    assert!(matches!(
        second.summary().availability,
        ComponentCoherenceAvailability::Available { .. }
    ));

    let after_gap = analyzer.process_window(&oriented.remove(0))?;
    assert!(after_gap.summary().state_reset);
    assert!(after_gap.summary().retained_vectors_before_input > 0);
    assert_eq!(
        after_gap.summary().discarded_retained_vectors_on_reset,
        after_gap.summary().retained_vectors_before_input
    );
    assert!(matches!(
        after_gap.summary().continuity,
        ComponentCoherenceContinuity::Reset { ref reasons }
            if reasons.iter().any(|reason| matches!(
                reason,
                ComponentCoherenceResetReason::UpstreamResamplingReset { .. }
            )) && reasons.iter().any(|reason| matches!(
                reason,
                ComponentCoherenceResetReason::InputWindowDiscontinuity { .. }
            ))
    ));
    assert!(matches!(
        after_gap.summary().availability,
        ComponentCoherenceAvailability::Unavailable {
            reason: ComponentCoherenceUnavailableReason::InsufficientValidSamples { .. }
        }
    ));
    let recovered = analyzer.process_window(&oriented.remove(0))?;
    assert!(matches!(
        recovered.summary().availability,
        ComponentCoherenceAvailability::Available { .. }
    ));

    analyzer.reset()?;
    let after_explicit_reset = analyzer.process_window(&oriented.remove(0))?;
    assert!(matches!(
        after_explicit_reset.summary().continuity,
        ComponentCoherenceContinuity::Reset { ref reasons }
            if reasons.contains(&ComponentCoherenceResetReason::AnalyzerStateMissing)
    ));
    // An explicit reset now behaves exactly like the gap reset above and like
    // the very first window: one window of vectors is not enough history to
    // analyze coherence, so the window after a reset is unavailable for the
    // same stated reason, and the one after that recovers. Under ADR-0034 a
    // window is a fixed second of signal rather than however many samples a
    // record happened to carry, so "enough history" is no longer something a
    // single fat record can supply on its own.
    assert!(matches!(
        after_explicit_reset.summary().availability,
        ComponentCoherenceAvailability::Unavailable {
            reason: ComponentCoherenceUnavailableReason::InsufficientValidSamples { .. }
        }
    ));
    let after_explicit_recovery = analyzer.process_window(&oriented.remove(0))?;
    assert!(matches!(
        after_explicit_recovery.summary().availability,
        ComponentCoherenceAvailability::Available { .. }
    ));
    let statistics = analyzer.statistics();
    assert_eq!(statistics.input_windows, 6);
    assert_eq!(statistics.available_windows, 3);
    assert_eq!(statistics.unavailable_windows, 3);
    assert_eq!(statistics.state_resets, 1);
    assert_eq!(statistics.explicit_resets, 1);
    assert_eq!(statistics.tracked_groups, 1);
    Ok(())
}

#[test]
fn component_coherence_unavailable_constant_and_capacity_paths_are_atomic()
-> Result<(), Box<dyn Error>> {
    let incomplete_resampled = resampled_window(
        &IDENTITY_AXES[..1],
        vec![RecordSpec {
            channel: "HH1",
            second: 0,
            nanosecond: 0,
            samples: proportional_series(100)[0].clone(),
            sequence: 600,
        }],
    )?;
    let mut orientation = CanonicalOrientationAnalyzer::new(CanonicalOrientationConfig::bounded());
    let incomplete = orientation.process_window(&incomplete_resampled)?;
    let mut unavailable_analyzer =
        ComponentCoherenceAnalyzer::new(ComponentCoherenceConfig::new(16, 32, 4, 512)?);
    let unavailable = unavailable_analyzer.process_window(&incomplete)?;
    assert!(matches!(
        unavailable.summary().availability,
        ComponentCoherenceAvailability::Unavailable {
            reason: ComponentCoherenceUnavailableReason::CanonicalOrientationUnavailable { .. }
        }
    ));
    assert_eq!(unavailable_analyzer.statistics().tracked_groups, 0);

    let zeros = [vec![0.0; 100], vec![0.0; 100], vec![0.0; 100]];
    let constant = oriented_product(&IDENTITY_AXES, &zeros)?;
    let constant = unavailable_analyzer.process_window(&constant)?;
    assert!(matches!(
        constant.summary().availability,
        ComponentCoherenceAvailability::Unavailable {
            reason: ComponentCoherenceUnavailableReason::NumericallyConstantAxis {
                axis: ComponentCoherenceAxis::ZUp,
                ..
            }
        }
    ));
    assert_eq!(
        constant.summary().recommendation,
        ComponentCoherenceUseRecommendation::UnavailableNoInference
    );

    let identity = oriented_product(&IDENTITY_AXES, &proportional_series(100))?;
    let rotated = oriented_product(&HORIZONTAL_ROTATION_AXES, &proportional_series(100))?;
    let mut bounded =
        ComponentCoherenceAnalyzer::new(ComponentCoherenceConfig::new(16, 32, 1, 512)?);
    assert!(matches!(
        bounded.process_window(&identity)?.summary().availability,
        ComponentCoherenceAvailability::Available { .. }
    ));
    assert!(matches!(
        bounded.process_window(&rotated),
        Err(ComponentCoherenceError::TrackedGroupCapacityExceeded { capacity: 1 })
    ));
    let after_failure = bounded.statistics();
    assert_eq!(after_failure.input_windows, 1);
    assert_eq!(after_failure.available_windows, 1);
    assert_eq!(after_failure.overload_rejections, 1);
    assert_eq!(after_failure.tracked_groups, 1);
    bounded.reset()?;
    assert!(matches!(
        bounded.process_window(&rotated)?.summary().availability,
        ComponentCoherenceAvailability::Available { .. }
    ));
    let after_recovery = bounded.statistics();
    assert_eq!(after_recovery.input_windows, 2);
    assert_eq!(after_recovery.overload_rejections, 1);
    assert_eq!(after_recovery.explicit_resets, 1);
    assert_eq!(after_recovery.tracked_groups, 1);

    // The input bound is measured against `output_vector_count`, which under
    // ADR-0034 is the resampler's target rate times the window duration: fifty
    // vectors here, for every available window, whatever the packetization or
    // the instrument's own rate. So an analyzer bounded below fifty rejects
    // every available window and can never "recover" onto one, and the old
    // shape of this sub-case -- reject, then succeed on the next window, same
    // analyzer -- is no longer reachable at a single output rate. What the
    // bound really guards is a configuration mismatch, so that is what is
    // asserted: the rejection is atomic, it stays atomic when repeated, and
    // the window itself is sound.
    let oversized = oriented_product(&IDENTITY_AXES, &proportional_series(100))?;
    let mut input_bounded =
        ComponentCoherenceAnalyzer::new(ComponentCoherenceConfig::new(16, 32, 4, 32)?);
    assert!(matches!(
        input_bounded.process_window(&oversized),
        Err(ComponentCoherenceError::InputVectorCapacityExceeded {
            actual: 50,
            maximum: 32
        })
    ));
    let after_input_rejection = input_bounded.statistics();
    assert_eq!(after_input_rejection.input_windows, 0);
    assert_eq!(after_input_rejection.overload_rejections, 1);
    assert_eq!(after_input_rejection.tracked_groups, 0);

    // Repeating it changes nothing but the rejection count, which is what
    // "atomic" has to mean: the refused window left nothing behind to corrupt
    // the next decision.
    assert!(matches!(
        input_bounded.process_window(&oversized),
        Err(ComponentCoherenceError::InputVectorCapacityExceeded { .. })
    ));
    let after_repeat = input_bounded.statistics();
    assert_eq!(after_repeat.input_windows, 0);
    assert_eq!(after_repeat.overload_rejections, 2);
    assert_eq!(after_repeat.tracked_groups, 0);

    // And the window was never the problem: an analyzer sized for the output
    // rate takes the same window and produces an available result.
    let mut input_sized =
        ComponentCoherenceAnalyzer::new(ComponentCoherenceConfig::new(16, 32, 4, 64)?);
    assert!(matches!(
        input_sized
            .process_window(&oversized)?
            .summary()
            .availability,
        ComponentCoherenceAvailability::Available { .. }
    ));
    let after_input_recovery = input_sized.statistics();
    assert_eq!(after_input_recovery.input_windows, 1);
    assert_eq!(after_input_recovery.available_windows, 1);
    assert_eq!(after_input_recovery.overload_rejections, 0);
    Ok(())
}

#[test]
fn component_coherence_basis_change_is_an_explicit_atomic_reset() -> Result<(), Box<dyn Error>> {
    let canonical = proportional_series(100);
    let sensors = sensor_series(&IDENTITY_AXES, &canonical)?;
    let resampled = resampled_window(&IDENTITY_AXES, records_for_series(&IDENTITY_AXES, sensors))?;
    let mut first_orientation =
        CanonicalOrientationAnalyzer::new(CanonicalOrientationConfig::bounded());
    let first = first_orientation.process_window(&resampled)?;
    let changed_orientation_config = CanonicalOrientationConfig::new(0.05, 20.0, 512)?;
    let mut changed_orientation = CanonicalOrientationAnalyzer::new(changed_orientation_config);
    let changed = changed_orientation.process_window(&resampled)?;

    let mut analyzer =
        ComponentCoherenceAnalyzer::new(ComponentCoherenceConfig::new(16, 32, 4, 512)?);
    assert!(matches!(
        analyzer.process_window(&first)?.summary().availability,
        ComponentCoherenceAvailability::Available { .. }
    ));
    let changed = analyzer.process_window(&changed)?;
    assert!(changed.summary().state_reset);
    assert_eq!(
        changed.summary().discarded_retained_vectors_on_reset,
        changed.summary().retained_vectors_before_input
    );
    assert!(matches!(
        changed.summary().continuity,
        ComponentCoherenceContinuity::Reset { ref reasons }
            if reasons.iter().any(|reason| matches!(
                reason,
                ComponentCoherenceResetReason::InputBasisChanged { .. }
            ))
    ));
    assert!(matches!(
        changed.summary().availability,
        ComponentCoherenceAvailability::Available { .. }
    ));
    assert_eq!(analyzer.statistics().state_resets, 1);
    Ok(())
}

#[test]
fn station_provider_aggregation_exposes_current_missing_stale_and_common_mode_observations()
-> Result<(), Box<dyn Error>> {
    let zeros = [vec![0.0; 100], vec![0.0; 100], vec![0.0; 100]];
    let first = coherence_product_for_station("DIF01", &zeros)?;
    let second = coherence_product_for_station("DIF02", &zeros)?;
    let third = coherence_product_for_station("DIF03", &proportional_series(100))?;
    let first_health = aggregation_health(first.summary());
    let second_health = aggregation_health(second.summary());
    let third_health = aggregation_health(third.summary());
    assert_eq!(
        first_health.station_health.level,
        WaveformHealthLevel::Ineligible
    );
    assert_eq!(
        second_health.station_health.level,
        WaveformHealthLevel::Ineligible
    );

    let shared_power = SharedInfrastructureDependency::new(
        SharedInfrastructureDependencyKind::Power,
        "power-domain-a",
    )?;
    let registrations = vec![
        StationHealthRegistration::from_group(
            &first_health.component_window.group,
            vec![shared_power.clone()],
        )?,
        StationHealthRegistration::from_group(
            &second_health.component_window.group,
            vec![shared_power.clone()],
        )?,
        StationHealthRegistration::from_group(&third_health.component_window.group, vec![])?,
    ];
    let config = StationProviderHealthAggregationConfig::new(1_000_000, 8, 4, 64)?;
    let mut analyzer = StationProviderHealthAggregationAnalyzer::new(config, registrations)?;

    let first_snapshot = analyzer.process_observation(
        MonotonicTimestamp::from_nanos(10_000_000),
        first_health,
        Some(first.summary()),
    )?;
    assert_eq!(first_snapshot.overall_counts.expected_paths, 3);
    assert_eq!(first_snapshot.overall_counts.current_paths, 1);
    assert_eq!(first_snapshot.overall_counts.never_observed_paths, 2);

    let current = analyzer.process_observation(
        MonotonicTimestamp::from_nanos(10_500_000),
        second_health,
        Some(second.summary()),
    )?;
    assert_eq!(current.overall_counts.current_paths, 2);
    assert_eq!(current.overall_counts.never_observed_paths, 1);
    assert_eq!(current.overall_counts.ineligible_current_paths, 2);
    assert_eq!(current.overall_counts.excluded_current_paths, 2);
    assert_eq!(
        current.overall_counts.correlation_unavailable_current_paths,
        2
    );
    assert_eq!(
        current
            .registered_paths
            .iter()
            .filter(|path| matches!(path.exposure, RegisteredStationPathExposure::Current { .. }))
            .count(),
        2
    );
    assert_eq!(
        current
            .registered_paths
            .iter()
            .filter(|path| matches!(path.exposure, RegisteredStationPathExposure::NeverObserved))
            .count(),
        1
    );

    let power_identity = HealthDependencyIdentity::SharedInfrastructure {
        dependency: shared_power,
    };
    let power = current
        .dependencies
        .iter()
        .find(|summary| summary.dependency == power_identity)
        .expect("declared power dependency is aggregated");
    assert_eq!(power.counts.expected_paths, 2);
    assert_eq!(power.counts.current_paths, 2);
    assert_eq!(power.expected_unique_stations, 2);
    assert_eq!(power.current_unique_stations, 2);
    assert_eq!(power.degraded_or_ineligible_current_unique_stations, 2);
    assert!(power.multiple_station_degradation_observed);
    assert!(power.complete_current_exposure);
    assert_eq!(
        power.cause_attribution,
        CommonModeCauseAttribution::NotInferredObservationOnly
    );
    assert_eq!(
        power.independence,
        InfrastructureIndependenceAssessment::UnavailableRequiresReviewedDependencyModel
    );
    assert!(!power.automatic_weight_change);
    assert!(!power.numeric_station_weight_emitted);
    assert!(current.multiple_station_degradation_dependency_groups >= 1);
    assert!(!current.waveform_correlation_used_to_infer_dependencies);
    assert!(!current.automatic_weight_change);
    assert!(!current.numeric_station_weight_emitted);
    assert!(!current.sample_values_displayed);
    let serialized = serde_json::to_string(&current)?;
    assert!(!serialized.contains("original_sample_bits_sha256"));
    assert!(!serialized.contains(r#""values""#));

    let stale = analyzer.advance_clock(MonotonicTimestamp::from_nanos(11_500_001))?;
    assert_eq!(stale.overall_counts.current_paths, 0);
    assert_eq!(stale.overall_counts.stale_paths, 2);
    assert_eq!(stale.overall_counts.never_observed_paths, 1);
    assert_eq!(stale.multiple_station_degradation_dependency_groups, 0);
    assert!(stale.dependencies.iter().all(|dependency| {
        !dependency.multiple_station_degradation_observed && dependency.current_unique_stations == 0
    }));

    analyzer.reset()?;
    let reset = analyzer.advance_clock(MonotonicTimestamp::from_nanos(11_500_001))?;
    assert!(reset.state_reset);
    assert_eq!(reset.overall_counts.never_observed_paths, 3);
    assert_eq!(analyzer.statistics().tracked_latest_observations, 0);
    assert_eq!(analyzer.statistics().state_resets_reported, 1);
    Ok(())
}

#[test]
fn station_provider_aggregation_registry_lineage_and_clock_failures_are_atomic()
-> Result<(), Box<dyn Error>> {
    let zeros = [vec![0.0; 100], vec![0.0; 100], vec![0.0; 100]];
    let first = coherence_product_for_station("DIF01", &zeros)?;
    let second = coherence_product_for_station("DIF02", &zeros)?;
    let first_health = aggregation_health(first.summary());
    let second_health = aggregation_health(second.summary());
    let power = SharedInfrastructureDependency::new(
        SharedInfrastructureDependencyKind::Power,
        "power-domain-a",
    )?;
    let clock = SharedInfrastructureDependency::new(
        SharedInfrastructureDependencyKind::Clock,
        "clock-domain-a",
    )?;
    let mut ordered = StationHealthRegistration::from_group(
        &first_health.component_window.group,
        vec![clock.clone(), power.clone()],
    )?;
    let canonical = ordered.clone();
    ordered.declared_shared_dependencies.reverse();
    let config = StationProviderHealthAggregationConfig::new(1_000_000, 4, 4, 32)?;
    let ordered_analyzer =
        StationProviderHealthAggregationAnalyzer::new(config, vec![ordered.clone()])?;
    let canonical_analyzer =
        StationProviderHealthAggregationAnalyzer::new(config, vec![canonical.clone()])?;
    assert_eq!(
        ordered_analyzer.registry_sha256(),
        canonical_analyzer.registry_sha256()
    );

    let mut duplicate_dependency = canonical.clone();
    duplicate_dependency
        .declared_shared_dependencies
        .push(clock.clone());
    assert!(matches!(
        StationProviderHealthAggregationAnalyzer::new(config, vec![duplicate_dependency]),
        Err(StationProviderHealthAggregationError::DuplicateDeclaredDependency { .. })
    ));
    assert!(matches!(
        StationHealthRegistration::from_group(
            &first_health.component_window.group,
            vec![power.clone(), power.clone()]
        ),
        Err(StationProviderHealthAggregationError::DuplicateDeclaredDependency { .. })
    ));

    let second_registration =
        StationHealthRegistration::from_group(&second_health.component_window.group, vec![])?;
    assert!(matches!(
        StationProviderHealthAggregationAnalyzer::new(
            StationProviderHealthAggregationConfig::new(1_000_000, 1, 4, 32)?,
            vec![canonical.clone(), second_registration.clone()]
        ),
        Err(
            StationProviderHealthAggregationError::RegisteredPathCapacityExceeded {
                capacity: 1,
                ..
            }
        )
    ));
    assert!(matches!(
        StationProviderHealthAggregationAnalyzer::new(
            StationProviderHealthAggregationConfig::new(1_000_000, 4, 1, 32)?,
            vec![canonical.clone()]
        ),
        Err(
            StationProviderHealthAggregationError::DeclaredDependencyCapacityExceeded {
                maximum: 1,
                ..
            }
        )
    ));
    let no_declared =
        StationHealthRegistration::from_group(&first_health.component_window.group, vec![])?;
    assert!(matches!(
        StationProviderHealthAggregationAnalyzer::new(
            StationProviderHealthAggregationConfig::new(1_000_000, 4, 4, 1)?,
            vec![no_declared.clone()]
        ),
        Err(
            StationProviderHealthAggregationError::DependencyGroupCapacityExceeded {
                capacity: 1,
                ..
            }
        )
    ));
    assert!(matches!(
        StationProviderHealthAggregationAnalyzer::new(
            config,
            vec![no_declared.clone(), no_declared.clone()]
        ),
        Err(StationProviderHealthAggregationError::DuplicateRegistration { .. })
    ));

    let mut analyzer = StationProviderHealthAggregationAnalyzer::new(config, vec![canonical])?;
    let pristine = analyzer.statistics();
    assert!(matches!(
        analyzer.process_observation(
            MonotonicTimestamp::from_nanos(10_000_000),
            first_health,
            Some(second.summary())
        ),
        Err(StationProviderHealthAggregationError::CoherenceSummaryMismatch)
    ));
    assert_eq!(analyzer.statistics(), pristine);

    let mut invalid_health = first_health.clone();
    invalid_health.channels[0].capture_record_id.push('x');
    assert!(matches!(
        analyzer.process_observation(
            MonotonicTimestamp::from_nanos(10_000_000),
            &invalid_health,
            None
        ),
        Err(StationProviderHealthAggregationError::HealthSummaryMismatch)
    ));
    assert_eq!(analyzer.statistics(), pristine);

    let accepted = analyzer.process_observation(
        MonotonicTimestamp::from_nanos(10_000_000),
        first_health,
        None,
    )?;
    assert_eq!(
        accepted
            .overall_counts
            .correlation_not_supplied_current_paths,
        1
    );
    let accepted_statistics = analyzer.statistics();
    assert!(matches!(
        analyzer.process_observation(
            MonotonicTimestamp::from_nanos(10_500_000),
            second_health,
            Some(second.summary())
        ),
        Err(StationProviderHealthAggregationError::UnregisteredPath { .. })
    ));
    assert_eq!(analyzer.statistics(), accepted_statistics);
    assert!(matches!(
        analyzer.advance_clock(MonotonicTimestamp::from_nanos(9_999_999)),
        Err(StationProviderHealthAggregationError::ProcessingClockMovedBackwards { .. })
    ));
    assert_eq!(analyzer.statistics(), accepted_statistics);

    let replaced = analyzer.process_observation(
        MonotonicTimestamp::from_nanos(10_500_000),
        first_health,
        Some(first.summary()),
    )?;
    assert_eq!(
        replaced
            .overall_counts
            .correlation_unavailable_current_paths,
        1
    );
    assert_eq!(analyzer.statistics().tracked_latest_observations, 1);
    Ok(())
}
