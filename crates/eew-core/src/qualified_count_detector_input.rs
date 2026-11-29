//! Qualified native-rate count-domain input for the first detector-development gate.
//!
//! This is deliberately separate from [`crate::DetectorInputFrame`]. That
//! product carries response-corrected, resampled, canonically oriented physical
//! values; this one carries one qualified vertical stream in unscaled digital
//! counts. Keeping separate types prevents a count-domain candidate from
//! acquiring physical-amplitude or orientation claims by accident.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use eew_capture::CaptureReceipt;
use eew_domain::{ContentHash, EndpointId, MonotonicTimestamp, ProviderId, UtcTimestamp};
use eew_ingest::{MiniSeedSamples, TimingPrecisionBasis};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    AssembledComponentWindow, CausalPassbandConfig, CausalPassbandDesign, CausalPassbandError,
    ChannelWaveformHealthSummary, Clock, ClockError, ComponentOrientationClass,
    ComponentRecordSummary, HealthAssessedComponentWindowSummary, MetadataContinuity,
    RateContinuity, ResponseContinuity, SampleContinuity, SessionContinuity,
    VerifiedCaptureHandoff,
    causal_filter::{StreamFilterState, duration_samples, valid_from_sample_index},
    detector_input_timing::timing_breakdown_from_boundaries,
};

/// Stable product identity frozen by ADR-0080 and EXP-0018.
pub const QUALIFIED_COUNT_DETECTOR_INPUT_IDENTITY: &str =
    "eew-core/exp0018-qualified-count-detector-input/1";
/// Count conditioning with explicit first-sample constant prehistory.
pub const QUALIFIED_COUNT_ANCHORED_INPUT_IDENTITY: &str =
    "eew-core/qualified-count-detector-input/2";
/// Explicit development scope extending the qualified header set by +97 us.
/// Numerical conditioning is unchanged; released v1/v2 scopes stay available.
pub const QUALIFIED_COUNT_DEVELOPMENT_INPUT_IDENTITY: &str =
    "eew-core/qualified-count-detector-input/3";
pub const QUALIFIED_COUNT_DEVELOPMENT_PROFILE_97: &str =
    "39495b9151adc561130a2db7c6fa867c038366b144ae1cfe3651e3ce8974d128";
pub const QUALIFIED_COUNT_ANCHOR_IDENTITY: &str = "first_sample_constant_prehistory/1";
/// Stable value domain. It is not a StationXML physical unit.
pub const QUALIFIED_COUNT_VALUE_DOMAIN: &str = "digital_counts";
/// Native sample rate required by the registered two-stream scope.
pub const QUALIFIED_COUNT_SAMPLE_RATE_HZ: f64 = 100.0;
pub const QUALIFIED_COUNT_HIGH_PASS_HZ: f64 = 0.5;
pub const QUALIFIED_COUNT_LOW_PASS_HZ: f64 = 20.0;
pub const QUALIFIED_COUNT_WARMUP_SAMPLES: usize = 150;
pub const QUALIFIED_COUNT_WARMUP_NANOS: u64 = 1_500_000_000;
pub const QUALIFIED_COUNT_LOOKAHEAD_SAMPLES: usize = 0;

pub const EXP0018_QUALIFIED_PROFILE_21DA: &str =
    "21da2bd1c5f0b65d535c707574d4c147d82b62bb1c205c499eac29d051736b0d";
pub const EXP0018_QUALIFIED_PROFILE_6B91: &str =
    "6b9114cf486cc9a9c0fd4e52ab9f7be976b081a001e8ac47e8ded40fa0545766";
pub const EXP0018_QUALIFIED_PROFILE_85BB: &str =
    "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f";
pub const EXP0018_QUALIFIED_PROFILE_8E93: &str =
    "8e934d763f98c005315ef14e3270262241721b65ab9d87e36672a7ed5d736b3b";
pub const EXP0018_QUALIFIED_PROFILE_9622: &str =
    "96224b7d74bfb6f2908d65452ad674a3045f4b3701c29b0c7865d69d6b4bea35";
pub const EXP0018_QUALIFIED_PROFILE_EBB1: &str =
    "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13";

pub const EXP0018_QUALIFIED_PROFILE_IDS: [&str; 6] = [
    EXP0018_QUALIFIED_PROFILE_21DA,
    EXP0018_QUALIFIED_PROFILE_6B91,
    EXP0018_QUALIFIED_PROFILE_85BB,
    EXP0018_QUALIFIED_PROFILE_8E93,
    EXP0018_QUALIFIED_PROFILE_9622,
    EXP0018_QUALIFIED_PROFILE_EBB1,
];

const QUALIFIED_TIMING_QUALITY: [u8; 3] = [80, 90, 100];
const QUALIFIED_FRAME_COUNTS: [u8; 6] = [1, 2, 3, 5, 6, 7];
const MIN_QUALIFIED_RECORD_SAMPLES: usize = 4;
const MAX_QUALIFIED_RECORD_SAMPLES: usize = 692;

/// Explicit regional count scope for exact, capture-verified transport handoffs.
pub const QUALIFIED_COUNT_HANDOFF_INPUT_IDENTITY: &str =
    "eew-core/qualified-count-detector-input/4";
pub const QUALIFIED_COUNT_PASC_CORRECTION_INPUT_IDENTITY: &str =
    "eew-core/qualified-count-detector-input/5";
pub const QUALIFIED_COUNT_PASC_CORRECTION_HANDOFF_INPUT_IDENTITY: &str =
    "eew-core/qualified-count-detector-input/6";
pub const QUALIFIED_COUNT_PASC_SOURCE: &str = "FDSN:CI_PASC_00_H_H_Z";

/// Versioned causal initialization; the registered zero-state path is retained.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QualifiedCountInitialization {
    ZeroState,
    FirstSampleAnchor,
}

impl QualifiedCountInitialization {
    #[must_use]
    pub const fn is_zero_state(&self) -> bool {
        matches!(self, Self::ZeroState)
    }

    #[must_use]
    pub const fn pipeline_identity(self) -> &'static str {
        match self {
            Self::ZeroState => QUALIFIED_COUNT_DETECTOR_INPUT_IDENTITY,
            Self::FirstSampleAnchor => QUALIFIED_COUNT_ANCHORED_INPUT_IDENTITY,
        }
    }
}

/// Caller-owned bounds and explicitly selected count conditioning.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct QualifiedCountDetectorInputConfig {
    passband: CausalPassbandConfig,
    #[serde(skip_serializing_if = "QualifiedCountInitialization::is_zero_state")]
    initialization: QualifiedCountInitialization,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    development_profile97: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    verified_regional_handoffs: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pasc_correction_continuity: bool,
}

impl QualifiedCountDetectorInputConfig {
    pub fn new(
        max_tracked_streams: usize,
        max_samples_per_frame: usize,
    ) -> Result<Self, QualifiedCountDetectorInputError> {
        Ok(Self {
            initialization: QualifiedCountInitialization::ZeroState,
            development_profile97: false,
            verified_regional_handoffs: false,
            pasc_correction_continuity: false,
            passband: CausalPassbandConfig::new(
                QUALIFIED_COUNT_HIGH_PASS_HZ,
                QUALIFIED_COUNT_LOW_PASS_HZ,
                QUALIFIED_COUNT_WARMUP_NANOS,
                max_tracked_streams,
                max_samples_per_frame,
            )?,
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
        }
        self
    }

    /// Selects only the independently checked +97 us development profile in
    /// addition to the frozen six. Rate, units and secondary limits still apply.
    #[must_use]
    pub const fn with_development_profile97(mut self) -> Self {
        self.development_profile97 = true;
        self
    }

    /// Selects the anchored regional profile and authorizes exact handoffs
    /// proven by the component assembler and this filter's last consumed input.
    #[must_use]
    pub const fn with_verified_regional_handoffs(mut self) -> Self {
        self.initialization = QualifiedCountInitialization::FirstSampleAnchor;
        self.development_profile97 = true;
        self.verified_regional_handoffs = true;
        self
    }

    /// Select the PASC development representation for adjacent +93/+94 µs records.
    #[must_use]
    pub const fn with_pasc_correction_continuity(mut self) -> Self {
        self.initialization = QualifiedCountInitialization::FirstSampleAnchor;
        self.development_profile97 = true;
        self.pasc_correction_continuity = true;
        self
    }

    #[must_use]
    pub const fn pipeline_identity(self) -> &'static str {
        if self.pasc_correction_continuity && self.verified_regional_handoffs {
            QUALIFIED_COUNT_PASC_CORRECTION_HANDOFF_INPUT_IDENTITY
        } else if self.pasc_correction_continuity {
            QUALIFIED_COUNT_PASC_CORRECTION_INPUT_IDENTITY
        } else if self.verified_regional_handoffs {
            QUALIFIED_COUNT_HANDOFF_INPUT_IDENTITY
        } else if self.development_profile97 {
            QUALIFIED_COUNT_DEVELOPMENT_INPUT_IDENTITY
        } else {
            self.initialization.pipeline_identity()
        }
    }

    #[must_use]
    pub const fn initialization(self) -> QualifiedCountInitialization {
        self.initialization
    }

    #[must_use]
    pub const fn passband(self) -> CausalPassbandConfig {
        self.passband
    }

    #[must_use]
    pub const fn max_tracked_streams(self) -> usize {
        self.passband.max_tracked_streams()
    }

    #[must_use]
    pub const fn max_samples_per_frame(self) -> usize {
        self.passband.max_samples_per_record()
    }
}

/// Why causal count-domain state was cleared before this frame.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum QualifiedCountResetReason {
    FilterStateMissing,
    Gap { duration_nanos: u64 },
    Overlap { duration_nanos: u64 },
    ConflictingDuplicateSource,
    MetadataEpochChanged,
    MetadataSnapshotChanged,
    ResponseIdentityChanged,
    SampleRateChanged,
    TransportSessionChanged,
    EncodingChanged,
    DecoderIdentityChanged,
    QualifiedProfileChanged,
    DeclaredUnitChanged,
    SensitivityChanged,
    ComponentProcessingBasisReset,
    IncompleteCoverage,
    InputUnavailable,
    ExplicitResetOrIntervalBoundary,
}

impl QualifiedCountResetReason {
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::FilterStateMissing => "filter_state_missing",
            Self::Gap { .. } => "gap",
            Self::Overlap { .. } => "overlap",
            Self::ConflictingDuplicateSource => "conflicting_duplicate_source",
            Self::MetadataEpochChanged => "metadata_epoch_changed",
            Self::MetadataSnapshotChanged => "metadata_snapshot_changed",
            Self::ResponseIdentityChanged => "response_identity_changed",
            Self::SampleRateChanged => "sample_rate_changed",
            Self::TransportSessionChanged => "transport_session_changed",
            Self::EncodingChanged => "encoding_changed",
            Self::DecoderIdentityChanged => "decoder_identity_changed",
            Self::QualifiedProfileChanged => "qualified_profile_changed",
            Self::DeclaredUnitChanged => "declared_unit_changed",
            Self::SensitivityChanged => "sensitivity_changed",
            Self::ComponentProcessingBasisReset => "component_processing_basis_reset",
            Self::IncompleteCoverage => "incomplete_coverage",
            Self::InputUnavailable => "input_unavailable",
            Self::ExplicitResetOrIntervalBoundary => "explicit_reset_or_interval_boundary",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum QualifiedCountContinuity {
    FirstObserved,
    Continuous,
    Reset {
        reasons: Vec<QualifiedCountResetReason>,
    },
}

/// A fail-closed data reason. Hard resource, clock, and summary contradictions
/// are returned as errors instead.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case", deny_unknown_fields)]
pub enum QualifiedCountUnavailableReason {
    ComponentProcessingBasisUnavailable,
    IncompleteVerticalCoverage { covered: u32, required: u32 },
    NonIntegerSourceSamples,
    UnqualifiedHeaderProfile { observed_sha256: String },
    UnqualifiedSecondaryDomain,
    UnsupportedSampleRate,
    UnsupportedDeclaredUnits,
    MissingOrInvalidSensitivity,
    MissingResponseIdentity,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum QualifiedCountAvailability {
    Available,
    Unavailable {
        reason: QualifiedCountUnavailableReason,
    },
}

/// Exact ownership of the source samples represented by one frame.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct QualifiedCountSourceOwnership {
    pub capture_record_id: String,
    pub raw_record_sha256: String,
    pub source_first_index: u32,
    pub window_first_index: u32,
    pub sample_count: u32,
}

/// Original ownership and the signed, precision-checked PASC timestamp boundary.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PascCorrectionContinuity {
    pub previous: QualifiedCountSourceOwnership,
    pub current: QualifiedCountSourceOwnership,
    pub previous_profile_id: String,
    pub current_profile_id: String,
    pub previous_end_utc: UtcTimestamp,
    pub current_start_utc: UtcTimestamp,
    pub previous_correction_nanos: i64,
    pub current_correction_nanos: i64,
    pub residual_nanos: i64,
    pub allowed_nanos: u64,
}

/// Exact first raw sample used as the constant-prehistory assumption.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct QualifiedCountFirstSampleAnchor {
    pub identity: &'static str,
    pub count: i32,
    pub raw_record_sha256: String,
    pub source_index: u32,
    pub sample_time_unix_nanos: i64,
}

