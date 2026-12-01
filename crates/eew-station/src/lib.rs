//! Station-level scientific processing: detector-input frames in, candidates
//! and phase picks out.
//!
//! `eew-core` produces a [`DetectorInputFrame`] and nothing consumed it.
//! `eew-detect` consumes samples and nothing produced them for it. The two
//! halves had never met, and this is where they do.
//!
//! ## Why a separate crate
//!
//! The obvious alternative is to have `eew-detect` read frames directly. That
//! would make the detector depend on the entire waveform stack — miniSEED
//! admission, StationXML, response correction, resampling, orientation — so a
//! change to any of them would be a change to the detector's dependency graph,
//! and a second detector method could not be reviewed without it. `eew-detect`
//! stays a crate about detection, `eew-core` stays a crate about waveforms, and
//! the join lives here, where it is allowed to know about both.
//!
//! ## What crosses the seam
//!
//! Everything the detection record contract asks for, carried rather than
//! reconstructed: canonical source, network, station, provider, metadata epoch,
//! the physical unit, the sample rate the detector actually ran at, whether the
//! representation was response-corrected and canonically oriented, why state
//! was last reset, and the separate latency components the frame already
//! measured. Anything this could not carry is `None` rather than a plausible
//! default.
//!
//! ## What it does not do
//!
//! It selects nothing. Thresholds arrive from the caller and carry their own
//! [`eew_detect::ThresholdBasis`]; the placeholder sets say `Unselected` and
//! ADR-0044 records why no other value is available yet. It does not associate, locate,
//! estimate a magnitude, or issue anything. A candidate is a threshold crossing
//! on one station and a pick is a refined arrival time on one station, and
//! neither is an event.

mod diagnostics;
pub mod envelope;
mod qualified_count;
mod secondary_s;

pub use diagnostics::{
    DeclinedPick, DeferredPick, DetectorObservationRange, DetectorSampleObservation,
    DiscardedPendingCandidate, PickAssessment, PickRefusal, RefinementAssessment,
    RefusalNumericBits, STATION_FRAME_DIAGNOSTICS_SCHEMA, StationFrameDiagnostics,
};

pub use qualified_count::{
    QUALIFIED_COUNT_ANCHORED_STATION_PROCESSOR_IDENTITY,
    QUALIFIED_COUNT_DEVELOPMENT_STATION_PROCESSOR_IDENTITY,
    QUALIFIED_COUNT_STATION_PROCESSOR_IDENTITY, QualifiedCountDetectorDiagnostics,
    QualifiedCountDetectorProgress, QualifiedCountFrameOutcome, QualifiedCountStationError,
    QualifiedCountStationProcessor, QualifiedCountStationProcessorConfig,
    QualifiedCountStationProcessorStatistics, QualifiedCountStationResetReason,
};

use std::{
    collections::{BTreeMap, VecDeque},
    num::NonZeroU64,
};

use eew_core::{
    CanonicalOrientationBasis, Clock, ClockError, ClockReading, ComponentEligibility,
    ComponentGroupKey, DetectorInputFrame, DetectorInputTimingBreakdown, DetectorInputTimingError,
    PhysicalUnit, ResamplingContinuity,
};
use eew_detect::{
    AmplitudeEvolution, ArrivalHistory, CandidateDetector, FirstMotion, Phase, ResetReason,
    candidate::{
        CandidateLatency, DETECTION_CANDIDATE_SCHEMA, DetectionCandidate, DetectorIdentity,
        Eligibility, EligibilityReason, InputCondition, InputLineage, StreamIdentity,
    },
    p_pick::{self, Thresholds as PThresholds},
    pick::{
        ComponentEvidence, OnsetQuality, OnsetUncertainty, PHASE_PICK_SCHEMA, PhaseFamily,
        PhasePick, PickConfidence, PickState, PickerIdentity, Polarity, RefinerIdentity,
    },
    polarization::{Covariance, Zne},
    refine::{self, Refinement, Window as RefinementWindow},
    s_pick::{self, Thresholds as SThresholds},
    timing::{
        PickProcessingTiming, StationMonotonicBoundaries, StationProcessingTiming,
        StationTimingError, StationUtcBoundaries,
    },
};
use eew_domain::{DurationNanos, UtcTimestamp};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Stable identity of this adapter.
pub const STATION_PROCESSOR_IDENTITY: &str = "eew-station/frame-to-pick/5";

/// Compiled ceiling on stations one processor tracks at once.
pub const MAX_TRACKED_STATIONS: usize = 4_096;
/// Compiled ceiling on candidates awaiting refinement per station.
///
/// One is enough for the P path, which declines a second arrival anyway, but a
/// hard number belongs here rather than in an assumption.
pub const MAX_PENDING_CANDIDATES: usize = 8;

/// Caller-owned configuration.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StationProcessorConfig {
    pub refinement: refine::Config,
    /// Rolling span the polarization covariance is measured over.
    pub polarization_seconds: f64,
    pub p_thresholds: PThresholds,
    /// Thresholds for the S path, which sees the arrivals the P path declines.
    pub s_thresholds: SThresholds,
    pub max_tracked_stations: usize,
    pub max_pending_candidates: usize,
    /// Optional sample-time limit for treating later onsets as part of the
    /// same station arrival sequence. Measured from its first refined onset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase_history_window_nanos: Option<NonZeroU64>,
    /// Selects the samples used for phase-amplitude growth and first-motion
    /// background. Crossing alignment uses the same bounds as the refiner.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase_energy_window: Option<refine::WindowPosition>,
    /// Assess rolling covariance through the last sample scored by the refiner.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub phase_polarization_at_refinement_end: bool,
    /// Assess optional secondary S proposals during a sustained vertical trigger.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub secondary_s_during_trigger: bool,
}

impl StationProcessorConfig {
    /// Placeholder values, declared as such.
    ///
    /// Every threshold here is a conventional magnitude rather than a value
    /// this project measured, and [`Self::p_thresholds`] says so on its face.
    #[must_use]
    pub fn unselected() -> Self {
        Self {
            refinement: refine::Config::unselected(),
            polarization_seconds: 1.0,
            p_thresholds: PThresholds::unselected(),
            s_thresholds: SThresholds::unselected(),
            max_tracked_stations: MAX_TRACKED_STATIONS,
            max_pending_candidates: MAX_PENDING_CANDIDATES,
            phase_history_window_nanos: None,
            phase_energy_window: None,
            phase_polarization_at_refinement_end: false,
            secondary_s_during_trigger: false,
        }
    }

    /// # Errors
    ///
    /// Returns [`StationError`] when a bound is outside its compiled ceiling or
    /// a threshold set could not separate anything.
    pub fn validate(&self) -> Result<(), StationError> {
        self.refinement.validate().map_err(|error| {
            StationError::UnusableRefinementConfiguration {
                detail: error.to_string(),
            }
        })?;
        if self.phase_energy_window == Some(refine::WindowPosition::CrossingAligned)
            && self.refinement.window_position != refine::WindowPosition::CrossingAligned
        {
            return Err(StationError::UnusableRefinementConfiguration {
                detail: "crossing-aligned phase energy requires crossing-aligned refinement"
                    .to_owned(),
            });
        }
        if self.phase_polarization_at_refinement_end
            && self.refinement.window_position != refine::WindowPosition::CrossingAligned
        {
            return Err(StationError::UnusableRefinementConfiguration {
                detail: "refinement-end polarization requires crossing-aligned refinement"
                    .to_owned(),
            });
        }
        if self.secondary_s_during_trigger
            && (self.phase_history_window_nanos.is_none()
                || self.phase_energy_window != Some(refine::WindowPosition::CrossingAligned)
                || !self.phase_polarization_at_refinement_end)
        {
            return Err(StationError::UnusableRefinementConfiguration {
                detail: "secondary S proposals require bounded phase history, crossing-aligned energy and refinement-end polarization".to_owned(),
            });
        }
        if !(1..=MAX_TRACKED_STATIONS).contains(&self.max_tracked_stations) {
            return Err(StationError::InvalidBound {
                bound: "max_tracked_stations",
                actual: self.max_tracked_stations,
                maximum: MAX_TRACKED_STATIONS,
            });
        }
        if !(1..=MAX_PENDING_CANDIDATES).contains(&self.max_pending_candidates) {
            return Err(StationError::InvalidBound {
                bound: "max_pending_candidates",
                actual: self.max_pending_candidates,
                maximum: MAX_PENDING_CANDIDATES,
            });
        }
        if !self.polarization_seconds.is_finite() || self.polarization_seconds <= 0.0 {
            return Err(StationError::InvalidPolarizationSpan {
                seconds: self.polarization_seconds,
            });
        }
        self.p_thresholds
            .validate()
            .map_err(|error| StationError::UnusableThresholds {
                detail: error.to_string(),
            })?;
        self.s_thresholds
            .validate()
            .map_err(|error| StationError::UnusableThresholds {
                detail: error.to_string(),
            })?;
        Ok(())
    }

    /// Binds all adapter settings and the instantiated detector's parameters,
    /// rate and method versions under the explicit /4 configuration domain.
    ///
    /// # Errors
    /// Returns an error for unusable adapter settings or serialization failure.
    pub fn configuration_identity(
        &self,
        detector: &dyn CandidateDetector,
    ) -> Result<String, StationError> {
        self.validate()?;
        let configuration =
            detector
                .configuration()
                .map_err(|error| StationError::IdentitySerialization {
                    message: error.to_string(),
                })?;
        self.configuration_identity_from(detector, &configuration)
    }

    fn configuration_identity_from(
        &self,
        detector: &dyn CandidateDetector,
        configuration: &eew_detect::DetectorConfiguration,
    ) -> Result<String, StationError> {
        if !configuration.sample_rate_hz.is_finite() || configuration.sample_rate_hz <= 0.0 {
            return Err(StationError::UnusableDetector {
                rate_hz: configuration.sample_rate_hz,
                detail: "declared detector rate is unusable".to_owned(),
            });
        }
        let rendered = serde_json::to_vec(&(
            self,
            (
                detector.detector(),
                detector.detector_version(),
                detector.threshold_basis(),
                detector.threshold_version(),
            ),
            (
                p_pick::PICKER,
                p_pick::PICKER_VERSION,
                s_pick::PICKER,
                s_pick::PICKER_VERSION,
            ),
            (
                refine::METHOD,
                self.refinement.window_position.method_version(),
            ),
            configuration,
        ))
        .map_err(|error| StationError::IdentitySerialization {
            message: error.to_string(),
        })?;
        let mut hasher = Sha256::new();
        hasher.update(b"eew-station-configuration-v4\0");
        hash_identity_text(&mut hasher, STATION_PROCESSOR_IDENTITY)?;
        hasher.update(rendered);
        Ok(eew_domain::ContentHash::from_bytes(hasher.finalize().into()).to_hex())
    }
}

