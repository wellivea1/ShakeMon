//! Product-reachability evidence for the EXP-0018 count-domain seam.
//!
//! Real public EXP-0016-qualified miniSEED bytes travel through capture-backed
//! normalization, assembly, waveform health, the qualified count passband,
//! and the existing recursive STA/LTA candidate detector. This is registered
//! synthetic/fault-injection engineering evidence, not detector accuracy.

use std::{
    collections::VecDeque,
    error::Error,
    sync::{Arc, Mutex},
};

use eew_capture::{CaptureWriter, FilesystemCaptureStorage};
use eew_core::{
    ArchiveOrigin, Clock, ClockError, ClockReading, ComponentAssembler, ComponentAssemblyConfig,
    ComponentReleasePolicy, ManualClock, QualifiedCountDetectorInputAnalyzer,
    QualifiedCountDetectorInputConfig, QualifiedCountDetectorInputFrame, WaveformHealthAnalyzer,
    WaveformHealthConfig, normalize_archive_record,
};
use eew_detect::{
    CandidateDetector, Onset, Phase, ResetReason, Step, ThresholdBasis,
    candidate::Eligibility,
    detector::DetectorConfiguration,
    recursive_sta_lta::{Config as StaLtaConfig, Detector as StaLtaDetector},
};
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_ingest::{
    AdmittedStationXmlSnapshot, MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance,
    admit_stationxml,
};
use eew_station::{
    QualifiedCountStationError, QualifiedCountStationProcessor,
    QualifiedCountStationProcessorConfig,
};

const PROFILE_6B91: &[u8] = include_bytes!(
    "../../../tests/fixtures/miniseed-differential/v2/records/exp0016-6b91-corr93-reserved70-samples692.mseed"
);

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

    fn record_bytes(
        &self,
        metadata: &AdmittedStationXmlSnapshot,
        bytes: &[u8],
    ) -> Result<Arc<eew_core::NormalizedWaveformRecord>, Box<dyn Error>> {
        self.record_bytes_at(metadata, bytes, 0)
    }

    fn record_bytes_at(
        &self,
        metadata: &AdmittedStationXmlSnapshot,
        bytes: &[u8],
        ordinal: u64,
    ) -> Result<Arc<eew_core::NormalizedWaveformRecord>, Box<dyn Error>> {
        let origin = ArchiveOrigin {
            provider: "qualified-count-public-fixture".to_owned(),
            endpoint: "fixture-object".to_owned(),
            object_key: "exp0016-6b91.mseed".to_owned(),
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

fn snapshot() -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    snapshot_for_source("XF", "DIF16")
}

fn snapshot_for_source(
    network: &str,
    station: &str,
) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>qualified-count-adapter-test</Source><Created>2026-08-14T00:00:00Z</Created>
  <Network code="{network}" startDate="2020-01-01T00:00:00Z">
    <Station code="{station}" startDate="2020-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
      <Site><Name>Qualified count fixture</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2020-01-01T00:00:00Z">
        <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
        <Depth>1</Depth><Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response><InstrumentSensitivity><Value>2000</Value><Frequency>1</Frequency>
          <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
        </InstrumentSensitivity></Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#
    );
    let provenance = StationXmlSnapshotProvenance::new(
        eew_domain::ProviderId::new("qualified-count-metadata")?,
        eew_domain::EndpointId::new("fixture-stationxml")?,
        eew_domain::TransportSessionId::new("fixture-stationxml-session")?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
        "https://example.invalid/qualified-count-stationxml",
    )?;
    Ok(admit_stationxml(
        document.as_bytes(),
        provenance,
        StationXmlLimits::default(),
    )?)
}

fn clock() -> Result<ManualClock, Box<dyn Error>> {
    Ok(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_900_000_000_000)?),
        MonotonicTimestamp::from_nanos(10_000_000),
    ))
}

fn count_frames() -> Result<Vec<QualifiedCountDetectorInputFrame>, Box<dyn Error>> {
    count_frames_with_initialization(eew_core::QualifiedCountInitialization::ZeroState)
}

fn count_frames_with_initialization(
    initialization: eew_core::QualifiedCountInitialization,
) -> Result<Vec<QualifiedCountDetectorInputFrame>, Box<dyn Error>> {
    count_frames_scoped(initialization, false)
}

