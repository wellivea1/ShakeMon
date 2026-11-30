//! Narrow station adapter for qualified count-domain detector input.
//!
//! This adapter emits threshold-crossing candidates only. A single vertical
//! count stream cannot support the existing polarization-based P/S picker, so
//! no phase pick is manufactured from it.

use std::collections::BTreeMap;

use eew_core::{
    Clock, ClockError, EncodingRailAssessment, HealthUseRecommendation, QualifiedCountAvailability,
    QualifiedCountContinuity, QualifiedCountDetectorInputFrame, QualifiedCountFirstSampleAnchor,
    QualifiedCountInitialization, QualifiedCountInputBasis, QualifiedCountResetReason,
    QualifiedCountSourceOwnership, RepeatedRailAssessment, WaveformHealthLevel,
    WaveformHealthReason,
};
use eew_detect::{
    CandidateDetector, Phase, ResetReason, Step, ThresholdBasis,
    candidate::{
        CandidateLatency, DETECTION_CANDIDATE_SCHEMA, DetectionCandidate, DetectorIdentity,
        Eligibility, EligibilityReason, InputCondition, InputLineage, StreamIdentity,
    },
    recursive_sta_lta::Detector,
    timing::{
        StationMonotonicBoundaries, StationProcessingTiming, StationTimingError,
        StationUtcBoundaries,
    },
};
use eew_domain::UtcTimestamp;
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Stable identity of the count-domain frame-to-candidate seam.
pub const QUALIFIED_COUNT_STATION_PROCESSOR_IDENTITY: &str =
    "eew-station/exp0018-qualified-count-frame-to-candidate/1";
pub const QUALIFIED_COUNT_ANCHORED_STATION_PROCESSOR_IDENTITY: &str =
    "eew-station/qualified-count-frame-to-candidate/2";
pub const QUALIFIED_COUNT_DEVELOPMENT_STATION_PROCESSOR_IDENTITY: &str =
    "eew-station/qualified-count-frame-to-candidate/3";
pub const QUALIFIED_COUNT_HANDOFF_STATION_PROCESSOR_IDENTITY: &str =
    "eew-station/qualified-count-frame-to-candidate/4";
const QUALIFIED_COUNT_PASC_CORRECTION_STATION_PROCESSOR_IDENTITY: &str =
    "eew-station/qualified-count-frame-to-candidate/5";
const QUALIFIED_COUNT_PASC_CORRECTION_HANDOFF_STATION_PROCESSOR_IDENTITY: &str =
    "eew-station/qualified-count-frame-to-candidate/6";
// Research-only variants that hold a Quiet detector across spike exclusions.
const QUALIFIED_COUNT_DEVELOPMENT_QUIET_HOLD_STATION_PROCESSOR_IDENTITY: &str =
    "eew-station/qualified-count-frame-to-candidate/7";
const QUALIFIED_COUNT_HANDOFF_QUIET_HOLD_STATION_PROCESSOR_IDENTITY: &str =
    "eew-station/qualified-count-frame-to-candidate/8";
const QUALIFIED_COUNT_PASC_CORRECTION_QUIET_HOLD_STATION_PROCESSOR_IDENTITY: &str =
    "eew-station/qualified-count-frame-to-candidate/9";
const QUALIFIED_COUNT_PASC_CORRECTION_HANDOFF_QUIET_HOLD_STATION_PROCESSOR_IDENTITY: &str =
    "eew-station/qualified-count-frame-to-candidate/10";

/// Caller-owned resource configuration. Scientific detector configuration is
/// still supplied by the detector factory and carries its own identity and
/// threshold basis on every candidate.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct QualifiedCountStationProcessorConfig {
    max_tracked_streams: usize,
    #[serde(skip_serializing_if = "QualifiedCountInitialization::is_zero_state")]
    initialization: QualifiedCountInitialization,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    development_profile97: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    verified_regional_handoffs: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pasc_correction_continuity: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    quiet_hold_across_spike_exclusion: bool,
}

impl QualifiedCountStationProcessorConfig {
    pub fn new(max_tracked_streams: usize) -> Result<Self, QualifiedCountStationError> {
        if !(1..=super::MAX_TRACKED_STATIONS).contains(&max_tracked_streams) {
            return Err(QualifiedCountStationError::InvalidTrackedStreamBound {
                actual: max_tracked_streams,
                maximum: super::MAX_TRACKED_STATIONS,
            });
        }
        Ok(Self {
            max_tracked_streams,
            initialization: QualifiedCountInitialization::ZeroState,
            development_profile97: false,
            verified_regional_handoffs: false,
            pasc_correction_continuity: false,
            quiet_hold_across_spike_exclusion: false,
        })
    }

    #[must_use]
    pub const fn with_initialization(
        mut self,
        initialization: QualifiedCountInitialization,
    ) -> Self {
        self.initialization = initialization;
        if initialization.is_zero_state() {
            self.verified_regional_handoffs = false;
            self.pasc_correction_continuity = false;
            self.quiet_hold_across_spike_exclusion = false;
        }
        self
    }