/// Why the processor refused.
#[derive(Clone, Debug, PartialEq, Error)]
pub enum StationError {
    #[error("refinement configuration is unusable: {detail}")]
    UnusableRefinementConfiguration { detail: String },
    #[error("{bound} is {actual}; 1..={maximum} is required")]
    InvalidBound {
        bound: &'static str,
        actual: usize,
        maximum: usize,
    },
    #[error("a polarization span of {seconds} seconds is not usable")]
    InvalidPolarizationSpan { seconds: f64 },
    #[error("the configured thresholds cannot separate anything: {detail}")]
    UnusableThresholds { detail: String },
    #[error("station capacity {capacity} is full")]
    StationCapacityExceeded { capacity: usize },
    #[error("pending-candidate capacity {capacity} is full for {station}")]
    PendingCapacityExceeded { capacity: usize, station: String },
    #[error("the refinement window could not be built at {rate_hz} Hz: {detail}")]
    UnusableRefinementWindow { rate_hz: f64, detail: String },
    #[error("the detector could not be built at {rate_hz} Hz: {detail}")]
    UnusableDetector { rate_hz: f64, detail: String },
    #[error("station processing counter overflow")]
    CounterOverflow,
    #[error("identity could not be serialized: {message}")]
    IdentitySerialization { message: String },
    #[error("canonical validity disagrees with its sample values or time grid")]
    ContradictoryCanonicalValidity,
    #[error("source time for sample {index} is outside the retained refinement window")]
    UnretainedSourceTime { index: u64 },
    #[error("station polarization state for sample index {index} is no longer retained")]
    UnretainedPolarization { index: u64 },
    #[error(transparent)]
    DetectorInputTiming(#[from] DetectorInputTimingError),
    #[error(transparent)]
    StationTiming(#[from] StationTimingError),
    #[error(transparent)]
    Clock(#[from] ClockError),
}

/// Why one station's causal state was cleared.
///
/// Distinct from [`ResetReason`], which is the detector's own vocabulary. This
/// says what the *frame* showed; the detector is told the nearest thing it can
/// express, and both are recorded.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameResetReason {
    /// Nothing has been seen for this station yet.
    FirstFrame,
    /// The frame's samples do not continue the previous frame's.
    TimeDiscontinuity,
    /// An upstream correction/resampling reset interrupts usable history.
    UpstreamDiscontinuity,
    /// The exact canonical or upstream processing basis changed.
    ProcessingBasisChanged,
    /// The station's sample rate changed.
    SampleRateChanged,
    /// The admitted metadata epoch changed.
    MetadataEpochChanged,
    /// The physical unit changed.
    UnitChanged,
    /// The frame carried no canonical samples.
    ///
    /// Includes the case `eew-core`'s station barrier already handled upstream:
    /// this side must clear its own state too, or the detector would carry a
    /// background estimate across a hole the waveform chain refused to carry
    /// filter memory across.
    NoCanonicalOutput,
    /// Canonical values exist, but an invalid interval interrupts usable history.
    InvalidCanonicalSamples,
}

impl FrameResetReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirstFrame => "first_frame",
            Self::TimeDiscontinuity => "time_discontinuity",
            Self::UpstreamDiscontinuity => "upstream_discontinuity",
            Self::ProcessingBasisChanged => "processing_basis_changed",
            Self::SampleRateChanged => "sample_rate_changed",
            Self::MetadataEpochChanged => "metadata_epoch_changed",
            Self::UnitChanged => "unit_changed",
            Self::NoCanonicalOutput => "no_canonical_output",
            Self::InvalidCanonicalSamples => "invalid_canonical_samples",
        }
    }

    /// The nearest thing the detector's own vocabulary can express.
    #[must_use]
    pub const fn detector_reason(self) -> ResetReason {
        match self {
            Self::FirstFrame => ResetReason::FirstObservation,
            Self::TimeDiscontinuity
            | Self::UpstreamDiscontinuity
            | Self::ProcessingBasisChanged
            | Self::NoCanonicalOutput
            | Self::InvalidCanonicalSamples => ResetReason::Discontinuity,
            Self::SampleRateChanged => ResetReason::SampleRateChanged,
            Self::MetadataEpochChanged | Self::UnitChanged => ResetReason::MetadataEpochChanged,
        }
    }
}

/// What one frame produced.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameOutcome {
    candidates: Vec<DetectionCandidate>,
    picks: Vec<PhasePick>,
    resets: Vec<FrameResetReason>,
    precision_continuity: Option<PrecisionContinuityAdmission>,
    diagnostics: Option<StationFrameDiagnostics>,
}

/// Exact reported times and the allowance used for a nonzero continuous boundary.
/// This records representational precision, not measured source-clock accuracy.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PrecisionContinuityAdmission {
    pub previous_window_index: i64,
    pub current_window_index: i64,
    pub previous_end_utc: UtcTimestamp,
    pub current_start_utc: UtcTimestamp,
    pub delta_nanos: i128,
    pub previous_quantum_nanos: u64,
    pub current_quantum_nanos: u64,
    pub allowance_nanos: u128,
    /// The smaller native input period; the residual must be below half of it.
    pub ambiguity_period_nanos: u64,
}

impl FrameOutcome {
    #[must_use]
    pub fn candidates(&self) -> &[DetectionCandidate] {
        &self.candidates
    }

    #[must_use]
    pub fn picks(&self) -> &[PhasePick] {
        &self.picks
    }

    /// Why this frame cleared the station's causal state, if it did.
    #[must_use]
    pub fn resets(&self) -> &[FrameResetReason] {
        &self.resets
    }

    #[must_use]
    pub const fn precision_continuity(&self) -> Option<&PrecisionContinuityAdmission> {
        self.precision_continuity.as_ref()
    }

    /// Present only for [`StationProcessor::observe_with_diagnostics`].
    #[must_use]
    pub const fn diagnostics(&self) -> Option<&StationFrameDiagnostics> {
        self.diagnostics.as_ref()
    }

    fn with_diagnostics(enabled: bool) -> Self {
        Self {
            diagnostics: enabled.then(StationFrameDiagnostics::default),
            ..Self::default()
        }
    }
}

/// Bounded counters over one processor's lifetime.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct StationProcessorStatistics {
    pub schema_version: &'static str,
    pub processor_identity: &'static str,
    pub frames_observed: u64,
    pub frames_without_canonical_output: u64,
    pub frames_without_valid_canonical_samples: u64,
    pub invalid_canonical_samples_skipped: u64,
    /// Valid canonical samples passed to the detector and all refinement state.
    pub samples_observed: u64,
    pub candidates: u64,
    pub picks: u64,
    pub p_picks: u64,
    pub indeterminate_picks: u64,
    pub declined_picks: u64,
    pub resets: u64,
    pub precision_continuations: u64,
    pub tracked_stations: usize,
    pub pending_candidates: usize,
}

/// A candidate waiting for enough post-onset signal to be refined.
///
/// Deliberately narrow. Stream identity, eligibility, lineage and reset reasons
/// all live on the candidate this names, and a pick names the candidate — so
/// holding a second copy here would create two records of the same facts that
/// could later disagree.
#[derive(Clone, Debug)]
struct PendingCandidate {
    candidate_id: String,
    first_crossing_index: u64,
    first_crossing_utc: UtcTimestamp,
    sample_rate_hz: f64,
}

#[derive(Clone, Copy, Debug)]
struct TimedCrossing {
    onset: eew_detect::Onset,
    phase: Phase,
    latest_sample_utc: UtcTimestamp,
    first_crossing_utc: UtcTimestamp,
    secondary_s: bool,
}

/// Per-sample energy, retained only as far back as refinement can reach.
#[derive(Clone, Debug)]
struct EnergyRing {
    vertical: Vec<f64>,
    horizontal: Vec<f64>,
    /// Source times share the refiner's bounded retention and sample indices.
    source_times: Vec<Option<UtcTimestamp>>,
    next: usize,
    filled: usize,
    latest_index: u64,
    assessment_capacity: usize,
}

impl EnergyRing {
    fn new(capacity: usize, assessment_capacity: usize) -> Self {
        let capacity = capacity.max(3);
        Self {
            vertical: vec![0.0; capacity],
            horizontal: vec![0.0; capacity],
            source_times: vec![None; capacity],
            next: 0,
            filled: 0,
            latest_index: 0,
            assessment_capacity,
        }
    }

    fn push(&mut self, index: u64, source_time: UtcTimestamp, vertical: f64, horizontal: f64) {
        let slot = self.next;
        self.vertical[slot] = vertical;
        self.horizontal[slot] = horizontal;
        self.source_times[slot] = Some(source_time);
        self.next = if slot + 1 == self.vertical.len() {
            0
        } else {
            slot + 1
        };
        if self.filled < self.vertical.len() {
            self.filled += 1;
        }
        self.latest_index = index;
    }

    fn clear(&mut self) {
        self.next = 0;
        self.filled = 0;
        self.latest_index = 0;
    }

    fn oldest_index(&self) -> u64 {
        let retained = u64::try_from(self.filled.saturating_sub(1)).unwrap_or(u64::MAX);
        self.latest_index.saturating_sub(retained)
    }

    fn assessment_start_index(&self) -> u64 {
        let retained = u64::try_from(self.filled.min(self.assessment_capacity).saturating_sub(1))
            .unwrap_or(u64::MAX);
        self.latest_index.saturating_sub(retained)
    }

    fn time_at(&self, index: u64) -> Result<UtcTimestamp, StationError> {
        if self.filled == 0 || index < self.oldest_index() || index > self.latest_index {
            return Err(StationError::UnretainedSourceTime { index });
        }
        let offset = usize::try_from(index - self.oldest_index())
            .map_err(|_| StationError::UnretainedSourceTime { index })?;
        let start = if self.filled < self.source_times.len() {
            0
        } else {
            self.next
        };
        self.source_times[(start + offset) % self.source_times.len()]
            .ok_or(StationError::UnretainedSourceTime { index })
    }