fn count_frames_scoped(
    initialization: eew_core::QualifiedCountInitialization,
    development: bool,
) -> Result<Vec<QualifiedCountDetectorInputFrame>, Box<dyn Error>> {
    let archive = Archive::new()?;
    let mut raw = PROFILE_6B91.to_vec();
    if development {
        raw[61] = 97;
    }
    let record = archive.record_bytes(&snapshot()?, &raw)?;
    let mut assembler = ComponentAssembler::with_release_policy(
        ComponentAssemblyConfig::new(250_000_000, 64, 256, 64, 32, 128, 512)?,
        ComponentReleasePolicy::CoverageWatermark,
    );
    assembler.ingest(&record, MonotonicTimestamp::from_nanos(1))?;
    let windows = assembler.finish()?;
    let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
    let config =
        QualifiedCountDetectorInputConfig::new(8, 1_024)?.with_initialization(initialization);
    let config = if development {
        config.with_development_profile97()
    } else {
        config
    };
    let mut input = QualifiedCountDetectorInputAnalyzer::new(config);
    let clock = clock()?;
    let mut frames = Vec::new();
    for window in windows {
        let assessed = health.assess_window(&window)?;
        frames.extend(input.process_window(&window, &assessed, &clock)?);
    }
    Ok(frames)
}

fn detector_config() -> StaLtaConfig {
    let mut config = StaLtaConfig::unselected();
    config.windows.short_seconds = 0.01;
    config.windows.long_seconds = 0.10;
    config.thresholds.trigger = 1.01;
    config.thresholds.detrigger = 0.50;
    config.thresholds.minimum_duration_seconds = 0.01;
    config.thresholds.debounce_seconds = 0.0;
    config.warmup_seconds = 0.0;
    config
}

fn onset_indices(values: &[f64], scale: f64) -> Result<Vec<u64>, Box<dyn Error>> {
    let mut detector = StaLtaDetector::new(detector_config(), 100.0)?;
    let mut onsets = Vec::new();
    for value in values {
        if let Some(onset) = detector
            .observe(*value * scale, Eligibility::Eligible)
            .candidate
        {
            onsets.push(onset.first_crossing_index);
        }
    }
    Ok(onsets)
}

struct SequenceClock {
    readings: Mutex<VecDeque<ClockReading>>,
}

impl SequenceClock {
    fn new(readings: impl IntoIterator<Item = ClockReading>) -> Self {
        Self {
            readings: Mutex::new(readings.into_iter().collect()),
        }
    }
}

impl Clock for SequenceClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        self.readings
            .lock()
            .map_err(|_| ClockError::Poisoned)?
            .pop_front()
            .ok_or(ClockError::Poisoned)
    }
}

#[test]
fn qualified_count_frame_reaches_unselected_recursive_sta_lta_candidate()
-> Result<(), Box<dyn Error>> {
    let frames = count_frames()?;
    let valid_values = frames
        .iter()
        .flat_map(|frame| frame.valid_values().unwrap_or_default().iter().copied())
        .collect::<Vec<_>>();
    assert!(!valid_values.is_empty());

    // Recursive STA/LTA consumes squared station-local values. The same real
    // implementation therefore has identical onset indices under nonzero
    // scale and sign changes, while its threshold provenance stays explicit.
    let baseline_onsets = onset_indices(&valid_values, 1.0)?;
    assert!(!baseline_onsets.is_empty());
    assert_eq!(baseline_onsets, onset_indices(&valid_values, 2.0)?);
    assert_eq!(baseline_onsets, onset_indices(&valid_values, -1.0)?);

    let make_detector = |rate_hz| {
        StaLtaDetector::new(detector_config(), rate_hz).map_err(|error| {
            QualifiedCountStationError::UnusableDetector {
                rate_hz,
                detail: error.to_string(),
            }
        })
    };
    let config = QualifiedCountStationProcessorConfig::new(8)?;
    let mut processor = QualifiedCountStationProcessor::new(config, make_detector);
    let mut observed = QualifiedCountStationProcessor::new(config, make_detector);
    let clock = clock()?;
    let mut candidates = Vec::new();
    let mut samples = 0;
    let mut crossings = 0;
    for frame in &frames {
        clock.advance(DurationNanos::from_nanos(1))?;
        let plain = processor.observe(frame, &clock)?;
        let (instrumented, diagnostics) = observed.observe_with_diagnostics(frame, &clock)?;
        assert_eq!(instrumented, plain);
        samples += diagnostics.samples_observed;
        crossings += diagnostics.opening_threshold_crossings;
        candidates.extend(plain.candidates().iter().cloned());
    }
    assert_eq!(observed.statistics(), processor.statistics());
    assert_eq!(samples, valid_values.len());
    assert!(!candidates.is_empty() && crossings >= candidates.len());
    for candidate in &candidates {
        candidate.validate()?;
        assert_eq!(
            candidate.detector.threshold_basis,
            Some(ThresholdBasis::Unselected)
        );
        assert_eq!(candidate.detector.detector, "recursive-sta-lta");
        assert_eq!(candidate.lineage.unit, "COUNTS");
        assert!(!candidate.lineage.response_corrected);
        assert!(!candidate.lineage.canonical_orientation);
        assert_eq!(candidate.stream.component.as_deref(), Some("HHZ"));
        assert_eq!(candidate.stream.contributing_sources.len(), 1);
        assert!(!candidate.declares_event);
        assert!(!candidate.warning_capability);
        assert!(candidate.experimental);
    }
    let statistics = processor.statistics();
    assert_eq!(
        usize::try_from(statistics.valid_samples_observed)?,
        valid_values.len()
    );
    assert_eq!(usize::try_from(statistics.candidates)?, candidates.len());
    Ok(())
}