    /// Requires frames from the explicit profile-97 development count scope.
    /// Detector thresholds remain caller-supplied and may stay unselected.
    #[must_use]
    pub const fn with_development_profile97(mut self) -> Self {
        self.development_profile97 = true;
        self
    }

    /// Accepts only the anchored regional input with exact capture-handoff checks.
    #[must_use]
    pub const fn with_verified_regional_handoffs(mut self) -> Self {
        self.initialization = QualifiedCountInitialization::FirstSampleAnchor;
        self.development_profile97 = true;
        self.verified_regional_handoffs = true;
        self
    }

    #[must_use]
    pub const fn with_pasc_correction_continuity(mut self) -> Self {
        self.initialization = QualifiedCountInitialization::FirstSampleAnchor;
        self.development_profile97 = true;
        self.pasc_correction_continuity = true;
        self
    }

    /// Research-only detector continuity across a short-spike exclusion.
    ///
    /// A Quiet detector keeps its state over an available, continuous frame
    /// that health excluded only for confirmed causal spikes and the
    /// accompanying unavailable noise baseline. That frame feeds no samples,
    /// performs no tests and updates no noise, so the held state carries the
    /// previous average across a gap in its time support. Every other
    /// exclusion, discontinuity, basis change and non-Quiet state keeps the
    /// original reset. Thresholds stay unselected; this is not a promoted
    /// detector change.
    #[must_use]
    pub const fn with_quiet_hold_across_spike_exclusion(mut self) -> Self {
        if self.initialization.is_zero_state() {
            self.initialization = QualifiedCountInitialization::FirstSampleAnchor;
        }
        self.development_profile97 = true;
        self.quiet_hold_across_spike_exclusion = true;
        self
    }

    const fn input_pipeline_identity(self) -> &'static str {
        if self.pasc_correction_continuity && self.verified_regional_handoffs {
            eew_core::QUALIFIED_COUNT_PASC_CORRECTION_HANDOFF_INPUT_IDENTITY
        } else if self.pasc_correction_continuity {
            eew_core::QUALIFIED_COUNT_PASC_CORRECTION_INPUT_IDENTITY
        } else if self.verified_regional_handoffs {
            eew_core::QUALIFIED_COUNT_HANDOFF_INPUT_IDENTITY
        } else if self.development_profile97 {
            eew_core::QUALIFIED_COUNT_DEVELOPMENT_INPUT_IDENTITY
        } else {
            self.initialization.pipeline_identity()
        }
    }

    const fn processor_identity(self) -> &'static str {
        if self.quiet_hold_across_spike_exclusion {
            return if self.pasc_correction_continuity && self.verified_regional_handoffs {
                QUALIFIED_COUNT_PASC_CORRECTION_HANDOFF_QUIET_HOLD_STATION_PROCESSOR_IDENTITY
            } else if self.pasc_correction_continuity {
                QUALIFIED_COUNT_PASC_CORRECTION_QUIET_HOLD_STATION_PROCESSOR_IDENTITY
            } else if self.verified_regional_handoffs {
                QUALIFIED_COUNT_HANDOFF_QUIET_HOLD_STATION_PROCESSOR_IDENTITY
            } else {
                QUALIFIED_COUNT_DEVELOPMENT_QUIET_HOLD_STATION_PROCESSOR_IDENTITY
            };
        }
        if self.pasc_correction_continuity && self.verified_regional_handoffs {
            QUALIFIED_COUNT_PASC_CORRECTION_HANDOFF_STATION_PROCESSOR_IDENTITY
        } else if self.pasc_correction_continuity {
            QUALIFIED_COUNT_PASC_CORRECTION_STATION_PROCESSOR_IDENTITY
        } else if self.verified_regional_handoffs {
            QUALIFIED_COUNT_HANDOFF_STATION_PROCESSOR_IDENTITY
        } else if self.development_profile97 {
            QUALIFIED_COUNT_DEVELOPMENT_STATION_PROCESSOR_IDENTITY
        } else if self.initialization.is_zero_state() {
            QUALIFIED_COUNT_STATION_PROCESSOR_IDENTITY
        } else {
            QUALIFIED_COUNT_ANCHORED_STATION_PROCESSOR_IDENTITY
        }
    }

    #[must_use]
    pub const fn max_tracked_streams(self) -> usize {
        self.max_tracked_streams
    }
}

/// Every visible reason this adapter cleared detector state.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum QualifiedCountStationResetReason {
    FirstFrame,
    Upstream { detail: QualifiedCountResetReason },
    TimeDiscontinuity,
    InputBasisChanged,
    NoAvailableOutput,
    HealthExcluded,
}

