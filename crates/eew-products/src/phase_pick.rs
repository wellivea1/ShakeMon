//! Versioned station-level phase-pick contracts.
//!
//! A pick refines one detection candidate. It remains a station observation,
//! may be indeterminate, and cannot claim warning capability. The contract is
//! shared by producers and clients without exposing picker implementation code.

use eew_domain::UtcTimestamp;
use serde::{Deserialize, Serialize};

use crate::detection::ThresholdBasis;
use crate::timing::{PickProcessingTiming, StationTimingError};

/// The immutable first released phase-pick contract.
pub const PHASE_PICK_SCHEMA_V1: &str = "eew.phase-pick/1";
/// The immutable second contract. Version 2 added threshold and refiner
/// provenance.
pub const PHASE_PICK_SCHEMA_V2: &str = "eew.phase-pick/2";
/// The current contract. Version 3 adds disjoint processing timing.
pub const PHASE_PICK_SCHEMA: &str = "eew.phase-pick/3";

/// Broad phase family, including the honest absence of a determination.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseFamily {
    P,
    S,
    Indeterminate,
}

/// Where a pick is in its station-local lifecycle.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PickState {
    Preliminary,
    Refined,
    Retracted,
    Expired,
}

/// Onset uncertainty or the explicit absence of a numeric estimate.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OnsetUncertainty {
    StandardDeviationSeconds { seconds: f64 },
    IntervalSeconds { earlier: f64, later: f64 },
    Categorical { quality: OnsetQuality },
    Unavailable,
}

/// Categorical onset quality.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OnsetQuality {
    Impulsive,
    Emergent,
    Questionable,
}

/// First-motion polarity when supported.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Polarity {
    Up,
    Down,
    Undetermined,
    NotSupported,
}

/// Picker score and calibration provenance.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PickConfidence {
    pub score: f64,
    pub calibration_version: Option<String>,
}

/// The onset refiner used by the picker.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RefinerIdentity {
    pub algorithm: String,
    pub algorithm_version: String,
    pub configuration_version: String,
    /// Absent only when reading the immutable version-1 payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_basis: Option<ThresholdBasis>,
}

/// Picker implementation and selection provenance.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PickerIdentity {
    pub algorithm: String,
    pub algorithm_version: String,
    pub model_id: Option<String>,
    pub training_provenance: Option<String>,
    pub matching_version: String,
    pub debounce_version: String,
    pub threshold_version: String,
    /// Phase-classification threshold basis. Absent in version 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_basis: Option<ThresholdBasis>,
    /// Explicit onset-refiner identity. Absent in version 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refiner: Option<RefinerIdentity>,
}

/// Component evidence behind a phase-family determination.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ComponentEvidence {
    pub vertical_available: bool,
    pub horizontal_available: bool,
    pub polarization_used: bool,
    pub amplitude_evolution_used: bool,
}

/// One phase pick linked to one detection candidate.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PhasePick {
    pub schema_version: String,
    pub pick_id: String,
    pub candidate_id: String,
    pub picker: PickerIdentity,
    pub family: PhaseFamily,
    pub detailed_phase: Option<String>,
    pub onset_utc: UtcTimestamp,
    pub uncertainty: OnsetUncertainty,
    pub confidence: PickConfidence,
    pub polarity: Polarity,
    pub evidence: ComponentEvidence,
    pub state: PickState,
    pub state_reason: Option<String>,
    pub refinement_wait_nanos: Option<u64>,
    /// Authoritative processing and refinement timing. Absent only in released
    /// schema 1 and 2 payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<PickProcessingTiming>,
    pub experimental: bool,
    pub warning_capability: bool,
}

