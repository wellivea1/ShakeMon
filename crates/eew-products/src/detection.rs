//! Versioned station-level detection-observation contracts.
//!
//! A candidate is a statement that one causal detector crossed one threshold
//! on one station representation. It is not an event, a source estimate, or an
//! alert. The contract lives in `eew-products` so producers and clients share a
//! reader without making a client depend on detector implementation code.

use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use serde::{Deserialize, Serialize};

use crate::timing::{StationProcessingTiming, StationTimingError};

/// The immutable first released candidate contract.
pub const DETECTION_CANDIDATE_SCHEMA_V1: &str = "eew.detection-candidate/1";
/// The immutable second candidate contract. Version 2 added explicit threshold
/// basis and the exact sources of a composed station representation.
pub const DETECTION_CANDIDATE_SCHEMA_V2: &str = "eew.detection-candidate/2";
/// The current contract. Version 3 adds a disjoint station-processing timeline.
pub const DETECTION_CANDIDATE_SCHEMA: &str = "eew.detection-candidate/3";

/// How a threshold set was selected.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThresholdBasis {
    /// Placeholder values not selected against data.
    Unselected,
    /// Values selected against synthetic fixtures only.
    Synthetic,
    /// Values selected against the development corpus after the required gate.
    Development,
    /// Values frozen for a protected evaluation.
    ProtectedFrozen,
}

/// The exact stream and metadata epoch that supplied the candidate.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StreamIdentity {
    pub canonical_source: String,
    pub network: String,
    pub station: String,
    pub provider: String,
    pub metadata_epoch: String,
    /// `None` means the detector consumed a composed multi-component product.
    pub component: Option<String>,
    /// Exact channels consumed by a composed representation. Empty only when
    /// reading the immutable version-1 payload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contributing_sources: Vec<String>,
}

/// Detector implementation, configuration, and threshold provenance.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DetectorIdentity {
    pub detector: String,
    pub detector_version: String,
    pub configuration_sha256: String,
    pub threshold_version: String,
    /// Absent only when reading the immutable version-1 payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_basis: Option<ThresholdBasis>,
}

/// Legacy scalar timing retained for schema compatibility.
///
/// `observation_wait_nanos` was historically a nested arrival-to-frame total,
/// not an observation-only interval. Schema 3 binds it to arrival-to-product;
/// consumers must use [`StationProcessingTiming`] for disjoint arithmetic.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct CandidateLatency {
    pub observation_wait_nanos: Option<u64>,
    pub preprocessing_nanos: Option<u64>,
    pub queue_nanos: Option<u64>,
    pub compute_nanos: Option<u64>,
}

/// Whether the detector could use this input and update its noise state.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Eligibility {
    Eligible,
    DetectOnly,
    Excluded,
}

/// Why an input was not fully eligible.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum EligibilityReason {
    HealthExcluded,
    HealthDegraded,
    HealthUnknown,
    NoiseWarmup { samples_remaining: u32 },
    Discontinuity,
    TimingUnqualified,
    AboveThreshold,
}

/// Input condition at candidate creation.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct InputCondition {
    pub gap: bool,
    pub overlap: bool,
    pub clipped: bool,
    pub saturated: bool,
    pub warming_up: bool,
    pub degraded: bool,
}

/// Processing representation and reset lineage consumed by the detector.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct InputLineage {
    pub pipeline_identity: String,
    pub unit: String,
    pub response_corrected: bool,
    pub sample_rate_hz: f64,
    pub canonical_orientation: bool,
    pub reset_reasons: Vec<String>,
    pub source_reference: Option<String>,
}

/// One causal detection candidate on one station representation.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct DetectionCandidate {
    pub schema_version: String,
    pub candidate_id: String,
    pub stream: StreamIdentity,
    pub detector: DetectorIdentity,
    pub first_sample_utc: UtcTimestamp,
    pub latest_sample_utc: UtcTimestamp,
    pub created_at_utc: UtcTimestamp,
    pub created_at_monotonic: MonotonicTimestamp,
    pub first_crossing_utc: UtcTimestamp,
    pub characteristic_value: f64,
    pub threshold: f64,
    pub peak_characteristic_value: f64,
    pub eligibility: Eligibility,
    pub eligibility_reasons: Vec<EligibilityReason>,
    pub condition: InputCondition,
    pub lineage: InputLineage,
    pub latency: CandidateLatency,
    /// Authoritative disjoint timing. Absent only in released schema 1 and 2
    /// payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<StationProcessingTiming>,
    /// Always false: a candidate cannot declare an event.
    pub declares_event: bool,
    pub experimental: bool,
    pub warning_capability: bool,
}