#[test]
fn anchored_count_frame_reaches_the_adapter_with_explicit_version_and_mode()
-> Result<(), Box<dyn Error>> {
    for development in [false, true] {
        check_anchored_adapter_scope(development)?;
    }
    Ok(())
}

fn check_anchored_adapter_scope(development: bool) -> Result<(), Box<dyn Error>> {
    use eew_core::{QUALIFIED_COUNT_ANCHORED_INPUT_IDENTITY, QualifiedCountInitialization};
    let frames = count_frames_scoped(QualifiedCountInitialization::FirstSampleAnchor, development)?;
    let config = detector_config();
    let factory = move |rate_hz| {
        StaLtaDetector::new(config.clone(), rate_hz).map_err(|error| {
            QualifiedCountStationError::UnusableDetector {
                rate_hz,
                detail: error.to_string(),
            }
        })
    };
    let mut wrong_mode = QualifiedCountStationProcessor::new(
        QualifiedCountStationProcessorConfig::new(8)?,
        factory.clone(),
    );
    assert_eq!(
        wrong_mode.observe(&frames[0], &clock()?),
        Err(QualifiedCountStationError::ContradictoryFrame)
    );
    assert_eq!(wrong_mode.statistics().frames_observed, 0);
    let processor_config = QualifiedCountStationProcessorConfig::new(8)?
        .with_initialization(QualifiedCountInitialization::FirstSampleAnchor);
    let processor_config = if development {
        processor_config.with_development_profile97()
    } else {
        processor_config
    };
    let expected_input = if development {
        eew_core::QUALIFIED_COUNT_DEVELOPMENT_INPUT_IDENTITY
    } else {
        QUALIFIED_COUNT_ANCHORED_INPUT_IDENTITY
    };
    let expected_processor = if development {
        eew_station::QUALIFIED_COUNT_DEVELOPMENT_STATION_PROCESSOR_IDENTITY
    } else {
        eew_station::QUALIFIED_COUNT_ANCHORED_STATION_PROCESSOR_IDENTITY
    };
    if development {
        let mut old_scope = QualifiedCountStationProcessor::new(
            QualifiedCountStationProcessorConfig::new(8)?
                .with_initialization(QualifiedCountInitialization::FirstSampleAnchor),
            factory.clone(),
        );
        assert_eq!(
            old_scope.observe(&frames[0], &clock()?),
            Err(QualifiedCountStationError::ContradictoryFrame)
        );
        assert_eq!(old_scope.statistics().frames_observed, 0);
        let mut wrong_initialization = QualifiedCountStationProcessor::new(
            QualifiedCountStationProcessorConfig::new(8)?.with_development_profile97(),
            factory.clone(),
        );
        assert_eq!(
            wrong_initialization.observe(&frames[0], &clock()?),
            Err(QualifiedCountStationError::ContradictoryFrame)
        );
        assert_eq!(wrong_initialization.statistics().frames_observed, 0);
    }
    let mut processor = QualifiedCountStationProcessor::new(processor_config, factory);
    let mut candidates = Vec::new();
    for frame in &frames {
        assert_eq!(frame.summary().pipeline_identity, expected_input);
        candidates.extend(
            processor
                .observe(frame, &clock()?)?
                .candidates()
                .iter()
                .cloned(),
        );
    }
    assert!(!candidates.is_empty());
    for candidate in candidates {
        candidate.validate()?;
        assert!(
            candidate
                .lineage
                .pipeline_identity
                .starts_with(expected_input)
        );
        assert!(
            candidate
                .lineage
                .pipeline_identity
                .ends_with(expected_processor)
        );
        assert_eq!(
            candidate.detector.threshold_basis,
            Some(ThresholdBasis::Unselected)
        );
        assert!(!candidate.warning_capability && !candidate.declares_event);
    }
    Ok(())
}