impl PhasePick {
    /// Validates schema compatibility and pick invariants.
    ///
    /// # Errors
    ///
    /// Returns [`PickError`] when the payload is unsupported or contradictory.
    pub fn validate(&self) -> Result<(), PickError> {
        match self.schema_version.as_str() {
            PHASE_PICK_SCHEMA_V1 => {
                if self.timing.is_some() {
                    return Err(PickError::TimingOnLegacySchema);
                }
            }
            PHASE_PICK_SCHEMA_V2 | PHASE_PICK_SCHEMA => {
                if self.picker.threshold_basis.is_none() {
                    return Err(PickError::MissingThresholdBasis);
                }
                let Some(refiner) = &self.picker.refiner else {
                    return Err(PickError::MissingRefinerIdentity);
                };
                if refiner.threshold_basis.is_none() {
                    return Err(PickError::MissingRefinerThresholdBasis);
                }
                if self.schema_version == PHASE_PICK_SCHEMA_V2 && self.timing.is_some() {
                    return Err(PickError::TimingOnLegacySchema);
                }
            }
            _ => {
                return Err(PickError::UnsupportedSchema {
                    observed: self.schema_version.clone(),
                });
            }
        }
        if self.schema_version == PHASE_PICK_SCHEMA {
            let timing = self.timing.as_ref().ok_or(PickError::MissingTiming)?;
            timing.validate()?;
            let expected = timing.refinement_observation_wait.nanos();
            if self.refinement_wait_nanos != Some(expected) {
                return Err(PickError::LegacyTimingMismatch {
                    observed: self.refinement_wait_nanos,
                    expected,
                });
            }
        }
        if self.warning_capability {
            return Err(PickError::ClaimsWarningCapability);
        }
        if self.candidate_id.is_empty() {
            return Err(PickError::NoCandidate);
        }
        if !self.confidence.score.is_finite() {
            return Err(PickError::NonFiniteScore);
        }
        if self.confidence.calibration_version.is_some()
            && !(0.0..=1.0).contains(&self.confidence.score)
        {
            return Err(PickError::CalibratedScoreOutOfRange);
        }
        match self.uncertainty {
            OnsetUncertainty::StandardDeviationSeconds { seconds } => {
                if !seconds.is_finite() || seconds <= 0.0 {
                    return Err(PickError::UnusableUncertainty);
                }
            }
            OnsetUncertainty::IntervalSeconds { earlier, later } => {
                if !earlier.is_finite() || !later.is_finite() || earlier < 0.0 || later < 0.0 {
                    return Err(PickError::UnusableUncertainty);
                }
                if earlier == 0.0 && later == 0.0 {
                    return Err(PickError::UnusableUncertainty);
                }
            }
            OnsetUncertainty::Categorical { .. } | OnsetUncertainty::Unavailable => {}
        }
        if matches!(self.state, PickState::Retracted | PickState::Expired)
            && self.state_reason.is_none()
        {
            return Err(PickError::WithdrawnWithoutReason);
        }
        if self.family == PhaseFamily::S
            && !self.evidence.polarization_used
            && !self.evidence.amplitude_evolution_used
        {
            return Err(PickError::SWithoutSufficientEvidence);
        }
        if self.family == PhaseFamily::Indeterminate && self.detailed_phase.is_some() {
            return Err(PickError::IndeterminateWithADetailedPhase);
        }
        Ok(())
    }
}

/// Why a phase-pick payload was refused.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PickError {
    #[error("schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error("the current phase-pick schema requires explicit threshold basis")]
    MissingThresholdBasis,
    #[error("the current phase-pick schema requires an onset-refiner identity")]
    MissingRefinerIdentity,
    #[error("the current phase-pick schema requires onset-refiner threshold basis")]
    MissingRefinerThresholdBasis,
    #[error("the current phase-pick schema requires processing timing")]
    MissingTiming,
    #[error("processing timing requires phase-pick schema 3")]
    TimingOnLegacySchema,
    #[error("legacy refinement wait is {observed:?}, expected {expected} ns")]
    LegacyTimingMismatch {
        observed: Option<u64>,
        expected: u64,
    },
    #[error(transparent)]
    InvalidTiming(#[from] StationTimingError),
    #[error("a phase pick may not claim a warning capability")]
    ClaimsWarningCapability,
    #[error("a pick must name the candidate it refines")]
    NoCandidate,
    #[error("the confidence score is not finite")]
    NonFiniteScore,
    #[error("a calibrated score must be a probability in 0..=1")]
    CalibratedScoreOutOfRange,
    #[error("the onset uncertainty is not usable")]
    UnusableUncertainty,
    #[error("a retracted or expired pick must say why")]
    WithdrawnWithoutReason,
    #[error("an S pick needs polarization or amplitude evolution, not a horizontal peak alone")]
    SWithoutSufficientEvidence,
    #[error("an indeterminate family cannot carry a detailed phase code")]
    IndeterminateWithADetailedPhase,
}