    /// Mean square either side of a split, over what is retained.
    ///
    /// Returns `None` when either side is empty: a growth ratio computed from
    /// no samples is a number with no measurement behind it.
    fn split_energy(
        &self,
        split_index: u64,
        (first_index, last_index): (u64, u64),
    ) -> Option<(f64, f64, f64, f64)> {
        let oldest_index = self.oldest_index();
        if self.filled == 0
            || first_index < oldest_index
            || split_index <= first_index
            || split_index > last_index
            || last_index > self.latest_index
        {
            return None;
        }
        let first_offset = usize::try_from(first_index - oldest_index).ok()?;
        let last_offset = usize::try_from(last_index - oldest_index).ok()?;
        let capacity = self.vertical.len();
        let start = if self.filled < capacity { 0 } else { self.next };
        let split_offset = usize::try_from(split_index - oldest_index).ok()?;
        let mut before = (0.0_f64, 0.0_f64, 0_u32);
        let mut after = (0.0_f64, 0.0_f64, 0_u32);
        for offset in first_offset..=last_offset {
            let slot = (start + offset) % capacity;
            let bucket = if offset < split_offset {
                &mut before
            } else {
                &mut after
            };
            bucket.0 += self.vertical[slot];
            bucket.1 += self.horizontal[slot];
            bucket.2 = bucket.2.saturating_add(1);
        }
        if before.2 == 0 || after.2 == 0 {
            return None;
        }
        let before_count = f64::from(before.2);
        let after_count = f64::from(after.2);
        Some((
            before.0 / before_count,
            before.1 / before_count,
            after.0 / after_count,
            after.1 / after_count,
        ))
    }
}

/// One station's causal state.
#[derive(Clone, Debug)]
struct StationState<D> {
    configuration_sha256: String,
    detector: D,
    refinement: RefinementWindow,
    covariance: Covariance,
    covariance_history: VecDeque<Covariance>,
    covariance_history_capacity: usize,
    energy: EnergyRing,
    /// Absolute sample counter since the last reset.
    sample_index: u64,
    /// The instant sample zero of the current state fell on.
    ///
    /// The detector's history begins here, which is usually many frames before
    /// the frame a crossing lands in. Deriving a candidate's first sample time
    /// from the *current* frame instead reports the detector as having been
    /// built from one frame of signal, and puts the first crossing outside the
    /// range the record says it came from.
    state_start_utc: Option<UtcTimestamp>,
    /// Reported end of the previous frame; never rounded to an inferred phase.
    next_expected_utc: Option<UtcTimestamp>,
    previous_basis: Option<CanonicalOrientationBasis>,
    sample_rate_hz: Option<u32>,
    unit: Option<PhysicalUnit>,
    metadata_epoch: Option<String>,
    history: Option<ArrivalEpisode>,
    held_s: secondary_s::HeldTrigger,
    pending: Vec<PendingCandidate>,
    last_reset: FrameResetReason,
}

#[derive(Clone, Copy, Debug)]
struct ArrivalEpisode {
    first_onset_utc: UtcTimestamp,
    previous_onset_index: u64,
}

impl ArrivalEpisode {
    fn includes(self, crossing_utc: UtcTimestamp, window: Option<NonZeroU64>) -> bool {
        window.is_none_or(|limit| {
            let age = i128::from(crossing_utc.unix_nanos())
                - i128::from(self.first_onset_utc.unix_nanos());
            age < i128::from(limit.get())
        })
    }
}

/// Drives one detector and one picker per station over detector-input frames.
///
/// The detector is built per station, at the rate that station's frames
/// actually arrive at. A detector constructed once at a rate chosen in advance
/// would be running windows of the wrong length the moment a stream resampled
/// to something else, and nothing would say so.
/// Detector clones must retain independent scientific state. One affected
/// station and the counters are snapshotted so a failed frame can be retried.
#[derive(Debug)]
pub struct StationProcessor<D, F> {
    config: StationProcessorConfig,
    make_detector: F,
    stations: BTreeMap<ComponentGroupKey, StationState<D>>,
    counters: StationProcessorStatistics,
}

