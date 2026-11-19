//! The seam between the waveform chain and the detector, driven end to end.
//!
//! Every other test in this repository exercises one side. `eew-core`'s tests
//! prove the frame is right; `eew-detect`'s prove the detector and the pickers
//! are right against evidence handed to them directly. Neither can see the
//! thing that goes wrong at a seam: a value carried across it with the right
//! type and the wrong meaning.
//!
//! So these run real miniSEED bytes through admission, assembly, health,
//! response correction, resampling, orientation, coherence, the detector, the
//! refinement and the P path, and check what comes out the far end.
//!
//! The signal is synthetic. Planning document 13's rule applies in full: this
//! establishes engineering behaviour and nothing whatever about natural-event
//! accuracy. No threshold here was selected against data, and every record the
//! adapter emits says so.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    error::Error,
    rc::Rc,
    sync::{Arc, Mutex},
};

use eew_capture::{CaptureWriter, FilesystemCaptureStorage};
use eew_core::{
    ArchiveOrigin, CanonicalOrientationConfig, CausalResamplingConfig, Clock, ClockError,
    ClockReading, ComponentAssemblyConfig, ComponentCoherenceConfig, DetectorInputFrame,
    DetectorInputPipeline, DetectorInputPipelineConfig, ManualClock, NormalizedWaveformRecord,
    ResponseCorrectionProfile, WaveformHealthConfig, normalize_archive_record,
};
use eew_detect::{
    CandidateDetector, Onset, Phase, ResetReason, StationTimingError, Step, ThresholdBasis,
    candidate::{Eligibility, EligibilityReason},
    pick::{PhaseFamily, PickState},
    recursive_sta_lta::{Config as StaLtaConfig, Detector as StaLtaDetector},
};
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_ingest::{
    AdmittedStationXmlSnapshot, MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance,
    admit_stationxml,
};
use eew_station::{
    FrameOutcome, FrameResetReason, StationError, StationProcessor, StationProcessorConfig,
};
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};

const NETWORK: &str = "XF";
const STATION: &str = "ADP01";
const LOCATION: &str = "00";
const CHANNELS: [&str; 3] = ["HHZ", "HHN", "HHE"];
const RATE_HZ: f64 = 100.0;
const SAMPLE_PERIOD_NANOS: u64 = 10_000_000;
/// One assembly window at the instrument rate.
const SAMPLES_PER_SECOND: usize = 100;

struct Archive {
    _directory: tempfile::TempDir,
    writer: CaptureWriter,
}

impl Archive {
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
        samples: &[i32],
        ordinal: u64,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        let bytes = record_bytes(station, channel, first_sample_index, samples)?;
        self.admit(
            metadata,
            station,
            channel,
            (first_sample_index, samples.len()),
            &bytes,
            ordinal,
        )
    }

    fn admit(
        &self,
        metadata: &AdmittedStationXmlSnapshot,
        station: &str,
        channel: &str,
        sample_span: (usize, usize),
        bytes: &[u8],
        ordinal: u64,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        let (first_sample_index, sample_count) = sample_span;
        let origin = ArchiveOrigin {
            provider: "test-archive".to_owned(),
            endpoint: "test-bucket".to_owned(),
            // The count is part of the key because two packetizations of the
            // same signal produce different bytes at the same start index, and
            // the capture writer refuses to file two payloads under one
            // identity -- correctly.
            object_key: format!(
                "{station}-{channel}-{first_sample_index}-{}.ms",
                sample_count
            ),
            receipt_sha256: "a".repeat(64),
        };
        Ok(Arc::new(normalize_archive_record(
            &self.writer,
            &origin,
            bytes,
            ordinal,
            MiniSeedLimits::default(),
            &[metadata],
        )?))
    }
}

fn start_time(sample_index: usize) -> Result<NanoTime, Box<dyn Error>> {
    let offset_nanos = u64::try_from(sample_index)?
        .checked_mul(SAMPLE_PERIOD_NANOS)
        .ok_or("offset overflow")?;
    let absolute_second = 3_u64
        .checked_add(offset_nanos / 1_000_000_000)
        .ok_or("second overflow")?;
    let minute = 2_u64
        .checked_add(absolute_second / 60)
        .ok_or("minute overflow")?;
    if minute >= 60 {
        return Err("record crossed an hour boundary".into());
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
    samples: &[i32],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let record = MseedRecord::new_v3()
        .with_nslc(NETWORK, station, LOCATION, channel)
        .with_start_time(start_time(first_sample_index)?)
        .with_sample_rate(RATE_HZ)
        .with_encoding(EncodingFormat::Int32)
        .with_samples(Samples::Int(samples.to_vec()));
    Ok(encode(&record)?)
}

/// A two-origin-zero, two-stable-pole velocity response.
///
/// The one analog family ADR-0038 registers as causally correctable. A bare
/// instrument sensitivity is not enough: the response-correction stage refuses
/// an unregistered chain rather than inventing one, so a fixture without poles
/// and zeros produces frames with no canonical output at all — which is what
/// the first version of this test measured.
fn channel_xml(channel: &str) -> String {
    let (azimuth, dip) = match channel {
        "HHZ" => (0.0, -90.0),
        "HHN" => (0.0, 0.0),
        _ => (90.0, 0.0),
    };
    format!(
        r#"<Channel code="{channel}" locationCode="{LOCATION}" startDate="2026-01-01T00:00:00Z">
  <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip>
  <SampleRate>{RATE_HZ}</SampleRate>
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

fn snapshot(station: &str) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    let channels = CHANNELS.map(channel_xml).join("");
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>adapter</Source>
  <Created>2026-08-21T00:00:00Z</Created>
  <Network code="{NETWORK}" startDate="2026-01-01T00:00:00Z">
    <Station code="{station}" startDate="2026-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
      <Site><Name>Adapter</Name></Site>{channels}
    </Station>
  </Network>
</FDSNStationXML>"#
    );
    let provenance = StationXmlSnapshotProvenance::new(
        eew_domain::ProviderId::new("adapter-provider")?,
        eew_domain::EndpointId::new("adapter-endpoint")?,
        eew_domain::TransportSessionId::new("adapter-session")?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
        "https://example.invalid/stationxml",
    )?;
    Ok(admit_stationxml(
        document.as_bytes(),
        provenance,
        StationXmlLimits::default(),
    )?)
}

/// Samples before an onset must outlast the detector's warmup.
///
/// `Config::unselected` warms up for ten seconds; at 100 Hz that is a thousand
/// samples, and an arrival inside it can never trigger however large it is.
const WARMUP_SAMPLES: usize = 1_500;

/// Quiet noise, then a steep, impulsive, vertically polarized arrival.
///
/// Shaped for the P path on purpose: the motion is linear, steeply inclined,
/// and grows on every component. That is the arrival the path is supposed to
/// name, and building one lets the negative cases below mean something.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "a synthetic fixture whose sample counts and amplitudes are small constants"
)]
fn waveform(count: usize, onset: usize) -> [Vec<i32>; 3] {
    let mut vertical = Vec::with_capacity(count);
    let mut north = Vec::with_capacity(count);
    let mut east = Vec::with_capacity(count);
    for index in 0..count {
        let noise = match index % 5 {
            0 => 2,
            1 => -1,
            2 => 1,
            3 => -2,
            _ => 0,
        };
        if index < onset {
            vertical.push(noise);
            north.push(noise);
            east.push(-noise);
        } else {
            let age = index - onset;
            // A decaying oscillation, large on the vertical and small but
            // present on the horizontals: linear, steep, growing everywhere.
            let envelope = 400.0 * (-(age as f64) / 60.0).exp();
            let phase = (age as f64) * 0.7;
            let swing = envelope * phase.sin();
            vertical.push(swing as i32 + noise);
            north.push((swing * 0.12) as i32 + noise);
            east.push((swing * 0.09) as i32 - noise);
        }
    }
    [vertical, north, east]
}

/// A clock the adapter can measure its own compute against.
///
/// The same shape the waveform chain uses. Sharing the clock domain is what
/// makes the preprocessing time already on a frame and the adapter's own
/// compute time comparable at all.
fn manual_clock() -> Result<ManualClock, Box<dyn Error>> {
    let offset = 120_000_000_000_i64;
    Ok(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            1_786_672_800_000_000_000_i64
                .checked_add(offset)
                .ok_or("station fixture UTC overflow")?,
        )?),
        MonotonicTimestamp::from_nanos(u64::try_from(offset)?),
    ))
}

fn pipeline_config() -> Result<DetectorInputPipelineConfig, Box<dyn Error>> {
    Ok(DetectorInputPipelineConfig::new(
        ComponentAssemblyConfig::new(250_000_000, 64, 256, 64, 32, 128, 512)?,
        WaveformHealthConfig::default(),
        eew_core::CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 64, 4_096)?,
        CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)?,
        CanonicalOrientationConfig::bounded(),
        ComponentCoherenceConfig::new(2, 32, 32, 4_096)?,
    ))
}

/// Runs the waveform chain and returns the frames a detector would consume.
fn frames(
    archive: &Archive,
    metadata: &AdmittedStationXmlSnapshot,
    traces: &[Vec<i32>; 3],
    window_samples: usize,
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    frames_for(archive, &[(metadata, STATION)], traces, window_samples)
}

/// The chain over one or more stations sharing one delivery order.
fn frames_for(
    archive: &Archive,
    stations: &[(&AdmittedStationXmlSnapshot, &str)],
    traces: &[Vec<i32>; 3],
    window_samples: usize,
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    frames_for_config(
        archive,
        stations,
        traces,
        window_samples,
        pipeline_config()?,
    )
}

fn frames_for_config(
    archive: &Archive,
    stations: &[(&AdmittedStationXmlSnapshot, &str)],
    traces: &[Vec<i32>; 3],
    window_samples: usize,
    config: DetectorInputPipelineConfig,
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    );
    let mut pipeline = DetectorInputPipeline::new(config);
    let mut produced = Vec::new();
    let mut ordinal = 0;
    let total = traces[0].len();
    let mut first = 0;
    let mut advanced_through = 0;
    while first < total {
        let end = (first + window_samples).min(total);
        for (metadata, station) in stations {
            for (channel, trace) in CHANNELS.iter().zip(traces) {
                let record = archive.record(
                    metadata,
                    station,
                    channel,
                    first,
                    &trace[first..end],
                    ordinal,
                )?;
                ordinal += 1;
                produced.extend(pipeline.ingest(&record, &clock)?.into_frames());
                clock.advance(DurationNanos::from_nanos(1))?;
            }
        }
        // Advance only on a whole-window boundary.
        //
        // The bounded reorder deadline is 250 ms, so advancing by the duration
        // of a half-window record expires it before the window's second half
        // arrives, and the window is emitted half-covered. That is the harness
        // delivering records later than the wall clock says they exist, not the
        // chain misbehaving -- so the clock waits until a window's records have
        // all been handed over, exactly as a live feed's would.
        if end.is_multiple_of(SAMPLES_PER_SECOND) {
            let covered = u64::try_from(end - advanced_through)?
                .checked_mul(SAMPLE_PERIOD_NANOS)
                .ok_or("record duration overflow")?;
            clock.advance(DurationNanos::from_nanos(covered))?;
            advanced_through = end;
        }
        first = end;
    }
    clock.advance(DurationNanos::from_nanos(500_000_000))?;
    produced.extend(pipeline.advance(&clock)?);
    produced.extend(pipeline.finish(&clock)?);
    assert!(!pipeline.is_poisoned(), "the waveform chain poisoned");
    Ok(produced)
}