/// Metadata and gain lineage retained without physical scaling of the counts.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct QualifiedCountInputBasis {
    pub value_domain: &'static str,
    /// Selected sample interpretation; raw/profile hashes alone do not identify it.
    pub miniseed_parser_identity: &'static str,
    pub canonical_source: String,
    pub network: String,
    pub station: String,
    pub location: String,
    pub channel: String,
    pub waveform_provider_id: String,
    pub waveform_endpoint_id: String,
    pub waveform_session_id: String,
    pub metadata_snapshot_sha256: String,
    pub metadata_epoch_sha256: String,
    pub response_sha256: String,
    pub declared_input_unit: String,
    pub declared_output_unit: String,
    pub sensitivity_value: f64,
    pub sensitivity_frequency_hz: f64,
    pub sensitivity_applied: bool,
    pub response_removed: bool,
    pub resampled: bool,
    pub orientation_applied: bool,
    pub causal: bool,
    pub lookahead_samples: usize,
    /// The first observed sample is an explicit constant-prehistory assumption,
    /// not a measured pre-event mean. Absent in the released zero-state format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_sample_anchor: Option<QualifiedCountFirstSampleAnchor>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct QualifiedCountValidity {
    pub required_warmup_samples: usize,
    pub samples_before_frame: usize,
    pub samples_after_frame: usize,
    pub valid_from_sample_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct QualifiedCountDetectorInputFrameSummary {
    pub schema_version: &'static str,
    pub pipeline_identity: &'static str,
    pub processing_started_at_utc: UtcTimestamp,
    pub processing_started_at_monotonic: MonotonicTimestamp,
    pub processing_completed_at_utc: UtcTimestamp,
    pub processing_completed_at_monotonic: MonotonicTimestamp,
    pub processing_duration_nanos: u64,
    pub first_observed_at_monotonic: MonotonicTimestamp,
    pub observation_wait_nanos: u64,
    pub output_start_utc: UtcTimestamp,
    pub output_end_exclusive_utc: UtcTimestamp,
    pub sample_rate_hz: f64,
    pub input_sample_count: usize,
    /// Observed normalized header profile, retained even when it is not in the
    /// six-profile allowlist and the frame is unavailable.
    pub observed_profile_id: String,
    /// Exact raw-record/source-sample ownership, retained on every frame.
    pub source_ownership: QualifiedCountSourceOwnership,
    pub output_sample_count: usize,
    pub input_count_bits_sha256: Option<String>,
    pub output_value_bits_sha256: Option<String>,
    pub continuity: QualifiedCountContinuity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_capture_handoff: Option<VerifiedCaptureHandoff>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pasc_correction_continuity: Option<PascCorrectionContinuity>,
    pub availability: QualifiedCountAvailability,
    pub validity: Option<QualifiedCountValidity>,
    pub basis: Option<QualifiedCountInputBasis>,
    pub health: ChannelWaveformHealthSummary,
    pub original_record_retained: bool,
    pub filtered_values_retained: bool,
    pub sample_values_displayed: bool,
    pub sensitivity_applied: bool,
    pub response_removed: bool,
    pub resampled: bool,
    pub orientation_applied: bool,
    pub causal: bool,
    pub lookahead_samples: usize,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QualifiedCountDetectorInputFrame {
    summary: QualifiedCountDetectorInputFrameSummary,
    design: Option<CausalPassbandDesign>,
    values: Option<Vec<f64>>,
}

impl QualifiedCountDetectorInputFrame {
    #[must_use]
    pub const fn summary(&self) -> &QualifiedCountDetectorInputFrameSummary {
        &self.summary
    }

    #[must_use]
    pub const fn design(&self) -> Option<CausalPassbandDesign> {
        self.design
    }

    #[must_use]
    pub fn values(&self) -> Option<&[f64]> {
        self.values.as_deref()
    }

    #[must_use]
    pub fn valid_values(&self) -> Option<&[f64]> {
        let values = self.values()?;
        let first = self.summary.validity?.valid_from_sample_index?;
        values.get(first..)
    }

    #[must_use]
    pub fn valid_start_utc(&self) -> Option<UtcTimestamp> {
        let first = self.summary.validity?.valid_from_sample_index?;
        sample_instant(self.summary.output_start_utc, first).ok()
    }

    /// Validates and decomposes the frame's preprocessing timeline without
    /// mixing UTC and process-monotonic arithmetic.
    pub fn timing_breakdown(
        &self,
    ) -> Result<crate::DetectorInputTimingBreakdown, crate::DetectorInputTimingError> {
        let summary = &self.summary;
        timing_breakdown_from_boundaries(
            summary.first_observed_at_monotonic,
            summary.processing_started_at_monotonic,
            summary.processing_completed_at_monotonic,
            summary.processing_started_at_utc,
            summary.processing_completed_at_utc,
            summary.processing_duration_nanos,
            summary.observation_wait_nanos,
        )
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct QualifiedCountDetectorInputStatistics {
    pub schema_version: &'static str,
    pub pipeline_identity: &'static str,
    pub emitted_frames: u64,
    pub available_frames: u64,
    pub unavailable_frames: u64,
    pub filtered_samples: u64,
    pub valid_samples: u64,
    pub state_resets: u64,
    pub explicit_resets: u64,
    pub overload_rejections: u64,
    pub tracked_streams: usize,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    emitted_frames: u64,
    available_frames: u64,
    unavailable_frames: u64,
    filtered_samples: u64,
    valid_samples: u64,
    state_resets: u64,
    explicit_resets: u64,
    overload_rejections: u64,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct StreamKey {
    provider: ProviderId,
    endpoint: EndpointId,
    canonical_source: String,
}

#[derive(Clone, Debug, PartialEq)]
struct StreamBasis {
    profile_id: String,
    miniseed_parser_identity: &'static str,
    metadata_snapshot_sha256: ContentHash,
    metadata_epoch_sha256: ContentHash,
    response_sha256: ContentHash,
    declared_input_unit: String,
    declared_output_unit: String,
    sensitivity_value: f64,
    sensitivity_frequency_hz: f64,
    sample_rate_hz: f64,
    session_id: String,
}

#[derive(Clone, Debug)]
struct StreamState {
    filter: StreamFilterState,
    basis: StreamBasis,
    next_expected_utc: UtcTimestamp,
    last_verified_capture: Option<Arc<CaptureReceipt>>,
    last_owner: Option<RecordOwner>,
    anchor: Option<QualifiedCountFirstSampleAnchor>,
}

#[derive(Clone, Debug)]
struct RecordOwner {
    slice: QualifiedCountSourceOwnership,
    original_sample_count: usize,
    applied_correction_nanos: i64,
}

#[derive(Clone, Debug)]
struct QualifiedSlice {
    key: StreamKey,
    basis: StreamBasis,
    public_basis: QualifiedCountInputBasis,
    input: Vec<f64>,
    first_count: i32,
    input_hash: String,
    observed_profile_id: String,
    source_ownership: QualifiedCountSourceOwnership,
    original_sample_count: usize,
    applied_correction_nanos: i64,
    verified_capture: Option<Arc<CaptureReceipt>>,
    output_start_utc: UtcTimestamp,
    output_end_exclusive_utc: UtcTimestamp,
}

#[derive(Clone, Debug)]
struct PreparedFrame {
    output_start_utc: UtcTimestamp,
    output_end_exclusive_utc: UtcTimestamp,
    input_sample_count: usize,
    observed_profile_id: String,
    source_ownership: QualifiedCountSourceOwnership,
    input_hash: Option<String>,
    output_hash: Option<String>,
    continuity: QualifiedCountContinuity,
    verified_capture_handoff: Option<VerifiedCaptureHandoff>,
    pasc_correction_continuity: Option<PascCorrectionContinuity>,
    availability: QualifiedCountAvailability,
    validity: Option<QualifiedCountValidity>,
    basis: Option<QualifiedCountInputBasis>,
    health: ChannelWaveformHealthSummary,
    design: Option<CausalPassbandDesign>,
    values: Option<Vec<f64>>,
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum QualifiedCountDetectorInputError {
    #[error("component, health, channel, and retained-record summaries disagree")]
    WindowSummaryMismatch,
    #[error("qualified count input requires exactly one vertical channel; observed {observed}")]
    VerticalChannelCount { observed: usize },
    #[error("tracked qualified-count stream capacity {capacity} is full")]
    TrackedStreamCapacityExceeded { capacity: usize },
    #[error("frame has {actual} samples; qualified-count maximum is {maximum}")]
    SampleCapacityExceeded { actual: usize, maximum: usize },
    #[error("qualified-count time arithmetic overflow")]
    TimeArithmeticOverflow,
    #[error("qualified-count processing clock moved backwards")]
    ProcessingClockMovedBackwards,
    #[error("qualified-count processing completed before the first observation")]
    ProcessingBeforeFirstObservation,
    #[error("qualified-count statistics counter overflow")]
    CounterOverflow,
    #[error(transparent)]
    Passband(#[from] CausalPassbandError),
    #[error(transparent)]
    Clock(#[from] ClockError),
}

/// Bounded per-stream state for qualified count-domain frames.
#[derive(Clone, Debug)]
pub struct QualifiedCountDetectorInputAnalyzer {
    config: QualifiedCountDetectorInputConfig,
    streams: BTreeMap<StreamKey, StreamState>,
    last_bases: BTreeMap<StreamKey, StreamBasis>,
    seen_streams: BTreeSet<StreamKey>,
    pending_explicit_resets: BTreeSet<StreamKey>,
    counters: Counters,
    last_processing_completion: Option<MonotonicTimestamp>,
}

impl QualifiedCountDetectorInputAnalyzer {
    #[must_use]
    pub fn new(config: QualifiedCountDetectorInputConfig) -> Self {
        Self {
            config,
            streams: BTreeMap::new(),
            last_bases: BTreeMap::new(),
            seen_streams: BTreeSet::new(),
            pending_explicit_resets: BTreeSet::new(),
            counters: Counters::default(),
            last_processing_completion: None,
        }
    }

    #[must_use]
    pub const fn config(&self) -> QualifiedCountDetectorInputConfig {
        self.config
    }

    /// Processes the one vertical channel in an assembled interval. A raw
    /// record boundary produces its own frame so profile/gain/reset lineage is
    /// never hidden inside a window.
    pub fn process_window(
        &mut self,
        window: &AssembledComponentWindow,
        health: &HealthAssessedComponentWindowSummary,
        clock: &dyn Clock,
    ) -> Result<Vec<QualifiedCountDetectorInputFrame>, QualifiedCountDetectorInputError> {
        let prior = self.clone();
        match self.process_window_inner(window, health, clock) {
            Ok(frames) => Ok(frames),
            Err(error) => {
                let overload = matches!(
                    error,
                    QualifiedCountDetectorInputError::TrackedStreamCapacityExceeded { .. }
                        | QualifiedCountDetectorInputError::SampleCapacityExceeded { .. }
                );
                *self = prior;
                if overload {
                    bump(&mut self.counters.overload_rejections)?;
                }
                Err(error)
            }
        }
    }

    /// Clears exact named streams and records the visible reset on their next
    /// frame. Unknown sources are harmless and do not invent state.
    pub fn reset_sources(
        &mut self,
        canonical_sources: &BTreeSet<String>,
    ) -> Result<usize, QualifiedCountDetectorInputError> {
        let keys = self
            .seen_streams
            .iter()
            .filter(|key| canonical_sources.contains(&key.canonical_source))
            .cloned()
            .collect::<Vec<_>>();
        for key in &keys {
            self.streams.remove(key);
            self.pending_explicit_resets.insert(key.clone());
        }
        if !keys.is_empty() {
            bump(&mut self.counters.explicit_resets)?;
        }
        Ok(keys.len())
    }

    pub fn reset(&mut self) -> Result<(), QualifiedCountDetectorInputError> {
        self.pending_explicit_resets
            .extend(self.seen_streams.iter().cloned());
        self.streams.clear();
        bump(&mut self.counters.explicit_resets)
    }

    #[must_use]
    pub fn statistics(&self) -> QualifiedCountDetectorInputStatistics {
        QualifiedCountDetectorInputStatistics {
            schema_version: "eew.qualified-count-detector-input.statistics/1",
            pipeline_identity: self.config.pipeline_identity(),
            emitted_frames: self.counters.emitted_frames,
            available_frames: self.counters.available_frames,
            unavailable_frames: self.counters.unavailable_frames,
            filtered_samples: self.counters.filtered_samples,
            valid_samples: self.counters.valid_samples,
            state_resets: self.counters.state_resets,
            explicit_resets: self.counters.explicit_resets,
            overload_rejections: self.counters.overload_rejections,
            tracked_streams: self.streams.len(),
        }
    }

    fn process_window_inner(
        &mut self,
        window: &AssembledComponentWindow,
        health: &HealthAssessedComponentWindowSummary,
        clock: &dyn Clock,
    ) -> Result<Vec<QualifiedCountDetectorInputFrame>, QualifiedCountDetectorInputError> {
        if window.summary() != &health.component_window
            || window.channels().len() != window.summary().components.len()
            || window.channels().len() != health.channels.len()
        {
            return Err(QualifiedCountDetectorInputError::WindowSummaryMismatch);
        }
        let vertical = window
            .summary()
            .components
            .iter()
            .enumerate()
            .filter(|(_, component)| {
                component.orientation_class == ComponentOrientationClass::Vertical
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if vertical.len() != 1 {
            return Err(QualifiedCountDetectorInputError::VerticalChannelCount {
                observed: vertical.len(),
            });
        }
        let index = vertical[0];
        let channel = window
            .channels()
            .get(index)
            .ok_or(QualifiedCountDetectorInputError::WindowSummaryMismatch)?;
        let component = window
            .summary()
            .components
            .get(index)
            .ok_or(QualifiedCountDetectorInputError::WindowSummaryMismatch)?;
        let channel_health = health
            .channels
            .get(index)
            .ok_or(QualifiedCountDetectorInputError::WindowSummaryMismatch)?;
        if component.normalization.canonical_source != channel.canonical_source()
            || channel_health.canonical_source != channel.canonical_source()
        {
            return Err(QualifiedCountDetectorInputError::WindowSummaryMismatch);
        }

        let started = clock.now()?;
        if self
            .last_processing_completion
            .is_some_and(|previous| started.monotonic < previous)
        {
            return Err(QualifiedCountDetectorInputError::ProcessingClockMovedBackwards);
        }

        let mut prepared = Vec::with_capacity(channel.slices().len());
        // Component assembly can materialize first-owner values across an
        // overlap. This path processes each original slice in full, so it
        // also needs unique ownership and compatible slice timing.
        let slice_samples = channel
            .slices()
            .iter()
            .map(|slice| u64::from(slice.count()))
            .sum::<u64>();
        let safe_slices = slice_samples == u64::from(channel.covered_samples())
            && safe_exact_slice_boundaries(component);
        let eligible_pasc = self.config.pasc_correction_continuity
            && channel.canonical_source() == QUALIFIED_COUNT_PASC_SOURCE
            && channel.continuous_processing_eligible()
            && safe_slices;
        for (slice_index, slice) in channel.slices().iter().enumerate() {
            let boundary_reasons = boundary_reasons(component, slice_index, slice.record());
            // This product emits one frame per retained raw slice, so an exact
            // metadata/response/rate/session/encoding boundary can be made
            // visible and reset here even though the broad component contract
            // correctly rejects treating the whole window as one interval.
            // Timing ambiguity, loss, overlap, or conflicting ownership still
            // cannot be repaired by splitting and remains closed.
            if !safe_slices {
                prepared.push(self.unavailable_slice(
                    slice,
                    channel_health,
                    boundary_reasons,
                    QualifiedCountUnavailableReason::ComponentProcessingBasisUnavailable,
                )?);
                continue;
            }
            let qualified = match qualify_slice(slice, self.config.development_profile97) {
                Ok(qualified) => qualified,
                Err(reason) => {
                    prepared.push(self.unavailable_slice(
                        slice,
                        channel_health,
                        append_reason(
                            boundary_reasons,
                            QualifiedCountResetReason::InputUnavailable,
                        ),
                        reason,
                    )?);
                    continue;
                }
            };
            prepared.push(self.process_qualified_slice(
                qualified,
                channel_health,
                boundary_reasons,
                handoff_proof_for_slice(component, slice_index, slice.record()),
                if eligible_pasc {
                    pasc_boundary_for_slice(
                        component,
                        channel_health,
                        channel.slices(),
                        slice_index,
                    )
                } else {
                    None
                },
                eligible_pasc,
            )?);
        }

        let completed = clock.now()?;
        let processing_duration_nanos = completed
            .monotonic
            .nanos()
            .checked_sub(started.monotonic.nanos())
            .ok_or(QualifiedCountDetectorInputError::ProcessingClockMovedBackwards)?;
        let observation_wait_nanos = completed
            .monotonic
            .nanos()
            .checked_sub(window.summary().first_observed_at.nanos())
            .ok_or(QualifiedCountDetectorInputError::ProcessingBeforeFirstObservation)?;
        self.last_processing_completion = Some(completed.monotonic);

        let mut frames = Vec::with_capacity(prepared.len());
        for prepared in prepared {
            let available = matches!(prepared.availability, QualifiedCountAvailability::Available);
            bump(&mut self.counters.emitted_frames)?;
            if available {
                bump(&mut self.counters.available_frames)?;
            } else {
                bump(&mut self.counters.unavailable_frames)?;
            }
            frames.push(QualifiedCountDetectorInputFrame {
                summary: QualifiedCountDetectorInputFrameSummary {
                    schema_version: if self.config.initialization.is_zero_state() {
                        "eew.qualified-count-detector-input-frame.summary/1"
                    } else {
                        "eew.qualified-count-detector-input-frame.summary/2"
                    },
                    pipeline_identity: self.config.pipeline_identity(),
                    processing_started_at_utc: started.utc.utc(),
                    processing_started_at_monotonic: started.monotonic,
                    processing_completed_at_utc: completed.utc.utc(),
                    processing_completed_at_monotonic: completed.monotonic,
                    processing_duration_nanos,
                    first_observed_at_monotonic: window.summary().first_observed_at,
                    observation_wait_nanos,
                    output_start_utc: prepared.output_start_utc,
                    output_end_exclusive_utc: prepared.output_end_exclusive_utc,
                    sample_rate_hz: QUALIFIED_COUNT_SAMPLE_RATE_HZ,
                    input_sample_count: prepared.input_sample_count,
                    observed_profile_id: prepared.observed_profile_id,
                    source_ownership: prepared.source_ownership,
                    output_sample_count: prepared.values.as_ref().map_or(0, Vec::len),
                    input_count_bits_sha256: prepared.input_hash,
                    output_value_bits_sha256: prepared.output_hash,
                    continuity: prepared.continuity,
                    verified_capture_handoff: prepared.verified_capture_handoff,
                    pasc_correction_continuity: prepared.pasc_correction_continuity,
                    availability: prepared.availability,
                    validity: prepared.validity,
                    basis: prepared.basis,
                    health: prepared.health,
                    original_record_retained: true,
                    filtered_values_retained: available,
                    sample_values_displayed: false,
                    sensitivity_applied: false,
                    response_removed: false,
                    resampled: false,
                    orientation_applied: false,
                    causal: true,
                    lookahead_samples: QUALIFIED_COUNT_LOOKAHEAD_SAMPLES,
                    experimental: true,
                    warning_capability: false,
                    qualification: if self.config.pasc_correction_continuity {
                        "qualified digital-count PASC development with proven adjacent Blockette 1001 correction changes; experimental processing only; no physical amplitude or warning qualification"
                    } else if self.config.verified_regional_handoffs {
                        "qualified digital-count regional development with exact verified capture handoffs; experimental processing only; no physical amplitude or warning qualification"
                    } else if self.config.development_profile97 {
                        "qualified digital-count development profile with +97 us header correction; experimental development only; no physical amplitude or warning qualification"
                    } else if self.config.initialization.is_zero_state() { concat!(
                        "qualified unscaled digital-count causal passband for EXP-0018 ",
                        "engineering and DSP Gate-A evaluation only; no physical amplitude, ",
                        "detector selection, event, ground-motion, or warning claim",
                    ) } else {
                        "qualified digital-count causal passband with first-sample constant prehistory; experimental detector development only; no physical amplitude or warning qualification"
                    },
                },
                design: prepared.design,
                values: prepared.values,
            });
        }
        Ok(frames)
    }

    fn process_qualified_slice(
        &mut self,
        mut slice: QualifiedSlice,
        health: &ChannelWaveformHealthSummary,
        mut reasons: Vec<QualifiedCountResetReason>,
        verified_handoff: Option<&VerifiedCaptureHandoff>,
        pasc_boundary: Option<&SampleContinuity>,
        retain_pasc_owner: bool,
    ) -> Result<PreparedFrame, QualifiedCountDetectorInputError> {
        if slice.input.len() > self.config.max_samples_per_frame() {
            return Err(QualifiedCountDetectorInputError::SampleCapacityExceeded {
                actual: slice.input.len(),
                maximum: self.config.max_samples_per_frame(),
            });
        }
        let seen = self.seen_streams.contains(&slice.key);
        if !seen && self.seen_streams.len() >= self.config.max_tracked_streams() {
            return Err(
                QualifiedCountDetectorInputError::TrackedStreamCapacityExceeded {
                    capacity: self.config.max_tracked_streams(),
                },
            );
        }
        if self.pending_explicit_resets.remove(&slice.key) {
            reasons.push(QualifiedCountResetReason::ExplicitResetOrIntervalBoundary);
        }
        if let Some(previous) = self.last_bases.get(&slice.key) {
            reasons.extend(basis_reset_reasons(previous, &slice.basis));
        }
        let mut matching_handoff = None;
        let mut pasc_correction_continuity = None;
        if let Some(previous) = self.streams.get(&slice.key) {
            if self.config.verified_regional_handoffs
                && previous.basis.session_id != slice.basis.session_id
                && previous.next_expected_utc == slice.output_start_utc
                && let (Some(proof), Some(prior)) =
                    (verified_handoff, previous.last_verified_capture.as_deref())
                && proof.matches_previous_capture(prior)
            {
                matching_handoff = Some(proof);
                reasons
                    .retain(|reason| *reason != QualifiedCountResetReason::TransportSessionChanged);
            }
            if reasons == [QualifiedCountResetReason::QualifiedProfileChanged] {
                pasc_correction_continuity = pasc_boundary
                    .and_then(|boundary| prove_pasc_boundary(previous, &slice, boundary));
                if pasc_correction_continuity.is_some() {
                    reasons.clear();
                }
            }
            if pasc_correction_continuity.is_none()
                && previous.next_expected_utc != slice.output_start_utc
            {
                let previous_nanos = previous.next_expected_utc.unix_nanos();
                let current_nanos = slice.output_start_utc.unix_nanos();
                if current_nanos > previous_nanos {
                    reasons.push(QualifiedCountResetReason::Gap {
                        duration_nanos: u64::try_from(current_nanos - previous_nanos).map_err(
                            |_| QualifiedCountDetectorInputError::TimeArithmeticOverflow,
                        )?,
                    });
                } else {
                    reasons.push(QualifiedCountResetReason::Overlap {
                        duration_nanos: u64::try_from(previous_nanos - current_nanos).map_err(
                            |_| QualifiedCountDetectorInputError::TimeArithmeticOverflow,
                        )?,
                    });
                }
            }
        } else if seen && reasons.is_empty() {
            reasons.push(QualifiedCountResetReason::FilterStateMissing);
        }
        normalize_reasons(&mut reasons);
        let verified_capture_handoff = matching_handoff.filter(|_| reasons.is_empty()).cloned();

        let continuity = if !reasons.is_empty() {
            QualifiedCountContinuity::Reset {
                reasons: reasons.clone(),
            }
        } else if seen {
            QualifiedCountContinuity::Continuous
        } else {
            QualifiedCountContinuity::FirstObserved
        };

        let design = CausalPassbandDesign::for_sample_rate(
            self.config.passband(),
            QUALIFIED_COUNT_SAMPLE_RATE_HZ,
        )
        .map_err(|_| QualifiedCountDetectorInputError::TimeArithmeticOverflow)?;
        let needs_new_state = !self.streams.contains_key(&slice.key) || !reasons.is_empty();
        if !self.streams.contains_key(&slice.key)
            && self.streams.len() >= self.config.max_tracked_streams()
        {
            return Err(
                QualifiedCountDetectorInputError::TrackedStreamCapacityExceeded {
                    capacity: self.config.max_tracked_streams(),
                },
            );
        }
        if needs_new_state {
            if seen || !reasons.is_empty() {
                bump(&mut self.counters.state_resets)?;
            }
            self.streams.insert(
                slice.key.clone(),
                StreamState {
                    filter: StreamFilterState::new(design),
                    basis: slice.basis.clone(),
                    next_expected_utc: slice.output_start_utc,
                    last_verified_capture: None,
                    last_owner: None,
                    anchor: if self.config.initialization.is_zero_state() {
                        None
                    } else {
                        Some(QualifiedCountFirstSampleAnchor {
                            identity: QUALIFIED_COUNT_ANCHOR_IDENTITY,
                            count: slice.first_count,
                            raw_record_sha256: slice.source_ownership.raw_record_sha256.clone(),
                            source_index: slice.source_ownership.source_first_index,
                            sample_time_unix_nanos: slice.output_start_utc.unix_nanos(),
                        })
                    },
                },
            );
        }
        self.seen_streams.insert(slice.key.clone());
        let state = self
            .streams
            .get_mut(&slice.key)
            .ok_or(QualifiedCountDetectorInputError::WindowSummaryMismatch)?;
        if verified_capture_handoff.is_some() {
            state.basis.session_id.clone_from(&slice.basis.session_id);
        }
        if pasc_correction_continuity.is_some() {
            state.basis.profile_id.clone_from(&slice.basis.profile_id);
        }
        if state.filter.design() != design || state.basis != slice.basis {
            return Err(QualifiedCountDetectorInputError::WindowSummaryMismatch);
        }
        let samples_before_frame = state.filter.processed_samples();
        if let Some(anchor) = &state.anchor {
            // Both operands are exact i32 values represented in f64; their
            // difference is exact even at the opposite integer limits.
            for value in &mut slice.input {
                *value -= f64::from(anchor.count);
            }
        }
        slice.public_basis.first_sample_anchor = state.anchor.clone();
        let values = state.filter.process(&slice.input)?;
        let samples_after_frame = state.filter.processed_samples();
        state.next_expected_utc = slice.output_end_exclusive_utc;
        if self.config.verified_regional_handoffs {
            state.last_verified_capture = slice.verified_capture;
        }
        state.last_owner = retain_pasc_owner.then(|| RecordOwner {
            slice: slice.source_ownership.clone(),
            original_sample_count: slice.original_sample_count,
            applied_correction_nanos: slice.applied_correction_nanos,
        });
        self.last_bases
            .insert(slice.key.clone(), slice.basis.clone());
        let required_warmup_samples = duration_samples(
            self.config.passband().warmup_duration_nanos(),
            QUALIFIED_COUNT_SAMPLE_RATE_HZ,
        )?;
        if required_warmup_samples != QUALIFIED_COUNT_WARMUP_SAMPLES {
            return Err(QualifiedCountDetectorInputError::WindowSummaryMismatch);
        }
        let valid_from_sample_index =
            valid_from_sample_index(required_warmup_samples, samples_before_frame, values.len());
        let validity = QualifiedCountValidity {
            required_warmup_samples,
            samples_before_frame,
            samples_after_frame,
            valid_from_sample_index,
        };
        let valid_count = valid_from_sample_index.map_or(0, |first| values.len() - first);
        bump_by(
            &mut self.counters.filtered_samples,
            u64::try_from(values.len())
                .map_err(|_| QualifiedCountDetectorInputError::CounterOverflow)?,
        )?;
        bump_by(
            &mut self.counters.valid_samples,
            u64::try_from(valid_count)
                .map_err(|_| QualifiedCountDetectorInputError::CounterOverflow)?,
        )?;
        let output_hash = count_output_hash(design, &values);
        Ok(PreparedFrame {
            output_start_utc: slice.output_start_utc,
            output_end_exclusive_utc: slice.output_end_exclusive_utc,
            input_sample_count: slice.input.len(),
            observed_profile_id: slice.observed_profile_id,
            source_ownership: slice.source_ownership,
            input_hash: Some(slice.input_hash),
            output_hash: Some(output_hash),
            continuity,
            verified_capture_handoff,
            pasc_correction_continuity,
            availability: QualifiedCountAvailability::Available,
            validity: Some(validity),
            basis: Some(slice.public_basis),
            health: health.clone(),
            design: Some(design),
            values: Some(values),
        })
    }

    fn unavailable_slice(
        &mut self,
        slice: &crate::ComponentSampleSlice,
        health: &ChannelWaveformHealthSummary,
        mut reasons: Vec<QualifiedCountResetReason>,
        reason: QualifiedCountUnavailableReason,
    ) -> Result<PreparedFrame, QualifiedCountDetectorInputError> {
        let record = slice.record();
        let key = stream_key(record);
        let seen = self.seen_streams.contains(&key);
        if !seen && self.seen_streams.len() >= self.config.max_tracked_streams() {
            return Err(
                QualifiedCountDetectorInputError::TrackedStreamCapacityExceeded {
                    capacity: self.config.max_tracked_streams(),
                },
            );
        }
        self.seen_streams.insert(key.clone());
        if self.pending_explicit_resets.remove(&key) {
            reasons.push(QualifiedCountResetReason::ExplicitResetOrIntervalBoundary);
        }
        reasons.push(QualifiedCountResetReason::InputUnavailable);
        normalize_reasons(&mut reasons);
        if self.streams.remove(&key).is_some() {
            bump(&mut self.counters.state_resets)?;
        }
        let output_start_utc = source_sample_instant(record, slice.source_first_index())?;
        let end_index = slice
            .source_first_index()
            .checked_add(slice.count())
            .ok_or(QualifiedCountDetectorInputError::TimeArithmeticOverflow)?;
        let output_end_exclusive_utc = source_sample_instant(record, end_index)?;
        let source_ownership = source_ownership(slice);
        Ok(PreparedFrame {
            output_start_utc,
            output_end_exclusive_utc,
            input_sample_count: slice.count() as usize,
            observed_profile_id: record
                .admitted_miniseed()
                .normalized_header_profile_sha256()
                .to_hex(),
            source_ownership,
            input_hash: None,
            output_hash: None,
            continuity: if seen {
                QualifiedCountContinuity::Reset { reasons }
            } else {
                QualifiedCountContinuity::FirstObserved
            },
            verified_capture_handoff: None,
            pasc_correction_continuity: None,
            availability: QualifiedCountAvailability::Unavailable { reason },
            validity: None,
            basis: None,
            health: health.clone(),
            design: None,
            values: None,
        })
    }
}

fn qualify_slice(
    slice: &crate::ComponentSampleSlice,
    development_profile97: bool,
) -> Result<QualifiedSlice, QualifiedCountUnavailableReason> {
    let record = slice.record();
    let admitted = record.admitted_miniseed();
    if admitted.effective_sample_rate_hz().to_bits() != QUALIFIED_COUNT_SAMPLE_RATE_HZ.to_bits()
        || record.metadata().epoch().sample_rate_hz().to_bits()
            != QUALIFIED_COUNT_SAMPLE_RATE_HZ.to_bits()
    {
        return Err(QualifiedCountUnavailableReason::UnsupportedSampleRate);
    }
    let profile_id = admitted.normalized_header_profile_sha256().to_hex();
    if !EXP0018_QUALIFIED_PROFILE_IDS.contains(&profile_id.as_str())
        && !(development_profile97 && profile_id == QUALIFIED_COUNT_DEVELOPMENT_PROFILE_97)
    {
        return Err(QualifiedCountUnavailableReason::UnqualifiedHeaderProfile {
            observed_sha256: profile_id,
        });
    }
    let timing = admitted.timing_quality();
    if !(MIN_QUALIFIED_RECORD_SAMPLES..=MAX_QUALIFIED_RECORD_SAMPLES)
        .contains(&admitted.samples().len())
        || !timing
            .timing_quality_percent
            .is_some_and(|value| QUALIFIED_TIMING_QUALITY.contains(&value))
        || !timing
            .blockette_1001_frame_count
            .is_some_and(|value| QUALIFIED_FRAME_COUNTS.contains(&value))
        || timing.activity_flags != 0
        || timing.io_clock_flags != 0x20
        || timing.data_quality_flags != 0
        || timing.v3_flags != 0
    {
        return Err(QualifiedCountUnavailableReason::UnqualifiedSecondaryDomain);
    }
    let source_values = match record.original_samples() {
        MiniSeedSamples::Integer(values) => values,
        MiniSeedSamples::Float32(_) | MiniSeedSamples::Float64(_) => {
            return Err(QualifiedCountUnavailableReason::NonIntegerSourceSamples);
        }
    };
    let source = source_values
        .get(slice.source_range())
        .ok_or(QualifiedCountUnavailableReason::UnqualifiedSecondaryDomain)?;
    let input = source
        .iter()
        .map(|value| f64::from(*value))
        .collect::<Vec<_>>();
    let first_count = *source
        .first()
        .ok_or(QualifiedCountUnavailableReason::UnqualifiedSecondaryDomain)?;
    let epoch = record.metadata().epoch();
    let declared_input_unit = epoch
        .input_units()
        .filter(|unit| matches!(*unit, "M/S" | "M/S**2"))
        .ok_or(QualifiedCountUnavailableReason::UnsupportedDeclaredUnits)?
        .to_owned();
    let declared_output_unit = epoch
        .output_units()
        .filter(|unit| *unit == "COUNTS")
        .ok_or(QualifiedCountUnavailableReason::UnsupportedDeclaredUnits)?
        .to_owned();
    let sensitivity_value = epoch
        .sensitivity_value()
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or(QualifiedCountUnavailableReason::MissingOrInvalidSensitivity)?;
    let sensitivity_frequency_hz = epoch
        .sensitivity_frequency_hz()
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or(QualifiedCountUnavailableReason::MissingOrInvalidSensitivity)?;
    let response_sha256 = epoch
        .response_sha256()
        .ok_or(QualifiedCountUnavailableReason::MissingResponseIdentity)?;
    let identity = record.raw_transport().identity();
    let ownership = source_ownership(slice);
    let output_start_utc = source_sample_instant(record, slice.source_first_index())
        .map_err(|_| QualifiedCountUnavailableReason::UnqualifiedSecondaryDomain)?;
    let end_index = slice
        .source_first_index()
        .checked_add(slice.count())
        .ok_or(QualifiedCountUnavailableReason::UnqualifiedSecondaryDomain)?;
    let output_end_exclusive_utc = source_sample_instant(record, end_index)
        .map_err(|_| QualifiedCountUnavailableReason::UnqualifiedSecondaryDomain)?;
    let basis = StreamBasis {
        profile_id: profile_id.clone(),
        miniseed_parser_identity: admitted.parser_identity(),
        metadata_snapshot_sha256: record.metadata().snapshot().raw_sha256(),
        metadata_epoch_sha256: epoch.epoch_sha256(),
        response_sha256,
        declared_input_unit: declared_input_unit.clone(),
        declared_output_unit: declared_output_unit.clone(),
        sensitivity_value,
        sensitivity_frequency_hz,
        sample_rate_hz: admitted.effective_sample_rate_hz(),
        session_id: identity.session().as_str().to_owned(),
    };
    let waveform_source = admitted.source();
    let public_basis = QualifiedCountInputBasis {
        value_domain: QUALIFIED_COUNT_VALUE_DOMAIN,
        miniseed_parser_identity: admitted.parser_identity(),
        canonical_source: waveform_source.source().canonical().to_owned(),
        network: waveform_source.network().to_owned(),
        station: waveform_source.station().to_owned(),
        location: waveform_source.location().to_owned(),
        channel: waveform_source.channel().to_owned(),
        waveform_provider_id: identity.provider().as_str().to_owned(),
        waveform_endpoint_id: identity.endpoint().as_str().to_owned(),
        waveform_session_id: identity.session().as_str().to_owned(),
        metadata_snapshot_sha256: record.metadata().snapshot().raw_sha256().to_hex(),
        metadata_epoch_sha256: epoch.epoch_sha256().to_hex(),
        response_sha256: response_sha256.to_hex(),
        declared_input_unit,
        declared_output_unit,
        sensitivity_value,
        sensitivity_frequency_hz,
        sensitivity_applied: false,
        response_removed: false,
        resampled: false,
        orientation_applied: false,
        causal: true,
        lookahead_samples: QUALIFIED_COUNT_LOOKAHEAD_SAMPLES,
        first_sample_anchor: None,
    };
    Ok(QualifiedSlice {
        key: stream_key(record),
        basis,
        public_basis,
        observed_profile_id: profile_id,
        source_ownership: ownership,
        original_sample_count: admitted.samples().len(),
        applied_correction_nanos: admitted.applied_time_correction_nanos(),
        verified_capture: record.verified_seedlink_capture().cloned(),
        input_hash: count_input_hash(source),
        input,
        first_count,
        output_start_utc,
        output_end_exclusive_utc,
    })
}

fn source_ownership(slice: &crate::ComponentSampleSlice) -> QualifiedCountSourceOwnership {
    QualifiedCountSourceOwnership {
        capture_record_id: slice.record().input_record_id().to_owned(),
        raw_record_sha256: slice.record().admitted_miniseed().raw_sha256().to_hex(),
        source_first_index: slice.source_first_index(),
        window_first_index: slice.window_first_index(),
        sample_count: slice.count(),
    }
}

fn stream_key(record: &crate::NormalizedWaveformRecord) -> StreamKey {
    let identity = record.raw_transport().identity();
    StreamKey {
        provider: identity.provider().clone(),
        endpoint: identity.endpoint().clone(),
        canonical_source: record
            .admitted_miniseed()
            .source()
            .source()
            .canonical()
            .to_owned(),
    }
}

fn pasc_boundary_for_slice<'a>(
    component: &'a ComponentRecordSummary,
    health: &'a ChannelWaveformHealthSummary,
    slices: &[crate::ComponentSampleSlice],
    index: usize,
) -> Option<&'a SampleContinuity> {
    if index == 0 {
        return health.retained_sample_continuity.as_ref();
    }
    let previous = slices.get(index - 1)?.record().input_record_id();
    let current = slices.get(index)?.record().input_record_id();
    component
        .processing
        .within_window_boundaries
        .iter()
        .find(|boundary| {
            boundary.previous_capture_record_id == previous
                && boundary.current_capture_record_id == current
                && !boundary.processing_reset_required
        })
        .map(|boundary| &boundary.sample_continuity)
}

fn prove_pasc_boundary(
    previous: &StreamState,
    current: &QualifiedSlice,
    boundary: &SampleContinuity,
) -> Option<PascCorrectionContinuity> {
    let owner = previous.last_owner.as_ref()?;
    let SampleContinuity::ContiguousWithinPrecision {
        residual_nanos,
        allowed_nanos,
        previous_basis: TimingPrecisionBasis::MiniSeed2Blockette1001,
        current_basis: TimingPrecisionBasis::MiniSeed2Blockette1001,
    } = *boundary
    else {
        return None;
    };
    let corrections = match (
        previous.basis.profile_id.as_str(),
        current.basis.profile_id.as_str(),
    ) {
        (EXP0018_QUALIFIED_PROFILE_EBB1, EXP0018_QUALIFIED_PROFILE_6B91) => (94_000, 93_000),
        (EXP0018_QUALIFIED_PROFILE_6B91, EXP0018_QUALIFIED_PROFILE_EBB1) => (93_000, 94_000),
        _ => return None,
    };
    let previous_end = previous.next_expected_utc.unix_nanos();
    let current_start = current.output_start_utc.unix_nanos();
    if corrections
        != (
            owner.applied_correction_nanos,
            current.applied_correction_nanos,
        )
        || current.source_ownership.source_first_index != 0
        || owner.slice.source_first_index as usize + owner.slice.sample_count as usize
            != owner.original_sample_count
        || owner.slice.capture_record_id == current.source_ownership.capture_record_id
        || residual_nanos.unsigned_abs() > allowed_nanos
        || previous_end.checked_sub(corrections.0)? != current_start.checked_sub(corrections.1)?
        || current_start.checked_sub(previous_end)? != residual_nanos
    {
        return None;
    }
    Some(PascCorrectionContinuity {
        previous: owner.slice.clone(),
        current: current.source_ownership.clone(),
        previous_profile_id: previous.basis.profile_id.clone(),
        current_profile_id: current.basis.profile_id.clone(),
        previous_end_utc: previous.next_expected_utc,
        current_start_utc: current.output_start_utc,
        previous_correction_nanos: corrections.0,
        current_correction_nanos: corrections.1,
        residual_nanos,
        allowed_nanos,
    })
}

fn handoff_proof_for_slice<'a>(
    component: &'a ComponentRecordSummary,
    slice_index: usize,
    record: &crate::NormalizedWaveformRecord,
) -> Option<&'a VerifiedCaptureHandoff> {
    let proof = record.verified_capture_handoff()?;
    if slice_index == 0 {
        return component
            .verified_capture_handoff
            .as_ref()
            .filter(|candidate| *candidate == proof);
    }
    component
        .processing
        .within_window_boundaries
        .iter()
        .find(|boundary| boundary.current_capture_record_id == record.input_record_id())
        .and_then(|boundary| boundary.verified_capture_handoff.as_ref())
        .filter(|candidate| *candidate == proof)
}

fn boundary_reasons(
    component: &ComponentRecordSummary,
    slice_index: usize,
    record: &crate::NormalizedWaveformRecord,
) -> Vec<QualifiedCountResetReason> {
    if slice_index == 0 {
        let mut reasons = Vec::new();
        match component.sample_continuity {
            SampleContinuity::Gap { duration_nanos, .. } => {
                reasons.push(QualifiedCountResetReason::Gap { duration_nanos });
            }
            SampleContinuity::Overlap { duration_nanos, .. } => {
                reasons.push(QualifiedCountResetReason::Overlap { duration_nanos });
            }
            SampleContinuity::ConflictingDuplicateSource => {
                reasons.push(QualifiedCountResetReason::ConflictingDuplicateSource);
            }
            SampleContinuity::FirstObserved
            | SampleContinuity::Contiguous
            | SampleContinuity::ContiguousWithinPrecision { .. } => {}
        }
        match component.metadata_continuity {
            MetadataContinuity::EpochChanged { .. } => {
                reasons.push(QualifiedCountResetReason::MetadataEpochChanged);
            }
            MetadataContinuity::SnapshotChanged { .. } => {
                reasons.push(QualifiedCountResetReason::MetadataSnapshotChanged);
            }
            MetadataContinuity::FirstObserved | MetadataContinuity::Unchanged => {}
        }
        if matches!(
            component.response_continuity,
            ResponseContinuity::Changed { .. }
        ) {
            reasons.push(QualifiedCountResetReason::ResponseIdentityChanged);
        }
        if matches!(component.rate_continuity, RateContinuity::Changed { .. }) {
            reasons.push(QualifiedCountResetReason::SampleRateChanged);
        }
        if matches!(
            component.session_continuity,
            SessionContinuity::Changed { .. }
        ) {
            reasons.push(QualifiedCountResetReason::TransportSessionChanged);
        }
        normalize_reasons(&mut reasons);
        return reasons;
    }
    let current_id = record.input_record_id();
    let Some(boundary) = component
        .processing
        .within_window_boundaries
        .iter()
        .find(|boundary| boundary.current_capture_record_id == current_id)
    else {
        return vec![QualifiedCountResetReason::ComponentProcessingBasisReset];
    };
    let mut reasons = Vec::new();
    match boundary.sample_continuity {
        SampleContinuity::Gap { duration_nanos, .. } => {
            reasons.push(QualifiedCountResetReason::Gap { duration_nanos });
        }
        SampleContinuity::Overlap { duration_nanos, .. } => {
            reasons.push(QualifiedCountResetReason::Overlap { duration_nanos });
        }
        SampleContinuity::ConflictingDuplicateSource => {
            reasons.push(QualifiedCountResetReason::ConflictingDuplicateSource);
        }
        SampleContinuity::FirstObserved
        | SampleContinuity::Contiguous
        | SampleContinuity::ContiguousWithinPrecision { .. } => {}
    }
    match boundary.metadata_continuity {
        MetadataContinuity::EpochChanged { .. } => {
            reasons.push(QualifiedCountResetReason::MetadataEpochChanged);
        }
        MetadataContinuity::SnapshotChanged { .. } => {
            reasons.push(QualifiedCountResetReason::MetadataSnapshotChanged);
        }
        MetadataContinuity::FirstObserved | MetadataContinuity::Unchanged => {}
    }
    if !matches!(boundary.response_continuity, ResponseContinuity::Unchanged) {
        reasons.push(QualifiedCountResetReason::ResponseIdentityChanged);
    }
    if !matches!(boundary.rate_continuity, RateContinuity::Unchanged) {
        reasons.push(QualifiedCountResetReason::SampleRateChanged);
    }
    if !matches!(boundary.session_continuity, SessionContinuity::Unchanged) {
        reasons.push(QualifiedCountResetReason::TransportSessionChanged);
    }
    if boundary.encoding_changed {
        reasons.push(QualifiedCountResetReason::EncodingChanged);
    }
    normalize_reasons(&mut reasons);
    reasons
}

fn safe_exact_slice_boundaries(component: &ComponentRecordSummary) -> bool {
    component.processing.slice_timing.iter().all(|slice| {
        matches!(
            slice.alignment,
            crate::ComponentTimingAlignment::Exact
                | crate::ComponentTimingAlignment::WithinRepresentationalPrecision
        )
    }) && component
        .processing
        .within_window_boundaries
        .iter()
        .all(|boundary| {
            matches!(
                boundary.sample_continuity,
                SampleContinuity::Contiguous | SampleContinuity::ContiguousWithinPrecision { .. }
            )
        })
}

fn basis_reset_reasons(
    previous: &StreamBasis,
    current: &StreamBasis,
) -> Vec<QualifiedCountResetReason> {
    let mut reasons = Vec::new();
    if previous.miniseed_parser_identity != current.miniseed_parser_identity {
        reasons.push(QualifiedCountResetReason::DecoderIdentityChanged);
    }
    if previous.profile_id != current.profile_id {
        reasons.push(QualifiedCountResetReason::QualifiedProfileChanged);
    }
    if previous.metadata_epoch_sha256 != current.metadata_epoch_sha256 {
        reasons.push(QualifiedCountResetReason::MetadataEpochChanged);
    }
    if previous.metadata_snapshot_sha256 != current.metadata_snapshot_sha256 {
        reasons.push(QualifiedCountResetReason::MetadataSnapshotChanged);
    }
    if previous.response_sha256 != current.response_sha256 {
        reasons.push(QualifiedCountResetReason::ResponseIdentityChanged);
    }
    if previous.declared_input_unit != current.declared_input_unit
        || previous.declared_output_unit != current.declared_output_unit
    {
        reasons.push(QualifiedCountResetReason::DeclaredUnitChanged);
    }
    if previous.sensitivity_value.to_bits() != current.sensitivity_value.to_bits()
        || previous.sensitivity_frequency_hz.to_bits() != current.sensitivity_frequency_hz.to_bits()
    {
        reasons.push(QualifiedCountResetReason::SensitivityChanged);
    }
    if previous.sample_rate_hz.to_bits() != current.sample_rate_hz.to_bits() {
        reasons.push(QualifiedCountResetReason::SampleRateChanged);
    }
    if previous.session_id != current.session_id {
        reasons.push(QualifiedCountResetReason::TransportSessionChanged);
    }
    normalize_reasons(&mut reasons);
    reasons
}

fn append_reason(
    mut reasons: Vec<QualifiedCountResetReason>,
    reason: QualifiedCountResetReason,
) -> Vec<QualifiedCountResetReason> {
    reasons.push(reason);
    normalize_reasons(&mut reasons);
    reasons
}

fn normalize_reasons(reasons: &mut Vec<QualifiedCountResetReason>) {
    reasons.sort_by_key(reset_reason_order);
    reasons.dedup();
}

fn reset_reason_order(reason: &QualifiedCountResetReason) -> u8 {
    match reason {
        QualifiedCountResetReason::FilterStateMissing => 0,
        QualifiedCountResetReason::Gap { .. } => 1,
        QualifiedCountResetReason::Overlap { .. } => 2,
        QualifiedCountResetReason::ConflictingDuplicateSource => 3,
        QualifiedCountResetReason::MetadataEpochChanged => 4,
        QualifiedCountResetReason::MetadataSnapshotChanged => 5,
        QualifiedCountResetReason::ResponseIdentityChanged => 6,
        QualifiedCountResetReason::SampleRateChanged => 7,
        QualifiedCountResetReason::TransportSessionChanged => 8,
        QualifiedCountResetReason::EncodingChanged => 9,
        QualifiedCountResetReason::QualifiedProfileChanged => 10,
        QualifiedCountResetReason::DeclaredUnitChanged => 11,
        QualifiedCountResetReason::SensitivityChanged => 12,
        QualifiedCountResetReason::ComponentProcessingBasisReset => 13,
        QualifiedCountResetReason::IncompleteCoverage => 14,
        QualifiedCountResetReason::InputUnavailable => 15,
        QualifiedCountResetReason::ExplicitResetOrIntervalBoundary => 16,
        QualifiedCountResetReason::DecoderIdentityChanged => 17,
    }
}

fn source_sample_instant(
    record: &crate::NormalizedWaveformRecord,
    source_index: u32,
) -> Result<UtcTimestamp, QualifiedCountDetectorInputError> {
    let sample_rate_hz = record.admitted_miniseed().effective_sample_rate_hz();
    if !sample_rate_hz.is_finite() || sample_rate_hz <= 0.0 {
        return Err(QualifiedCountDetectorInputError::TimeArithmeticOverflow);
    }
    let duration = Duration::try_from_secs_f64(f64::from(source_index) / sample_rate_hz)
        .map_err(|_| QualifiedCountDetectorInputError::TimeArithmeticOverflow)?;
    let offset = i64::try_from(duration.as_nanos())
        .map_err(|_| QualifiedCountDetectorInputError::TimeArithmeticOverflow)?;
    let nanos = record
        .admitted_miniseed()
        .start_time_utc()
        .unix_nanos()
        .checked_add(offset)
        .ok_or(QualifiedCountDetectorInputError::TimeArithmeticOverflow)?;
    UtcTimestamp::from_unix_nanos(nanos)
        .map_err(|_| QualifiedCountDetectorInputError::TimeArithmeticOverflow)
}

fn sample_instant(
    start: UtcTimestamp,
    sample_index: usize,
) -> Result<UtcTimestamp, QualifiedCountDetectorInputError> {
    let offset = i64::try_from(sample_index)
        .ok()
        .and_then(|value| value.checked_mul(10_000_000))
        .ok_or(QualifiedCountDetectorInputError::TimeArithmeticOverflow)?;
    let nanos = start
        .unix_nanos()
        .checked_add(offset)
        .ok_or(QualifiedCountDetectorInputError::TimeArithmeticOverflow)?;
    UtcTimestamp::from_unix_nanos(nanos)
        .map_err(|_| QualifiedCountDetectorInputError::TimeArithmeticOverflow)
}

fn count_input_hash(values: &[i32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-exp0018-qualified-count-input-bits-v1\0");
    for value in values {
        hasher.update(value.to_be_bytes());
    }
    ContentHash::from_bytes(hasher.finalize().into()).to_hex()
}

fn count_output_hash(design: CausalPassbandDesign, values: &[f64]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-exp0018-qualified-count-output-bits-v1\0");
    for coefficient in [design.high_pass, design.low_pass] {
        for value in coefficient.as_sos_row() {
            hasher.update(value.to_bits().to_be_bytes());
        }
    }
    for value in values {
        hasher.update(value.to_bits().to_be_bytes());
    }
    ContentHash::from_bytes(hasher.finalize().into()).to_hex()
}

fn bump(value: &mut u64) -> Result<(), QualifiedCountDetectorInputError> {
    bump_by(value, 1)
}

fn bump_by(value: &mut u64, amount: u64) -> Result<(), QualifiedCountDetectorInputError> {
    *value = value
        .checked_add(amount)
        .ok_or(QualifiedCountDetectorInputError::CounterOverflow)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{error::Error, sync::Arc};

    use eew_capture::CaptureReceipt;
    use eew_domain::{
        EvidenceClass, MonotonicTimestamp, RawRecordMetadata, RecordIdentity, RecordSequence,
        ServerReceiptTimestamp, SourceIdentity, TransportSessionId,
    };
    use eew_ingest::{
        MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance, admit_miniseed,
        admit_stationxml,
    };

    use super::*;
    use crate::{
        ComponentAssembler, ComponentAssemblyConfig, ComponentReleasePolicy, ManualClock,
        WaveformHealthAnalyzer, WaveformHealthConfig, normalization::normalize_admitted_waveform,
    };

    const PROFILE_6B91: &[u8] = include_bytes!(
        "../../../tests/fixtures/miniseed-differential/v2/records/exp0016-6b91-corr93-reserved70-samples692.mseed"
    );
    const PROFILE_8E93: &[u8] = include_bytes!(
        "../../../tests/fixtures/miniseed-differential/v2/records/exp0016-8e93-corr91-reserved70-frame3.mseed"
    );

    fn snapshot(
        sensitivity: f64,
        input_unit: &str,
        identity: &str,
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        snapshot_for_station(sensitivity, input_unit, identity, "DIF16")
    }

    fn snapshot_for_station(
        sensitivity: f64,
        input_unit: &str,
        identity: &str,
        station: &str,
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        snapshot_for_codes(sensitivity, input_unit, identity, "XF", station)
    }

    fn snapshot_for_codes(
        sensitivity: f64,
        input_unit: &str,
        identity: &str,
        network: &str,
        station: &str,
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>qualified-count-test</Source><Created>2026-08-14T00:00:00Z</Created>
  <Network code="{network}" startDate="2020-01-01T00:00:00Z">
    <Station code="{station}" startDate="2020-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
      <Site><Name>Qualified count fixture</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2020-01-01T00:00:00Z">
        <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
        <Depth>1</Depth><Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response><InstrumentSensitivity><Value>{sensitivity}</Value><Frequency>1</Frequency>
          <InputUnits><Name>{input_unit}</Name></InputUnits>
          <OutputUnits><Name>COUNTS</Name></OutputUnits>
        </InstrumentSensitivity></Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#
        );
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("metadata-endpoint")?,
            TransportSessionId::new(format!("metadata-{identity}"))?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            format!("https://metadata.invalid/{identity}.xml"),
        )?;
        Ok(admit_stationxml(
            document.as_bytes(),
            provenance,
            StationXmlLimits::default(),
        )?)
    }

    fn normalized_record(
        bytes: &[u8],
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        sequence: u64,
    ) -> Result<Arc<crate::NormalizedWaveformRecord>, Box<dyn Error>> {
        normalized_record_with_decoder(
            bytes,
            metadata,
            sequence,
            eew_ingest::MiniSeedAdmissionProfile::CurrentV2,
        )
    }

    fn normalized_record_with_decoder(
        bytes: &[u8],
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        sequence: u64,
        profile: eew_ingest::MiniSeedAdmissionProfile,
    ) -> Result<Arc<crate::NormalizedWaveformRecord>, Box<dyn Error>> {
        normalized_record_in_session(bytes, metadata, sequence, profile, "waveform-session")
    }

    fn normalized_record_in_session(
        bytes: &[u8],
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        sequence: u64,
        profile: eew_ingest::MiniSeedAdmissionProfile,
        session: &str,
    ) -> Result<Arc<crate::NormalizedWaveformRecord>, Box<dyn Error>> {
        let admitted =
            eew_ingest::admit_miniseed_with_profile(bytes, MiniSeedLimits::default(), profile)?;
        let source = admitted.source();
        let subscription = format!(
            "SEEDLINK:{}_{}:{}{}.D",
            source.network(),
            source.station(),
            source.location(),
            source.channel()
        );
        let raw_transport = RawRecordMetadata::new(
            RecordIdentity::new(
                ProviderId::new("waveform-provider")?,
                EndpointId::new("waveform-endpoint")?,
                TransportSessionId::new(session)?,
                SourceIdentity::new(&subscription, &subscription)?,
                RecordSequence::new(sequence)?,
            ),
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                1_786_669_400_000_000_000 + i64::try_from(sequence)?,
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

    fn shifted_bytes(
        original: &[u8],
        offset_samples: usize,
        sequence: u64,
    ) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut bytes = original.to_vec();
        let sequence_text = format!("{sequence:06}");
        bytes[..6].copy_from_slice(sequence_text.as_bytes());
        let units_100_microseconds = 30_000_usize
            .checked_add(
                offset_samples
                    .checked_mul(100)
                    .ok_or("fixture time overflow")?,
            )
            .ok_or("fixture time overflow")?;
        let second = units_100_microseconds / 10_000;
        let fraction = u16::try_from(units_100_microseconds % 10_000)?;
        bytes[26] = u8::try_from(second)?;
        bytes[28..30].copy_from_slice(&fraction.to_be_bytes());
        Ok(bytes)
    }

    fn shifted_record(offset_samples: usize, sequence: u64) -> Result<Vec<u8>, Box<dyn Error>> {
        shifted_bytes(PROFILE_6B91, offset_samples, sequence)
    }

    fn pasc_bytes(offset: usize, sequence: u64, correction: u8) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut bytes = shifted_record(offset, sequence)?;
        bytes[8..13].copy_from_slice(b"PASC ");
        bytes[18..20].copy_from_slice(b"CI");
        bytes[61] = correction;
        Ok(bytes)
    }

    fn assembled(
        records: &[Arc<crate::NormalizedWaveformRecord>],
    ) -> Result<Vec<AssembledComponentWindow>, Box<dyn Error>> {
        let mut assembler = ComponentAssembler::with_release_policy(
            ComponentAssemblyConfig::new(250_000_000, 64, 256, 64, 32, 128, 512)?,
            ComponentReleasePolicy::CoverageWatermark,
        );
        for (index, record) in records.iter().enumerate() {
            let result = assembler.ingest(
                record,
                MonotonicTimestamp::from_nanos(u64::try_from(index + 1)?),
            )?;
            assert!(result.emitted().is_empty());
        }
        Ok(assembler.finish()?)
    }

    fn frames(
        records: &[Arc<crate::NormalizedWaveformRecord>],
    ) -> Result<Vec<QualifiedCountDetectorInputFrame>, Box<dyn Error>> {
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut analyzer = QualifiedCountDetectorInputAnalyzer::new(
            QualifiedCountDetectorInputConfig::new(8, 1_024)?,
        );
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            MonotonicTimestamp::from_nanos(1_000_000),
        );
        let mut frames = Vec::new();
        for window in assembled(records)? {
            let assessed = health.assess_window(&window)?;
            frames.extend(analyzer.process_window(&window, &assessed, &clock)?);
        }
        Ok(frames)
    }

    fn available(
        frames: &[QualifiedCountDetectorInputFrame],
    ) -> Vec<&QualifiedCountDetectorInputFrame> {
        frames
            .iter()
            .filter(|frame| {
                matches!(
                    frame.summary().availability,
                    QualifiedCountAvailability::Available
                )
            })
            .collect()
    }

    // The existing test encoder supplies real qualified records, so these
    // relationships exercise admission, assembly, health and the count product.
    fn authored_records(
        station: &str,
        samples: &[i32],
        chunk_size: usize,
    ) -> Result<Vec<Arc<crate::NormalizedWaveformRecord>>, Box<dyn Error>> {
        authored_records_scoped(station, samples, chunk_size, false)
    }

    fn authored_records_scoped(
        station: &str,
        samples: &[i32],
        chunk_size: usize,
        development: bool,
    ) -> Result<Vec<Arc<crate::NormalizedWaveformRecord>>, Box<dyn Error>> {
        use miniseed_rs::{ByteOrder, EncodingFormat, MseedRecord, NanoTime, Samples, encode};
        let metadata = snapshot_for_station(2.0, "M/S", "anchor", station)?;
        let mut records = Vec::new();
        for (index, chunk) in samples.chunks(chunk_size).enumerate() {
            let first = index * chunk_size;
            let mut record = MseedRecord::new()
                .with_nslc("XF", station, "00", "HHZ")
                .with_start_time(NanoTime {
                    year: 2026,
                    day: 226,
                    hour: 1,
                    minute: 2,
                    second: u8::try_from(3 + first / 100)?,
                    nanosecond: u32::try_from(first % 100)? * 10_000_000,
                })
                .with_sample_rate(100.0)
                .with_encoding(EncodingFormat::Steim2)
                .with_samples(Samples::Int(chunk.to_vec()))
                .with_record_length(512)
                .with_clock_locked(true)
                .with_timing_quality(100);
            record.byte_order = ByteOrder::Big;
            let mut bytes = encode(&record)?;
            assert_eq!(bytes.len(), 512);
            assert_eq!(&bytes[56..58], &1001_u16.to_be_bytes());
            bytes[61] = if development { 97 } else { 93 };
            bytes[62] = 70;
            bytes[63] = u8::try_from(
                bytes[64..]
                    .chunks_exact(64)
                    .filter(|frame| frame[..4] != [0; 4])
                    .count(),
            )?;
            let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())?;
            assert_eq!(
                admitted.normalized_header_profile_sha256().to_hex(),
                if development {
                    QUALIFIED_COUNT_DEVELOPMENT_PROFILE_97
                } else {
                    EXP0018_QUALIFIED_PROFILE_6B91
                }
            );
            assert!(
                QUALIFIED_FRAME_COUNTS.contains(&bytes[63]),
                "authored chunk {chunk_size}, record {index}, frames {}",
                bytes[63]
            );
            let sequence = u64::try_from(index + 1)? + if station == "DIF16" { 0 } else { 10_000 };
            records.push(normalized_record(&bytes, &metadata, sequence)?);
        }
        Ok(records)
    }

    fn anchored_config() -> Result<QualifiedCountDetectorInputConfig, Box<dyn Error>> {
        Ok(QualifiedCountDetectorInputConfig::new(8, 1_024)?
            .with_initialization(QualifiedCountInitialization::FirstSampleAnchor))
    }

    fn anchor_clock() -> Result<ManualClock, Box<dyn Error>> {
        Ok(ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            MonotonicTimestamp::from_nanos(1_000_000),
        ))
    }

    fn anchored_windows(
        windows: Vec<AssembledComponentWindow>,
    ) -> Result<Vec<QualifiedCountDetectorInputFrame>, Box<dyn Error>> {
        anchored_windows_scoped(windows, anchored_config()?)
    }

    fn anchored_windows_scoped(
        windows: Vec<AssembledComponentWindow>,
        config: QualifiedCountDetectorInputConfig,
    ) -> Result<Vec<QualifiedCountDetectorInputFrame>, Box<dyn Error>> {
        let mut health = if config.pasc_correction_continuity {
            WaveformHealthAnalyzer::with_retained_sample_continuity(WaveformHealthConfig::default())
        } else {
            WaveformHealthAnalyzer::new(WaveformHealthConfig::default())
        };
        let mut analyzer = QualifiedCountDetectorInputAnalyzer::new(config);
        let clock = anchor_clock()?;
        let mut result = Vec::new();
        for window in windows {
            let assessed = health.assess_window(&window)?;
            result.extend(analyzer.process_window(&window, &assessed, &clock)?);
        }
        Ok(result)
    }

    #[test]
    fn overlapping_window_refuses_both_count_owners_and_restarts_cleanly()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot_for_codes(2.0, "M/S", "pasc-overlap", "CI", "PASC")?;
        let first = normalized_record(&pasc_bytes(0, 1, 93)?, &metadata, 1)?;
        let second = normalized_record(&pasc_bytes(682, 2, 93)?, &metadata, 2)?;
        let wait = ComponentAssembler::MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS;
        let time = MonotonicTimestamp::from_nanos;
        let mut assembler =
            ComponentAssembler::with_precision_aligned_single_channel_coverage_wait(
                ComponentAssemblyConfig::default(),
                QUALIFIED_COUNT_PASC_SOURCE.to_owned(),
                wait,
            )?;
        let prefix = assembler.ingest(&first, time(0))?.into_emitted();
        assert!(!prefix.is_empty());
        assert!(
            assembler
                .ingest(&second, time(1_000_000_000))?
                .emitted()
                .is_empty()
        );
        assert!(assembler.advance_to(time(wait - 1))?.is_empty());
        let released = assembler.advance_to(time(wait))?;
        let [overlap, next, ..] = released.as_slice() else {
            return Err("expected the expired overlap and the next complete window".into());
        };
        let channel = &overlap.channels()[0];
        assert!(channel.continuous_processing_eligible());
        assert_eq!(channel.covered_samples(), 100);
        assert_eq!(
            overlap.summary().emission_reason,
            crate::ComponentEmissionReason::Deadline
        );
        assert!(matches!(
            channel.processing().within_window_boundaries[0].sample_continuity,
            SampleContinuity::Overlap {
                duration_nanos: 100_000_000,
                ..
            }
        ));

        let config = anchored_config()?.with_development_profile97();
        for config in [config, config.with_pasc_correction_continuity()] {
            let mut health = WaveformHealthAnalyzer::with_retained_sample_spike_ownership(
                WaveformHealthConfig::default(),
            );
            let clock = anchor_clock()?;
            let mut analyzer = QualifiedCountDetectorInputAnalyzer::new(config);
            let mut frames = Vec::new();
            for window in &prefix {
                frames.extend(analyzer.process_window(
                    window,
                    &health.assess_window(window)?,
                    &clock,
                )?);
            }
            clock.advance(eew_domain::DurationNanos::from_nanos(wait))?;
            for window in [overlap, next] {
                frames.extend(analyzer.process_window(
                    window,
                    &health.assess_window(window)?,
                    &clock,
                )?);
            }
            let [.., earlier, left, right, clean] = frames.as_slice() else {
                return Err(
                    "expected a warmed frame, two overlapping owners and a clean frame".into(),
                );
            };
            assert!(
                earlier
                    .valid_values()
                    .is_some_and(|values| !values.is_empty())
            );
            for (frame, slice) in [(left, &channel.slices()[0]), (right, &channel.slices()[1])] {
                assert_eq!(frame.summary().source_ownership, source_ownership(slice));
                assert!(matches!(
                    frame.summary().availability,
                    QualifiedCountAvailability::Unavailable {
                        reason:
                            QualifiedCountUnavailableReason::ComponentProcessingBasisUnavailable
                    }
                ));
                assert!(frame.values().is_none());
                assert!(frame.summary().validity.is_none());
            }
            assert!(matches!(
                &right.summary().continuity,
                QualifiedCountContinuity::Reset { reasons }
                    if reasons.contains(&QualifiedCountResetReason::Overlap { duration_nanos: 100_000_000 })
            ));
            assert_eq!(
                clean
                    .summary()
                    .validity
                    .ok_or("clean window")?
                    .samples_before_frame,
                0
            );
            assert!(clean.valid_values().is_none());
        }
        Ok(())
    }

    #[test]
    fn pasc_correction_proves_both_transition_directions_and_keeps_raw_utc()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot_for_codes(2.0, "M/S", "pasc-correction", "CI", "PASC")?;
        let exact = anchored_config()?.with_development_profile97();
        for (offset, before, after, residual) in [(0, 94, 93, -1_000), (8, 93, 94, 1_000)] {
            let first = normalized_record(&pasc_bytes(offset, 1, before)?, &metadata, 1)?;
            let second = normalized_record(&pasc_bytes(offset + 692, 2, after)?, &metadata, 2)?;
            let windows = assembled(&[first.clone(), second.clone()])?;
            let observed =
                anchored_windows_scoped(windows.clone(), exact.with_pasc_correction_continuity())?;
            let frozen = anchored_windows_scoped(windows, exact)?;
            let transition = observed
                .iter()
                .map(QualifiedCountDetectorInputFrame::summary)
                .find(|frame| {
                    frame.source_ownership.capture_record_id == second.input_record_id()
                        && frame.source_ownership.source_first_index == 0
                })
                .ok_or("first slice of second original")?;
            let proof = transition
                .pasc_correction_continuity
                .as_ref()
                .ok_or("precision boundary")?;
            assert_eq!(proof.previous.capture_record_id, first.input_record_id());
            assert_eq!(proof.current, transition.source_ownership);
            assert_eq!(
                proof.previous.source_first_index + proof.previous.sample_count,
                692
            );
            assert_eq!(proof.residual_nanos, residual);
            assert_eq!(proof.allowed_nanos, 2_001);
            assert_eq!(
                proof.previous_end_utc,
                first.admitted_miniseed().expected_next_sample_time_utc()
            );
            assert_eq!(
                proof.current_start_utc,
                second.admitted_miniseed().start_time_utc()
            );
            assert_eq!(transition.output_start_utc, proof.current_start_utc);
            assert_eq!(transition.continuity, QualifiedCountContinuity::Continuous);
            assert_eq!(
                transition.validity.ok_or("validity")?.samples_before_frame,
                692
            );
            let legacy = frozen
                .iter()
                .map(QualifiedCountDetectorInputFrame::summary)
                .find(|frame| frame.source_ownership == transition.source_ownership)
                .ok_or("matching original in exact path")?;
            assert_eq!(legacy.output_start_utc, transition.output_start_utc);
            assert_eq!(
                legacy.input_count_bits_sha256,
                transition.input_count_bits_sha256
            );
            assert!(legacy.pasc_correction_continuity.is_none());
            assert!(matches!(
                legacy.continuity,
                QualifiedCountContinuity::Reset { .. }
            ));
        }
        Ok(())
    }

    #[test]
    fn pasc_correction_keeps_gap_profile_metadata_and_session_refusals()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot_for_codes(2.0, "M/S", "pasc-correction", "CI", "PASC")?;
        let changed_metadata = snapshot_for_codes(4.0, "M/S", "pasc-new-epoch", "CI", "PASC")?;
        let config = anchored_config()?.with_pasc_correction_continuity();
        let first = normalized_record(&pasc_bytes(8, 1, 94)?, &metadata, 1)?;
        for (offset, correction, epoch, session, expected) in [
            (701, 93, &metadata, "waveform-session", "gap"),
            (700, 92, &metadata, "waveform-session", "unknown profile"),
            (700, 93, &changed_metadata, "waveform-session", "metadata"),
            (700, 93, &metadata, "new-waveform-session", "session"),
        ] {
            let second = normalized_record_in_session(
                &pasc_bytes(offset, 2, correction)?,
                epoch,
                2,
                eew_ingest::MiniSeedAdmissionProfile::CurrentV2,
                session,
            )?;
            let observed =
                anchored_windows_scoped(assembled(&[first.clone(), second.clone()])?, config)?;
            let transition = observed
                .iter()
                .map(QualifiedCountDetectorInputFrame::summary)
                .find(|frame| {
                    frame.source_ownership.capture_record_id == second.input_record_id()
                        && frame.source_ownership.source_first_index == 0
                })
                .ok_or("first slice at refused boundary")?;
            assert!(
                transition.pasc_correction_continuity.is_none(),
                "{expected}"
            );
            let QualifiedCountContinuity::Reset { reasons } = &transition.continuity else {
                return Err(format!("{expected} failed to reset").into());
            };
            assert!(
                match expected {
                    "gap" => reasons.iter().any(|reason| matches!(
                        reason,
                        QualifiedCountResetReason::Gap {
                            duration_nanos: 9_999_000
                        }
                    )),
                    "unknown profile" => matches!(
                        transition.availability,
                        QualifiedCountAvailability::Unavailable {
                            reason: QualifiedCountUnavailableReason::UnqualifiedHeaderProfile { .. },
                        }
                    ),
                    "metadata" => reasons.contains(&QualifiedCountResetReason::SensitivityChanged),
                    "session" =>
                        reasons.contains(&QualifiedCountResetReason::TransportSessionChanged),
                    _ => false,
                },
                "{expected}: {transition:?}"
            );
        }
        Ok(())
    }

    fn anchored_trace(
        frames: &[QualifiedCountDetectorInputFrame],
    ) -> BTreeMap<String, Vec<(i64, u64, bool)>> {
        anchored_trace_scoped(frames, QUALIFIED_COUNT_ANCHORED_INPUT_IDENTITY)
    }

    fn anchored_trace_scoped(
        frames: &[QualifiedCountDetectorInputFrame],
        pipeline_identity: &str,
    ) -> BTreeMap<String, Vec<(i64, u64, bool)>> {
        let mut traces = BTreeMap::<String, Vec<(i64, u64, bool)>>::new();
        for frame in frames {
            let summary = frame.summary();
            assert_eq!(summary.pipeline_identity, pipeline_identity);
            assert_eq!(
                summary.schema_version,
                "eew.qualified-count-detector-input-frame.summary/2"
            );
            let basis = summary.basis.as_ref().expect("available basis");
            let anchor = basis
                .first_sample_anchor
                .as_ref()
                .expect("anchor provenance");
            assert!(anchor.sample_time_unix_nanos <= summary.output_start_utc.unix_nanos());
            let validity = summary.validity.expect("available validity");
            let trace = traces.entry(basis.canonical_source.clone()).or_default();
            for (index, value) in frame.values().expect("available values").iter().enumerate() {
                trace.push((
                    summary.output_start_utc.unix_nanos()
                        + i64::try_from(index).expect("small index") * 10_000_000,
                    value.to_bits(),
                    validity
                        .valid_from_sample_index
                        .is_some_and(|first| index >= first),
                ));
            }
        }
        traces
    }

    fn onset_samples() -> Vec<i32> {
        (0..1680)
            .map(|index| {
                if (500..900).contains(&index) {
                    (index - 500) % 30 - 15
                } else {
                    0
                }
            })
            .collect()
    }

    #[test]
    fn anchored_constant_offsets_are_zero_with_original_ownership() -> Result<(), Box<dyn Error>> {
        for offset in [0, -5_000, i32::MIN, i32::MAX] {
            let records = authored_records("DIF16", &vec![offset; 1680], 560)?;
            let frames = anchored_windows(assembled(&records)?)?;
            let trace = anchored_trace(&frames);
            assert_eq!(trace.values().map(Vec::len).sum::<usize>(), 1680);
            assert!(
                trace
                    .values()
                    .flatten()
                    .all(|(_, bits, _)| f64::from_bits(*bits) == 0.0)
            );
            assert_eq!(
                trace
                    .values()
                    .flatten()
                    .filter(|(_, _, valid)| *valid)
                    .count(),
                1530
            );
            for frame in &frames {
                let summary = frame.summary();
                let anchor = summary
                    .basis
                    .as_ref()
                    .ok_or("basis")?
                    .first_sample_anchor
                    .as_ref()
                    .ok_or("anchor")?;
                assert_eq!(anchor.count, offset);
                assert_eq!(
                    anchor.raw_record_sha256,
                    records[0].admitted_miniseed().raw_sha256().to_hex()
                );
                assert!(
                    summary.original_record_retained && summary.input_count_bits_sha256.is_some()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn anchored_onsets_keep_offset_packetization_and_prefix_invariants()
    -> Result<(), Box<dyn Error>> {
        let samples = onset_samples();
        let baseline = anchored_trace(&anchored_windows(assembled(&authored_records(
            "DIF16", &samples, 560,
        )?)?)?);
        assert!(
            baseline
                .values()
                .flatten()
                .any(|(_, value, valid)| *valid && f64::from_bits(*value).abs() > 1.0)
        );
        for offset in [0, -5_000, i32::MIN + 32, i32::MAX - 32] {
            let shifted = samples
                .iter()
                .map(|value| value.checked_add(offset).ok_or("offset overflow"))
                .collect::<Result<Vec<_>, _>>()?;
            for chunk in [70, 140, 560] {
                let frames =
                    anchored_windows(assembled(&authored_records("DIF16", &shifted, chunk)?)?)?;
                assert_eq!(anchored_trace(&frames), baseline);
            }
        }
        let prefix = anchored_trace(&anchored_windows(assembled(&authored_records(
            "DIF16",
            &samples[..1120],
            560,
        )?)?)?);
        for (source, values) in prefix {
            assert_eq!(values, baseline[&source][..values.len()]);
        }
        Ok(())
    }

    #[test]
    fn anchored_station_interleaving_and_replay_do_not_share_state() -> Result<(), Box<dyn Error>> {
        let samples = onset_samples();
        let first = authored_records("DIF16", &samples, 140)?;
        let second_samples = samples
            .iter()
            .map(|value| 100_000 - value * 2)
            .collect::<Vec<_>>();
        let second = authored_records("DIF17", &second_samples, 140)?;
        let mut expected = anchored_trace(&anchored_windows(assembled(&first)?)?);
        expected.extend(anchored_trace(&anchored_windows(assembled(&second)?)?));
        assert_eq!(expected.len(), 2);
        let interleaved = first
            .iter()
            .zip(&second)
            .flat_map(|(a, b)| [a.clone(), b.clone()])
            .collect::<Vec<_>>();
        for station_first in [false, true] {
            let mut windows = assembled(&interleaved)?;
            if station_first {
                windows.sort_by_key(|window| {
                    (
                        window.channels()[0].canonical_source().to_owned(),
                        window.summary().record_start_utc.unix_nanos(),
                    )
                });
            }
            let actual = anchored_trace(&anchored_windows(windows)?);
            assert_eq!(actual, expected);
        }
        assert_eq!(
            anchored_trace(&anchored_windows(assembled(&first)?)?),
            anchored_trace(&anchored_windows(assembled(&first)?)?)
        );
        Ok(())
    }

    #[test]
    fn development_profile97_packetization_prefix_and_station_order_invariants()
    -> Result<(), Box<dyn Error>> {
        let samples = onset_samples();
        let config = anchored_config()?.with_development_profile97();
        let collect =
            |records: &[Arc<crate::NormalizedWaveformRecord>]| -> Result<_, Box<dyn Error>> {
                Ok(anchored_trace_scoped(
                    &anchored_windows_scoped(assembled(records)?, config)?,
                    config.pipeline_identity(),
                ))
            };
        let baseline = collect(&authored_records_scoped("DIF16", &samples, 560, true)?)?;
        assert!(
            baseline
                .values()
                .flatten()
                .any(|(_, bits, valid)| *valid && f64::from_bits(*bits).abs() > 1.0)
        );
        for chunk in [70, 140, 560] {
            for offset in [0, -5_000, i32::MIN + 32, i32::MAX - 32] {
                let shifted = samples
                    .iter()
                    .map(|value| value.checked_add(offset).ok_or("offset overflow"))
                    .collect::<Result<Vec<_>, _>>()?;
                assert_eq!(
                    collect(&authored_records_scoped("DIF16", &shifted, chunk, true)?)?,
                    baseline
                );
            }
        }
        let prefix = collect(&authored_records_scoped(
            "DIF16",
            &samples[..1120],
            560,
            true,
        )?)?;
        for (source, values) in prefix {
            assert_eq!(values, baseline[&source][..values.len()]);
        }
        let first = authored_records_scoped("DIF16", &samples, 140, true)?;
        let second_samples = samples
            .iter()
            .map(|value| 100_000 - value * 2)
            .collect::<Vec<_>>();
        let second = authored_records_scoped("DIF17", &second_samples, 140, true)?;
        let mut expected = collect(&first)?;
        expected.extend(collect(&second)?);
        let interleaved = first
            .iter()
            .zip(&second)
            .flat_map(|(a, b)| [a.clone(), b.clone()])
            .collect::<Vec<_>>();
        assert_eq!(collect(&interleaved)?, expected);
        let mut windows = assembled(&interleaved)?;
        windows.sort_by_key(|window| {
            (
                window.channels()[0].canonical_source().to_owned(),
                window.summary().record_start_utc.unix_nanos(),
            )
        });
        assert_eq!(
            anchored_trace_scoped(
                &anchored_windows_scoped(windows, config)?,
                config.pipeline_identity()
            ),
            expected
        );
        Ok(())
    }

    #[test]
    fn anchored_gap_profile_and_metadata_boundaries_replace_the_anchor()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot(2.0, "M/S", "anchor-reset")?;
        let changed = snapshot(4.0, "M/S**2", "anchor-reset-changed")?;
        let first = normalized_record(&shifted_record(0, 1)?, &metadata, 1)?;
        let cases = [
            (
                normalized_record(&shifted_record(700, 2)?, &metadata, 2)?,
                "gap",
            ),
            (
                normalized_record(&shifted_bytes(PROFILE_8E93, 692, 2)?, &metadata, 2)?,
                "qualified_profile_changed",
            ),
            (
                normalized_record(&shifted_record(692, 2)?, &changed, 2)?,
                "sensitivity_changed",
            ),
        ];
        for (second, expected_reason) in cases {
            let frames = anchored_windows(assembled(&[first.clone(), second])?)?;
            let reset = frames
                .iter()
                .find(|frame| match &frame.summary().continuity {
                    QualifiedCountContinuity::Reset { reasons } => {
                        frame.values().is_some()
                            && reasons
                                .iter()
                                .any(|reason| reason.as_str() == expected_reason)
                    }
                    _ => false,
                })
                .ok_or("expected anchored reset missing")?;
            let summary = reset.summary();
            let anchor = summary
                .basis
                .as_ref()
                .ok_or("basis")?
                .first_sample_anchor
                .as_ref()
                .ok_or("anchor")?;
            assert_eq!(
                anchor.raw_record_sha256,
                summary.source_ownership.raw_record_sha256
            );
            assert_eq!(
                anchor.source_index,
                summary.source_ownership.source_first_index
            );
            assert_eq!(
                anchor.sample_time_unix_nanos,
                summary.output_start_utc.unix_nanos()
            );
            assert_eq!(summary.validity.ok_or("validity")?.samples_before_frame, 0);
            assert_eq!(reset.values().ok_or("values")?[0], 0.0);
        }
        Ok(())
    }

    #[test]
    fn anchored_explicit_and_cold_restart_agree_and_late_failure_is_atomic()
    -> Result<(), Box<dyn Error>> {
        for development in [false, true] {
            check_anchored_restart_atomicity(development)?;
        }
        Ok(())
    }

    fn check_anchored_restart_atomicity(development: bool) -> Result<(), Box<dyn Error>> {
        let config = if development {
            anchored_config()?.with_development_profile97()
        } else {
            anchored_config()?
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct FailsAtCompletion {
            calls: AtomicUsize,
            reading: crate::ClockReading,
        }
        impl Clock for FailsAtCompletion {
            fn now(&self) -> Result<crate::ClockReading, ClockError> {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(self.reading)
                } else {
                    Err(ClockError::Poisoned)
                }
            }
        }
        let windows = assembled(&authored_records_scoped(
            "DIF16",
            &onset_samples(),
            560,
            development,
        )?)?;
        assert!(windows.len() > 4);
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let assessed = windows
            .iter()
            .map(|window| health.assess_window(window))
            .collect::<Result<Vec<_>, _>>()?;
        let mut analyzer = QualifiedCountDetectorInputAnalyzer::new(config);
        let clock = anchor_clock()?;
        for index in 0..2 {
            analyzer.process_window(&windows[index], &assessed[index], &clock)?;
        }
        assert_eq!(
            analyzer.reset_sources(&BTreeSet::from(["FDSN:XF_DIF16_00_H_H_Z".to_owned()]))?,
            1
        );
        let explicit = analyzer.process_window(&windows[2], &assessed[2], &clock)?;
        let mut cold = QualifiedCountDetectorInputAnalyzer::new(config);
        let restarted = cold.process_window(&windows[2], &assessed[2], &clock)?;
        assert_eq!(
            anchored_trace_scoped(&explicit, config.pipeline_identity()),
            anchored_trace_scoped(&restarted, config.pipeline_identity())
        );
        assert!(matches!(
            explicit[0].summary().continuity,
            QualifiedCountContinuity::Reset { .. }
        ));
        assert!(matches!(
            restarted[0].summary().continuity,
            QualifiedCountContinuity::FirstObserved
        ));
        assert_eq!(explicit[0].values().ok_or("values")?[0], 0.0);
        analyzer.reset()?;
        let mut expected = analyzer.clone();
        let prior = analyzer.statistics();
        let failed_clock = FailsAtCompletion {
            calls: AtomicUsize::new(0),
            reading: clock.now()?,
        };
        assert!(matches!(
            analyzer.process_window(&windows[3], &assessed[3], &failed_clock),
            Err(QualifiedCountDetectorInputError::Clock(
                ClockError::Poisoned
            ))
        ));
        assert_eq!(analyzer.statistics(), prior);
        assert_eq!(
            analyzer.process_window(&windows[3], &assessed[3], &clock)?,
            expected.process_window(&windows[3], &assessed[3], &clock)?
        );
        Ok(())
    }

    fn capture_count_fixture(
        raw: &crate::NormalizedWaveformRecord,
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        session: &str,
    ) -> Result<Arc<crate::NormalizedWaveformRecord>, Box<dyn Error>> {
        use eew_capture::{CaptureWriter, FilesystemCaptureStorage, verify_manifest_file};
        use eew_domain::RawTransportRecord;
        use eew_ingest::SeedLinkProtocol;

        let source = raw.admitted_miniseed().source();
        let station = format!("{}_{}", source.network(), source.station());
        let metadata_raw = raw.raw_transport();
        let identity = metadata_raw.identity();
        let miniseed = raw.admitted_miniseed().raw_record();
        let mut bytes = b"SE2D".to_vec();
        bytes.extend_from_slice(&u32::try_from(miniseed.len())?.to_le_bytes());
        bytes.extend_from_slice(&identity.sequence().get().to_le_bytes());
        bytes.push(u8::try_from(station.len())?);
        bytes.extend_from_slice(station.as_bytes());
        bytes.extend_from_slice(miniseed);
        let metadata_raw = RawRecordMetadata::new(
            RecordIdentity::new(
                identity.provider().clone(),
                identity.endpoint().clone(),
                TransportSessionId::new(session)?,
                identity.source().clone(),
                identity.sequence(),
            ),
            metadata_raw.arrival_utc(),
            metadata_raw.arrival_monotonic(),
            metadata_raw.evidence_class(),
        );
        let temporary = tempfile::TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(temporary.path())?);
        let receipt = CaptureWriter::new(storage.clone())
            .capture(&RawTransportRecord::new(metadata_raw, bytes)?)?;
        let verified = verify_manifest_file(storage.as_ref(), &receipt.manifest_file)?;
        Ok(Arc::new(crate::normalize_verified_seedlink_capture(
            &verified,
            SeedLinkProtocol::V4,
            &[metadata],
        )?))
    }

    #[test]
    fn qualified_regional_count_handoff_carries_exact_filter_history_with_original_receipts()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot(2.0, "M/S", "anchor")?;
        let samples = onset_samples();
        let config = anchored_config()?.with_verified_regional_handoffs();

        for chunk in [100, 140] {
            let records = authored_records("DIF16", &samples[..700], chunk)?;
            let uninterrupted = records
                .iter()
                .map(|record| capture_count_fixture(record, &metadata, "capture-a"))
                .collect::<Result<Vec<_>, _>>()?;
            let mut successor = uninterrupted.clone();
            for (input, record) in successor[2..].iter_mut().zip(&records[2..]) {
                *input = capture_count_fixture(record, &metadata, "capture-b")?;
            }
            let unproved = anchored_windows_scoped(assembled(&successor)?, config)?;
            let predecessor = successor[1].clone();
            let proof = Arc::make_mut(&mut successor[2])
                .verify_capture_handoff(&predecessor)?
                .clone();
            let verified = anchored_windows_scoped(assembled(&successor)?, config)?;
            let reference = anchored_windows_scoped(assembled(&uninterrupted)?, config)?;
            assert_eq!(
                anchored_trace_scoped(&reference, QUALIFIED_COUNT_HANDOFF_INPUT_IDENTITY),
                anchored_trace_scoped(&verified, QUALIFIED_COUNT_HANDOFF_INPUT_IDENTITY),
                "all exact sample times, values and warmup eligibility"
            );
            let handoffs = verified
                .iter()
                .filter(|frame| frame.summary().verified_capture_handoff.is_some())
                .collect::<Vec<_>>();
            assert_eq!(handoffs.len(), 1);
            let transition = handoffs[0].summary();
            assert_eq!(transition.verified_capture_handoff.as_ref(), Some(&proof));
            assert_eq!(transition.continuity, QualifiedCountContinuity::Continuous);
            assert_eq!(
                transition
                    .basis
                    .as_ref()
                    .ok_or("basis")?
                    .waveform_session_id,
                "capture-b"
            );
            assert_eq!(
                transition.source_ownership.capture_record_id,
                successor[2].input_record_id()
            );
            assert!(
                unproved
                    .iter()
                    .any(|frame| matches!(&frame.summary().continuity,
                QualifiedCountContinuity::Reset { reasons }
                    if reasons.contains(&QualifiedCountResetReason::TransportSessionChanged)))
            );
            assert_ne!(
                anchored_trace_scoped(&verified, QUALIFIED_COUNT_HANDOFF_INPUT_IDENTITY),
                anchored_trace_scoped(&unproved, QUALIFIED_COUNT_HANDOFF_INPUT_IDENTITY),
            );
            let legacy = anchored_windows(assembled(&successor)?)?;
            assert!(
                legacy
                    .iter()
                    .all(|frame| frame.summary().verified_capture_handoff.is_none())
            );
            assert!(
                legacy
                    .iter()
                    .any(|frame| matches!(&frame.summary().continuity,
                QualifiedCountContinuity::Reset { reasons }
                    if reasons.contains(&QualifiedCountResetReason::TransportSessionChanged)))
            );
        }
        Ok(())
    }

    #[test]
    fn anchored_unavailable_input_clears_the_prior_anchor() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot(2.0, "M/S", "anchor-unavailable")?;
        let first = normalized_record(&shifted_record(0, 1)?, &metadata, 1)?;
        let mut unsupported = shifted_record(692, 2)?;
        unsupported[62] = 69;
        let unsupported = normalized_record(&unsupported, &metadata, 2)?;
        let last = normalized_record(&shifted_record(1384, 3)?, &metadata, 3)?;
        let expected_raw = last.admitted_miniseed().raw_sha256().to_hex();
        let frames = anchored_windows(assembled(&[first, unsupported, last])?)?;
        assert!(frames.iter().any(|frame| matches!(
            frame.summary().availability,
            QualifiedCountAvailability::Unavailable { .. }
        ) && frame.summary().basis.is_none()
            && frame.values().is_none()));
        let recovered = frames
            .iter()
            .find(|frame| {
                frame.summary().source_ownership.raw_record_sha256 == expected_raw
                    && frame.values().is_some()
            })
            .ok_or("no recovery")?;
        let summary = recovered.summary();
        let anchor = summary
            .basis
            .as_ref()
            .ok_or("basis")?
            .first_sample_anchor
            .as_ref()
            .ok_or("anchor")?;
        assert_eq!(anchor.raw_record_sha256, expected_raw);
        assert_eq!(
            anchor.sample_time_unix_nanos,
            summary.output_start_utc.unix_nanos()
        );
        assert_eq!(summary.validity.ok_or("validity")?.samples_before_frame, 0);
        assert_eq!(recovered.values().ok_or("values")?[0], 0.0);
        Ok(())
    }

    #[test]
    fn exact_integer_counts_ignore_sensitivity_and_use_the_shared_causal_filter()
    -> Result<(), Box<dyn Error>> {
        let low = snapshot(2.0, "M/S", "low")?;
        let high = snapshot(2_000_000.0, "M/S", "high")?;
        let low_frames = frames(&[normalized_record(PROFILE_6B91, &low, 1)?])?;
        let high_frames = frames(&[normalized_record(PROFILE_6B91, &high, 1)?])?;
        let low_available = available(&low_frames);
        let high_available = available(&high_frames);
        assert!(!low_available.is_empty());
        assert_eq!(low_available.len(), high_available.len());
        for (left, right) in low_available.iter().zip(high_available) {
            assert_eq!(left.values(), right.values());
            assert_eq!(
                left.summary().input_count_bits_sha256,
                right.summary().input_count_bits_sha256
            );
            assert_eq!(
                left.summary().output_value_bits_sha256,
                right.summary().output_value_bits_sha256
            );
            let left_basis = left.summary().basis.as_ref().ok_or("missing basis")?;
            let right_basis = right.summary().basis.as_ref().ok_or("missing basis")?;
            assert_eq!(left_basis.sensitivity_value, 2.0);
            assert_eq!(right_basis.sensitivity_value, 2_000_000.0);
            assert!(!left_basis.sensitivity_applied);
            assert!(!left_basis.response_removed);
            assert_eq!(left_basis.value_domain, QUALIFIED_COUNT_VALUE_DOMAIN);
        }

        let first = low_available[0];
        let admitted = admit_miniseed(PROFILE_6B91, MiniSeedLimits::default())?;
        let counts = match admitted.samples() {
            MiniSeedSamples::Integer(values) => values,
            _ => return Err("fixture is not integer".into()),
        };
        let design = CausalPassbandDesign::for_sample_rate(
            QualifiedCountDetectorInputConfig::new(8, 1_024)?.passband(),
            QUALIFIED_COUNT_SAMPLE_RATE_HZ,
        )
        .map_err(|reason| format!("unexpected design failure: {reason:?}"))?;
        let mut reference = StreamFilterState::new(design);
        let ownership = &first.summary().source_ownership;
        let source_start = ownership.source_first_index as usize;
        let source_end = source_start
            .checked_add(ownership.sample_count as usize)
            .ok_or("source range overflow")?;
        let expected = reference.process(
            &counts[source_start..source_end]
                .iter()
                .map(|value| f64::from(*value))
                .collect::<Vec<_>>(),
        )?;
        assert_eq!(first.values(), Some(expected.as_slice()));
        assert_eq!(
            low_available[0]
                .summary()
                .validity
                .ok_or("missing validity")?
                .valid_from_sample_index,
            None
        );
        assert_eq!(
            low_available[1]
                .summary()
                .validity
                .ok_or("missing validity")?
                .valid_from_sample_index,
            Some(
                QUALIFIED_COUNT_WARMUP_SAMPLES
                    .checked_sub(low_available[0].summary().output_sample_count)
                    .ok_or("first frame exceeded registered warmup")?
            )
        );
        assert_eq!(first.summary().lookahead_samples, 0);
        assert!(!first.summary().orientation_applied);
        assert!(!first.summary().resampled);
        assert!(!first.summary().warning_capability);
        Ok(())
    }

    #[test]
    fn decoder_transition_restarts_conditioning_and_exposes_selected_identity()
    -> Result<(), Box<dyn Error>> {
        use eew_ingest::MiniSeedAdmissionProfile::{CurrentV2, LegacyV1};
        let metadata = snapshot(2.0, "M/S", "decoder-transition")?;
        for initialization in [
            QualifiedCountInitialization::ZeroState,
            QualifiedCountInitialization::FirstSampleAnchor,
        ] {
            for (old, new) in [(LegacyV1, CurrentV2), (CurrentV2, LegacyV1)] {
                let first =
                    normalized_record_with_decoder(&shifted_record(0, 1)?, &metadata, 1, old)?;
                let second =
                    normalized_record_with_decoder(&shifted_record(692, 2)?, &metadata, 2, new)?;
                // The unchanged raw record/profile identity cannot distinguish decoders.
                let alternate =
                    normalized_record_with_decoder(&shifted_record(692, 2)?, &metadata, 2, old)?;
                assert_eq!(
                    second.admitted_miniseed().raw_sha256(),
                    alternate.admitted_miniseed().raw_sha256()
                );
                assert_eq!(
                    second
                        .admitted_miniseed()
                        .normalized_header_profile_sha256(),
                    alternate
                        .admitted_miniseed()
                        .normalized_header_profile_sha256()
                );
                let windows = assembled(&[first, second])?;
                let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
                let mut analyzer = QualifiedCountDetectorInputAnalyzer::new(
                    QualifiedCountDetectorInputConfig::new(8, 1_024)?
                        .with_initialization(initialization),
                );
                let clock = anchor_clock()?;
                let mut saw_reset = false;
                for window in &windows {
                    let assessed = health.assess_window(window)?;
                    let frames = analyzer.process_window(window, &assessed, &clock)?;
                    for frame in frames {
                        let summary = frame.summary();
                        let basis = summary.basis.as_ref().ok_or("basis unavailable")?;
                        if let QualifiedCountContinuity::Reset { reasons } = &summary.continuity
                            && reasons.contains(&QualifiedCountResetReason::DecoderIdentityChanged)
                        {
                            saw_reset = true;
                            assert_eq!(basis.miniseed_parser_identity, new.parser_identity());
                            assert_eq!(summary.validity.ok_or("validity")?.samples_before_frame, 0);
                            if initialization == QualifiedCountInitialization::FirstSampleAnchor {
                                assert_eq!(frame.values().ok_or("values")?[0], 0.0);
                                let anchor = basis.first_sample_anchor.as_ref().ok_or("anchor")?;
                                assert_eq!(
                                    anchor.raw_record_sha256,
                                    summary.source_ownership.raw_record_sha256
                                );
                                assert_eq!(
                                    anchor.source_index,
                                    summary.source_ownership.source_first_index
                                );
                            }
                        }
                    }
                }
                assert!(saw_reset, "decoder transition was not reported");
            }
        }
        Ok(())
    }

    #[test]
    fn sensitivity_and_unit_changes_are_visible_resets_without_numerical_scaling()
    -> Result<(), Box<dyn Error>> {
        for (second_sensitivity, second_unit, expected_reason) in [
            (20.0, "M/S", QualifiedCountResetReason::SensitivityChanged),
            (
                2.0,
                "M/S**2",
                QualifiedCountResetReason::DeclaredUnitChanged,
            ),
        ] {
            let first_metadata = snapshot(2.0, "M/S", "first")?;
            let second_metadata = snapshot(second_sensitivity, second_unit, "second")?;
            let first_bytes = shifted_record(0, 1)?;
            let second_bytes = shifted_record(692, 2)?;
            let first = normalized_record(&first_bytes, &first_metadata, 1)?;
            let second = normalized_record(&second_bytes, &second_metadata, 2)?;
            assert_eq!(
                first.admitted_miniseed().normalized_header_profile_sha256(),
                second
                    .admitted_miniseed()
                    .normalized_header_profile_sha256()
            );
            let observed = frames(&[first, second])?;
            let reset = observed
                .iter()
                .find(|frame| match &frame.summary().continuity {
                    QualifiedCountContinuity::Reset { reasons } => {
                        reasons.contains(&expected_reason)
                    }
                    _ => false,
                })
                .ok_or_else(|| {
                    format!(
                        "registered metadata mutation did not reset: {:?}",
                        observed
                            .iter()
                            .map(|frame| (
                                &frame.summary().availability,
                                &frame.summary().continuity,
                                frame.summary().basis.as_ref().map(|basis| (
                                    basis.sensitivity_value,
                                    basis.declared_input_unit.as_str(),
                                )),
                            ))
                            .collect::<Vec<_>>()
                    )
                })?;
            assert_eq!(
                reset
                    .summary()
                    .validity
                    .ok_or("reset frame missing validity")?
                    .samples_before_frame,
                0
            );
            assert!(
                !reset
                    .summary()
                    .basis
                    .as_ref()
                    .ok_or("reset frame missing basis")?
                    .sensitivity_applied
            );
        }
        Ok(())
    }

    #[test]
    fn gap_profile_and_explicit_boundaries_restart_zero_state_and_warmup()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot(2.0, "M/S", "reset-boundaries")?;

        let gap_frames = frames(&[
            normalized_record(&shifted_record(0, 1)?, &metadata, 1)?,
            normalized_record(&shifted_record(700, 2)?, &metadata, 2)?,
        ])?;
        let gap = gap_frames
            .iter()
            .find(|frame| match &frame.summary().continuity {
                QualifiedCountContinuity::Reset { reasons } => reasons
                    .iter()
                    .any(|reason| matches!(reason, QualifiedCountResetReason::Gap { .. })),
                _ => false,
            })
            .ok_or("gap did not produce a visible reset")?;
        assert_eq!(
            gap.summary()
                .validity
                .ok_or("gap frame missing validity")?
                .samples_before_frame,
            0
        );

        let profile_frames = frames(&[
            normalized_record(&shifted_record(0, 1)?, &metadata, 1)?,
            normalized_record(&shifted_bytes(PROFILE_8E93, 692, 2)?, &metadata, 2)?,
        ])?;
        let profile = profile_frames
            .iter()
            .find(|frame| match &frame.summary().continuity {
                QualifiedCountContinuity::Reset { reasons } => {
                    reasons.contains(&QualifiedCountResetReason::QualifiedProfileChanged)
                }
                _ => false,
            })
            .ok_or("qualified profile transition did not reset")?;
        assert_eq!(
            profile
                .summary()
                .validity
                .ok_or("profile frame missing validity")?
                .samples_before_frame,
            0
        );

        let record = normalized_record(&shifted_record(0, 1)?, &metadata, 1)?;
        let windows = assembled(&[record])?;
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut analyzer = QualifiedCountDetectorInputAnalyzer::new(
            QualifiedCountDetectorInputConfig::new(8, 1_024)?,
        );
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            MonotonicTimestamp::from_nanos(1_000_000),
        );
        let first_health = health.assess_window(&windows[0])?;
        analyzer.process_window(&windows[0], &first_health, &clock)?;
        let sources = BTreeSet::from(["FDSN:XF_DIF16_00_H_H_Z".to_owned()]);
        assert_eq!(analyzer.reset_sources(&sources)?, 1);
        let second_health = health.assess_window(&windows[1])?;
        let explicit = analyzer.process_window(&windows[1], &second_health, &clock)?;
        assert!(
            explicit
                .iter()
                .any(|frame| match &frame.summary().continuity {
                    QualifiedCountContinuity::Reset { reasons } => reasons
                        .contains(&QualifiedCountResetReason::ExplicitResetOrIntervalBoundary),
                    _ => false,
                })
        );
        assert_eq!(
            explicit[0]
                .summary()
                .validity
                .ok_or("explicit-reset frame missing validity")?
                .samples_before_frame,
            0
        );
        Ok(())
    }

    #[test]
    fn resource_failure_rolls_back_filter_state_and_counters_atomically()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot(2.0, "M/S", "atomic")?;
        let record = normalized_record(PROFILE_6B91, &metadata, 1)?;
        let windows = assembled(&[record])?;
        assert!(windows.len() >= 2);
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut analyzer = QualifiedCountDetectorInputAnalyzer::new(
            QualifiedCountDetectorInputConfig::new(8, 80)?,
        );
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            MonotonicTimestamp::from_nanos(1_000_000),
        );
        let first_health = health.assess_window(&windows[0])?;
        let first = analyzer.process_window(&windows[0], &first_health, &clock)?;
        assert_eq!(first[0].summary().output_sample_count, 60);
        let before = analyzer.statistics();
        let second_health = health.assess_window(&windows[1])?;
        assert_eq!(
            analyzer.process_window(&windows[1], &second_health, &clock),
            Err(QualifiedCountDetectorInputError::SampleCapacityExceeded {
                actual: 100,
                maximum: 80,
            })
        );
        let after = analyzer.statistics();
        assert_eq!(after.emitted_frames, before.emitted_frames);
        assert_eq!(after.filtered_samples, before.filtered_samples);
        assert_eq!(after.valid_samples, before.valid_samples);
        assert_eq!(after.state_resets, before.state_resets);
        assert_eq!(after.tracked_streams, before.tracked_streams);
        assert_eq!(after.overload_rejections, before.overload_rejections + 1);
        Ok(())
    }

    #[test]
    fn development_profile97_is_explicit_and_preserves_unavailable_defaults()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot(2.0, "M/S", "development97")?;
        let mut raw = PROFILE_6B91.to_vec();
        raw[61] = 97;
        let record = normalized_record(&raw, &metadata, 77)?;
        let defaults = frames(std::slice::from_ref(&record))?;
        assert!(!defaults.is_empty());
        assert!(defaults.iter().all(|frame| frame.values().is_none()));
        let config = anchored_config()?.with_development_profile97();
        assert_eq!(
            config.pipeline_identity(),
            QUALIFIED_COUNT_DEVELOPMENT_INPUT_IDENTITY
        );
        assert!(!serde_json::to_string(&anchored_config()?)?.contains("development_profile97"));
        assert!(serde_json::to_string(&config)?.contains("development_profile97"));
        let mut analyzer = QualifiedCountDetectorInputAnalyzer::new(config);
        let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
        let mut count = 0;
        for window in assembled(&[record])? {
            let assessed = health.assess_window(&window)?;
            for frame in analyzer.process_window(&window, &assessed, &anchor_clock()?)? {
                assert!(frame.values().is_some());
                assert_eq!(
                    frame.summary().pipeline_identity,
                    QUALIFIED_COUNT_DEVELOPMENT_INPUT_IDENTITY
                );
                assert_eq!(
                    frame.summary().observed_profile_id,
                    QUALIFIED_COUNT_DEVELOPMENT_PROFILE_97
                );
                assert!(
                    frame
                        .summary()
                        .basis
                        .as_ref()
                        .is_some_and(|basis| basis.first_sample_anchor.is_some())
                );
                count += frame.summary().input_sample_count;
            }
        }
        assert_eq!(count, 692);
        raw[61] = 98;
        let unqualified = normalized_record(&raw, &metadata, 78)?;
        for window in assembled(&[unqualified])? {
            let assessed = health.assess_window(&window)?;
            assert!(
                analyzer
                    .process_window(&window, &assessed, &anchor_clock()?)?
                    .iter()
                    .all(|frame| frame.values().is_none())
            );
        }
        Ok(())
    }

    #[test]
    fn unqualified_profile_fails_closed_but_retains_exact_raw_ownership()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot(2.0, "M/S", "unqualified")?;
        let mut bytes = PROFILE_6B91.to_vec();
        bytes[36] ^= 0x01;
        let record = normalized_record(&bytes, &metadata, 77)?;
        let expected_record_id = record.input_record_id().to_owned();
        let expected_raw_sha256 = record.admitted_miniseed().raw_sha256().to_hex();
        let expected_profile_id = record
            .admitted_miniseed()
            .normalized_header_profile_sha256()
            .to_hex();
        assert!(!EXP0018_QUALIFIED_PROFILE_IDS.contains(&expected_profile_id.as_str()));
        let observed = frames(&[record])?;
        assert!(!observed.is_empty());
        for frame in observed {
            assert!(matches!(
                frame.summary().availability,
                QualifiedCountAvailability::Unavailable {
                    reason: QualifiedCountUnavailableReason::UnqualifiedHeaderProfile { .. }
                }
            ));
            assert_eq!(frame.summary().observed_profile_id, expected_profile_id);
            assert_eq!(
                frame.summary().source_ownership.capture_record_id,
                expected_record_id
            );
            assert_eq!(
                frame.summary().source_ownership.raw_record_sha256,
                expected_raw_sha256
            );
            assert!(frame.values().is_none());
            assert!(!frame.summary().filtered_values_retained);
        }
        Ok(())
    }
}