impl<D, F> StationProcessor<D, F>
where
    D: CandidateDetector + Clone,
    F: Fn(f64) -> Result<D, StationError>,
{
    /// # Errors
    ///
    /// Returns [`StationError`] when the configuration is unusable.
    pub fn new(config: StationProcessorConfig, make_detector: F) -> Result<Self, StationError> {
        config.validate()?;
        Ok(Self {
            config,
            make_detector,
            stations: BTreeMap::new(),
            counters: StationProcessorStatistics {
                schema_version: "eew.station-processor.statistics/5",
                processor_identity: STATION_PROCESSOR_IDENTITY,
                ..StationProcessorStatistics::default()
            },
        })
    }

    /// Builds an empty processor with the same settings and detector factory.
    ///
    /// # Errors
    /// Returns an error if those settings fail validation.
    pub fn fresh(&self) -> Result<Self, StationError>
    where
        F: Clone,
    {
        Self::new(self.config.clone(), self.make_detector.clone())
    }

    #[must_use]
    pub fn statistics(&self) -> StationProcessorStatistics {
        let mut statistics = self.counters.clone();
        statistics.tracked_stations = self.stations.len();
        statistics.pending_candidates = self
            .stations
            .values()
            .map(|station| station.pending.len())
            .sum();
        statistics
    }

    /// Removes a finalized superseded metadata group after its upstream windows
    /// have been delivered. Returns the number of unfinished refinements
    /// explicitly discarded; no candidate or pick is rewritten or fabricated.
    pub fn retire_group(&mut self, group: &ComponentGroupKey) -> Option<usize> {
        self.stations.remove(group).map(|state| state.pending.len())
    }

    /// Consumes one detector-input frame. The independent shadow DSP path
    /// cannot enter a picker, even after a later capture acknowledgement.
    ///
    /// ```compile_fail,E0308
    /// use eew_core::{Clock, ShadowDetectorInputFrame};
    /// use eew_detect::CandidateDetector;
    /// use eew_station::{StationProcessor, StationError};
    /// fn observe_shadow<D, F>(
    ///     processor: &mut StationProcessor<D, F>, frame: &ShadowDetectorInputFrame, clock: &dyn Clock,
    /// ) where D: CandidateDetector + Clone, F: Fn(f64) -> Result<D, StationError> {
    ///     processor.observe(frame, clock);
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`StationError`] on a bound or an unusable rate. A frame that
    /// carries no usable samples is not an error: it resets the station and
    /// says so in [`FrameOutcome::resets`].
    pub fn observe(
        &mut self,
        frame: &DetectorInputFrame,
        clock: &dyn Clock,
    ) -> Result<FrameOutcome, StationError> {
        self.observe_impl(frame, clock, false)
    }

    /// Consumes the same frame with bounded actual method/disposition records.
    /// Diagnostic work is included in adapter compute time. Scientific settings,
    /// state transitions and product formats are unchanged.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::observe`], with the same rollback.
    pub fn observe_with_diagnostics(
        &mut self,
        frame: &DetectorInputFrame,
        clock: &dyn Clock,
    ) -> Result<FrameOutcome, StationError> {
        self.observe_impl(frame, clock, true)
    }

    fn observe_impl(
        &mut self,
        frame: &DetectorInputFrame,
        clock: &dyn Clock,
        diagnostics_enabled: bool,
    ) -> Result<FrameOutcome, StationError> {
        // Reject a contradictory upstream timeline before advancing any
        // station state or counter.
        let frame_timing = frame.timing_breakdown()?;
        // The same injected monotonic clock the waveform chain used, so this
        // adapter's compute time and the preprocessing time already on the
        // frame are measured against one clock rather than two.
        let started = clock.now()?;
        if started.monotonic < frame_timing.processing_completed_at_monotonic {
            return Err(StationTimingError::IntervalReversed {
                interval: "adapter_handoff",
            }
            .into());
        }
        if started.utc.utc() < frame_timing.processing_completed_at_utc {
            return Err(StationTimingError::UtcBoundaryReversed {
                earlier: "preprocessing_completed_at",
                later: "adapter_started_at",
            }
            .into());
        }
        // This path touches only the frame's group; never copy or restore
        // unrelated stations. Snapshot work belongs inside adapter compute time.
        // Retain a bounded pre-frame snapshot through
        // candidate/refinement and final clock/timing validation.
        let group = frame.component_window().summary().group.clone();
        let prior = self.stations.get(&group).cloned();
        let counters = self.counters.clone();
        match self.observe_inner(frame, clock, frame_timing, started, diagnostics_enabled) {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                match prior {
                    Some(station) => {
                        self.stations.insert(group, station);
                    }
                    None => {
                        self.stations.remove(&group);
                    }
                }
                self.counters = counters;
                Err(error)
            }
        }
    }

    fn observe_inner(
        &mut self,
        frame: &DetectorInputFrame,
        clock: &dyn Clock,
        frame_timing: DetectorInputTimingBreakdown,
        started: ClockReading,
        diagnostics_enabled: bool,
    ) -> Result<FrameOutcome, StationError> {
        bump(&mut self.counters.frames_observed)?;
        let summary = frame.component_window().summary();
        let group = summary.group.clone();

        let Some(canonical) = frame.canonical() else {
            bump(&mut self.counters.frames_without_canonical_output)?;
            let mut outcome = FrameOutcome::with_diagnostics(diagnostics_enabled);
            if let Some(station) = self.stations.get_mut(&group) {
                station.record_pending_discard(&mut outcome, FrameResetReason::NoCanonicalOutput);
                station.reset(FrameResetReason::NoCanonicalOutput);
                outcome.resets.push(FrameResetReason::NoCanonicalOutput);
                bump(&mut self.counters.resets)?;
            }
            return Ok(outcome);
        };
        let Some(start_utc) = canonical.output_start_utc() else {
            bump(&mut self.counters.frames_without_canonical_output)?;
            return Ok(FrameOutcome::with_diagnostics(diagnostics_enabled));
        };
        let basis = canonical.basis();
        let rate_hz = basis.target_sample_rate_hz;
        let validity = canonical.validity();
        let valid_from = validity
            .valid_from_output_sample_index
            .unwrap_or(canonical.values().len());
        let valid_values = canonical
            .values()
            .get(valid_from..)
            .ok_or(StationError::ContradictoryCanonicalValidity)?;
        if valid_values.len() != validity.valid_sample_count || rate_hz == 0 {
            return Err(StationError::ContradictoryCanonicalValidity);
        }
        self.counters.invalid_canonical_samples_skipped = self
            .counters
            .invalid_canonical_samples_skipped
            .checked_add(u64::try_from(valid_from).map_err(|_| StationError::CounterOverflow)?)
            .ok_or(StationError::CounterOverflow)?;
        if valid_values.is_empty() {
            bump(&mut self.counters.frames_without_valid_canonical_samples)?;
            let mut outcome = FrameOutcome::with_diagnostics(diagnostics_enabled);
            if let Some(station) = self.stations.get_mut(&group)
                && station.state_start_utc.is_some()
            {
                station.record_pending_discard(
                    &mut outcome,
                    FrameResetReason::InvalidCanonicalSamples,
                );
                station.reset(FrameResetReason::InvalidCanonicalSamples);
                outcome
                    .resets
                    .push(FrameResetReason::InvalidCanonicalSamples);
                bump(&mut self.counters.resets)?;
            }
            return Ok(outcome);
        }
        let offset = u64::try_from(valid_from)
            .map_err(|_| StationError::ContradictoryCanonicalValidity)?
            .checked_mul(1_000_000_000)
            .filter(|value| value.is_multiple_of(u64::from(rate_hz)))
            .ok_or(StationError::ContradictoryCanonicalValidity)?
            / u64::from(rate_hz);
        let valid_start_utc = start_utc
            .unix_nanos()
            .checked_add(
                i64::try_from(offset).map_err(|_| StationError::ContradictoryCanonicalValidity)?,
            )
            .and_then(|value| UtcTimestamp::from_unix_nanos(value).ok())
            .ok_or(StationError::ContradictoryCanonicalValidity)?;
        let unit = canonical.unit();
        let epoch = summary
            .components
            .first()
            .map(|component| component.normalization.metadata_epoch_sha256.clone())
            .unwrap_or_default();

        if !self.stations.contains_key(&group) {
            if self.stations.len() >= self.config.max_tracked_stations {
                return Err(StationError::StationCapacityExceeded {
                    capacity: self.config.max_tracked_stations,
                });
            }
            let detector = (self.make_detector)(f64::from(rate_hz))?;
            let state = StationState::new(detector, &self.config, f64::from(rate_hz))?;
            self.stations.insert(group.clone(), state);
        }

        // Reasons are collected before any sample is consumed, so a frame that
        // both resets and produces a candidate reports the reset that preceded
        // the candidate rather than one discovered afterwards.
        let mut outcome = FrameOutcome::with_diagnostics(diagnostics_enabled);
        {
            let station = self
                .stations
                .get_mut(&group)
                .ok_or(StationError::CounterOverflow)?;
            let mut reasons = station.reset_reasons(frame, start_utc, basis, unit, &epoch);
            // An invalid prefix is a hole even when the enclosing windows
            // touch. None of the detector, covariance, energy, refinement or
            // pending arrival history may cross it.
            if valid_from > 0 && station.state_start_utc.is_some() {
                reasons.push(FrameResetReason::InvalidCanonicalSamples);
            }
            if reasons.contains(&FrameResetReason::SampleRateChanged) {
                // Rebuild every rate-derived window/coefficient before consuming
                // a sample. Failed admission leaves the previous state intact.
                let detector = (self.make_detector)(f64::from(rate_hz))?;
                station.record_pending_discard(&mut outcome, FrameResetReason::SampleRateChanged);
                *station = StationState::new(detector, &self.config, f64::from(rate_hz))?;
            }
            if reasons.is_empty()
                && let (Some(expected), Some(previous)) =
                    (station.next_expected_utc, station.previous_basis.as_ref())
                && expected != start_utc
            {
                outcome.precision_continuity =
                    timing_precision_admission(expected, start_utc, previous, basis);
                bump(&mut self.counters.precision_continuations)?;
            }
            for reason in reasons {
                station.record_pending_discard(&mut outcome, reason);
                station.reset(reason);
                outcome.resets.push(reason);
                bump(&mut self.counters.resets)?;
            }
            station.sample_rate_hz = Some(rate_hz);
            station.unit = Some(unit);
            station.metadata_epoch = Some(epoch.clone());
        }

        let stream = stream_identity(summary, unit.stationxml_symbol(), &epoch);
        let eligibility = eligibility_of(summary.eligibility);

        // Only the intersected valid suffix reaches any scientific state.
        let mut crossings = Vec::new();
        let mut secondary = Vec::new();
        {
            let station = self
                .stations
                .get_mut(&group)
                .ok_or(StationError::CounterOverflow)?;
            for (offset, vector) in valid_values.iter().enumerate() {
                let index = station.sample_index;
                let source_time = sample_instant(
                    valid_start_utc,
                    u64::try_from(offset).map_err(|_| StationError::CounterOverflow)?,
                    f64::from(rate_hz),
                );
                if station.state_start_utc.is_none() {
                    station.state_start_utc = Some(valid_start_utc);
                }
                station.covariance.push(Zne {
                    vertical: vector.z_up,
                    north: vector.north,
                    east: vector.east,
                });
                if station.covariance_history_capacity > 0 {
                    if station.covariance_history.len() == station.covariance_history_capacity {
                        station.covariance_history.pop_front();
                    }
                    station.covariance_history.push_back(station.covariance);
                }
                station.refinement.push(index, vector.z_up);
                station.energy.push(
                    index,
                    source_time,
                    vector.z_up * vector.z_up,
                    vector
                        .north
                        .mul_add(vector.north, vector.east * vector.east),
                );
                let before = outcome.diagnostics.as_ref().map(|_| {
                    (
                        station.detector.phase(),
                        station.detector.characteristic_value().is_some(),
                        station.detector.samples_seen(),
                    )
                });
                let step = station.detector.observe(vector.z_up, eligibility);
                if let (Some(diagnostics), Some((phase_before, available_before, samples_before))) =
                    (outcome.diagnostics.as_mut(), before)
                {
                    diagnostics.record_sample(
                        valid_from + offset,
                        DetectorSampleObservation {
                            phase_before,
                            phase_after: step.phase,
                            characteristic_available_before: available_before,
                            characteristic_available_after: station
                                .detector
                                .characteristic_value()
                                .is_some(),
                            noise_updated: step.noise_updated,
                            sample_count_advanced: station.detector.samples_seen() > samples_before,
                            eligibility,
                        },
                    );
                }
                if let Some(onset) = step.candidate {
                    crossings.push(TimedCrossing {
                        onset,
                        phase: step.phase,
                        latest_sample_utc: source_time,
                        first_crossing_utc: station.energy.time_at(onset.first_crossing_index)?,
                        secondary_s: false,
                    });
                }
                if self.config.secondary_s_during_trigger
                    && let Some(proposal) = station.held_s.observe(
                        &station.energy,
                        station.refinement.capacities(),
                        index,
                        step.phase == Phase::Triggered
                            && eligibility == Eligibility::Eligible
                            && station.detector.characteristic_value().is_some(),
                        &self.config.s_thresholds,
                        u64::from(rate_hz),
                    )
                    && let Some(draft) =
                        station.assess_secondary_s(proposal, source_time, &self.config)?
                {
                    secondary.push(draft);
                }
                station.sample_index = station.sample_index.saturating_add(1);
                bump(&mut self.counters.samples_observed)?;
            }
            station.next_expected_utc = canonical.output_end_exclusive_utc();
            station.previous_basis = Some(basis.clone());
        }

        for crossing in crossings {
            let candidate = self.build_candidate(&group, &stream, frame, crossing, eligibility)?;
            let station = self
                .stations
                .get_mut(&group)
                .ok_or(StationError::CounterOverflow)?;
            if station.pending.len() >= self.config.max_pending_candidates {
                return Err(StationError::PendingCapacityExceeded {
                    capacity: self.config.max_pending_candidates,
                    station: stream.canonical_source.clone(),
                });
            }
            station.pending.push(PendingCandidate {
                candidate_id: candidate.candidate_id.clone(),
                first_crossing_index: crossing.onset.first_crossing_index,
                first_crossing_utc: crossing.first_crossing_utc,
                sample_rate_hz: f64::from(rate_hz),
            });
            outcome.candidates.push(candidate);
            bump(&mut self.counters.candidates)?;
        }

        outcome.picks = self.refine_pending(&group, outcome.diagnostics.as_mut())?;
        for draft in secondary {
            if outcome
                .picks
                .iter()
                .any(|pick| pick.onset_utc == draft.onset_utc)
            {
                continue;
            }
            let candidate =
                self.build_candidate(&group, &stream, frame, draft.crossing, eligibility)?;
            let witness = PendingCandidate {
                candidate_id: candidate.candidate_id.clone(),
                first_crossing_index: draft.crossing.onset.first_crossing_index,
                first_crossing_utc: draft.crossing.first_crossing_utc,
                sample_rate_hz: f64::from(rate_hz),
            };
            outcome.picks.push(build_pick(
                &witness,
                draft.onset_utc,
                &draft.determination,
                &self.config.refinement,
            ));
            outcome.candidates.push(candidate);
            bump(&mut self.counters.candidates)?;
        }
        let completed = clock.now()?;
        if completed.utc.utc() < started.utc.utc() {
            return Err(StationTimingError::UtcBoundaryReversed {
                earlier: "adapter_started_at",
                later: "product_created_at",
            }
            .into());
        }
        let processing_timing = StationProcessingTiming::from_boundaries(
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
            candidate.created_at_utc = processing_timing.utc.product_created_at;
            candidate.created_at_monotonic = processing_timing.adapter_compute.completed_at;
            candidate.latency = CandidateLatency {
                // Preserved schema-1/2 meaning: this legacy field is the nested
                // arrival-to-product total. Schema 3's typed intervals are the
                // authoritative disjoint view.
                observation_wait_nanos: Some(processing_timing.arrival_to_product.duration.nanos()),
                preprocessing_nanos: Some(processing_timing.preprocessing_compute.duration.nanos()),
                queue_nanos: Some(processing_timing.adapter_handoff.duration.nanos()),
                compute_nanos: Some(processing_timing.adapter_compute.duration.nanos()),
            };
            candidate.timing = Some(processing_timing.clone());
        }
        for pick in &mut outcome.picks {
            let refinement_wait = DurationNanos::from_nanos(
                pick.refinement_wait_nanos
                    .ok_or(StationError::CounterOverflow)?,
            );
            pick.timing = Some(PickProcessingTiming::new(
                processing_timing.clone(),
                refinement_wait,
            ));
        }
        for pick in &outcome.picks {
            bump(&mut self.counters.picks)?;
            match pick.family {
                PhaseFamily::P => bump(&mut self.counters.p_picks)?,
                PhaseFamily::Indeterminate => bump(&mut self.counters.indeterminate_picks)?,
                PhaseFamily::S => {}
            }
        }
        Ok(outcome)
    }

    fn build_candidate(
        &mut self,
        group: &ComponentGroupKey,
        stream: &StreamIdentity,
        frame: &DetectorInputFrame,
        crossing: TimedCrossing,
        eligibility: Eligibility,
    ) -> Result<DetectionCandidate, StationError> {
        let station = self
            .stations
            .get(group)
            .ok_or(StationError::CounterOverflow)?;
        let summary = frame.summary();
        let rate_hz = f64::from(
            frame
                .target_sample_rate_hz()
                .ok_or(StationError::CounterOverflow)?,
        );
        // Continuous sample indices do not imply one immutable reported UTC
        // phase. Each crossing/decision time comes from its original frame.
        let origin = station
            .state_start_utc
            .ok_or(StationError::CounterOverflow)?;
        let first_sample_utc = origin;
        let latest_sample_utc = crossing.latest_sample_utc;
        let first_crossing_utc = crossing.first_crossing_utc;
        let onset = crossing.onset;
        let phase = crossing.phase;
        let component_summary = frame.component_window().summary();
        let mut candidate_id =
            candidate_identity(stream, first_crossing_utc, onset.first_crossing_value)?;
        if crossing.secondary_s {
            let mut hasher = Sha256::new();
            hasher.update(b"eew-station/secondary-s/1\0");
            hasher.update(candidate_id.as_bytes());
            candidate_id = format!("{:x}", hasher.finalize());
        }

        let mut reasons = station.detector.eligibility_reasons();
        match component_summary.eligibility {
            ComponentEligibility::Eligible => {}
            ComponentEligibility::Degraded => reasons.push(EligibilityReason::HealthDegraded),
            ComponentEligibility::Ineligible => reasons.push(EligibilityReason::HealthExcluded),
        }
        if phase == Phase::Warmup {
            reasons.push(EligibilityReason::NoiseWarmup {
                samples_remaining: 0,
            });
        }

        Ok(DetectionCandidate {
            schema_version: DETECTION_CANDIDATE_SCHEMA.to_owned(),
            candidate_id,
            stream: stream.clone(),
            detector: if crossing.secondary_s {
                DetectorIdentity {
                    detector: "horizontal-energy-growth-during-vertical-trigger".to_owned(),
                    detector_version: "eew-station/secondary-s/1".to_owned(),
                    configuration_sha256: station.configuration_sha256.clone(),
                    threshold_version: self.config.s_thresholds.version.clone(),
                    threshold_basis: Some(self.config.s_thresholds.basis),
                }
            } else {
                DetectorIdentity {
                    detector: station.detector.detector().to_owned(),
                    detector_version: station.detector.detector_version().to_owned(),
                    configuration_sha256: station.configuration_sha256.clone(),
                    threshold_version: station.detector.threshold_version().to_owned(),
                    threshold_basis: Some(station.detector.threshold_basis()),
                }
            },
            first_sample_utc,
            latest_sample_utc,
            created_at_utc: summary.processing_completed_at_utc,
            created_at_monotonic: summary.processing_completed_at_monotonic,
            first_crossing_utc,
            characteristic_value: onset.first_crossing_value,
            threshold: onset.threshold,
            peak_characteristic_value: onset.peak_value,
            eligibility,
            eligibility_reasons: reasons,
            condition: input_condition(frame, phase == Phase::Warmup),
            lineage: InputLineage {
                pipeline_identity: format!(
                    "{} [{} -> {}]",
                    summary.pipeline_identity,
                    stage_identities(frame),
                    STATION_PROCESSOR_IDENTITY,
                ),
                unit: frame
                    .unit()
                    .map(|unit| unit.stationxml_symbol().to_owned())
                    .unwrap_or_default(),
                response_corrected: true,
                sample_rate_hz: rate_hz,
                canonical_orientation: true,
                reset_reasons: vec![station.last_reset.as_str().to_owned()],
                source_reference: component_summary
                    .components
                    .first()
                    .map(|component| component.normalization.capture_record_id.clone()),
            },
            latency: CandidateLatency {
                observation_wait_nanos: Some(summary.observation_wait_nanos),
                preprocessing_nanos: Some(summary.processing_duration_nanos),
                // Not measured here: nothing queues frames on the way in, and
                // a number this adapter invented would be indistinguishable
                // from one it measured.
                queue_nanos: None,
                // Filled in once the whole frame has been consumed, since that
                // is when this adapter's own compute for it is known.
                compute_nanos: None,
            },
            timing: None,
            declares_event: false,
            experimental: true,
            warning_capability: false,
        })
    }

    /// Refines every pending candidate whose post-onset window has filled.
    fn refine_pending(
        &mut self,
        group: &ComponentGroupKey,
        mut diagnostics: Option<&mut StationFrameDiagnostics>,
    ) -> Result<Vec<PhasePick>, StationError> {
        let mut picks = Vec::new();
        let mut still_pending = Vec::new();
        let Some(station) = self.stations.get_mut(group) else {
            return Ok(picks);
        };
        let align_energy =
            self.config.phase_energy_window == Some(refine::WindowPosition::CrossingAligned);
        let align_polarization = self.config.phase_polarization_at_refinement_end;
        let pending = std::mem::take(&mut station.pending);
        for candidate in pending {
            let mut scored = None;
            let refinement = if diagnostics.is_some() || align_energy || align_polarization {
                station.refinement.refine_with_assessment(
                    &self.config.refinement,
                    candidate.first_crossing_index,
                    |assessment| scored = Some(assessment),
                )
            } else {
                station
                    .refinement
                    .refine(&self.config.refinement, candidate.first_crossing_index)
            };
            if let Err(refusal @ refine::Refused::WindowIncomplete { .. }) = refinement {
                // Not a decision yet. The observation wait has not elapsed, and
                // saying how much is left is more useful than a guess.
                if let Some(diagnostics) = diagnostics.as_mut() {
                    diagnostics.deferred_picks.push(DeferredPick {
                        candidate_id: candidate.candidate_id.clone(),
                        refusal,
                    });
                }
                still_pending.push(candidate);
                continue;
            }

            let polarization_end_index = scored
                .filter(|_| align_polarization)
                .map(|window| window.last_index);
            let polarization = match polarization_end_index {
                Some(index) => station.covariance_at(index)?.measure(),
                None => station.covariance.measure(),
            };
            if let (Some(diagnostics), Some(window)) = (diagnostics.as_mut(), scored) {
                diagnostics
                    .refinement_assessments
                    .push(RefinementAssessment {
                        candidate_id: candidate.candidate_id.clone(),
                        first_crossing_index: candidate.first_crossing_index,
                        first_crossing_utc: candidate.first_crossing_utc,
                        window,
                        window_first_utc: station.energy.time_at(window.first_index)?,
                        window_last_utc: station.energy.time_at(window.last_index)?,
                        winning_utc: station.energy.time_at(window.winning_index)?,
                        polarization_end_index,
                        polarization,
                        polarization_bits_le: polarization.as_ref().ok().map(|p| {
                            [
                                p.rectilinearity,
                                p.horizontality,
                                p.horizontal_energy_fraction,
                            ]
                            .map(f64::to_le_bytes)
                        }),
                    });
            }
            // A successful refinement always reports its scored bounds to the
            // callback. A refusal without a score cannot produce a phase pick.
            let energy_bounds = if align_energy {
                scored.map(|window| (window.first_index, window.last_index))
            } else {
                Some((
                    station.energy.assessment_start_index(),
                    station.energy.latest_index,
                ))
            };
            let phase_energy = energy_bounds.and_then(|bounds| {
                station
                    .energy
                    .split_energy(candidate.first_crossing_index, bounds)
            });
            let evolution = phase_energy.map_or(
                AmplitudeEvolution {
                    horizontal_growth: 1.0,
                    vertical_growth: 1.0,
                },
                |(before_v, before_h, after_v, after_h)| AmplitudeEvolution {
                    horizontal_growth: growth_ratio(before_h, after_h),
                    vertical_growth: growth_ratio(before_v, after_v),
                },
            );
            let first_motion = refinement.as_ref().ok().and_then(|refined| {
                let amplitude = station.refinement.value_at(refined.onset_index)?;
                let (before_v, _, _, _) = phase_energy?;
                Some(FirstMotion {
                    vertical_amplitude: amplitude,
                    background_amplitude: before_v.sqrt(),
                })
            });

            let episode = station.history.filter(|episode| {
                episode.includes(
                    candidate.first_crossing_utc,
                    self.config.phase_history_window_nanos,
                )
            });
            let history = episode.map_or(ArrivalHistory::First, |episode| {
                ArrivalHistory::Subsequent {
                    previous_onset_index: episode.previous_onset_index,
                }
            });
            let determination = determine(
                &self.config,
                history,
                polarization,
                refinement,
                evolution,
                first_motion,
            );
            match determination {
                Ok(determination) => {
                    if let (Some(diagnostics), Some((energy_start, energy_end))) =
                        (diagnostics.as_mut(), energy_bounds)
                    {
                        diagnostics.pick_assessments.push(PickAssessment {
                            candidate_id: candidate.candidate_id.clone(),
                            family: determination.family,
                            picker: determination.picker,
                            previous_onset_index: match history {
                                ArrivalHistory::First => None,
                                ArrivalHistory::Subsequent {
                                    previous_onset_index,
                                } => Some(previous_onset_index),
                            },
                            first_crossing_index: candidate.first_crossing_index,
                            refined_onset_index: determination.refinement.onset_index,
                            energy_start_index: energy_start,
                            energy_end_index_inclusive: energy_end,
                            polarization,
                            amplitude_evolution: evolution,
                            p_path_first_motion: first_motion,
                            phase_criteria: determination.phase_criteria,
                            polarization_bits_le: polarization.as_ref().ok().map(|p| {
                                [
                                    p.rectilinearity,
                                    p.horizontality,
                                    p.horizontal_energy_fraction,
                                ]
                                .map(f64::to_le_bytes)
                            }),
                            amplitude_evolution_bits_le: [
                                evolution.horizontal_growth,
                                evolution.vertical_growth,
                            ]
                            .map(f64::to_le_bytes),
                            p_path_first_motion_bits_le: first_motion.map(|motion| {
                                [motion.vertical_amplitude, motion.background_amplitude]
                                    .map(f64::to_le_bytes)
                            }),
                        });
                    }
                    let onset_utc = station
                        .energy
                        .time_at(determination.refinement.onset_index)?;
                    picks.push(build_pick(
                        &candidate,
                        onset_utc,
                        &determination,
                        &self.config.refinement,
                    ));
                    station.history = Some(ArrivalEpisode {
                        first_onset_utc: episode
                            .map_or(onset_utc, |episode| episode.first_onset_utc),
                        previous_onset_index: determination.refinement.onset_index,
                    });
                }
                Err(refusal) => {
                    if let Some(diagnostics) = diagnostics.as_mut() {
                        diagnostics
                            .declined_picks
                            .push(DeclinedPick::new(candidate.candidate_id, refusal));
                    }
                    self.counters.declined_picks = self.counters.declined_picks.saturating_add(1);
                }
            }
        }
        if let Some(station) = self.stations.get_mut(group) {
            station.pending = still_pending;
        }
        Ok(picks)
    }
}