/// Builds one detector at whatever rate the station's frames arrive at.
fn build_detector(rate_hz: f64) -> Result<StaLtaDetector, StationError> {
    StaLtaDetector::new(StaLtaConfig::unselected(), rate_hz).map_err(|error| {
        StationError::UnusableDetector {
            rate_hz,
            detail: error.to_string(),
        }
    })
}

type Processor = StationProcessor<StaLtaDetector, fn(f64) -> Result<StaLtaDetector, StationError>>;

fn processor() -> Result<Processor, Box<dyn Error>> {
    Ok(StationProcessor::new(
        StationProcessorConfig::unselected(),
        build_detector as fn(f64) -> Result<StaLtaDetector, StationError>,
    )?)
}

#[test]
fn opt_in_diagnostics_match_both_actual_detectors_without_changing_products()
-> Result<(), Box<dyn Error>> {
    let produced = frames(
        &Archive::new()?,
        &snapshot(STATION)?,
        &waveform(4_000, WARMUP_SAMPLES),
        100,
    )?;
    check_actual_diagnostics(
        &produced,
        build_detector,
        StationProcessorConfig::unselected(),
    )?;
    check_actual_diagnostics(
        &produced,
        |rate_hz| {
            eew_detect::baer_kradolfer::Detector::new(
                eew_detect::baer_kradolfer::Config::unselected(),
                rate_hz,
            )
            .map_err(|error| StationError::UnusableDetector {
                rate_hz,
                detail: error.to_string(),
            })
        },
        StationProcessorConfig::unselected(),
    )?;
    let mut aligned = StationProcessorConfig::unselected();
    let crossing_aligned = eew_detect::refine::WindowPosition::CrossingAligned;
    aligned.phase_polarization_at_refinement_end = true;
    assert!(aligned.validate().is_err());
    aligned.phase_polarization_at_refinement_end = false;
    aligned.phase_energy_window = Some(crossing_aligned);
    assert!(aligned.validate().is_err());
    aligned.refinement.window_position = crossing_aligned;
    check_actual_diagnostics(&produced, build_detector, aligned.clone())?;
    aligned.phase_polarization_at_refinement_end = true;
    check_actual_diagnostics(&produced, build_detector, aligned)
}

fn check_actual_diagnostics<D: CandidateDetector + Clone>(
    produced: &[DetectorInputFrame],
    make: fn(f64) -> Result<D, StationError>,
    config: StationProcessorConfig,
) -> Result<(), Box<dyn Error>> {
    use eew_detect::phase_criteria::Comparison;

    let aligned_energy =
        config.phase_energy_window == Some(eew_detect::refine::WindowPosition::CrossingAligned);
    let aligned_polarization = config.phase_polarization_at_refinement_end;
    let p_limits = (
        config.p_thresholds.maximum_horizontality,
        config.p_thresholds.maximum_horizontal_growth_ratio,
    );
    let s_limits = (
        config.s_thresholds.minimum_horizontality,
        config.s_thresholds.minimum_horizontal_growth_ratio,
    );
    let mut normal = StationProcessor::new(config.clone(), make)?;
    let mut observed = StationProcessor::new(config, make)?;
    let mut direct = make(50.0)?;
    let mut covariance = eew_detect::polarization::Covariance::new(1.0, 50.0)
        .map_err(|reason| format!("unusable diagnostic covariance: {reason:?}"))?;
    let mut covariance_by_index = Vec::new();
    let mut saw_covariance_change_after_cutoff = false;
    let clock = manual_clock()?;
    let mut warmup = 0;
    let mut noise_updates = 0;
    let mut candidates = 0;
    let mut picks = 0;
    let mut terminals = std::collections::BTreeSet::new();
    let mut owners = std::collections::BTreeSet::new();
    for frame in produced {
        let expected = normal.observe(frame, &clock)?;
        let before = observed.statistics();
        let actual = observed.observe_with_diagnostics(frame, &clock)?;
        assert!(expected.diagnostics().is_none());
        assert_eq!(actual.candidates(), expected.candidates());
        assert_eq!(actual.picks(), expected.picks());
        assert_eq!(actual.resets(), expected.resets());
        assert_eq!(
            actual.precision_continuity(),
            expected.precision_continuity()
        );
        assert_eq!(normal.statistics(), observed.statistics());
        let diagnostic = actual.diagnostics().ok_or("missing opt-in diagnostic")?;
        assert_eq!(
            diagnostic.schema_version,
            eew_station::STATION_FRAME_DIAGNOSTICS_SCHEMA
        );
        for reason in actual.resets() {
            direct.reset(reason.detector_reason());
            covariance.clear();
            covariance_by_index.clear();
        }
        let mut expected_reports = Vec::new();
        if let Some(samples) = frame.canonical() {
            let first = samples
                .validity()
                .valid_from_output_sample_index
                .unwrap_or(samples.values().len());
            let eligibility = match frame.component_window().summary().eligibility {
                eew_core::ComponentEligibility::Eligible => Eligibility::Eligible,
                eew_core::ComponentEligibility::Degraded => Eligibility::DetectOnly,
                eew_core::ComponentEligibility::Ineligible => Eligibility::Excluded,
            };
            for (index, vector) in samples.values().iter().enumerate().skip(first) {
                covariance.push(eew_detect::polarization::Zne {
                    vertical: vector.z_up,
                    north: vector.north,
                    east: vector.east,
                });
                if aligned_polarization {
                    covariance_by_index.push(covariance.measure());
                }
                let phase_before = direct.phase();
                let available_before = direct.characteristic_value().is_some();
                let seen_before = direct.samples_seen();
                let step = direct.observe(vector.z_up, eligibility);
                expected_reports.push((
                    index,
                    eew_station::DetectorSampleObservation {
                        phase_before,
                        phase_after: step.phase,
                        characteristic_available_before: available_before,
                        characteristic_available_after: direct.characteristic_value().is_some(),
                        noise_updated: step.noise_updated,
                        sample_count_advanced: direct.samples_seen() > seen_before,
                        eligibility,
                    },
                ));
                warmup += usize::from(step.phase == Phase::Warmup);
                noise_updates += usize::from(step.noise_updated);
            }
        }
        let expanded = diagnostic
            .method_ranges
            .iter()
            .flat_map(|range| {
                assert!(
                    range.first_canonical_sample_index < range.end_canonical_sample_index_exclusive
                );
                (range.first_canonical_sample_index..range.end_canonical_sample_index_exclusive)
                    .map(|index| (index, range.observation))
            })
            .collect::<Vec<_>>();
        assert_eq!(expanded, expected_reports);
        assert_eq!(diagnostic.pick_assessments.len(), actual.picks().len());
        for scored in &diagnostic.refinement_assessments {
            let frame_end = covariance.measure();
            if aligned_polarization {
                let cutoff = scored.window.last_index;
                assert_eq!(scored.polarization_end_index, Some(cutoff));
                let expected = covariance_by_index[usize::try_from(cutoff)?];
                assert_eq!(scored.polarization, expected);
                saw_covariance_change_after_cutoff |= expected != frame_end;
            } else {
                assert_eq!(scored.polarization_end_index, None);
                assert_eq!(scored.polarization, frame_end);
            }
        }
        for (assessment, pick) in diagnostic.pick_assessments.iter().zip(actual.picks()) {
            assert_eq!(assessment.candidate_id, pick.candidate_id);
            let scored = diagnostic
                .refinement_assessments
                .iter()
                .find(|scored| scored.candidate_id == pick.candidate_id)
                .ok_or("accepted fixture pick has no scored refiner window")?;
            assert_eq!(scored.window.winning_index, assessment.refined_onset_index);
            assert_eq!(scored.winning_utc, pick.onset_utc);
            if aligned_energy {
                assert_eq!(assessment.energy_start_index, scored.window.first_index);
                assert_eq!(
                    assessment.energy_end_index_inclusive,
                    scored.window.last_index
                );
            }
            assert_eq!(scored.polarization_bits_le, assessment.polarization_bits_le);
            assert_eq!(
                scored.window.numeric_bits_le,
                [
                    scored.window.criterion,
                    scored.window.before_variance,
                    scored.window.following_variance
                ]
                .map(f64::to_le_bytes)
            );
            assert_eq!(assessment.family, pick.family);
            assert_eq!(assessment.picker, pick.picker.algorithm);
            assert_eq!(assessment.polarization, scored.polarization);
            assert!(assessment.energy_start_index <= assessment.first_crossing_index);
            assert!(assessment.first_crossing_index <= assessment.energy_end_index_inclusive);
            assert!(assessment.energy_start_index <= assessment.refined_onset_index);
            assert!(assessment.refined_onset_index <= assessment.energy_end_index_inclusive);
            assert_eq!(
                assessment.previous_onset_index.is_none(),
                assessment.picker == eew_detect::p_pick::PICKER
            );
            let measured = scored.polarization.map_err(|reason| {
                format!("accepted fixture pick has unavailable covariance: {reason:?}")
            })?;
            let criteria = assessment.phase_criteria;
            let ((direction_limit, growth_ratio_limit), comparison) =
                if assessment.previous_onset_index.is_none() {
                    (p_limits, Comparison::AtMost)
                } else {
                    (s_limits, Comparison::AtLeast)
                };
            assert_eq!(criteria.horizontality.comparison, comparison);
            assert_eq!(criteria.horizontal_growth_ratio.comparison, comparison);
            assert_eq!(
                criteria.horizontality.threshold.to_bits(),
                direction_limit.to_bits()
            );
            assert_eq!(
                criteria.horizontal_growth_ratio.threshold.to_bits(),
                growth_ratio_limit.to_bits()
            );
            assert_eq!(
                criteria.horizontality.measured.to_bits(),
                measured.horizontality.to_bits()
            );
            assert_eq!(
                criteria.horizontal_growth_ratio.measured.to_bits(),
                assessment
                    .amplitude_evolution
                    .horizontal_growth_ratio()
                    .to_bits()
            );
            assert_eq!(
                criteria.horizontality.passed && criteria.horizontal_growth_ratio.passed,
                pick.family != eew_detect::PhaseFamily::Indeterminate
            );
            assert_eq!(
                assessment.polarization_bits_le,
                Some(
                    [
                        measured.rectilinearity,
                        measured.horizontality,
                        measured.horizontal_energy_fraction,
                    ]
                    .map(f64::to_le_bytes)
                )
            );
            assert_eq!(
                assessment.amplitude_evolution_bits_le,
                [
                    assessment.amplitude_evolution.horizontal_growth,
                    assessment.amplitude_evolution.vertical_growth,
                ]
                .map(f64::to_le_bytes)
            );
        }
        owners.extend(
            actual
                .candidates()
                .iter()
                .map(|candidate| candidate.candidate_id.clone()),
        );
        for candidate in &diagnostic.deferred_picks {
            assert!(owners.contains(&candidate.candidate_id));
            assert!(!terminals.contains(&candidate.candidate_id));
            assert!(matches!(
                candidate.refusal,
                eew_detect::refine::Refused::WindowIncomplete { .. }
            ));
        }
        for identity in actual
            .picks()
            .iter()
            .map(|pick| &pick.candidate_id)
            .chain(
                diagnostic
                    .declined_picks
                    .iter()
                    .map(|decline| &decline.candidate_id),
            )
            .chain(
                diagnostic
                    .discarded_pending_candidates
                    .iter()
                    .map(|discard| &discard.candidate_id),
            )
        {
            assert!(owners.contains(identity));
            assert!(
                terminals.insert(identity.clone()),
                "duplicate terminal disposition"
            );
        }
        assert_eq!(
            diagnostic.declined_picks.len() as u64,
            observed.statistics().declined_picks - before.declined_picks
        );
        assert_eq!(
            owners.len() - terminals.len(),
            observed.statistics().pending_candidates
        );
        candidates += actual.candidates().len();
        picks += actual.picks().len();
    }
    assert!(!aligned_polarization || saw_covariance_change_after_cutoff);
    assert!(warmup > 0 && noise_updates > 0 && candidates > 0 && picks > 0);
    Ok(())
}