#[test]
fn adapter_clock_failure_rolls_back_detector_state_and_counters() -> Result<(), Box<dyn Error>> {
    let frames = count_frames()?;
    let frame = frames
        .iter()
        .find(|frame| {
            frame
                .valid_values()
                .is_some_and(|values| !values.is_empty())
        })
        .ok_or("fixture produced no valid count frame")?;
    let detector_config = detector_config();
    let mut processor = QualifiedCountStationProcessor::new(
        QualifiedCountStationProcessorConfig::new(8)?,
        move |rate_hz| {
            StaLtaDetector::new(detector_config.clone(), rate_hz).map_err(|error| {
                QualifiedCountStationError::UnusableDetector {
                    rate_hz,
                    detail: error.to_string(),
                }
            })
        },
    );
    let summary = frame.summary();
    let completed_monotonic = summary.processing_completed_at_monotonic.nanos();
    let completed_utc = summary.processing_completed_at_utc.unix_nanos();
    let clock = SequenceClock::new([
        ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(completed_utc + 2)?),
            monotonic: MonotonicTimestamp::from_nanos(completed_monotonic + 2),
        },
        ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(completed_utc + 3)?),
            // Deliberately before adapter start: failure occurs only after the
            // detector consumed the complete valid slice.
            monotonic: MonotonicTimestamp::from_nanos(completed_monotonic + 1),
        },
    ]);
    assert!(matches!(
        processor.observe(frame, &clock),
        Err(QualifiedCountStationError::StationTiming(_))
    ));
    let statistics = processor.statistics();
    assert_eq!(statistics.frames_observed, 0);
    assert_eq!(statistics.valid_samples_observed, 0);
    assert_eq!(statistics.candidates, 0);
    assert_eq!(statistics.resets, 0);
    assert_eq!(statistics.tracked_streams, 0);
    Ok(())
}

#[test]
fn exp0018_adapter_rejects_non_unselected_threshold_provenance() -> Result<(), Box<dyn Error>> {
    let frames = count_frames()?;
    let frame = frames
        .iter()
        .find(|frame| {
            frame
                .valid_values()
                .is_some_and(|values| !values.is_empty())
        })
        .ok_or("fixture produced no valid count frame")?;
    let mut detector_config = detector_config();
    detector_config.thresholds.basis = ThresholdBasis::Synthetic;
    detector_config.thresholds.version = "synthetic-test-only/1".to_owned();
    let mut processor = QualifiedCountStationProcessor::new(
        QualifiedCountStationProcessorConfig::new(8)?,
        move |rate_hz| {
            StaLtaDetector::new(detector_config.clone(), rate_hz).map_err(|error| {
                QualifiedCountStationError::UnusableDetector {
                    rate_hz,
                    detail: error.to_string(),
                }
            })
        },
    );
    assert_eq!(
        processor.observe(frame, &clock()?),
        Err(QualifiedCountStationError::ThresholdBasisNotUnselected {
            observed: ThresholdBasis::Synthetic,
        })
    );
    let statistics = processor.statistics();
    assert_eq!(statistics.frames_observed, 0);
    assert_eq!(statistics.tracked_streams, 0);
    Ok(())
}

// Author a single crossing one sample before confirmation. This makes the
// source timestamps decisive without selecting a detector threshold.
#[derive(Clone)]
struct BoundaryDetector {
    index: u64,
    crossing: u64,
    phase: Phase,
    reset: ResetReason,
}