/// What one arrival turned out to be, from whichever path could name it.
#[derive(Clone, Debug, PartialEq)]
struct Determination {
    family: PhaseFamily,
    picker: &'static str,
    picker_version: &'static str,
    refinement: Refinement,
    quality: OnsetQuality,
    polarity: Polarity,
    evidence: ComponentEvidence,
    phase_criteria: eew_detect::phase_criteria::PhaseCriteria,
    threshold_basis: eew_detect::ThresholdBasis,
    threshold_version: String,
}

impl Determination {
    fn from_s(
        config: &StationProcessorConfig,
        family: PhaseFamily,
        support: s_pick::Support,
    ) -> Self {
        Self {
            family,
            picker: s_pick::PICKER,
            picker_version: s_pick::PICKER_VERSION,
            refinement: support.refinement,
            quality: support.quality,
            polarity: Polarity::NotSupported,
            evidence: support.evidence,
            phase_criteria: support.phase_criteria,
            threshold_basis: config.s_thresholds.basis,
            threshold_version: config.s_thresholds.version.clone(),
        }
    }
}

/// Asks the P path first, then the S path, and only for the right arrivals.
///
/// The two paths are not alternatives to try until one says yes. The P path
/// declines a later arrival outright, because a P is the first arrival and this
/// evidence cannot separate a second event from a converted or later phase —
/// and a *later* arrival is exactly where an S can be. So the S path is asked
/// precisely when the P path declined for that one reason, on the same
/// evidence, and never as a second opinion on an arrival the P path judged on
/// its merits.
///
/// Returning a typed refusal is a complete answer: the arrival was real enough to
/// produce a candidate, and neither path can name it.
fn determine(
    config: &StationProcessorConfig,
    history: ArrivalHistory,
    polarization: Result<
        eew_detect::polarization::Polarization,
        eew_detect::PolarizationUnavailable,
    >,
    refinement: Result<Refinement, refine::Refused>,
    evolution: AmplitudeEvolution,
    first_motion: Option<FirstMotion>,
) -> Result<Determination, PickRefusal> {
    let p = p_pick::assess(
        &config.p_thresholds,
        true,
        history,
        polarization,
        refinement,
        evolution,
        first_motion,
    );
    match p {
        p_pick::Outcome::P(support) | p_pick::Outcome::Indeterminate(support) => {
            let family = if matches!(p, p_pick::Outcome::P(_)) {
                PhaseFamily::P
            } else {
                PhaseFamily::Indeterminate
            };
            Ok(Determination {
                family,
                picker: p_pick::PICKER,
                picker_version: p_pick::PICKER_VERSION,
                refinement: support.refinement,
                quality: support.quality,
                polarity: support.polarity,
                evidence: support.evidence,
                phase_criteria: support.phase_criteria,
                threshold_basis: config.p_thresholds.basis,
                threshold_version: config.p_thresholds.version.clone(),
            })
        }
        p_pick::Outcome::Rejected(p_pick::Rejected::NotFirstArrival {
            previous_onset_index,
        }) => {
            let s = s_pick::assess(
                &config.s_thresholds,
                true,
                polarization,
                refinement,
                evolution,
            );
            let support = match &s {
                s_pick::Outcome::S(support) | s_pick::Outcome::Indeterminate(support) => *support,
                s_pick::Outcome::Rejected(reason) => {
                    return Err(PickRefusal::S {
                        previous_onset_index,
                        reason: *reason,
                    });
                }
            };
            let family = if matches!(s, s_pick::Outcome::S(_)) {
                PhaseFamily::S
            } else {
                PhaseFamily::Indeterminate
            };
            Ok(Determination::from_s(config, family, support))
        }
        p_pick::Outcome::Rejected(reason) => Err(PickRefusal::P { reason }),
    }
}