#[test]
fn opt_in_diagnostic_failure_rolls_back_and_retries_complete_outcomes() -> Result<(), Box<dyn Error>>
{
    let produced = frames(
        &Archive::new()?,
        &snapshot(STATION)?,
        &waveform(3_000, WARMUP_SAMPLES),
        100,
    )?;
    let clock = manual_clock()?;
    let mut reference = processor()?;
    let mut recovered = processor()?;
    let mut failed = false;
    for frame in &produced {
        let expected = reference.observe_with_diagnostics(frame, &clock)?;
        if !failed && !expected.picks().is_empty() {
            let before = recovered.statistics();
            let bad = SequenceClock {
                readings: Mutex::new(VecDeque::from([
                    Ok(clock.now()?),
                    Err(ClockError::Poisoned),
                ])),
            };
            assert!(matches!(
                recovered.observe_with_diagnostics(frame, &bad),
                Err(StationError::Clock(ClockError::Poisoned))
            ));
            assert_eq!(recovered.statistics(), before);
            failed = true;
        }
        assert_eq!(recovered.observe_with_diagnostics(frame, &clock)?, expected);
        assert_eq!(recovered.statistics(), reference.statistics());
    }
    assert!(failed, "actual refined-pick frame required");
    Ok(())
}

#[test]
fn opt_in_diagnostics_record_pending_work_discarded_by_invalid_input() -> Result<(), Box<dyn Error>>
{
    let warm = validity_frames(2_450_000_000)?;
    let ready = validity_frames(1_000_000)?;
    let invalid = warm
        .iter()
        .find(|frame| {
            frame.canonical().is_some_and(|samples| {
                samples.validity().valid_sample_count == 0
                    && ready.iter().any(|prior| {
                        prior.canonical().is_some_and(|p| {
                            p.validity().valid_sample_count > 0
                                && p.output_end_exclusive_utc() == samples.output_start_utc()
                        })
                    })
            })
        })
        .ok_or("no invalid frame with usable prior")?;
    let start = invalid
        .canonical()
        .ok_or("no canonical")?
        .output_start_utc();
    let prior = ready
        .iter()
        .find(|frame| {
            frame.canonical().is_some_and(|samples| {
                samples.validity().valid_sample_count > 0
                    && samples.output_end_exclusive_utc() == start
            })
        })
        .ok_or("no prior")?;
    let mut config = StationProcessorConfig::unselected();
    config.refinement.post_seconds = 2.0;
    let mut processor = StationProcessor::new(config, |rate_hz| {
        Ok(ValidityProbe {
            rate_hz,
            configuration_error: false,
            observed_bits: Rc::new(RefCell::new(Vec::new())),
            seen: 0,
            last_reset: ResetReason::FirstObservation,
            emissions: Some(vec![(0, 0)]),
        })
    })?;
    let clock = manual_clock()?;
    let first = processor.observe_with_diagnostics(prior, &clock)?;
    assert_eq!(first.candidates().len(), 1);
    assert_eq!(processor.statistics().pending_candidates, 1);
    assert_eq!(
        first
            .diagnostics()
            .ok_or("diagnostic absent")?
            .deferred_picks
            .len(),
        1
    );
    let second = processor.observe_with_diagnostics(invalid, &clock)?;
    let diagnostic = second.diagnostics().ok_or("diagnostic absent")?;
    assert_eq!(diagnostic.discarded_pending_candidates.len(), 1);
    assert_eq!(
        diagnostic.discarded_pending_candidates[0].candidate_id,
        first.candidates()[0].candidate_id
    );
    assert_eq!(
        diagnostic.discarded_pending_candidates[0].reset_reason,
        FrameResetReason::InvalidCanonicalSamples
    );
    assert!(diagnostic.method_ranges.is_empty() && diagnostic.declined_picks.is_empty());
    assert_eq!(processor.statistics().pending_candidates, 0);
    assert_eq!(processor.statistics().declined_picks, 0);
    Ok(())
}

/// Authored seam probe: record every value actually consumed and emit once
/// after each reset, so timestamps and discarded pending state are observable.
#[derive(Clone, Debug)]
struct ValidityProbe {
    rate_hz: f64,
    configuration_error: bool,
    observed_bits: Rc<RefCell<Vec<u64>>>,
    seen: u64,
    last_reset: ResetReason,
    emissions: Option<Vec<(u64, u64)>>,
}

impl CandidateDetector for ValidityProbe {
    fn configuration(&self) -> Result<eew_detect::DetectorConfiguration, serde_json::Error> {
        if self.configuration_error {
            return Err(<serde_json::Error as serde::ser::Error>::custom(
                "authored configuration failure",
            ));
        }
        Ok(eew_detect::DetectorConfiguration {
            sample_rate_hz: self.rate_hz,
            parameters: serde_json::json!({"emissions": self.emissions}),
        })
    }

    fn detector(&self) -> &'static str {
        "authored-validity-probe"
    }
    fn detector_version(&self) -> &'static str {
        "1"
    }
    fn threshold_basis(&self) -> ThresholdBasis {
        ThresholdBasis::Unselected
    }
    fn threshold_version(&self) -> &str {
        "authored-probe/1"
    }
    fn observe(&mut self, value: f64, _eligibility: Eligibility) -> Step {
        self.observed_bits.borrow_mut().push(value.to_bits());
        let crossing = self.emissions.as_ref().map_or_else(
            || (self.seen == 0).then_some(0),
            |emissions| {
                emissions
                    .iter()
                    .find_map(|&(emitted, crossing)| (self.seen == emitted).then_some(crossing))
            },
        );
        let candidate = crossing.map(|first_crossing_index| Onset {
            first_crossing_index,
            first_crossing_value: 1.0,
            peak_value: 1.0,
            threshold: 0.5,
        });
        self.seen += 1;
        Step {
            characteristic_value: 1.0,
            phase: Phase::Quiet,
            noise_updated: false,
            candidate,
        }
    }
    fn reset(&mut self, reason: ResetReason) {
        self.seen = 0;
        self.last_reset = reason;
    }
    fn phase(&self) -> Phase {
        Phase::Quiet
    }
    fn samples_seen(&self) -> u64 {
        self.seen
    }
    fn characteristic_value(&self) -> Option<f64> {
        Some(1.0)
    }
    fn last_reset(&self) -> ResetReason {
        self.last_reset
    }
    fn eligibility_reasons(&self) -> Vec<EligibilityReason> {
        Vec::new()
    }
}

fn validity_frames(warmup_nanos: u64) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    let archive = Archive::new()?;
    let metadata = snapshot(STATION)?;
    let base = pipeline_config()?;
    let config = DetectorInputPipelineConfig::new(
        base.component_assembly(),
        base.waveform_health(),
        eew_core::CausalPassbandConfig::new(0.5, 20.0, warmup_nanos, 64, 4_096)?,
        base.resampling(),
        base.orientation(),
        base.component_coherence(),
    )
    .with_response_correction_profile(ResponseCorrectionProfile::CompensatedAnchorV5);
    frames_for_config(
        &archive,
        &[(&metadata, STATION)],
        &waveform(1_000, 1_000),
        100,
        config,
    )
}

/// Actual miniSEED 2 records with a 1 us Blockette 1001 quantum, reproducing
/// the retained DJJ 8.394/8.396 ms phase changes without changing sample values.
fn precision_frames(
    phases: &[i8],
    config: DetectorInputPipelineConfig,
    traces: &[Vec<i32>; 3],
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    precision_frames_from(0, phases, config, traces)
}

fn precision_frames_from(
    first_window: usize,
    phases: &[i8],
    config: DetectorInputPipelineConfig,
    traces: &[Vec<i32>; 3],
) -> Result<Vec<DetectorInputFrame>, Box<dyn Error>> {
    let archive = Archive::new()?;
    let metadata = snapshot(STATION)?;
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    );
    let mut pipeline = DetectorInputPipeline::new(config);
    let mut produced = Vec::new();
    let mut ordinal = 0;
    for (window, &phase) in phases.iter().enumerate() {
        let first = window * SAMPLES_PER_SECOND;
        for (channel, trace) in CHANNELS.iter().zip(traces) {
            let mut start = start_time(first + first_window * SAMPLES_PER_SECOND)?;
            start.nanosecond = 8_300_000;
            let record = MseedRecord::new()
                .with_nslc(NETWORK, STATION, LOCATION, channel)
                .with_start_time(start)
                .with_sample_rate(RATE_HZ)
                .with_encoding(EncodingFormat::Int32)
                .with_samples(Samples::Int(
                    trace[first..first + SAMPLES_PER_SECOND].to_vec(),
                ))
                .with_record_length(1_024)
                .with_timing_quality(100);
            let mut bytes = encode(&record)?;
            // Encoder's fixed 1000 -> 1001 layout, also used by core's
            // admitted microsecond-precision reference fixture.
            assert_eq!(&bytes[56..58], &1_001_u16.to_be_bytes());
            bytes[61] = phase.to_be_bytes()[0];
            let normalized = archive.admit(
                &metadata,
                STATION,
                channel,
                (first, SAMPLES_PER_SECOND),
                &bytes,
                ordinal,
            )?;
            ordinal += 1;
            produced.extend(pipeline.ingest(&normalized, &clock)?.into_frames());
            clock.advance(DurationNanos::from_nanos(1))?;
        }
        clock.advance(DurationNanos::from_nanos(1_000_000_000))?;
        produced.extend(pipeline.advance(&clock)?);
    }
    clock.advance(DurationNanos::from_nanos(500_000_000))?;
    produced.extend(pipeline.finish(&clock)?);
    assert!(!pipeline.is_poisoned());
    Ok(produced)
}