impl CandidateDetector for BoundaryDetector {
    fn detector(&self) -> &'static str {
        eew_detect::recursive_sta_lta::DETECTOR
    }
    fn detector_version(&self) -> &'static str {
        eew_detect::recursive_sta_lta::DETECTOR_VERSION
    }
    fn configuration(&self) -> Result<DetectorConfiguration, serde_json::Error> {
        Ok(DetectorConfiguration {
            sample_rate_hz: 100.0,
            parameters: serde_json::json!(self.crossing),
        })
    }
    fn threshold_basis(&self) -> ThresholdBasis {
        ThresholdBasis::Unselected
    }
    fn threshold_version(&self) -> &str {
        "authored-boundary/1"
    }
    fn observe(&mut self, _value: f64, _eligibility: Eligibility) -> Step {
        let index = self.index;
        self.index += 1;
        self.phase = if index == self.crossing {
            Phase::Triggered
        } else {
            Phase::Quiet
        };
        Step {
            characteristic_value: 4.0,
            phase: self.phase,
            noise_updated: false,
            candidate: (index == self.crossing + 1).then_some(Onset {
                first_crossing_index: self.crossing,
                first_crossing_value: 4.0,
                peak_value: 4.5,
                threshold: 4.0,
            }),
        }
    }
    fn reset(&mut self, reason: ResetReason) {
        self.reset = reason;
        self.index = 0;
        self.phase = Phase::Quiet;
    }
    fn phase(&self) -> Phase {
        self.phase
    }
    fn samples_seen(&self) -> u64 {
        self.index
    }
    fn characteristic_value(&self) -> Option<f64> {
        Some(4.0)
    }
    fn last_reset(&self) -> ResetReason {
        self.reset
    }
    fn eligibility_reasons(&self) -> Vec<eew_detect::candidate::EligibilityReason> {
        Vec::new()
    }
}

#[test]
fn pasc_candidate_keeps_exact_crossing_and_confirmation_utc_across_owners()
-> Result<(), Box<dyn Error>> {
    let archive = Archive::new()?;
    let metadata = snapshot_for_source("CI", "PASC")?;
    let make_record = |ordinal, second, fraction: u16, correction| {
        let mut bytes = PROFILE_6B91.to_vec();
        bytes[8..13].copy_from_slice(b"PASC ");
        bytes[18..20].copy_from_slice(b"CI");
        bytes[26] = second;
        bytes[28..30].copy_from_slice(&fraction.to_be_bytes());
        bytes[61] = correction;
        archive.record_bytes_at(&metadata, &bytes, ordinal)
    };
    let first = make_record(0, 3, 0, 94)?;
    let last = make_record(1, 9, 9_200, 93)?;
    let mut assembler = ComponentAssembler::with_release_policy(
        ComponentAssemblyConfig::new(250_000_000, 64, 256, 64, 32, 128, 512)?,
        ComponentReleasePolicy::CoverageWatermark,
    );
    assembler.ingest(&first, MonotonicTimestamp::from_nanos(1))?;
    assembler.ingest(&last, MonotonicTimestamp::from_nanos(2))?;
    let mut health =
        WaveformHealthAnalyzer::with_retained_sample_continuity(WaveformHealthConfig::default());
    let mut input = QualifiedCountDetectorInputAnalyzer::new(
        QualifiedCountDetectorInputConfig::new(8, 1_024)?.with_pasc_correction_continuity(),
    );
    let clock = clock()?;
    let mut frames = Vec::new();
    for window in assembler.finish()? {
        let assessed = health.assess_window(&window)?;
        frames.extend(input.process_window(&window, &assessed, &clock)?);
    }
    let boundary = frames
        .iter()
        .position(|frame| frame.summary().pasc_correction_continuity.is_some())
        .ok_or("missing mixed-owner boundary")?;
    let crossing = u64::try_from(
        frames[..boundary]
            .iter()
            .map(|frame| frame.valid_values().map_or(0, <[f64]>::len))
            .sum::<usize>(),
    )? - 1;
    let mut processor = QualifiedCountStationProcessor::new(
        QualifiedCountStationProcessorConfig::new(8)?.with_pasc_correction_continuity(),
        |_| {
            Ok(BoundaryDetector {
                index: 0,
                crossing,
                phase: Phase::Quiet,
                reset: ResetReason::FirstObservation,
            })
        },
    );
    for frame in &frames[..boundary] {
        assert!(processor.observe(frame, &clock)?.candidates().is_empty());
    }
    let confirmed = processor.observe(&frames[boundary], &clock)?;
    assert!(confirmed.resets().is_empty());
    let [candidate] = confirmed.candidates() else {
        return Err("expected one boundary candidate".into());
    };
    assert_eq!(
        candidate.first_crossing_utc.unix_nanos(),
        first
            .admitted_miniseed()
            .expected_next_sample_time_utc()
            .unix_nanos()
            - 10_000_000
    );
    assert_eq!(
        candidate.latest_sample_utc,
        last.admitted_miniseed().start_time_utc()
    );
    assert_eq!(
        candidate.lineage.source_reference.as_deref(),
        Some(first.input_record_id())
    );
    candidate.validate()?;
    Ok(())
}