impl DetectionCandidate {
    /// Validates schema compatibility and the record's internal invariants.
    ///
    /// # Errors
    ///
    /// Returns [`CandidateError`] when the payload is unsupported or
    /// contradictory.
    pub fn validate(&self) -> Result<(), CandidateError> {
        match self.schema_version.as_str() {
            DETECTION_CANDIDATE_SCHEMA_V1 => {
                if self.timing.is_some() {
                    return Err(CandidateError::TimingOnLegacySchema);
                }
            }
            DETECTION_CANDIDATE_SCHEMA_V2 | DETECTION_CANDIDATE_SCHEMA => {
                if self.detector.threshold_basis.is_none() {
                    return Err(CandidateError::MissingThresholdBasis);
                }
                if self.stream.contributing_sources.is_empty() {
                    return Err(CandidateError::MissingContributingSources);
                }
                if self.schema_version == DETECTION_CANDIDATE_SCHEMA_V2 && self.timing.is_some() {
                    return Err(CandidateError::TimingOnLegacySchema);
                }
            }
            _ => {
                return Err(CandidateError::UnsupportedSchema {
                    observed: self.schema_version.clone(),
                });
            }
        }
        if self.schema_version == DETECTION_CANDIDATE_SCHEMA {
            let timing = self.timing.as_ref().ok_or(CandidateError::MissingTiming)?;
            timing.validate()?;
            if self.created_at_utc != timing.utc.product_created_at
                || self.created_at_monotonic != timing.adapter_compute.completed_at
            {
                return Err(CandidateError::CreationBoundaryMismatch);
            }
            for (field, observed, expected) in [
                (
                    "observation_wait_nanos",
                    self.latency.observation_wait_nanos,
                    timing.arrival_to_product.duration.nanos(),
                ),
                (
                    "preprocessing_nanos",
                    self.latency.preprocessing_nanos,
                    timing.preprocessing_compute.duration.nanos(),
                ),
                (
                    "queue_nanos",
                    self.latency.queue_nanos,
                    timing.adapter_handoff.duration.nanos(),
                ),
                (
                    "compute_nanos",
                    self.latency.compute_nanos,
                    timing.adapter_compute.duration.nanos(),
                ),
            ] {
                if observed != Some(expected) {
                    return Err(CandidateError::LegacyTimingMismatch {
                        field,
                        observed,
                        expected,
                    });
                }
            }
        }
        if self.declares_event || self.warning_capability {
            return Err(CandidateError::DeclaresMoreThanACandidate);
        }
        if self.latest_sample_utc < self.first_sample_utc {
            return Err(CandidateError::SampleRangeReversed);
        }
        if self.first_crossing_utc < self.first_sample_utc
            || self.first_crossing_utc > self.latest_sample_utc
        {
            return Err(CandidateError::CrossingOutsideSamples);
        }
        if !self.characteristic_value.is_finite()
            || !self.threshold.is_finite()
            || !self.peak_characteristic_value.is_finite()
        {
            return Err(CandidateError::NonFiniteValue);
        }
        if self.peak_characteristic_value < self.characteristic_value {
            return Err(CandidateError::PeakBelowCrossing);
        }
        if self.eligibility == Eligibility::Excluded {
            return Err(CandidateError::ExcludedStreamProducedACandidate);
        }
        if self.eligibility == Eligibility::DetectOnly && self.eligibility_reasons.is_empty() {
            return Err(CandidateError::RestrictedWithoutReason);
        }
        if self.lineage.sample_rate_hz <= 0.0 || !self.lineage.sample_rate_hz.is_finite() {
            return Err(CandidateError::UnusableSampleRate);
        }
        Ok(())
    }
}

/// Why a candidate payload was refused.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CandidateError {
    #[error("schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error("the current candidate schema requires explicit threshold basis")]
    MissingThresholdBasis,
    #[error("the current candidate schema requires exact contributing sources")]
    MissingContributingSources,
    #[error("the current candidate schema requires disjoint station timing")]
    MissingTiming,
    #[error("station timing requires candidate schema 3")]
    TimingOnLegacySchema,
    #[error("candidate creation timestamps do not match completed station timing")]
    CreationBoundaryMismatch,
    #[error("legacy candidate timing field {field} is {observed:?}, expected {expected} ns")]
    LegacyTimingMismatch {
        field: &'static str,
        observed: Option<u64>,
        expected: u64,
    },
    #[error(transparent)]
    InvalidTiming(#[from] StationTimingError),
    #[error("a candidate may not declare an event or a warning capability")]
    DeclaresMoreThanACandidate,
    #[error("the latest sample precedes the first")]
    SampleRangeReversed,
    #[error("the first crossing lies outside the samples it was found in")]
    CrossingOutsideSamples,
    #[error("a characteristic value, threshold, or peak is not finite")]
    NonFiniteValue,
    #[error("the peak characteristic value is below the crossing value")]
    PeakBelowCrossing,
    #[error("an excluded stream produced a candidate")]
    ExcludedStreamProducedACandidate,
    #[error("a restricted stream produced a candidate without saying why it was restricted")]
    RestrictedWithoutReason,
    #[error("the sample rate is not usable")]
    UnusableSampleRate,
}