fn source_times(frames: &[DetectorInputFrame]) -> Result<Vec<UtcTimestamp>, Box<dyn Error>> {
    let mut times = Vec::new();
    for frame in frames {
        if let Some(canonical) = frame.canonical()
            && let Some(first) = canonical.validity().valid_from_output_sample_index
        {
            let start = canonical.output_start_utc().ok_or("missing source time")?;
            for index in first..canonical.values().len() {
                times.push(UtcTimestamp::from_unix_nanos(
                    start.unix_nanos() + i64::try_from(index)? * 20_000_000,
                )?);
            }
        }
    }
    Ok(times)
}

#[test]
fn precision_admitted_phases_keep_state_and_original_crossing_times() -> Result<(), Box<dyn Error>>
{
    let phases = [94, 94, 94, 94, 94, 96, 94, 94, 94, 94];
    let frames = precision_frames(&phases, pipeline_config()?, &waveform(1_000, 1_000))?;
    assert_eq!(frames.len(), phases.len());
    let times = source_times(&frames)?;
    let initial = frames[..5]
        .iter()
        .filter_map(DetectorInputFrame::canonical)
        .map(|samples| samples.validity().valid_sample_count)
        .sum::<usize>();
    let initial = u64::try_from(initial)?;
    let emissions = vec![(initial + 5, initial + 3), (initial + 51, initial + 49)];
    let observed = Rc::new(RefCell::new(Vec::new()));
    let mut config = StationProcessorConfig::unselected();
    config.refinement.post_seconds = 3.0;
    let mut processor = StationProcessor::new(config, |rate_hz| {
        Ok(ValidityProbe {
            rate_hz,
            configuration_error: false,
            observed_bits: observed.clone(),
            seen: 0,
            last_reset: ResetReason::FirstObservation,
            emissions: Some(emissions.clone()),
        })
    })?;
    let clock = manual_clock()?;
    let mut candidates = Vec::new();
    let mut admissions = Vec::new();
    for frame in &frames {
        let outcome = processor.observe(frame, &clock)?;
        assert!(
            outcome
                .resets()
                .iter()
                .all(|reason| *reason == FrameResetReason::FirstFrame)
        );
        candidates.extend(outcome.candidates().to_vec());
        admissions.extend(outcome.precision_continuity().cloned());
    }
    assert_eq!(processor.statistics().precision_continuations, 2);
    assert_eq!(
        admissions.iter().map(|a| a.delta_nanos).collect::<Vec<_>>(),
        [2_000, -2_000]
    );
    for admission in &admissions {
        assert_eq!(admission.allowance_nanos, 2_001);
        assert_eq!(admission.ambiguity_period_nanos, 10_000_000);
        assert_eq!(
            admission.current_window_index,
            admission.previous_window_index + 1
        );
        assert_eq!(
            admission.current_start_utc.unix_nanos() - admission.previous_end_utc.unix_nanos(),
            i64::try_from(admission.delta_nanos)?
        );
    }
    assert_eq!(candidates.len(), emissions.len());
    for (candidate, &(latest, crossing)) in candidates.iter().zip(&emissions) {
        assert_eq!(candidate.first_sample_utc, times[0]);
        assert_eq!(candidate.latest_sample_utc, times[usize::try_from(latest)?]);
        assert_eq!(
            candidate.first_crossing_utc,
            times[usize::try_from(crossing)?]
        );
        candidate.validate()?;
    }
    let expected = frames
        .iter()
        .filter_map(DetectorInputFrame::canonical)
        .flat_map(|samples| {
            samples.values()[samples
                .validity()
                .valid_from_output_sample_index
                .unwrap_or(samples.values().len())..]
                .iter()
                .map(|v| v.z_up.to_bits())
        })
        .collect::<Vec<_>>();
    assert_eq!(*observed.borrow(), expected);
    Ok(())
}

#[test]
fn precision_does_not_bridge_skipped_repeated_or_changed_basis_frames() -> Result<(), Box<dyn Error>>
{
    let phases = [94, 94, 94, 94, 94, 96, 94, 94, 94, 94];
    let frames = precision_frames(&phases, pipeline_config()?, &waveform(1_000, 1_000))?;
    let base = pipeline_config()?;
    let different = DetectorInputPipelineConfig::new(
        base.component_assembly(),
        base.waveform_health(),
        eew_core::CausalPassbandConfig::new(0.6, 20.0, 1_000_000, 64, 4_096)?,
        base.resampling(),
        base.orientation(),
        base.component_coherence(),
    );
    let changed = precision_frames(&phases, different, &waveform(1_000, 1_000))?;
    let restarted = precision_frames_from(5, &[94; 3], pipeline_config()?, &waveform(300, 300))?;
    for (current, expected_reason) in [
        (&frames[6], FrameResetReason::TimeDiscontinuity),
        (&frames[4], FrameResetReason::TimeDiscontinuity),
        (&changed[5], FrameResetReason::ProcessingBasisChanged),
        (&restarted[0], FrameResetReason::UpstreamDiscontinuity),
    ] {
        let mut processor =
            StationProcessor::new(StationProcessorConfig::unselected(), |rate_hz| {
                Ok(ValidityProbe {
                    rate_hz,
                    configuration_error: false,
                    observed_bits: Rc::new(RefCell::new(Vec::new())),
                    seen: 0,
                    last_reset: ResetReason::FirstObservation,
                    emissions: None,
                })
            })?;
        let clock = manual_clock()?;
        processor.observe(&frames[4], &clock)?;
        let outcome = processor.observe(current, &clock)?;
        assert!(outcome.resets().contains(&expected_reason));
        assert!(outcome.precision_continuity().is_none());
        assert_eq!(processor.statistics().precision_continuations, 0);
        let samples = current.canonical().ok_or("missing canonical")?;
        let first = samples
            .validity()
            .valid_from_output_sample_index
            .ok_or("missing valid suffix")?;
        assert_eq!(
            outcome.candidates()[0].first_sample_utc,
            UtcTimestamp::from_unix_nanos(
                samples
                    .output_start_utc()
                    .ok_or("missing start")?
                    .unix_nanos()
                    + i64::try_from(first)? * 20_000_000,
            )?
        );
    }
    Ok(())
}

#[test]
fn precision_admitted_candidate_and_pick_utc_follow_each_source_frame() -> Result<(), Box<dyn Error>>
{
    let reference = precision_frames(
        &[94; 30],
        pipeline_config()?,
        &waveform(3_000, WARMUP_SAMPLES),
    )?;
    let phases = (0..30)
        .map(|index| if index % 2 == 0 { 94 } else { 96 })
        .collect::<Vec<_>>();
    let shifted = precision_frames(
        &phases,
        pipeline_config()?,
        &waveform(3_000, WARMUP_SAMPLES),
    )?;
    let reference_times = source_times(&reference)?;
    let shifted_times = source_times(&shifted)?;
    assert_eq!(reference_times.len(), shifted_times.len());
    let run = |frames: &[DetectorInputFrame]| -> Result<_, Box<dyn Error>> {
        let mut processor = processor()?;
        let clock = manual_clock()?;
        let mut candidates = Vec::new();
        let mut picks = Vec::new();
        for frame in frames {
            let outcome = processor.observe(frame, &clock)?;
            assert!(
                !outcome
                    .resets()
                    .contains(&FrameResetReason::TimeDiscontinuity)
            );
            candidates.extend(outcome.candidates().to_vec());
            picks.extend(outcome.picks().to_vec());
        }
        Ok((candidates, picks))
    };
    let (reference_candidates, reference_picks) = run(&reference)?;
    let (shifted_candidates, shifted_picks) = run(&shifted)?;
    assert!(!reference_candidates.is_empty() && !reference_picks.is_empty());
    assert_eq!(reference_candidates.len(), shifted_candidates.len());
    assert_eq!(reference_picks.len(), shifted_picks.len());
    let mapped = |time| -> Result<_, Box<dyn Error>> {
        Ok(shifted_times[reference_times
            .iter()
            .position(|&value| value == time)
            .ok_or("missing source ordinal")?])
    };
    let mut changed_times = 0;
    for (a, b) in reference_candidates.iter().zip(&shifted_candidates) {
        assert_eq!(b.first_sample_utc, mapped(a.first_sample_utc)?);
        assert_eq!(b.first_crossing_utc, mapped(a.first_crossing_utc)?);
        assert_eq!(b.latest_sample_utc, mapped(a.latest_sample_utc)?);
        assert_eq!(
            a.characteristic_value.to_bits(),
            b.characteristic_value.to_bits()
        );
        changed_times += usize::from(a.first_crossing_utc != b.first_crossing_utc);
        b.validate()?;
    }
    for (a, b) in reference_picks.iter().zip(&shifted_picks) {
        assert_eq!(b.onset_utc, mapped(a.onset_utc)?);
        assert_eq!(a.family, b.family);
        changed_times += usize::from(a.onset_utc != b.onset_utc);
        b.validate()?;
    }
    assert!(
        changed_times > 0,
        "the fixture must exercise shifted product timestamps"
    );
    Ok(())
}

#[test]
fn canonical_invalid_samples_never_reach_detector_and_valid_suffix_keeps_utc()
-> Result<(), Box<dyn Error>> {
    let produced = validity_frames(2_450_000_000)?;
    let observed = Rc::new(RefCell::new(Vec::new()));
    let mut processor = StationProcessor::new(StationProcessorConfig::unselected(), |rate_hz| {
        Ok(ValidityProbe {
            rate_hz,
            configuration_error: false,
            observed_bits: observed.clone(),
            seen: 0,
            last_reset: ResetReason::FirstObservation,
            emissions: None,
        })
    })?;
    let clock = manual_clock()?;
    let mut expected = Vec::new();
    let mut first_valid_utc = None;
    let mut invalid_frames = 0;
    let mut partial_frames = 0;
    let mut candidates = Vec::new();
    for frame in &produced {
        let canonical = frame
            .canonical()
            .ok_or("missing authored canonical product")?;
        let validity = canonical.validity();
        match validity.valid_from_output_sample_index {
            None => invalid_frames += 1,
            Some(first) => {
                partial_frames += usize::from(first > 0);
                if first_valid_utc.is_none() {
                    let start = canonical.output_start_utc().ok_or("missing start")?;
                    first_valid_utc = Some(UtcTimestamp::from_unix_nanos(
                        start.unix_nanos() + i64::try_from(first)? * 20_000_000,
                    )?);
                }
                expected.extend(canonical.values()[first..].iter().map(|v| v.z_up.to_bits()));
            }
        }
        let outcome = processor.observe(frame, &clock)?;
        if validity.valid_sample_count == 0 {
            assert!(outcome.candidates().is_empty());
            assert!(outcome.picks().is_empty());
            assert_eq!(processor.statistics().samples_observed, 0);
        }
        candidates.extend(outcome.candidates().to_vec());
    }
    assert!(invalid_frames > 0 && partial_frames > 0 && !expected.is_empty());
    assert_eq!(*observed.borrow(), expected);
    assert_eq!(
        processor.statistics().samples_observed,
        u64::try_from(expected.len())?
    );
    let stats = processor.statistics();
    assert_eq!(stats.processor_identity, "eew-station/frame-to-pick/5");
    assert_eq!(stats.schema_version, "eew.station-processor.statistics/5");
    assert_eq!(stats.frames_without_valid_canonical_samples, invalid_frames);
    let total = produced
        .iter()
        .filter_map(DetectorInputFrame::canonical)
        .map(|samples| samples.values().len())
        .sum::<usize>();
    assert_eq!(
        stats.invalid_canonical_samples_skipped,
        u64::try_from(total - expected.len())?
    );
    assert_eq!(candidates.len(), 1);
    let candidate = &candidates[0];
    assert_eq!(
        candidate.first_sample_utc,
        first_valid_utc.ok_or("no valid source time")?
    );
    assert_eq!(candidate.first_crossing_utc, candidate.first_sample_utc);
    assert_eq!(candidate.latest_sample_utc, candidate.first_sample_utc);
    assert!(
        candidate
            .lineage
            .pipeline_identity
            .contains("eew-station/frame-to-pick/5")
    );
    candidate
        .timing
        .as_ref()
        .ok_or("missing finalized timing")?
        .validate()?;
    Ok(())
}