fn build_pick(
    candidate: &PendingCandidate,
    onset_utc: UtcTimestamp,
    determination: &Determination,
    refinement: &refine::Config,
) -> PhasePick {
    let family = determination.family;
    let quality = determination.quality;
    let polarity = determination.polarity;
    let evidence = determination.evidence;
    let observation_wait_samples = determination.refinement.observation_wait_samples;
    let sample_rate_hz = candidate.sample_rate_hz;
    PhasePick {
        schema_version: PHASE_PICK_SCHEMA.to_owned(),
        pick_id: format!("{}::{}", candidate.candidate_id, determination.picker),
        candidate_id: candidate.candidate_id.clone(),
        picker: PickerIdentity {
            algorithm: determination.picker.to_owned(),
            algorithm_version: determination.picker_version.to_owned(),
            // No model, so no training provenance. Absent rather than empty:
            // an empty string would read as "trained on nothing".
            model_id: None,
            training_provenance: None,
            matching_version: "unselected/1".to_owned(),
            debounce_version: "unselected/1".to_owned(),
            threshold_version: determination.threshold_version.clone(),
            threshold_basis: Some(determination.threshold_basis),
            refiner: Some(RefinerIdentity {
                algorithm: refine::METHOD.to_owned(),
                algorithm_version: refinement.window_position.method_version().to_owned(),
                configuration_version: refinement.version.clone(),
                threshold_basis: Some(refinement.basis),
            }),
        },
        family,
        // Only a family is claimed. A detailed code from this evidence would be
        // a guess, and section 3.2 forbids one on an indeterminate family
        // outright.
        detailed_phase: None,
        onset_utc,
        uncertainty: OnsetUncertainty::Categorical { quality },
        confidence: PickConfidence {
            score: 0.0,
            calibration_version: None,
        },
        polarity,
        evidence,
        state: PickState::Refined,
        state_reason: None,
        refinement_wait_nanos: Some(samples_to_nanos(observation_wait_samples, sample_rate_hz)),
        timing: None,
        experimental: true,
        warning_capability: false,
    }
}

impl<D: CandidateDetector> StationState<D> {
    fn record_pending_discard(&self, outcome: &mut FrameOutcome, reason: FrameResetReason) {
        if let Some(diagnostics) = outcome.diagnostics.as_mut() {
            diagnostics
                .discarded_pending_candidates
                .extend(
                    self.pending
                        .iter()
                        .map(|candidate| DiscardedPendingCandidate {
                            candidate_id: candidate.candidate_id.clone(),
                            reset_reason: reason,
                        }),
                );
        }
    }

    fn new(
        detector: D,
        config: &StationProcessorConfig,
        rate_hz: f64,
    ) -> Result<Self, StationError> {
        let configuration =
            detector
                .configuration()
                .map_err(|error| StationError::IdentitySerialization {
                    message: error.to_string(),
                })?;
        if configuration.sample_rate_hz != rate_hz {
            return Err(StationError::UnusableDetector {
                rate_hz,
                detail: format!(
                    "detector was instantiated at {} Hz",
                    configuration.sample_rate_hz
                ),
            });
        }
        let configuration_sha256 = config.configuration_identity_from(&detector, &configuration)?;
        let refinement = RefinementWindow::new(&config.refinement, rate_hz).map_err(|error| {
            StationError::UnusableRefinementWindow {
                rate_hz,
                detail: error.to_string(),
            }
        })?;
        let covariance =
            Covariance::new(config.polarization_seconds, rate_hz).map_err(|error| {
                StationError::UnusableRefinementWindow {
                    rate_hz,
                    detail: format!("{error:?}"),
                }
            })?;
        let capacity = refinement.capacity();
        let (pre, post) = refinement.capacities();
        // A retained crossing-aligned scored window uses pre + post + 1
        // samples. Only its possible frame overhang can precede the current
        // covariance, so keep one snapshot per possible distance to that end.
        let covariance_history_capacity = if config.phase_polarization_at_refinement_end {
            capacity - (pre + post)
        } else {
            0
        };
        Ok(Self {
            detector,
            configuration_sha256,
            refinement,
            covariance,
            covariance_history: VecDeque::with_capacity(covariance_history_capacity),
            covariance_history_capacity,
            energy: EnergyRing::new(capacity, (pre + post).max(3)),
            sample_index: 0,
            state_start_utc: None,
            next_expected_utc: None,
            previous_basis: None,
            sample_rate_hz: None,
            unit: None,
            metadata_epoch: None,
            history: None,
            held_s: secondary_s::HeldTrigger::default(),
            pending: Vec::new(),
            last_reset: FrameResetReason::FirstFrame,
        })
    }

    fn covariance_at(&self, index: u64) -> Result<&Covariance, StationError> {
        let back = self
            .energy
            .latest_index
            .checked_sub(index)
            .and_then(|back| usize::try_from(back).ok())
            .ok_or(StationError::UnretainedPolarization { index })?;
        self.covariance_history
            .iter()
            .rev()
            .nth(back)
            .ok_or(StationError::UnretainedPolarization { index })
    }

    /// Every reason this frame breaks continuity with the last one.
    ///
    /// All of them, not the first: a station that changed epoch *and* skipped
    /// time has two things wrong with it, and reporting one would leave the
    /// other invisible.
    fn reset_reasons(
        &self,
        frame: &DetectorInputFrame,
        start_utc: UtcTimestamp,
        current: &CanonicalOrientationBasis,
        unit: PhysicalUnit,
        epoch: &str,
    ) -> Vec<FrameResetReason> {
        let mut reasons = Vec::new();
        let rate_hz = current.target_sample_rate_hz;
        match self.next_expected_utc {
            None => reasons.push(FrameResetReason::FirstFrame),
            Some(expected) => {
                let previous = self.previous_basis.as_ref();
                let adjacent = previous.is_some_and(|basis| {
                    basis.input_window_index.checked_add(1) == Some(current.input_window_index)
                });
                let precision_admitted = previous.is_some_and(|basis| {
                    timing_precision_admission(expected, start_utc, basis, current).is_some()
                });
                if !adjacent || (expected != start_utc && !precision_admitted) {
                    reasons.push(FrameResetReason::TimeDiscontinuity);
                }
                if frame.resampling().channels().len() != 3
                    || !frame.resampling().channels().iter().all(|channel| {
                        channel.summary().continuity == ResamplingContinuity::Continuous
                    })
                {
                    reasons.push(FrameResetReason::UpstreamDiscontinuity);
                }
                if !previous.is_some_and(|basis| same_processing_basis(basis, current)) {
                    reasons.push(FrameResetReason::ProcessingBasisChanged);
                }
            }
        }
        if self
            .sample_rate_hz
            .is_some_and(|previous| previous != rate_hz)
        {
            reasons.push(FrameResetReason::SampleRateChanged);
        }
        if self.unit.is_some_and(|previous| previous != unit) {
            reasons.push(FrameResetReason::UnitChanged);
        }
        if self
            .metadata_epoch
            .as_ref()
            .is_some_and(|previous| previous != epoch)
        {
            reasons.push(FrameResetReason::MetadataEpochChanged);
        }
        reasons
    }

    fn reset(&mut self, reason: FrameResetReason) {
        self.detector.reset(reason.detector_reason());
        self.refinement.clear();
        self.covariance.clear();
        self.covariance_history.clear();
        self.energy.clear();
        self.sample_index = 0;
        self.state_start_utc = None;
        self.next_expected_utc = None;
        self.previous_basis = None;
        self.pending.clear();
        // The arrival history resets with the state: after a discontinuity the
        // next arrival is the first one this stream has seen, which is what
        // makes it eligible to be a P again.
        self.history = None;
        self.held_s = secondary_s::HeldTrigger::default();
        self.last_reset = reason;
    }
}