impl QualifiedCountStationResetReason {
    fn label(&self) -> String {
        match self {
            Self::FirstFrame => "first_frame".to_owned(),
            Self::Upstream { detail } => format!("upstream:{}", detail.as_str()),
            Self::TimeDiscontinuity => "time_discontinuity".to_owned(),
            Self::InputBasisChanged => "input_basis_changed".to_owned(),
            Self::NoAvailableOutput => "no_available_output".to_owned(),
            Self::HealthExcluded => "health_excluded".to_owned(),
        }
    }
}

/// Counts actual recursive STA/LTA decisions in one accepted frame. Sample
/// offsets index the offered valid suffix, after upstream validity and health.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct QualifiedCountDetectorDiagnostics {
    pub samples_observed: usize,
    pub warmup_samples_after_step: usize,
    pub detect_only_samples: usize,
    pub noise_updates: usize,
    pub opening_threshold_tests: usize,
    pub opening_threshold_crossings: usize,
    pub first_test_offset_in_valid_suffix: Option<usize>,
    pub peak_tested_ratio: Option<f64>,
    pub max_samples_since_detector_reset: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct QualifiedCountFrameOutcome {
    candidates: Vec<DetectionCandidate>,
    resets: Vec<QualifiedCountStationResetReason>,
    held_quiet_detector: bool,
    detector_progress: Option<QualifiedCountDetectorProgress>,
}

/// Detector startup after the frame committed: samples since the last reset
/// against the samples the detector needs before it tests for onsets.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct QualifiedCountDetectorProgress {
    pub samples_since_reset: u64,
    pub startup_samples: u64,
}

impl QualifiedCountFrameOutcome {
    #[must_use]
    pub fn candidates(&self) -> &[DetectionCandidate] {
        &self.candidates
    }

    /// True when the research-only hold kept a Quiet detector over this
    /// spike-excluded frame instead of resetting it.
    #[must_use]
    pub const fn held_quiet_detector(&self) -> bool {
        self.held_quiet_detector
    }

    /// Startup of the station's detector after this frame, when one exists.
    #[must_use]
    pub const fn detector_progress(&self) -> Option<QualifiedCountDetectorProgress> {
        self.detector_progress
    }