#[test]
fn canonical_validity_gaps_discard_pending_history_and_match_fresh_suffix()
-> Result<(), Box<dyn Error>> {
    let warm = validity_frames(2_450_000_000)?;
    let ready = validity_frames(1_000_000)?;
    let partial = warm
        .iter()
        .find(|frame| {
            frame.canonical().is_some_and(|samples| {
                samples
                    .validity()
                    .valid_from_output_sample_index
                    .is_some_and(|first| first > 0)
            })
        })
        .ok_or("no partial validity frame")?;
    let partial_start = partial
        .canonical()
        .ok_or("partial absent")?
        .output_start_utc()
        .ok_or("partial start absent")?;
    let invalid = warm
        .iter()
        .find(|frame| {
            frame.canonical().is_some_and(|samples| {
                samples.validity().valid_sample_count == 0
                    && samples.output_end_exclusive_utc() == Some(partial_start)
            })
        })
        .ok_or("no preceding invalid frame")?;
    let invalid_start = invalid
        .canonical()
        .ok_or("invalid absent")?
        .output_start_utc()
        .ok_or("invalid start absent")?;
    for include_invalid_frame in [false, true] {
        let prefix_end = if include_invalid_frame {
            invalid_start
        } else {
            partial_start
        };
        let prior = ready
            .iter()
            .find(|frame| {
                frame.canonical().is_some_and(|samples| {
                    samples.output_end_exclusive_utc() == Some(prefix_end)
                        && samples.validity().valid_sample_count == samples.values().len()
                })
            })
            .ok_or("no valid prefix frame")?;
        let make = |observed: Rc<RefCell<Vec<u64>>>| {
            let mut config = StationProcessorConfig::unselected();
            // Keep the first candidate pending beyond this one-second frame.
            config.refinement.post_seconds = 3.0;
            StationProcessor::new(config, move |rate_hz| {
                Ok(ValidityProbe {
                    rate_hz,
                    configuration_error: false,
                    observed_bits: observed.clone(),
                    seen: 0,
                    last_reset: ResetReason::FirstObservation,
                    emissions: None,
                })
            })
        };
        let observed = Rc::new(RefCell::new(Vec::new()));
        let mut recovered = make(observed.clone())?;
        let clock = manual_clock()?;
        let first = recovered.observe(prior, &clock)?;
        assert_eq!(first.candidates().len(), 1);
        assert_eq!(recovered.statistics().pending_candidates, 1);
        observed.borrow_mut().clear();
        if include_invalid_frame {
            let outcome = recovered.observe(invalid, &clock)?;
            assert_eq!(
                outcome.resets(),
                &[FrameResetReason::InvalidCanonicalSamples]
            );
            assert!(outcome.candidates().is_empty() && outcome.picks().is_empty());
            assert_eq!(recovered.statistics().pending_candidates, 0);
            assert!(observed.borrow().is_empty());
        }
        let outcome = recovered.observe(partial, &clock)?;
        if !include_invalid_frame {
            assert!(
                outcome
                    .resets()
                    .contains(&FrameResetReason::InvalidCanonicalSamples)
            );
        }
        let fresh_bits = Rc::new(RefCell::new(Vec::new()));
        let mut fresh = make(fresh_bits.clone())?;
        let control = fresh.observe(partial, &clock)?;
        assert_eq!(*observed.borrow(), *fresh_bits.borrow());
        assert!(!observed.borrow().is_empty());
        assert_eq!(outcome.candidates().len(), 1);
        assert_eq!(control.candidates().len(), 1);
        let mut expected_candidate = control.candidates()[0].clone();
        // Recovery carries its actual reset provenance; a cold owner names
        // first_frame. Every other candidate field, including clocks, matches.
        expected_candidate.lineage.reset_reasons = vec![
            if include_invalid_frame {
                "first_frame"
            } else {
                "invalid_canonical_samples"
            }
            .to_owned(),
        ];
        assert_eq!(outcome.candidates(), &[expected_candidate]);
        assert_eq!(outcome.picks(), control.picks());
        assert_eq!(outcome.candidates().len(), 1);
        assert_eq!(
            recovered.statistics().pending_candidates,
            fresh.statistics().pending_candidates
        );
    }
    Ok(())
}

#[test]
fn a_clock_behind_the_frame_fails_before_station_state_advances() -> Result<(), Box<dyn Error>> {
    let archive = Archive::new()?;
    let metadata = snapshot(STATION)?;
    let traces = waveform(300, 200);
    let produced = frames(&archive, &metadata, &traces, 100)?;
    let frame = produced
        .iter()
        .find(|frame| frame.canonical().is_some())
        .ok_or("no canonical frame")?;
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    );
    let mut processor = processor()?;

    assert!(matches!(
        processor.observe(frame, &clock),
        Err(StationError::StationTiming(
            StationTimingError::IntervalReversed {
                interval: "adapter_handoff"
            }
        ))
    ));
    let statistics = processor.statistics();
    assert_eq!(statistics.frames_observed, 0);
    assert_eq!(statistics.tracked_stations, 0);
    Ok(())
}

struct SequenceClock {
    readings: Mutex<VecDeque<Result<ClockReading, ClockError>>>,
}

impl Clock for SequenceClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        self.readings
            .lock()
            .map_err(|_| ClockError::Poisoned)?
            .pop_front()
            .ok_or(ClockError::Poisoned)?
    }
}

#[test]
fn late_clock_failure_rolls_back_refinement_and_retries_exactly() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot(STATION)?;
    let neighbor = snapshot("ADP02")?;
    let produced = frames_for(
        &Archive::new()?,
        &[(&metadata, STATION), (&neighbor, "ADP02")],
        &waveform(3_000, WARMUP_SAMPLES),
        100,
    )?;
    let good = manual_clock()?;
    let mut control = processor()?;
    let mut prefix = Vec::new();
    let mut target = None;
    for (index, frame) in produced.iter().enumerate() {
        let outcome = control.observe(frame, &good)?;
        if !outcome.picks().is_empty() {
            target = Some((index, outcome));
            break;
        }
        prefix.push(outcome);
    }
    let (index, reference) = target.ok_or("fixture must complete an actual classical pick")?;
    let mut recovered = processor()?;
    for (frame, expected) in produced.iter().zip(&prefix) {
        assert_eq!(recovered.observe(frame, &good)?, *expected);
    }
    let before = recovered.statistics();
    assert!(before.samples_observed > 0);
    let clock = SequenceClock {
        readings: Mutex::new(VecDeque::from([Ok(good.now()?), Err(ClockError::Poisoned)])),
    };
    assert!(matches!(
        recovered.observe(&produced[index], &clock),
        Err(StationError::Clock(ClockError::Poisoned))
    ));
    assert_eq!(recovered.statistics(), before);
    assert_eq!(recovered.observe(&produced[index], &good)?, reference);
    assert_eq!(recovered.statistics(), control.statistics());
    for frame in &produced[index + 1..] {
        assert_eq!(
            recovered.observe(frame, &good)?,
            control.observe(frame, &good)?
        );
    }
    assert_eq!(recovered.statistics(), control.statistics());
    Ok(())
}

#[test]
fn late_timing_failures_remove_new_station_state_and_allow_exact_retry()
-> Result<(), Box<dyn Error>> {
    let metadata = snapshot(STATION)?;
    let produced = frames(&Archive::new()?, &metadata, &waveform(300, 200), 100)?;
    let frame = produced
        .iter()
        .find(|frame| {
            frame
                .canonical()
                .is_some_and(|samples| samples.validity().valid_sample_count > 0)
        })
        .ok_or("no valid frame")?;
    let good = manual_clock()?;
    let started = good.now()?;
    let timing = frame.timing_breakdown()?;
    for completion in [
        Err(ClockError::Poisoned),
        Ok(ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                started.utc.utc().unix_nanos() - 1,
            )?),
            monotonic: started.monotonic,
        }),
        Ok(ClockReading {
            utc: started.utc,
            monotonic: MonotonicTimestamp::from_nanos(started.monotonic.nanos() - 1),
        }),
        Ok(ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                timing.processing_completed_at_utc.unix_nanos() - 1,
            )?),
            monotonic: started.monotonic,
        }),
    ] {
        let mut recovered = processor()?;
        let before = recovered.statistics();
        let clock = SequenceClock {
            readings: Mutex::new(VecDeque::from([Ok(started), completion])),
        };
        assert!(matches!(
            recovered.observe(frame, &clock),
            Err(StationError::Clock(_) | StationError::StationTiming(_))
        ));
        assert_eq!(recovered.statistics(), before);
        let mut control = processor()?;
        assert_eq!(
            recovered.observe(frame, &good)?,
            control.observe(frame, &good)?
        );
        assert_eq!(recovered.statistics(), control.statistics());
    }
    Ok(())
}

#[test]
fn impossible_refinement_capacity_keeps_processing_later_candidates() -> Result<(), Box<dyn Error>>
{
    use eew_detect::{
        p_pick::Rejected,
        refine::{Refused, WindowPosition},
    };
    use eew_station::PickRefusal;

    let produced = validity_frames(1_000_000)?;
    let mut config = StationProcessorConfig::unselected();
    config.max_pending_candidates = 1;
    config.refinement.window_position = WindowPosition::CrossingAligned;
    config.refinement.minimum_segment_samples = 38;
    let mut processor = StationProcessor::new(config, |rate_hz| {
        Ok(ValidityProbe {
            rate_hz,
            configuration_error: false,
            observed_bits: Rc::new(RefCell::new(Vec::new())),
            seen: 0,
            last_reset: ResetReason::FirstObservation,
            emissions: Some(vec![(55, 55), (105, 105), (155, 155)]),
        })
    })?;
    let clock = manual_clock()?;
    let mut count = 0;
    for frame in &produced {
        let outcome = processor.observe_with_diagnostics(frame, &clock)?;
        let diagnostics = outcome.diagnostics().ok_or("diagnostic absent")?;
        assert!(diagnostics.deferred_picks.is_empty());
        assert!(outcome.picks().is_empty());
        assert_eq!(diagnostics.declined_picks.len(), outcome.candidates().len());
        for (declined, candidate) in diagnostics.declined_picks.iter().zip(outcome.candidates()) {
            assert_eq!(declined.candidate_id, candidate.candidate_id);
            assert_eq!(
                declined.refusal,
                PickRefusal::P {
                    reason: Rejected::OnsetNotRefined {
                        detail: Refused::InsufficientWindowCapacity {
                            maximum: 76,
                            required: 77,
                        },
                    },
                }
            );
            count += 1;
        }
        assert_eq!(processor.statistics().pending_candidates, 0);
    }
    assert_eq!(count, 3);
    Ok(())
}