fn timing_precision_admission(
    expected: UtcTimestamp,
    observed: UtcTimestamp,
    previous: &CanonicalOrientationBasis,
    current: &CanonicalOrientationBasis,
) -> Option<PrecisionContinuityAdmission> {
    let ambiguity_period = previous
        .inputs
        .first()?
        .resampling_basis
        .design
        .input_period_nanos
        .min(
            current
                .inputs
                .first()?
                .resampling_basis
                .design
                .input_period_nanos,
        );
    let (delta, allowance) = precision_limits(
        expected,
        observed,
        previous.timing_quantum_nanos,
        current.timing_quantum_nanos,
        ambiguity_period,
    )?;
    Some(PrecisionContinuityAdmission {
        previous_window_index: previous.input_window_index,
        current_window_index: current.input_window_index,
        previous_end_utc: expected,
        current_start_utc: observed,
        delta_nanos: delta,
        previous_quantum_nanos: previous.timing_quantum_nanos,
        current_quantum_nanos: current.timing_quantum_nanos,
        allowance_nanos: allowance,
        ambiguity_period_nanos: ambiguity_period,
    })
}

fn precision_limits(
    expected: UtcTimestamp,
    observed: UtcTimestamp,
    previous_quantum: u64,
    current_quantum: u64,
    ambiguity_period: u64,
) -> Option<(i128, u128)> {
    if previous_quantum == 0 || current_quantum == 0 {
        return None;
    }
    let delta = i128::from(observed.unix_nanos()) - i128::from(expected.unix_nanos());
    let allowance = u128::from(previous_quantum) + u128::from(current_quantum) + 1;
    (delta.unsigned_abs() <= allowance && delta.unsigned_abs() * 2 < u128::from(ambiguity_period))
        .then_some((delta, allowance))
}

/// Compare every processing field, excluding per-window values, indices,
/// reported phase/start and precision quantum. Upstream continuity separately
/// binds session/encoding transitions, and exact window adjacency is mandatory.
fn same_processing_basis(a: &CanonicalOrientationBasis, b: &CanonicalOrientationBasis) -> bool {
    a.method_identity == b.method_identity
        && a.analytical_reference_identity == b.analytical_reference_identity
        && a.config == b.config
        && a.design == b.design
        && a.response_removed == b.response_removed
        && a.passband_limited == b.passband_limited
        && a.causal == b.causal
        && a.lookahead_samples == b.lookahead_samples
        && a.target_sample_rate_hz == b.target_sample_rate_hz
        && a.signal_group_delay_target_samples == b.signal_group_delay_target_samples
        && a.signal_group_delay_nanos == b.signal_group_delay_nanos
        && a.timing_precision_basis == b.timing_precision_basis
        && a.timing_basis_selection_identity == b.timing_basis_selection_identity
        && a.output_grid_anchor == b.output_grid_anchor
        && a.output_timestamp_semantics == b.output_timestamp_semantics
        && a.validity_intersection_semantics == b.validity_intersection_semantics
        && a.inputs.len() == b.inputs.len()
        && a.inputs.iter().zip(&b.inputs).all(|(a, b)| {
            let ar = &a.resampling_basis;
            let br = &b.resampling_basis;
            a.canonical_source == b.canonical_source
                && a.azimuth_degrees == b.azimuth_degrees
                && a.dip_degrees == b.dip_degrees
                && a.direction_cosines_zne == b.direction_cosines_zne
                && a.metadata_epoch_sha256 == b.metadata_epoch_sha256
                && a.response_sha256 == b.response_sha256
                && ar.method_identity == br.method_identity
                && ar.independent_reference_identity == br.independent_reference_identity
                && ar.config == br.config
                && ar.design == br.design
                && ar.input_basis == br.input_basis
                && ar.timing_precision_basis == br.timing_precision_basis
                && ar.timing_basis_selection_identity == br.timing_basis_selection_identity
                && ar.response_removed == br.response_removed
                && ar.passband_limited == br.passband_limited
                && ar.causal == br.causal
                && ar.lookahead_samples == br.lookahead_samples
                && ar.output_grid_anchor == br.output_grid_anchor
                && ar.output_timestamp_semantics == br.output_timestamp_semantics
        })
}

fn growth_ratio(before: f64, after: f64) -> f64 {
    if before <= 0.0 {
        return if after > 0.0 { f64::INFINITY } else { 1.0 };
    }
    after / before
}

fn samples_to_nanos(samples: u64, rate_hz: f64) -> u64 {
    if !rate_hz.is_finite() || rate_hz <= 0.0 {
        return 0;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "sample counts are bounded by the retained window"
    )]
    let nanos = (samples as f64 / rate_hz * 1e9).round();
    if nanos.is_finite() && nanos >= 0.0 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked finite and non-negative immediately above"
        )]
        let value = nanos as u64;
        value
    } else {
        0
    }
}

/// The instant one absolute sample index falls on.
///
/// `origin` is the reported first valid source time in this frame. A later
/// frame may select a different precision-admitted phase.
fn sample_instant(origin: UtcTimestamp, index: u64, rate_hz: f64) -> UtcTimestamp {
    let nanos = samples_to_nanos(index, rate_hz);
    let absolute = origin
        .unix_nanos()
        .saturating_add(i64::try_from(nanos).unwrap_or(i64::MAX));
    UtcTimestamp::from_unix_nanos(absolute).unwrap_or(origin)
}

fn eligibility_of(component: ComponentEligibility) -> Eligibility {
    match component {
        ComponentEligibility::Eligible => Eligibility::Eligible,
        // Usable for detection, not for learning the background. The
        // distinction planning document 08 section 5.1 requires, and the reason
        // a degraded station does not teach the detector that its own fault is
        // the new normal.
        ComponentEligibility::Degraded => Eligibility::DetectOnly,
        ComponentEligibility::Ineligible => Eligibility::Excluded,
    }
}

/// What the frame said about its own input, as flags rather than a grade.
///
/// Every flag is read from the frame. Clipping and saturation come from the
/// health stage's own assessments rather than being left `false`, because a
/// `false` this adapter never looked at reads exactly like a `false` it
/// checked, and a detector consuming a clipped station has to be able to tell.
///
/// A flag is set when *any* component of the station reports it. A station
/// whose vertical is clipped is a clipped station for a three-component
/// detector, whichever channel it was.
fn input_condition(frame: &DetectorInputFrame, warming_up: bool) -> InputCondition {
    let summary = frame.component_window().summary();
    let mut gap = false;
    let mut overlap = false;
    for component in &summary.components {
        for boundary in &component.processing.within_window_boundaries {
            match boundary.sample_continuity {
                eew_core::SampleContinuity::Gap { .. } => gap = true,
                eew_core::SampleContinuity::Overlap { .. } => overlap = true,
                _ => {}
            }
        }
    }

    let health = &frame
        .component_coherence()
        .summary()
        .orientation_window
        .resampling_window
        .correction_window
        .health_assessed_window;
    let clipped = health.channels.iter().any(|channel| {
        matches!(
            channel.clipping,
            eew_core::RepeatedRailAssessment::Detected { .. }
        )
    });
    let saturated = health.channels.iter().any(|channel| {
        matches!(
            channel.saturation,
            eew_core::EncodingRailAssessment::Contact { .. }
        )
    });

    InputCondition {
        gap,
        overlap,
        clipped,
        saturated,
        warming_up,
        degraded: summary.eligibility != ComponentEligibility::Eligible,
    }
}

/// The identity of every stage the samples passed through, in order.
///
/// Section 8.2 asks for the response, filter, resampling and orientation
/// identities, not just the composed pipeline's. A consumer comparing two runs
/// needs to know which stage changed; a single composed identity says only that
/// something did.
fn stage_identities(frame: &DetectorInputFrame) -> String {
    let coherence = frame.component_coherence().summary();
    let orientation = &coherence.orientation_window;
    let resampling = &orientation.resampling_window;
    let correction = &resampling.correction_window;
    let health = &correction.health_assessed_window;
    [
        health.analyzer_identity,
        correction.correction_identity,
        resampling.resampling_identity,
        orientation.orientation_identity,
        coherence.coherence_identity,
    ]
    .join(" -> ")
}

fn stream_identity(
    summary: &eew_core::AssembledComponentWindowSummary,
    unit: &str,
    epoch: &str,
) -> StreamIdentity {
    let _ = unit;
    StreamIdentity {
        canonical_source: summary
            .components
            .first()
            .map(|component| component.normalization.canonical_source.clone())
            .unwrap_or_default(),
        network: summary.group.network().to_owned(),
        station: summary.group.station().to_owned(),
        provider: summary.group.waveform_provider().as_str().to_owned(),
        metadata_epoch: epoch.to_owned(),
        // Deliberately absent. The detector read a composed three-component
        // representation, which is a different claim from reading a named
        // component, and the contract has a shape for saying so.
        component: None,
        contributing_sources: summary
            .components
            .iter()
            .map(|component| component.normalization.canonical_source.clone())
            .collect(),
    }
}