    #[must_use]
    pub fn resets(&self) -> &[QualifiedCountStationResetReason] {
        &self.resets
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct QualifiedCountStationProcessorStatistics {
    pub schema_version: &'static str,
    pub processor_identity: &'static str,
    pub frames_observed: u64,
    pub frames_without_available_output: u64,
    pub health_excluded_frames: u64,
    pub valid_samples_observed: u64,
    pub candidates: u64,
    pub resets: u64,
    pub tracked_streams: usize,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    frames_observed: u64,
    frames_without_available_output: u64,
    health_excluded_frames: u64,
    valid_samples_observed: u64,
    candidates: u64,
    resets: u64,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct StationKey {
    provider: String,
    canonical_source: String,
}

#[derive(Clone, Debug, PartialEq)]
struct StationBasis {
    first_sample_anchor: Option<QualifiedCountFirstSampleAnchor>,
    qualified_profile_id: String,
    metadata_snapshot_sha256: String,
    metadata_epoch_sha256: String,
    response_sha256: String,
    declared_input_unit: String,
    declared_output_unit: String,
    sensitivity_value_bits: u64,
    sensitivity_frequency_bits: u64,
    sample_rate_bits: u64,
}

impl StationBasis {
    fn from_frame(
        value: &QualifiedCountInputBasis,
        observed_profile_id: &str,
        sample_rate_hz: f64,
    ) -> Self {
        Self {
            first_sample_anchor: value.first_sample_anchor.clone(),
            qualified_profile_id: observed_profile_id.to_owned(),
            metadata_snapshot_sha256: value.metadata_snapshot_sha256.clone(),
            metadata_epoch_sha256: value.metadata_epoch_sha256.clone(),
            response_sha256: value.response_sha256.clone(),
            declared_input_unit: value.declared_input_unit.clone(),
            declared_output_unit: value.declared_output_unit.clone(),
            sensitivity_value_bits: value.sensitivity_value.to_bits(),
            sensitivity_frequency_bits: value.sensitivity_frequency_hz.to_bits(),
            sample_rate_bits: sample_rate_hz.to_bits(),
        }
    }
}

#[derive(Clone, Debug)]
struct StationState<D> {
    detector: D,
    basis: StationBasis,
    state_start_utc: Option<UtcTimestamp>,
    next_input_utc: UtcTimestamp,
    previous_ownership: Option<QualifiedCountSourceOwnership>,
    pending_crossing: Option<OriginalCrossing>,
    last_reset_reasons: Vec<String>,
}

#[derive(Clone, Debug)]
struct OriginalCrossing {
    index: u64,
    utc: UtcTimestamp,
    capture_record_id: String,
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum QualifiedCountStationError {
    #[error("tracked-stream bound {actual} is outside 1..={maximum}")]
    InvalidTrackedStreamBound { actual: usize, maximum: usize },
    #[error("qualified-count station capacity {capacity} is full")]
    StreamCapacityExceeded { capacity: usize },
    #[error("the detector could not be built at {rate_hz} Hz: {detail}")]
    UnusableDetector { rate_hz: f64, detail: String },
    #[error("EXP-0018 requires recursive STA/LTA; observed {detector} {version}")]
    UnsupportedDetector { detector: String, version: String },
    #[error("EXP-0018 requires unselected thresholds; observed {observed:?}")]
    ThresholdBasisNotUnselected { observed: ThresholdBasis },
    #[error("qualified-count frame has contradictory availability or basis")]
    ContradictoryFrame,
    #[error("qualified-count station counter overflow")]
    CounterOverflow,
    #[error("identity could not be serialized: {message}")]
    IdentitySerialization { message: String },
    #[error(transparent)]
    DetectorInputTiming(#[from] eew_core::DetectorInputTimingError),
    #[error(transparent)]
    StationTiming(#[from] StationTimingError),
    #[error(transparent)]
    Clock(#[from] ClockError),
}

/// Drives one scale-invariant candidate detector per qualified vertical count
/// stream. `D: Clone` permits whole-frame rollback on clock, identity, or
/// product-construction failure.
#[derive(Debug)]
pub struct QualifiedCountStationProcessor<D, F> {
    config: QualifiedCountStationProcessorConfig,
    make_detector: F,
    stations: BTreeMap<StationKey, StationState<D>>,
    counters: Counters,
}

impl<F> QualifiedCountStationProcessor<Detector, F>
where
    F: Fn(f64) -> Result<Detector, QualifiedCountStationError>,
{
    /// Observes the same single pass and returns diagnostics only on frame commit.
    pub fn observe_with_diagnostics(
        &mut self,
        frame: &QualifiedCountDetectorInputFrame,
        clock: &dyn Clock,
    ) -> Result<
        (
            QualifiedCountFrameOutcome,
            QualifiedCountDetectorDiagnostics,
        ),
        QualifiedCountStationError,
    > {
        let mut diagnostics = QualifiedCountDetectorDiagnostics::default();
        let mut outcome = self.observe_using(frame, clock, |detector, value, eligibility| {
            let mut tested = false;
            let step = detector.observe_with_trigger_test(value, eligibility, |ratio| {
                diagnostics
                    .first_test_offset_in_valid_suffix
                    .get_or_insert(diagnostics.samples_observed);
                diagnostics.opening_threshold_tests += 1;
                diagnostics.peak_tested_ratio = Some(
                    diagnostics
                        .peak_tested_ratio
                        .map_or(ratio, |peak| peak.max(ratio)),
                );
                tested = true;
            });
            diagnostics.opening_threshold_crossings +=
                usize::from(tested && step.phase == Phase::Triggered);
            diagnostics.samples_observed += 1;
            diagnostics.warmup_samples_after_step += usize::from(step.phase == Phase::Warmup);
            diagnostics.detect_only_samples += usize::from(eligibility == Eligibility::DetectOnly);
            diagnostics.noise_updates += usize::from(step.noise_updated);
            diagnostics.max_samples_since_detector_reset = diagnostics
                .max_samples_since_detector_reset
                .max(detector.samples_seen());
            step
        })?;
        outcome.detector_progress = frame.summary().basis.as_ref().and_then(|basis| {
            let key = StationKey {
                provider: basis.waveform_provider_id.clone(),
                canonical_source: basis.canonical_source.clone(),
            };
            self.stations
                .get(&key)
                .map(|station| QualifiedCountDetectorProgress {
                    samples_since_reset: station.detector.samples_seen(),
                    startup_samples: station.detector.warmup_samples(),
                })
        });
        Ok((outcome, diagnostics))
    }
}

impl<D, F> QualifiedCountStationProcessor<D, F>
where
    D: CandidateDetector + Clone,
    F: Fn(f64) -> Result<D, QualifiedCountStationError>,
{
    #[must_use]
    pub fn new(config: QualifiedCountStationProcessorConfig, make_detector: F) -> Self {
        Self {
            config,
            make_detector,
            stations: BTreeMap::new(),
            counters: Counters::default(),
        }
    }

    #[must_use]
    pub fn statistics(&self) -> QualifiedCountStationProcessorStatistics {
        QualifiedCountStationProcessorStatistics {
            schema_version: "eew.qualified-count-station-processor.statistics/1",
            processor_identity: self.config.processor_identity(),
            frames_observed: self.counters.frames_observed,
            frames_without_available_output: self.counters.frames_without_available_output,
            health_excluded_frames: self.counters.health_excluded_frames,
            valid_samples_observed: self.counters.valid_samples_observed,
            candidates: self.counters.candidates,
            resets: self.counters.resets,
            tracked_streams: self.stations.len(),
        }
    }

    pub fn observe(
        &mut self,
        frame: &QualifiedCountDetectorInputFrame,
        clock: &dyn Clock,
    ) -> Result<QualifiedCountFrameOutcome, QualifiedCountStationError> {
        self.observe_using(frame, clock, D::observe)
    }

    fn observe_using(
        &mut self,
        frame: &QualifiedCountDetectorInputFrame,
        clock: &dyn Clock,
        observe_sample: impl FnMut(&mut D, f64, Eligibility) -> Step,
    ) -> Result<QualifiedCountFrameOutcome, QualifiedCountStationError> {
        let prior_stations = self.stations.clone();
        let prior_counters = self.counters.clone();
        match self.observe_inner(frame, clock, observe_sample) {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                self.stations = prior_stations;
                self.counters = prior_counters;
                Err(error)
            }
        }
    }

    fn observe_inner(
        &mut self,
        frame: &QualifiedCountDetectorInputFrame,
        clock: &dyn Clock,
        mut observe_sample: impl FnMut(&mut D, f64, Eligibility) -> Step,
    ) -> Result<QualifiedCountFrameOutcome, QualifiedCountStationError> {
        let frame_timing = frame.timing_breakdown()?;
        let started = clock.now()?;
        bump(&mut self.counters.frames_observed)?;
        let mut outcome = QualifiedCountFrameOutcome::default();
        let summary = frame.summary();
        if summary.pipeline_identity != self.config.input_pipeline_identity() {
            return Err(QualifiedCountStationError::ContradictoryFrame);
        }

        let available = matches!(summary.availability, QualifiedCountAvailability::Available);
        let Some(basis) = summary.basis.as_ref() else {
            if available {
                return Err(QualifiedCountStationError::ContradictoryFrame);
            }
            self.reset_matching_source(
                &summary.health.canonical_source,
                QualifiedCountStationResetReason::NoAvailableOutput,
                &mut outcome,
            )?;
            bump(&mut self.counters.frames_without_available_output)?;
            return Ok(outcome);
        };
        let Some(values) = frame.values() else {
            return Err(QualifiedCountStationError::ContradictoryFrame);
        };
        if basis.first_sample_anchor.is_none() != self.config.initialization.is_zero_state() {
            return Err(QualifiedCountStationError::ContradictoryFrame);
        }
        if !available || values.len() != summary.output_sample_count {
            return Err(QualifiedCountStationError::ContradictoryFrame);
        }
        let key = StationKey {
            provider: basis.waveform_provider_id.clone(),
            canonical_source: basis.canonical_source.clone(),
        };
        if summary.health.detection_recommendation == HealthUseRecommendation::Exclude {
            if self.config.quiet_hold_across_spike_exclusion
                && let Some(station) = self.stations.get_mut(&key)
            {
                let station_basis = StationBasis::from_frame(
                    basis,
                    &summary.observed_profile_id,
                    summary.sample_rate_hz,
                );
                if summary.continuity == QualifiedCountContinuity::Continuous
                    && station.detector.phase() == Phase::Quiet
                    && only_confirmed_spike_exclusion(&summary.health.reasons)
                    && station_resets(frame, Some(&*station), &station_basis).is_empty()
                {
                    station.basis = station_basis;
                    station.next_input_utc = summary.output_end_exclusive_utc;
                    station.previous_ownership = self
                        .config
                        .pasc_correction_continuity
                        .then(|| summary.source_ownership.clone());
                    outcome.held_quiet_detector = true;
                    bump(&mut self.counters.health_excluded_frames)?;
                    return Ok(outcome);
                }
            }
            if self.stations.remove(&key).is_some() {
                outcome
                    .resets
                    .push(QualifiedCountStationResetReason::HealthExcluded);
                bump(&mut self.counters.resets)?;
            }
            bump(&mut self.counters.health_excluded_frames)?;
            return Ok(outcome);
        }

        let station_basis =
            StationBasis::from_frame(basis, &summary.observed_profile_id, summary.sample_rate_hz);
        let mut resets = station_resets(frame, self.stations.get(&key), &station_basis);
        if !self.stations.contains_key(&key) {
            if self.stations.len() >= self.config.max_tracked_streams() {
                return Err(QualifiedCountStationError::StreamCapacityExceeded {
                    capacity: self.config.max_tracked_streams(),
                });
            }
            let detector = (self.make_detector)(summary.sample_rate_hz)?;
            if detector.detector() != eew_detect::recursive_sta_lta::DETECTOR
                || detector.detector_version() != eew_detect::recursive_sta_lta::DETECTOR_VERSION
            {
                return Err(QualifiedCountStationError::UnsupportedDetector {
                    detector: detector.detector().to_owned(),
                    version: detector.detector_version().to_owned(),
                });
            }
            if detector.threshold_basis() != ThresholdBasis::Unselected {
                return Err(QualifiedCountStationError::ThresholdBasisNotUnselected {
                    observed: detector.threshold_basis(),
                });
            }
            self.stations.insert(
                key.clone(),
                StationState {
                    detector,
                    basis: station_basis.clone(),
                    state_start_utc: None,
                    next_input_utc: summary.output_start_utc,
                    previous_ownership: None,
                    pending_crossing: None,
                    last_reset_reasons: vec!["first_frame".to_owned()],
                },
            );
            if resets.is_empty() {
                resets.push(QualifiedCountStationResetReason::FirstFrame);
            }
        }
        if !resets.is_empty() {
            let detector_reason = detector_reset_reason(&resets);
            let station = self
                .stations
                .get_mut(&key)
                .ok_or(QualifiedCountStationError::ContradictoryFrame)?;
            station.detector.reset(detector_reason);
            station.state_start_utc = None;
            station.pending_crossing = None;
            station.last_reset_reasons = resets.iter().map(|reason| reason.label()).collect();
            for reset in &resets {
                outcome.resets.push(reset.clone());
                bump(&mut self.counters.resets)?;
            }
        }
        let station = self
            .stations
            .get_mut(&key)
            .ok_or(QualifiedCountStationError::ContradictoryFrame)?;
        station.basis = station_basis;
        station.next_input_utc = summary.output_end_exclusive_utc;
        station.previous_ownership = self
            .config
            .pasc_correction_continuity
            .then(|| summary.source_ownership.clone());

        let eligibility = eligibility(summary.health.detection_recommendation);
        let Some(validity) = summary.validity else {
            return Err(QualifiedCountStationError::ContradictoryFrame);
        };
        let Some(valid_from) = validity.valid_from_sample_index else {
            return Ok(outcome);
        };
        let valid_values = values
            .get(valid_from..)
            .ok_or(QualifiedCountStationError::ContradictoryFrame)?;
        let valid_start = frame
            .valid_start_utc()
            .ok_or(QualifiedCountStationError::ContradictoryFrame)?;
        if station.state_start_utc.is_none() {
            station.state_start_utc = Some(valid_start);
        }
        let origin = station
            .state_start_utc
            .ok_or(QualifiedCountStationError::ContradictoryFrame)?;
        let stream = stream_identity(basis);
        let mut crossings = Vec::new();
        for (offset, value) in valid_values.iter().enumerate() {
            let latest_index = station.detector.samples_seen();
            let previous_phase = station.detector.phase();
            let step = observe_sample(&mut station.detector, *value, eligibility);
            // Original sample positions stay exact across PASC corrections and
            // across samples omitted while a held detector skipped a frame.
            if self.config.pasc_correction_continuity
                || self.config.quiet_hold_across_spike_exclusion
            {
                if step.phase == Phase::Triggered && previous_phase != Phase::Triggered {
                    let utc = super::sample_instant(
                        valid_start,
                        u64::try_from(offset)
                            .map_err(|_| QualifiedCountStationError::CounterOverflow)?,
                        summary.sample_rate_hz,
                    );
                    station.pending_crossing = Some(OriginalCrossing {
                        index: latest_index,
                        utc,
                        capture_record_id: summary.source_ownership.capture_record_id.clone(),
                    });
                }
                if let Some(onset) = step.candidate {
                    let original = station
                        .pending_crossing
                        .take()
                        .filter(|crossing| crossing.index == onset.first_crossing_index)
                        .ok_or(QualifiedCountStationError::ContradictoryFrame)?;
                    let confirmed_at = super::sample_instant(
                        valid_start,
                        u64::try_from(offset)
                            .map_err(|_| QualifiedCountStationError::CounterOverflow)?,
                        summary.sample_rate_hz,
                    );
                    crossings.push((
                        onset,
                        step.phase,
                        original.utc,
                        confirmed_at,
                        original.capture_record_id,
                    ));
                }
                if step.phase != Phase::Triggered {
                    station.pending_crossing = None;
                }
            } else if let Some(onset) = step.candidate {
                crossings.push((
                    onset,
                    step.phase,
                    super::sample_instant(
                        origin,
                        onset.first_crossing_index,
                        summary.sample_rate_hz,
                    ),
                    super::sample_instant(origin, latest_index, summary.sample_rate_hz),
                    summary.source_ownership.capture_record_id.clone(),
                ));
            }
            bump(&mut self.counters.valid_samples_observed)?;
        }
        for (onset, phase, first_crossing_utc, latest_sample_utc, source_reference) in crossings {
            let candidate_id =
                super::candidate_identity(&stream, first_crossing_utc, onset.first_crossing_value)
                    .map_err(|error| QualifiedCountStationError::IdentitySerialization {
                        message: error.to_string(),
                    })?;
            let mut eligibility_reasons = station.detector.eligibility_reasons();
            match summary.health.level {
                WaveformHealthLevel::Healthy => {}
                WaveformHealthLevel::Unknown => {
                    eligibility_reasons.push(EligibilityReason::HealthUnknown);
                }
                WaveformHealthLevel::Degraded => {
                    eligibility_reasons.push(EligibilityReason::HealthDegraded);
                }
                WaveformHealthLevel::Ineligible => {
                    eligibility_reasons.push(EligibilityReason::HealthExcluded);
                }
            }
            if phase == Phase::Warmup {
                eligibility_reasons.push(EligibilityReason::NoiseWarmup {
                    samples_remaining: 0,
                });
            }
            outcome.candidates.push(DetectionCandidate {
                schema_version: DETECTION_CANDIDATE_SCHEMA.to_owned(),
                candidate_id,
                stream: stream.clone(),
                detector: DetectorIdentity {
                    detector: station.detector.detector().to_owned(),
                    detector_version: station.detector.detector_version().to_owned(),
                    configuration_sha256: configuration_identity(self.config)?,
                    threshold_version: station.detector.threshold_version().to_owned(),
                    threshold_basis: Some(station.detector.threshold_basis()),
                },
                first_sample_utc: origin,
                latest_sample_utc,
                created_at_utc: summary.processing_completed_at_utc,
                created_at_monotonic: summary.processing_completed_at_monotonic,
                first_crossing_utc,
                characteristic_value: onset.first_crossing_value,
                threshold: onset.threshold,
                peak_characteristic_value: onset.peak_value,
                eligibility,
                eligibility_reasons,
                condition: input_condition(frame, phase == Phase::Warmup),
                lineage: InputLineage {
                    pipeline_identity: format!(
                        "{} -> {}",
                        summary.pipeline_identity,
                        self.config.processor_identity()
                    ),
                    unit: "COUNTS".to_owned(),
                    response_corrected: false,
                    sample_rate_hz: summary.sample_rate_hz,
                    canonical_orientation: false,
                    reset_reasons: station.last_reset_reasons.clone(),
                    source_reference: Some(source_reference),
                },
                latency: CandidateLatency::default(),
                timing: None,
                declares_event: false,
                experimental: true,
                warning_capability: false,
            });
            bump(&mut self.counters.candidates)?;
        }

        let completed = clock.now()?;
        let timing = StationProcessingTiming::from_boundaries(
            StationUtcBoundaries {
                preprocessing_started_at: frame_timing.processing_started_at_utc,
                preprocessing_completed_at: frame_timing.processing_completed_at_utc,
                product_created_at: completed.utc.utc(),
            },
            StationMonotonicBoundaries {
                first_observed_at: frame_timing.first_observed_at_monotonic,
                preprocessing_started_at: frame_timing.processing_started_at_monotonic,
                preprocessing_completed_at: frame_timing.processing_completed_at_monotonic,
                adapter_started_at: started.monotonic,
                product_created_at: completed.monotonic,
            },
        )?;
        for candidate in &mut outcome.candidates {
            candidate.created_at_utc = timing.utc.product_created_at;
            candidate.created_at_monotonic = timing.adapter_compute.completed_at;
            candidate.latency = CandidateLatency {
                observation_wait_nanos: Some(timing.arrival_to_product.duration.nanos()),
                preprocessing_nanos: Some(timing.preprocessing_compute.duration.nanos()),
                queue_nanos: Some(timing.adapter_handoff.duration.nanos()),
                compute_nanos: Some(timing.adapter_compute.duration.nanos()),
            };
            candidate.timing = Some(timing.clone());
            candidate.validate().map_err(|error| {
                QualifiedCountStationError::IdentitySerialization {
                    message: error.to_string(),
                }
            })?;
        }
        Ok(outcome)
    }

    fn reset_matching_source(
        &mut self,
        canonical_source: &str,
        reason: QualifiedCountStationResetReason,
        outcome: &mut QualifiedCountFrameOutcome,
    ) -> Result<(), QualifiedCountStationError> {
        let keys = self
            .stations
            .keys()
            .filter(|key| key.canonical_source == canonical_source)
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            self.stations.remove(&key);
            outcome.resets.push(reason.clone());
            bump(&mut self.counters.resets)?;
        }
        Ok(())
    }
}

fn station_resets<D>(
    frame: &QualifiedCountDetectorInputFrame,
    station: Option<&StationState<D>>,
    basis: &StationBasis,
) -> Vec<QualifiedCountStationResetReason> {
    let summary = frame.summary();
    let mut resets = match &summary.continuity {
        QualifiedCountContinuity::Reset { reasons } => reasons
            .iter()
            .cloned()
            .map(|detail| QualifiedCountStationResetReason::Upstream { detail })
            .collect(),
        QualifiedCountContinuity::FirstObserved | QualifiedCountContinuity::Continuous => {
            Vec::new()
        }
    };
    if let Some(station) = station {
        let correction_continues =
            summary
                .pasc_correction_continuity
                .as_ref()
                .is_some_and(|proof| {
                    let mut previous_basis = station.basis.clone();
                    previous_basis
                        .qualified_profile_id
                        .clone_from(&basis.qualified_profile_id);
                    summary.continuity == QualifiedCountContinuity::Continuous
                        && station.previous_ownership.as_ref() == Some(&proof.previous)
                        && summary.source_ownership == proof.current
                        && station.next_input_utc == proof.previous_end_utc
                        && summary.output_start_utc == proof.current_start_utc
                        && station.basis.qualified_profile_id == proof.previous_profile_id
                        && basis.qualified_profile_id == proof.current_profile_id
                        && &previous_basis == basis
                });
        if station.next_input_utc != summary.output_start_utc && !correction_continues {
            resets.push(QualifiedCountStationResetReason::TimeDiscontinuity);
        }
        if &station.basis != basis && !correction_continues {
            resets.push(QualifiedCountStationResetReason::InputBasisChanged);
        }
    }
    let mut unique = Vec::with_capacity(resets.len());
    for reset in resets {
        if !unique.contains(&reset) {
            unique.push(reset);
        }
    }
    unique
}

/// Health excluded the frame only for confirmed causal spikes, with at most the
/// noise baseline those spikes made unavailable.
fn only_confirmed_spike_exclusion(reasons: &[WaveformHealthReason]) -> bool {
    reasons
        .iter()
        .any(|reason| matches!(reason, WaveformHealthReason::CausalSpike { .. }))
        && reasons.iter().all(|reason| {
            matches!(
                reason,
                WaveformHealthReason::CausalSpike { .. }
                    | WaveformHealthReason::NoiseUnavailable { .. }
            )
        })
}

fn detector_reset_reason(resets: &[QualifiedCountStationResetReason]) -> ResetReason {
    for reset in resets {
        if matches!(
            reset,
            QualifiedCountStationResetReason::Upstream {
                detail: QualifiedCountResetReason::SampleRateChanged
            }
        ) {
            return ResetReason::SampleRateChanged;
        }
    }
    for reset in resets {
        if matches!(
            reset,
            QualifiedCountStationResetReason::InputBasisChanged
                | QualifiedCountStationResetReason::Upstream {
                    detail: QualifiedCountResetReason::MetadataEpochChanged
                        | QualifiedCountResetReason::MetadataSnapshotChanged
                        | QualifiedCountResetReason::ResponseIdentityChanged
                        | QualifiedCountResetReason::QualifiedProfileChanged
                        | QualifiedCountResetReason::DeclaredUnitChanged
                        | QualifiedCountResetReason::SensitivityChanged
                }
        ) {
            return ResetReason::MetadataEpochChanged;
        }
    }
    if resets == [QualifiedCountStationResetReason::FirstFrame] {
        ResetReason::FirstObservation
    } else {
        ResetReason::Discontinuity
    }
}

fn eligibility(recommendation: HealthUseRecommendation) -> Eligibility {
    match recommendation {
        HealthUseRecommendation::NoRestriction => Eligibility::Eligible,
        HealthUseRecommendation::Downweight => Eligibility::DetectOnly,
        HealthUseRecommendation::Exclude => Eligibility::Excluded,
    }
}

fn stream_identity(basis: &QualifiedCountInputBasis) -> StreamIdentity {
    StreamIdentity {
        canonical_source: basis.canonical_source.clone(),
        network: basis.network.clone(),
        station: basis.station.clone(),
        provider: basis.waveform_provider_id.clone(),
        metadata_epoch: basis.metadata_epoch_sha256.clone(),
        component: Some(basis.channel.clone()),
        contributing_sources: vec![basis.canonical_source.clone()],
    }
}

fn input_condition(frame: &QualifiedCountDetectorInputFrame, warming_up: bool) -> InputCondition {
    let summary = frame.summary();
    let (gap, overlap) = match &summary.continuity {
        QualifiedCountContinuity::Reset { reasons } => (
            reasons
                .iter()
                .any(|reason| matches!(reason, QualifiedCountResetReason::Gap { .. })),
            reasons
                .iter()
                .any(|reason| matches!(reason, QualifiedCountResetReason::Overlap { .. })),
        ),
        QualifiedCountContinuity::FirstObserved | QualifiedCountContinuity::Continuous => {
            (false, false)
        }
    };
    InputCondition {
        gap,
        overlap,
        clipped: matches!(
            summary.health.clipping,
            RepeatedRailAssessment::Detected { .. }
        ),
        saturated: matches!(
            summary.health.saturation,
            EncodingRailAssessment::Contact { .. }
        ),
        warming_up,
        degraded: summary.health.detection_recommendation != HealthUseRecommendation::NoRestriction,
    }
}

fn configuration_identity(
    config: QualifiedCountStationProcessorConfig,
) -> Result<String, QualifiedCountStationError> {
    let rendered = serde_json::to_vec(&config).map_err(|error| {
        QualifiedCountStationError::IdentitySerialization {
            message: error.to_string(),
        }
    })?;
    let mut hasher = Sha256::new();
    hasher.update(b"eew-qualified-count-station-configuration-v1\0");
    hasher.update(rendered);
    Ok(eew_domain::ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

fn bump(value: &mut u64) -> Result<(), QualifiedCountStationError> {
    *value = value
        .checked_add(1)
        .ok_or(QualifiedCountStationError::CounterOverflow)?;
    Ok(())
}