#[test]
fn pending_capacity_failure_rolls_back_the_entire_frame() -> Result<(), Box<dyn Error>> {
    let produced = validity_frames(1_000_000)?;
    let frame = produced
        .iter()
        .find(|frame| {
            frame
                .canonical()
                .is_some_and(|samples| samples.validity().valid_sample_count > 2)
        })
        .ok_or("no valid frame")?;
    let excess = Rc::new(Cell::new(true));
    let mut config = StationProcessorConfig::unselected();
    config.max_pending_candidates = 1;
    config.refinement.post_seconds = 2.0;
    let make = || {
        let excess = excess.clone();
        StationProcessor::new(config.clone(), move |rate_hz| {
            Ok(ValidityProbe {
                rate_hz,
                configuration_error: false,
                observed_bits: Rc::new(RefCell::new(Vec::new())),
                seen: 0,
                last_reset: ResetReason::FirstObservation,
                emissions: Some(if excess.get() {
                    vec![(0, 0), (1, 1)]
                } else {
                    vec![(0, 0)]
                }),
            })
        })
    };
    let mut recovered = make()?;
    let before = recovered.statistics();
    let good = manual_clock()?;
    assert!(matches!(
        recovered.observe(frame, &good),
        Err(StationError::PendingCapacityExceeded { capacity: 1, .. })
    ));
    assert_eq!(recovered.statistics(), before);
    excess.set(false);
    let mut control = make()?;
    let actual = recovered.observe(frame, &good)?;
    assert_eq!(actual, control.observe(frame, &good)?);
    assert_eq!(actual.candidates().len(), 1);
    assert_eq!(recovered.statistics().pending_candidates, 1);
    assert_eq!(recovered.statistics(), control.statistics());
    Ok(())
}

#[test]
fn a_frame_reaches_the_detector_and_produces_a_candidate() -> Result<(), Box<dyn Error>> {
    let archive = Archive::new()?;
    let metadata = snapshot(STATION)?;
    let traces = waveform(3_000, WARMUP_SAMPLES);
    let produced = frames(&archive, &metadata, &traces, 100)?;
    assert!(!produced.is_empty(), "the chain produced no frames");

    let mut processor = processor()?;

    let clock = manual_clock()?;
    let mut candidates = Vec::new();
    let mut picks = Vec::new();
    for frame in &produced {
        let outcome = processor.observe(frame, &clock)?;
        candidates.extend(outcome.candidates().to_vec());
        picks.extend(outcome.picks().to_vec());
    }

    assert!(
        !candidates.is_empty(),
        "a clear arrival produced no candidate; the seam is not carrying samples"
    );
    for candidate in &candidates {
        let detector = build_detector(candidate.lineage.sample_rate_hz)?;
        assert_eq!(
            candidate.detector.configuration_sha256,
            StationProcessorConfig::unselected().configuration_identity(&detector)?
        );
    }
    let statistics = processor.statistics();
    assert!(statistics.samples_observed > 0);
    assert_eq!(statistics.tracked_stations, 1);
    let _ = picks;
    Ok(())
}

#[test]
fn a_candidate_carries_the_lineage_the_contract_asks_for() -> Result<(), Box<dyn Error>> {
    // The failure mode a seam test exists for: a field carried across with the
    // right type and the wrong meaning, or quietly defaulted.
    let archive = Archive::new()?;
    let metadata = snapshot(STATION)?;
    let traces = waveform(3_000, WARMUP_SAMPLES);
    let produced = frames(&archive, &metadata, &traces, 100)?;

    let mut processor = processor()?;

    let clock = manual_clock()?;
    let mut candidates = Vec::new();
    for frame in &produced {
        candidates.extend(processor.observe(frame, &clock)?.candidates().to_vec());
    }
    let candidate = candidates.first().ok_or("no candidate to inspect")?;

    assert_eq!(candidate.stream.network, NETWORK);
    assert_eq!(candidate.stream.station, STATION);
    assert!(candidate.stream.canonical_source.contains(STATION));
    assert!(
        !candidate.stream.metadata_epoch.is_empty(),
        "the metadata epoch did not cross the seam"
    );
    assert_eq!(
        candidate.stream.component, None,
        "a composed three-component representation is not a named component"
    );

    // The detector ran at the resampled rate, not the instrument rate. Carrying
    // the instrument's 100 Hz here would misstate every duration computed from
    // it downstream.
    assert!(
        (candidate.lineage.sample_rate_hz - 50.0).abs() < f64::EPSILON,
        "the detector's rate was reported as {}",
        candidate.lineage.sample_rate_hz
    );
    assert!(candidate.lineage.response_corrected);
    assert!(candidate.lineage.canonical_orientation);
    assert!(!candidate.lineage.unit.is_empty());
    assert!(!candidate.lineage.pipeline_identity.is_empty());
    assert!(candidate.lineage.source_reference.is_some());

    let timing = candidate.timing.as_ref().ok_or("candidate timing absent")?;
    timing.validate()?;
    let recomposed = timing
        .observation_accumulation
        .duration
        .nanos()
        .checked_add(timing.preprocessing_compute.duration.nanos())
        .and_then(|value| value.checked_add(timing.adapter_handoff.duration.nanos()))
        .and_then(|value| value.checked_add(timing.adapter_compute.duration.nanos()))
        .ok_or("fixture timing overflow")?;
    assert_eq!(recomposed, timing.arrival_to_product.duration.nanos());
    assert_eq!(
        candidate.created_at_monotonic,
        timing.adapter_compute.completed_at
    );
    assert_eq!(candidate.created_at_utc, timing.utc.product_created_at);
    assert_eq!(
        candidate.latency.observation_wait_nanos,
        Some(timing.arrival_to_product.duration.nanos())
    );
    assert_eq!(
        candidate.latency.preprocessing_nanos,
        Some(timing.preprocessing_compute.duration.nanos())
    );
    assert_eq!(
        candidate.latency.queue_nanos,
        Some(timing.adapter_handoff.duration.nanos())
    );
    assert_eq!(
        candidate.latency.compute_nanos,
        Some(timing.adapter_compute.duration.nanos())
    );

    // Every stage the samples passed through is named, not just the composed
    // pipeline. A consumer comparing two runs needs to know which stage
    // changed.
    for stage in [
        "causal-waveform-health",
        "pz-correction",
        "decimator",
        "zne",
        "component-correlation",
    ] {
        assert!(
            candidate.lineage.pipeline_identity.contains(stage),
            "the {stage} stage identity did not cross the seam: {}",
            candidate.lineage.pipeline_identity
        );
    }

    assert!(!candidate.declares_event);
    assert!(!candidate.warning_capability);
    assert!(candidate.experimental);
    candidate.validate()?;
    Ok(())
}

#[test]
fn the_onset_reported_is_the_first_crossing_not_the_moment_of_decision()
-> Result<(), Box<dyn Error>> {
    // Section 5.1's rule, checked across the seam rather than inside the
    // detector: a stronger signal must not produce a later onset.
    let archive = Archive::new()?;
    let metadata = snapshot(STATION)?;
    let traces = waveform(3_000, WARMUP_SAMPLES);
    let produced = frames(&archive, &metadata, &traces, 100)?;

    let mut processor = processor()?;

    let clock = manual_clock()?;
    let mut candidates = Vec::new();
    for frame in &produced {
        candidates.extend(processor.observe(frame, &clock)?.candidates().to_vec());
    }
    let candidate = candidates.first().ok_or("no candidate to inspect")?;
    assert!(
        candidate.first_crossing_utc <= candidate.latest_sample_utc,
        "the crossing was reported after the sample that decided it"
    );
    assert!(candidate.first_sample_utc <= candidate.first_crossing_utc);
    Ok(())
}

#[test]
fn a_pick_names_the_candidate_it_refines_and_claims_no_more_than_it_can()
-> Result<(), Box<dyn Error>> {
    let archive = Archive::new()?;
    let metadata = snapshot(STATION)?;
    let traces = waveform(3_000, WARMUP_SAMPLES);
    let produced = frames(&archive, &metadata, &traces, 100)?;

    let mut processor = processor()?;

    let clock = manual_clock()?;
    let mut candidate_ids = Vec::new();
    let mut picks = Vec::new();
    for frame in &produced {
        let outcome = processor.observe(frame, &clock)?;
        candidate_ids.extend(
            outcome
                .candidates()
                .iter()
                .map(|candidate| candidate.candidate_id.clone()),
        );
        picks.extend(outcome.picks().to_vec());
    }

    assert!(
        !picks.is_empty(),
        "the refinement window never filled, so nothing was picked"
    );
    for pick in &picks {
        assert!(
            candidate_ids.contains(&pick.candidate_id),
            "a pick named a candidate that was never emitted"
        );
        assert!(!pick.warning_capability);
        assert!(pick.experimental);
        assert_eq!(pick.state, PickState::Refined);
        // The refinement wait is observation, not compute, and it is reported.
        assert!(pick.refinement_wait_nanos.is_some_and(|wait| wait > 0));
        let timing = pick.timing.as_ref().ok_or("pick timing absent")?;
        timing.validate()?;
        assert_eq!(
            pick.refinement_wait_nanos,
            Some(timing.refinement_observation_wait.nanos())
        );
        assert_eq!(
            timing.station_processing.adapter_compute.completed_at,
            timing.station_processing.arrival_to_product.completed_at
        );
        assert!(
            timing.station_processing.utc.product_created_at
                >= timing.station_processing.utc.preprocessing_completed_at
        );
        // An indeterminate family may not carry a detailed code; this path
        // never emits one either way.
        assert_eq!(pick.detailed_phase, None);
        assert!(matches!(
            pick.family,
            PhaseFamily::P | PhaseFamily::Indeterminate
        ));
        pick.validate()?;
    }
    Ok(())
}