fn candidate_identity(
    stream: &StreamIdentity,
    first_crossing_utc: UtcTimestamp,
    value: f64,
) -> Result<String, StationError> {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-station-candidate-v2\0");
    for field in [
        stream.canonical_source.as_str(),
        stream.network.as_str(),
        stream.station.as_str(),
        stream.provider.as_str(),
        stream.metadata_epoch.as_str(),
    ] {
        hash_identity_text(&mut hasher, field)?;
    }
    match stream.component.as_deref() {
        Some(component) => {
            hasher.update([1]);
            hash_identity_text(&mut hasher, component)?;
        }
        None => hasher.update([0]),
    }
    let source_count = u64::try_from(stream.contributing_sources.len()).map_err(|_| {
        StationError::IdentitySerialization {
            message: "contributing-source count does not fit u64".to_owned(),
        }
    })?;
    hasher.update(source_count.to_le_bytes());
    for source in &stream.contributing_sources {
        hash_identity_text(&mut hasher, source)?;
    }
    hasher.update(first_crossing_utc.unix_nanos().to_le_bytes());
    hasher.update(value.to_le_bytes());
    Ok(eew_domain::ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

fn hash_identity_text(hasher: &mut Sha256, value: &str) -> Result<(), StationError> {
    let length = u64::try_from(value.len()).map_err(|_| StationError::IdentitySerialization {
        message: "identity field length does not fit u64".to_owned(),
    })?;
    hasher.update(length.to_le_bytes());
    hasher.update(value.as_bytes());
    Ok(())
}

fn bump(value: &mut u64) -> Result<(), StationError> {
    *value = value.checked_add(1).ok_or(StationError::CounterOverflow)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ArrivalEpisode, EnergyRing, StationError, candidate_identity, precision_limits};
    use eew_detect::StreamIdentity;
    use eew_domain::UtcTimestamp;
    use std::num::NonZeroU64;

    #[test]
    fn energy_split_uses_only_its_requested_retained_samples()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut energy = super::EnergyRing::new(8, 5);
        let utc = UtcTimestamp::from_unix_nanos(1_500_000_000_000_000_000)?;
        for index in 0..8 {
            let (vertical, horizontal) = if index < 5 { (1.0, 9.0) } else { (16.0, 4.0) };
            energy.push(index, utc, vertical, horizontal);
        }
        let expected = Some((1.0, 9.0, 16.0, 4.0));
        assert_eq!(energy.split_energy(5, (3, 7)), expected);
        for index in 8..11 {
            energy.push(index, utc, 5_000.0, 6_000.0);
        }
        assert_eq!(energy.split_energy(5, (3, 7)), expected);
        assert_eq!(energy.split_energy(5, (2, 7)), None);
        assert_eq!(energy.split_energy(5, (5, 7)), None);
        assert_eq!(energy.split_energy(5, (3, 11)), None);
        energy.clear();
        assert_eq!(energy.split_energy(5, (3, 7)), None);
        Ok(())
    }

    #[test]
    fn arrival_history_uses_a_half_open_window_from_the_first_onset()
    -> Result<(), Box<dyn std::error::Error>> {
        let origin = 1_500_000_000_000_000_000_i64;
        let end = origin + 60_000_000_000;
        let window = NonZeroU64::new(60_000_000_000);
        let episode = ArrivalEpisode {
            first_onset_utc: UtcTimestamp::from_unix_nanos(origin)?,
            previous_onset_index: 2_900,
        };
        assert!(episode.includes(UtcTimestamp::from_unix_nanos(end - 1)?, window));
        assert!(!episode.includes(UtcTimestamp::from_unix_nanos(end)?, window));
        assert!(!episode.includes(UtcTimestamp::from_unix_nanos(end + 1)?, window));
        assert!(episode.includes(UtcTimestamp::from_unix_nanos(end + 1)?, None));
        Ok(())
    }

    #[test]
    fn determination_retains_actual_terminal_paths_and_all_supported_families() {
        use super::{PickRefusal, StationProcessorConfig, determine};
        use eew_detect::{
            AmplitudeEvolution, ArrivalHistory, p_pick,
            pick::{OnsetQuality, PhaseFamily},
            polarization::Polarization,
            refine::{Refinement, Refused},
            s_pick,
        };
        let config = StationProcessorConfig::unselected();
        let vertical = Polarization {
            rectilinearity: 0.99,
            horizontality: 0.0,
            horizontal_energy_fraction: 0.0,
        };
        let horizontal = Polarization {
            rectilinearity: 0.99,
            horizontality: 1.0,
            horizontal_energy_fraction: 1.0,
        };
        let refinement = Refinement {
            onset_index: 100,
            shift_samples: 0,
            quality: OnsetQuality::Impulsive,
            observation_wait_samples: 10,
            variance_ratio: 10.0,
        };
        let later = ArrivalHistory::Subsequent {
            previous_onset_index: 42,
        };
        for (history, polarization, evolution, family) in [
            (
                ArrivalHistory::First,
                vertical,
                AmplitudeEvolution {
                    horizontal_growth: 1.0,
                    vertical_growth: 8.0,
                },
                PhaseFamily::P,
            ),
            (
                ArrivalHistory::First,
                horizontal,
                AmplitudeEvolution {
                    horizontal_growth: 8.0,
                    vertical_growth: 1.0,
                },
                PhaseFamily::Indeterminate,
            ),
            (
                later,
                horizontal,
                AmplitudeEvolution {
                    horizontal_growth: 8.0,
                    vertical_growth: 1.0,
                },
                PhaseFamily::S,
            ),
            (
                later,
                vertical,
                AmplitudeEvolution {
                    horizontal_growth: 2.0,
                    vertical_growth: 8.0,
                },
                PhaseFamily::Indeterminate,
            ),
        ] {
            assert_eq!(
                determine(
                    &config,
                    history,
                    Ok(polarization),
                    Ok(refinement),
                    evolution,
                    None
                )
                .expect("authored supported determination")
                .family,
                family
            );
        }
        let evolution = AmplitudeEvolution {
            horizontal_growth: 8.0,
            vertical_growth: 1.0,
        };
        assert_eq!(
            determine(
                &config,
                ArrivalHistory::First,
                Ok(vertical),
                Err(Refused::MinimumAtWindowEdge),
                evolution,
                None
            ),
            Err(PickRefusal::P {
                reason: p_pick::Rejected::OnsetNotRefined {
                    detail: Refused::MinimumAtWindowEdge
                }
            })
        );
        assert_eq!(
            determine(
                &config,
                later,
                Ok(vertical),
                Err(Refused::MinimumAtWindowEdge),
                evolution,
                None
            ),
            Err(PickRefusal::S {
                previous_onset_index: 42,
                reason: s_pick::Rejected::OnsetNotRefined {
                    detail: Refused::MinimumAtWindowEdge
                }
            })
        );
    }

    #[test]
    fn terminal_refusal_json_retains_nonfinite_and_signed_zero_measurement_bits() {
        use super::{DeclinedPick, PickRefusal};
        use eew_detect::{p_pick, refine::Refused, s_pick};
        let nan = f64::from_bits(0x7ff8_0000_0000_0123);
        for measured in [0.0, -0.0, f64::INFINITY, f64::NEG_INFINITY, nan] {
            for refusal in [
                PickRefusal::P {
                    reason: p_pick::Rejected::NoArrival {
                        measured,
                        required: 2.0,
                    },
                },
                PickRefusal::S {
                    previous_onset_index: 42,
                    reason: s_pick::Rejected::NoArrival {
                        measured,
                        required: 2.0,
                    },
                },
                PickRefusal::P {
                    reason: p_pick::Rejected::OnsetNotRefined {
                        detail: Refused::InsufficientSeparation {
                            ratio: measured,
                            required: 2.0,
                        },
                    },
                },
                PickRefusal::S {
                    previous_onset_index: 42,
                    reason: s_pick::Rejected::OnsetNotRefined {
                        detail: Refused::InsufficientSeparation {
                            ratio: measured,
                            required: 2.0,
                        },
                    },
                },
            ] {
                let record = DeclinedPick::new("candidate".to_owned(), refusal);
                let value = serde_json::to_value(&record).expect("lossless diagnostic projection");
                assert_eq!(record.numeric_f64_bits.len(), 2);
                assert_eq!(record.numeric_f64_bits[0].bits_le, measured.to_le_bytes());
                assert_eq!(
                    value["numeric_f64_bits"][0]["bits_le"],
                    serde_json::json!(measured.to_le_bytes())
                );
                assert_eq!(record.numeric_f64_bits[1].bits_le, 2.0_f64.to_le_bytes());
            }
        }
    }

    #[test]
    fn precision_limits_refuse_zero_quanta_excess_residual_and_half_sample_ambiguity() {
        let origin = UtcTimestamp::from_unix_nanos(1_000_000_000).expect("fixture UTC");
        for delta in [-2_002, -2_001, 0, 2_001, 2_002] {
            let observed =
                UtcTimestamp::from_unix_nanos(origin.unix_nanos() + delta).expect("fixture UTC");
            assert_eq!(
                precision_limits(origin, observed, 1_000, 1_000, 10_000_000).is_some(),
                delta.abs() <= 2_001
            );
        }
        assert!(precision_limits(origin, origin, 0, 1_000, 10_000_000).is_none());
        assert!(precision_limits(origin, origin, 1_000, 0, 10_000_000).is_none());
        for delta in [-5_000_000, 5_000_000] {
            let observed =
                UtcTimestamp::from_unix_nanos(origin.unix_nanos() + delta).expect("fixture UTC");
            assert!(precision_limits(origin, observed, u64::MAX, u64::MAX, 10_000_000).is_none());
        }
        assert!(precision_limits(origin, origin, u64::MAX, u64::MAX, 0).is_none());
        // Finite encoded timestamps and coarse quanta must not overflow either
        // arithmetic comparison and turn an ambiguous boundary into admission.
        let early = UtcTimestamp::from_unix_nanos(0).expect("fixture UTC");
        let late = UtcTimestamp::from_unix_nanos(4_102_444_800_000_000_000).expect("fixture UTC");
        assert!(precision_limits(early, late, u64::MAX, u64::MAX, 10_000_000).is_none());
    }

    #[test]
    fn retained_source_times_follow_ring_wrap_and_reset_without_extrapolation() {
        let mut ring = EnergyRing::new(3, 3);
        for index in 0..5 {
            let time = UtcTimestamp::from_unix_nanos(
                1_000
                    + i64::try_from(index).expect("small index") * 20
                    + if index >= 3 { 2 } else { 0 },
            )
            .expect("fixture UTC");
            ring.push(index, time, 1.0, 1.0);
            assert_eq!(ring.time_at(index).expect("retained sample"), time);
        }
        assert_eq!(
            ring.time_at(2).expect("oldest"),
            UtcTimestamp::from_unix_nanos(1_040).expect("fixture UTC")
        );
        assert_eq!(
            ring.time_at(1),
            Err(StationError::UnretainedSourceTime { index: 1 })
        );
        assert_eq!(
            ring.time_at(5),
            Err(StationError::UnretainedSourceTime { index: 5 })
        );
        ring.clear();
        assert_eq!(
            ring.time_at(4),
            Err(StationError::UnretainedSourceTime { index: 4 })
        );
    }

    fn stream() -> StreamIdentity {
        StreamIdentity {
            canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
            network: "XF".to_owned(),
            station: "TEST".to_owned(),
            provider: "fixture".to_owned(),
            metadata_epoch: "epoch.1".to_owned(),
            component: None,
            contributing_sources: vec![
                "FDSN:XF_TEST_00_H_H_Z".to_owned(),
                "FDSN:XF_TEST_00_H_H_N".to_owned(),
                "FDSN:XF_TEST_00_H_H_E".to_owned(),
            ],
        }
    }

    #[test]
    fn candidate_identity_binds_the_complete_station_representation() {
        let crossing = UtcTimestamp::from_unix_nanos(1_000).expect("valid fixture time");
        let original = candidate_identity(&stream(), crossing, 5.0).expect("identity");
        assert_eq!(
            candidate_identity(&stream(), crossing, 5.0).expect("identity"),
            original,
            "identical evidence remains deterministic"
        );

        let mut different_epoch = stream();
        different_epoch.metadata_epoch = "epoch.2".to_owned();
        assert_ne!(
            candidate_identity(&different_epoch, crossing, 5.0).expect("identity"),
            original,
            "metadata epoch is part of the candidate identity"
        );

        let mut different_components = stream();
        different_components.contributing_sources[2] = "FDSN:XF_TEST_10_H_H_E".to_owned();
        assert_ne!(
            candidate_identity(&different_components, crossing, 5.0).expect("identity"),
            original,
            "the exact contributing-source set is part of the candidate identity"
        );
    }
}