#[test]
fn a_second_arrival_is_not_picked_as_a_p() -> Result<(), Box<dyn Error>> {
    // The P path declines a later arrival, and the adapter has to carry that
    // rule across the seam by remembering the stream's history rather than
    // asking the picker fresh each time.
    let archive = Archive::new()?;
    let metadata = snapshot(STATION)?;
    let mut traces = waveform(4_000, WARMUP_SAMPLES);
    // A second arrival, well after the first has decayed.
    let second = waveform(4_000, 3_000);
    for (index, trace) in traces.iter_mut().enumerate() {
        for sample in 3_000..4_000 {
            trace[sample] = trace[sample].saturating_add(second[index][sample]);
        }
    }
    let produced = frames(&archive, &metadata, &traces, 100)?;

    let mut processor = processor()?;

    let clock = manual_clock()?;
    let mut picks = Vec::new();
    for frame in &produced {
        picks.extend(processor.observe(frame, &clock)?.picks().to_vec());
    }
    let p_picks = picks
        .iter()
        .filter(|pick| pick.family == PhaseFamily::P)
        .count();
    assert!(
        p_picks <= 1,
        "{p_picks} arrivals were declared P on one continuous stream"
    );
    Ok(())
}

#[test]
fn a_frame_without_canonical_output_resets_the_station() -> Result<(), Box<dyn Error>> {
    // The barrier, carried across the seam. `eew-core` refuses to carry filter
    // memory across a hole; this side must refuse to carry a background
    // estimate across the same hole, or the detector's threshold after the gap
    // is a threshold learned before it.
    let archive = Archive::new()?;
    let metadata = snapshot(STATION)?;
    let traces = waveform(3_000, WARMUP_SAMPLES);
    let mut produced = frames(&archive, &metadata, &traces, 100)?;
    assert!(produced.len() > 4);

    let mut contiguous = processor()?;

    let clock = manual_clock()?;
    let mut saw_reset = false;
    for frame in &mut produced {
        let outcome = contiguous.observe(frame, &clock)?;
        if outcome
            .resets()
            .contains(&FrameResetReason::TimeDiscontinuity)
        {
            saw_reset = true;
        }
    }
    // A contiguous run resets exactly once, on its first frame.
    assert!(!saw_reset, "a contiguous run reported a discontinuity");
    assert_eq!(contiguous.statistics().resets, 1);

    // Now feed the same frames again to a fresh processor with a hole in them.
    let mut gapped = processor()?;
    let clock = manual_clock()?;
    let mut reasons = Vec::new();
    for (index, frame) in produced.iter().enumerate() {
        if index == 3 {
            continue;
        }
        reasons.extend(gapped.observe(frame, &clock)?.resets().to_vec());
    }
    assert!(
        reasons.contains(&FrameResetReason::TimeDiscontinuity),
        "a skipped frame did not reset the station: {reasons:?}"
    );
    Ok(())
}

#[test]
fn a_later_arrival_reaches_the_s_path_rather_than_being_dropped() -> Result<(), Box<dyn Error>> {
    // The two paths are not alternatives tried until one says yes. The P path
    // declines a later arrival because a P is the first arrival; a later
    // arrival is exactly where an S can be, so the same evidence goes to the S
    // path and nowhere else.
    //
    // What this asserts is the routing, not the classification: whether the
    // synthetic second arrival looks like an S is a property of the fixture,
    // and calling it one would be exactly the fabricated claim these records
    // exist to prevent.
    let archive = Archive::new()?;
    let metadata = snapshot(STATION)?;
    let mut traces = waveform(4_000, WARMUP_SAMPLES);
    let second = waveform(4_000, 3_000);
    for (index, trace) in traces.iter_mut().enumerate() {
        for sample in 3_000..4_000 {
            trace[sample] = trace[sample].saturating_add(second[index][sample]);
        }
    }
    let produced = frames(&archive, &metadata, &traces, 100)?;

    let mut processor = processor()?;

    let clock = manual_clock()?;
    let mut picks = Vec::new();
    for frame in &produced {
        picks.extend(processor.observe(frame, &clock)?.picks().to_vec());
    }
    assert!(picks.len() >= 2, "only {} arrival was picked", picks.len());

    // The first pick came from the P path; every later one from the S path.
    let first = picks.first().ok_or("no first pick")?;
    assert_eq!(first.picker.algorithm, "three-component-p");
    for later in picks.iter().skip(1) {
        assert_eq!(
            later.picker.algorithm, "three-component-s",
            "a later arrival was judged by the P path"
        );
        // The S path measures no first motion and says so, rather than
        // reporting Undetermined, which would mean it looked.
        assert_eq!(later.polarity, eew_detect::pick::Polarity::NotSupported);
        assert_ne!(
            later.pick_id, first.pick_id,
            "two arrivals shared a pick identity"
        );
        later.validate()?;
    }
    Ok(())
}

#[test]
fn nothing_the_adapter_emits_claims_a_selected_threshold() -> Result<(), Box<dyn Error>> {
    // ADR-0044. The detector's basis travels onto every candidate through its
    // threshold version, and the placeholder set says what it is.
    let detector = build_detector(50.0)?;
    assert_eq!(
        eew_detect::CandidateDetector::threshold_basis(&detector),
        ThresholdBasis::Unselected
    );
    assert_eq!(
        StationProcessorConfig::unselected().p_thresholds.basis,
        ThresholdBasis::Unselected
    );
    Ok(())
}

#[test]
fn an_unusable_configuration_is_refused_before_any_frame_is_read() {
    let mut config = StationProcessorConfig::unselected();
    config.polarization_seconds = 0.0;
    assert!(
        StationProcessor::new(
            config,
            build_detector as fn(f64) -> Result<StaLtaDetector, StationError>
        )
        .is_err()
    );

    let mut config = StationProcessorConfig::unselected();
    config.p_thresholds.maximum_horizontality = 1.0;
    assert!(
        StationProcessor::new(
            config,
            build_detector as fn(f64) -> Result<StaLtaDetector, StationError>
        )
        .is_err()
    );
}

#[test]
fn configuration_failure_and_wrong_factory_rate_consume_no_samples() -> Result<(), Box<dyn Error>> {
    let produced = validity_frames(1_000_000)?;
    let frame = produced
        .iter()
        .find(|frame| {
            frame
                .canonical()
                .is_some_and(|samples| samples.validity().valid_sample_count > 0)
        })
        .ok_or("no valid frame")?;
    for configuration_error in [true, false] {
        let observed = Rc::new(RefCell::new(Vec::new()));
        let mut processor =
            StationProcessor::new(StationProcessorConfig::unselected(), |rate_hz| {
                Ok(ValidityProbe {
                    rate_hz: if configuration_error {
                        rate_hz
                    } else {
                        rate_hz + 50.0
                    },
                    configuration_error,
                    observed_bits: observed.clone(),
                    seen: 0,
                    last_reset: ResetReason::FirstObservation,
                    emissions: None,
                })
            })?;
        let error = processor
            .observe(frame, &manual_clock()?)
            .expect_err("invalid configuration");
        if configuration_error {
            assert!(matches!(error, StationError::IdentitySerialization { .. }));
        } else {
            assert!(matches!(error, StationError::UnusableDetector { .. }));
        }
        assert!(observed.borrow().is_empty());
        assert_eq!(processor.statistics().tracked_stations, 0);
        assert_eq!(processor.statistics().samples_observed, 0);
        assert_eq!(processor.statistics().pending_candidates, 0);
    }
    Ok(())
}

#[test]
fn a_rate_change_rebuilds_detector_and_refinement_like_a_fresh_processor()
-> Result<(), Box<dyn Error>> {
    let metadata = snapshot(STATION)?;
    let traces = waveform(3_000, WARMUP_SAMPLES);
    let initial = frames(&Archive::new()?, &metadata, &traces, 100)?;
    let base = pipeline_config()?;
    let config = DetectorInputPipelineConfig::new(
        base.component_assembly(),
        base.waveform_health(),
        eew_core::CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 64, 4_096)?,
        CausalResamplingConfig::new(100, 64, 32, 4_096, 4_096)?,
        base.orientation(),
        base.component_coherence(),
    );
    let changed = frames_for_config(
        &Archive::new()?,
        &[(&metadata, STATION)],
        &traces,
        100,
        config,
    )?;
    let rates = Rc::new(RefCell::new(Vec::new()));
    let mut recovered = StationProcessor::new(StationProcessorConfig::unselected(), |rate_hz| {
        rates.borrow_mut().push(rate_hz);
        build_detector(rate_hz)
    })?;
    let clock = manual_clock()?;
    let initial = initial
        .iter()
        .find(|frame| {
            frame
                .canonical()
                .is_some_and(|samples| samples.validity().valid_sample_count > 0)
        })
        .ok_or("no initial valid frame")?;
    recovered.observe(initial, &clock)?;
    let mut fresh = processor()?;
    let mut candidates = 0;
    let mut picks = 0;
    let mut reset_seen = false;
    let mut last_reset = FrameResetReason::FirstFrame;
    for frame in &changed {
        let actual = recovered.observe(frame, &clock)?;
        let reference = fresh.observe(frame, &clock)?;
        reset_seen |= actual
            .resets()
            .contains(&FrameResetReason::SampleRateChanged);
        if let Some(reason) = actual.resets().last() {
            last_reset = *reason;
        }
        // A prior stream has its actual rate/validity reset provenance. Bind
        // that field to the recorded outcome; compare every other field to
        // the cold processor, including complete timing and configuration.
        let mut expected = reference.candidates().to_vec();
        for candidate in &mut expected {
            candidate.lineage.reset_reasons = vec![last_reset.as_str().to_owned()];
        }
        assert_eq!(actual.candidates(), expected);
        assert_eq!(actual.picks(), reference.picks());
        candidates += actual.candidates().len();
        picks += actual.picks().len();
    }
    assert_eq!(*rates.borrow(), vec![50.0, 100.0]);
    assert!(reset_seen);
    assert!(
        candidates > 0,
        "rate comparison must produce a real classical candidate"
    );
    assert!(
        picks > 0,
        "rate comparison must consume the rebuilt refinement state"
    );
    assert_eq!(
        recovered.statistics().pending_candidates,
        fresh.statistics().pending_candidates
    );
    Ok(())
}

#[test]
fn failed_rate_readmission_preserves_the_previous_pending_state() -> Result<(), Box<dyn Error>> {
    let metadata = snapshot(STATION)?;
    let traces = waveform(1_000, 1_000);
    let old = frames(&Archive::new()?, &metadata, &traces, 100)?;
    let base = pipeline_config()?;
    let changed = frames_for_config(
        &Archive::new()?,
        &[(&metadata, STATION)],
        &traces,
        100,
        DetectorInputPipelineConfig::new(
            base.component_assembly(),
            base.waveform_health(),
            eew_core::CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 64, 4_096)?,
            CausalResamplingConfig::new(100, 64, 32, 4_096, 4_096)?,
            base.orientation(),
            base.component_coherence(),
        ),
    )?;
    let first = old
        .iter()
        .position(|frame| {
            frame
                .canonical()
                .is_some_and(|samples| samples.validity().valid_sample_count > 0)
        })
        .ok_or("no initial frame")?;
    let attempted = changed
        .iter()
        .find(|frame| {
            frame
                .canonical()
                .is_some_and(|samples| samples.validity().valid_sample_count > 0)
        })
        .ok_or("no changed frame")?;
    let fail = Rc::new(Cell::new(false));
    let observed = Rc::new(RefCell::new(Vec::new()));
    let config = {
        let mut config = StationProcessorConfig::unselected();
        config.refinement.post_seconds = 2.0;
        config
    };
    let make = |trace: Rc<RefCell<Vec<u64>>>| {
        let fail = fail.clone();
        StationProcessor::new(config.clone(), move |rate_hz| {
            Ok(ValidityProbe {
                rate_hz,
                configuration_error: fail.get() && rate_hz == 100.0,
                observed_bits: trace.clone(),
                seen: 0,
                last_reset: ResetReason::FirstObservation,
                emissions: None,
            })
        })
    };
    let mut processor = make(observed.clone())?;
    let control_bits = Rc::new(RefCell::new(Vec::new()));
    let mut control = make(control_bits.clone())?;
    let clock = manual_clock()?;
    assert_eq!(
        processor.observe(&old[first], &clock)?,
        control.observe(&old[first], &clock)?
    );
    assert_eq!(processor.statistics().pending_candidates, 1);
    let before = processor.statistics();
    let bits = observed.borrow().clone();
    fail.set(true);
    assert!(matches!(
        processor.observe(attempted, &clock),
        Err(StationError::IdentitySerialization { .. })
    ));
    assert_eq!(*observed.borrow(), bits);
    assert_eq!(
        processor.statistics().samples_observed,
        before.samples_observed
    );
    assert_eq!(
        processor.statistics().pending_candidates,
        before.pending_candidates
    );
    assert_eq!(
        processor.observe(&old[first + 1], &clock)?,
        control.observe(&old[first + 1], &clock)?
    );
    assert_eq!(*observed.borrow(), *control_bits.borrow());
    assert_eq!(
        processor.statistics().pending_candidates,
        control.statistics().pending_candidates
    );
    Ok(())
}

#[test]
fn later_waveform_input_preserves_complete_emitted_candidates_and_picks()
-> Result<(), Box<dyn Error>> {
    let metadata = snapshot(STATION)?;
    let whole = waveform(3_000, WARMUP_SAMPLES);
    let short = whole.clone().map(|mut values| {
        values.truncate(2_200);
        values
    });
    let config = pipeline_config()?
        .with_response_correction_profile(ResponseCorrectionProfile::CompensatedAnchorV5);
    let prefix = frames_for_config(
        &Archive::new()?,
        &[(&metadata, STATION)],
        &short,
        100,
        config,
    )?;
    let extended = frames_for_config(
        &Archive::new()?,
        &[(&metadata, STATION)],
        &whole,
        100,
        config,
    )?;
    assert!(extended.len() > prefix.len());
    let good = manual_clock()?;
    let mut prefix_processor = processor()?;
    let mut extended_processor = processor()?;
    let mut candidate_count = 0;
    let mut pick_count = 0;
    for (short_frame, long_frame) in prefix.iter().zip(&extended) {
        let expected = prefix_processor.observe(short_frame, &good)?;
        let actual = extended_processor.observe(long_frame, &good)?;
        candidate_count += expected.candidates().len();
        pick_count += expected.picks().len();
        assert!(expected.candidates().iter().all(|candidate| {
            candidate
                .lineage
                .pipeline_identity
                .contains("causal-sensitivity-anchored-pz-correction/5")
        }));
        assert_eq!(
            actual, expected,
            "later source input changed an emitted product"
        );
    }
    assert!(
        candidate_count > 0 && pick_count > 0,
        "prefix must emit actual classical products"
    );
    assert_eq!(
        prefix_processor.statistics(),
        extended_processor.statistics()
    );
    for frame in &extended[prefix.len()..] {
        extended_processor.observe(frame, &good)?;
    }
    Ok(())
}

#[test]
fn station_reordering_preserves_complete_products_and_pending_state() -> Result<(), Box<dyn Error>>
{
    let first = snapshot(STATION)?;
    let second = snapshot("ADP02")?;
    let produced = frames_for_config(
        &Archive::new()?,
        &[(&first, STATION), (&second, "ADP02")],
        &waveform(3_000, WARMUP_SAMPLES),
        100,
        pipeline_config()?
            .with_response_correction_profile(ResponseCorrectionProfile::CompensatedAnchorV5),
    )?;
    let good = manual_clock()?;
    let collect = |order: Vec<&DetectorInputFrame>| -> Result<Vec<FrameOutcome>, Box<dyn Error>> {
        let mut processor = processor()?;
        Ok(order
            .into_iter()
            .map(|frame| processor.observe(frame, &good))
            .collect::<Result<_, _>>()?)
    };
    for station in [STATION, "ADP02"] {
        let own = produced
            .iter()
            .filter(|frame| frame.component_window().summary().group.station() == station)
            .collect::<Vec<_>>();
        let isolated = collect(own)?;
        assert!(
            isolated
                .iter()
                .flat_map(FrameOutcome::candidates)
                .all(|candidate| candidate
                    .lineage
                    .pipeline_identity
                    .contains("causal-sensitivity-anchored-pz-correction/5"))
        );
        assert!(
            isolated
                .iter()
                .any(|outcome| !outcome.candidates().is_empty())
        );
        assert!(isolated.iter().any(|outcome| !outcome.picks().is_empty()));
        let mut expected_statistics = None;
        for other_first in [false, true] {
            let mut ordered = produced.iter().collect::<Vec<_>>();
            ordered.sort_by_key(|frame| {
                let wanted = frame.component_window().summary().group.station() == station;
                (
                    frame
                        .component_window()
                        .summary()
                        .window_timing_basis
                        .window_index,
                    wanted == other_first,
                )
            });
            let mut processor = processor()?;
            let mut observed = Vec::new();
            for frame in ordered {
                let outcome = processor.observe(frame, &good)?;
                if frame.component_window().summary().group.station() == station {
                    observed.push(outcome);
                }
            }
            assert_eq!(
                observed, isolated,
                "station {station} changed under reordered neighbors"
            );
            let statistics = processor.statistics();
            if let Some(expected) = &expected_statistics {
                assert_eq!(&statistics, expected);
            } else {
                expected_statistics = Some(statistics);
            }
        }
    }
    Ok(())
}

#[test]
fn legal_packetizations_of_one_signal_produce_the_same_picks() -> Result<(), Box<dyn Error>> {
    // Section 8.3's packetization property, at the seam rather than inside the
    // waveform chain. The chain already proves the *frames* are invariant; what
    // this proves is that the adapter's own state -- the sample counter its
    // onsets are indexed against, the refinement ring, the polarization
    // covariance -- is driven by the frames and not by how many records built
    // them.
    let metadata = snapshot(STATION)?;
    let traces = waveform(3_000, WARMUP_SAMPLES);

    for (profile, expected_identity) in [
        (
            ResponseCorrectionProfile::LegacyV3,
            "causal-sensitivity-anchored-pz-correction/3",
        ),
        (
            ResponseCorrectionProfile::CompensatedAnchorV5,
            "causal-sensitivity-anchored-pz-correction/5",
        ),
    ] {
        let mut runs = Vec::new();
        for window_samples in [50_usize, 100, 250] {
            // A fresh archive per run. The capture writer files records by
            // provider, endpoint and ordinal, and every run restarts its ordinals
            // -- so sharing one archive asks it to store two different payloads
            // under one identity, which it refuses. Correctly.
            let archive = Archive::new()?;
            let produced = frames_for_config(
                &archive,
                &[(&metadata, STATION)],
                &traces,
                window_samples,
                pipeline_config()?.with_response_correction_profile(profile),
            )?;
            let mut processor = processor()?;
            let clock = manual_clock()?;
            let mut onsets = Vec::new();
            let mut candidates = Vec::new();
            for frame in &produced {
                let outcome = processor.observe(frame, &clock)?;
                for candidate in outcome.candidates() {
                    candidate.validate()?;
                    assert!(
                        candidate
                            .lineage
                            .pipeline_identity
                            .contains(expected_identity)
                    );
                    let mut scientific = serde_json::to_value(candidate)?;
                    // Packet sizes change capture records and upstream receipt/compute
                    // boundaries. Retain those on actual products and validate timing;
                    // exclude only these transport clocks and raw capture reference
                    // from the scientific packetization comparison.
                    for key in [
                        "created_at_utc",
                        "created_at_monotonic",
                        "latency",
                        "timing",
                    ] {
                        scientific
                            .as_object_mut()
                            .ok_or("candidate is not an object")?
                            .remove(key)
                            .ok_or("missing candidate clock field")?;
                    }
                    scientific["lineage"]["source_reference"] = serde_json::Value::Null;
                    candidates.push(serde_json::to_string(&scientific)?);
                }
                for pick in outcome.picks() {
                    pick.validate()?;
                    let mut scientific = serde_json::to_value(pick)?;
                    scientific
                        .as_object_mut()
                        .ok_or("pick is not an object")?
                        .remove("timing")
                        .ok_or("missing pick timing field")?;
                    onsets.push(serde_json::to_string(&scientific)?);
                }
            }
            assert!(
                !onsets.is_empty(),
                "packetization of {window_samples} produced no pick"
            );
            assert!(!candidates.is_empty(), "packetization must emit candidates");
            runs.push((window_samples, candidates, onsets));
        }

        let (first_size, first_candidates, first) = runs.first().ok_or("no runs")?;
        for (size, candidates, onsets) in runs.iter().skip(1) {
            assert_eq!(
                candidates, first_candidates,
                "packetization {size} changed scientific candidate fields"
            );
            assert_eq!(
                onsets, first,
                "packetization {size} disagreed with {first_size} about the picks"
            );
        }
    }
    Ok(())
}

#[test]
fn one_station_reaching_the_detector_does_not_disturb_another() -> Result<(), Box<dyn Error>> {
    // Section 8.3's station-isolation property. One processor tracks many
    // stations, and a shared detector or a shared refinement ring would make
    // every station's picks depend on its neighbours' traffic.
    let alone = snapshot(STATION)?;
    let neighbour = snapshot("ADP02")?;
    let traces = waveform(3_000, WARMUP_SAMPLES);

    // One archive each, for the reason above.
    let solo_archive = Archive::new()?;
    let solo_frames = frames_for(&solo_archive, &[(&alone, STATION)], &traces, 100)?;
    let shared_archive = Archive::new()?;
    let shared_frames = frames_for(
        &shared_archive,
        &[(&alone, STATION), (&neighbour, "ADP02")],
        &traces,
        100,
    )?;

    let picks_for =
        |produced: &[DetectorInputFrame], station: &str| -> Result<Vec<_>, Box<dyn Error>> {
            let mut processor = processor()?;
            let clock = manual_clock()?;
            let mut picks = Vec::new();
            for frame in produced {
                let is_wanted = frame.component_window().summary().group.station() == station;
                for pick in processor.observe(frame, &clock)?.picks() {
                    if is_wanted {
                        picks.push((pick.family, pick.onset_utc, pick.polarity));
                    }
                }
            }
            Ok(picks)
        };

    let solo = picks_for(&solo_frames, STATION)?;
    let shared = picks_for(&shared_frames, STATION)?;
    assert!(!solo.is_empty(), "the lone station produced no pick");
    assert_eq!(
        solo, shared,
        "a neighbouring station changed this station's picks"
    );
    Ok(())
}
