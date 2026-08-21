//! The `PhasePick` record contract, from planning document 08 section 3.2.
//!
//! Document 08 ends that section with the requirement this file is built
//! around:
//!
//! > The contract must allow an indeterminate result. Forced P/S labels turn
//! > uncertainty into false certainty.
//!
//! So [`PhaseFamily`] has an `Indeterminate` variant that is not a failure and
//! not a default, and a pick that carries it is a complete, valid record. A
//! detector that knows something arrived and does not know what it was has said
//! something true, and the type lets it.

use eew_domain::UtcTimestamp;
use serde::Serialize;

/// This record's contract.
pub const PHASE_PICK_SCHEMA: &str = "eew.phase-pick/1";

/// The broad phase family, or the honest absence of one.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseFamily {
    P,
    S,
    /// Something arrived and this picker cannot say what.
    ///
    /// A complete answer, not a missing one. Association may still use it as
    /// evidence of an arrival while treating its identity as unknown.
    Indeterminate,
}

/// Where a pick is in its life.
///
/// Document 08 section 3.2 requires these four states by name.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PickState {
    /// First answer, expected to be refined.
    Preliminary,
    /// Refined and not expected to change again.
    Refined,
    /// Withdrawn by the picker.
    Retracted,
    /// Outlived its usefulness without being refined.
    Expired,
}

/// How confident the picker is about the onset time.
///
/// Either a numeric uncertainty or a categorical quality, never a default of
/// zero: an uncertainty of zero is a claim of perfect knowledge, and no picker
/// has one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OnsetUncertainty {
    /// A symmetric one-sigma uncertainty in seconds.
    StandardDeviationSeconds { seconds: f64 },
    /// An asymmetric interval in seconds either side of the onset.
    IntervalSeconds { earlier: f64, later: f64 },
    /// A categorical quality, for methods that do not produce a number.
    Categorical { quality: OnsetQuality },
    /// The method produced no usable statement about its own error.
    Unavailable,
}

/// A categorical onset quality.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OnsetQuality {
    Impulsive,
    Emergent,
    Questionable,
}

/// First-motion polarity, when the method reports one.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Polarity {
    Up,
    Down,
    /// Looked for and not determined, which is different from not looked for.
    Undetermined,
    /// This method does not report polarity at all.
    NotSupported,
}

/// The score a picker attached, with the calibration that makes it comparable.
///
/// A probability without its calibration version is a number that cannot be
/// compared across runs, which is why the two travel together or not at all.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PickConfidence {
    /// The method's own score. Not necessarily a probability.
    pub score: f64,
    /// Whether `score` is calibrated as a probability, and under what version.
    pub calibration_version: Option<String>,
}

/// What produced a pick.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PickerIdentity {
    pub algorithm: String,
    pub algorithm_version: String,
    /// The model identity, for methods that use one.
    pub model_id: Option<String>,
    /// What the model was trained on, for methods that use one.
    ///
    /// Required by document 08 section 3.2. A learned pick whose training
    /// provenance is unknown cannot be evaluated against a corpus that may
    /// overlap it.
    pub training_provenance: Option<String>,
    /// The matching and debounce rules in force.
    pub matching_version: String,
    pub debounce_version: String,
    pub threshold_version: String,
}

/// Component evidence behind an S determination.
///
/// Document 08 section 5.1: "A horizontal-energy peak alone is insufficient."
/// Recording which evidence was actually available is what allows a later
/// reader to see whether that rule was honoured.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ComponentEvidence {
    pub vertical_available: bool,
    pub horizontal_available: bool,
    /// Whether a polarization measurement contributed.
    pub polarization_used: bool,
    /// Whether amplitude evolution across components contributed.
    pub amplitude_evolution_used: bool,
}

/// One phase pick on one stream.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PhasePick {
    pub schema_version: &'static str,
    pub pick_id: String,
    /// The candidate this pick refines.
    ///
    /// Required by document 08 section 3.2. A pick with no candidate is a pick
    /// nobody can trace to the detection that produced it.
    pub candidate_id: String,
    pub picker: PickerIdentity,

    pub family: PhaseFamily,
    /// A detailed phase code, when the method produces one.
    pub detailed_phase: Option<String>,
    pub onset_utc: UtcTimestamp,
    pub uncertainty: OnsetUncertainty,
    pub confidence: PickConfidence,
    pub polarity: Polarity,
    pub evidence: ComponentEvidence,
    pub state: PickState,
    /// Why the pick was retracted or expired.
    pub state_reason: Option<String>,
    /// Post-onset samples consumed by refinement, which document 08 section 5.1
    /// classifies as observation wait rather than compute.
    pub refinement_wait_nanos: Option<u64>,

    pub experimental: bool,
    pub warning_capability: bool,
}

impl PhasePick {
    /// Whether this record is internally coherent.
    ///
    /// # Errors
    ///
    /// Returns [`PickError`] when the record contradicts itself.
    pub fn validate(&self) -> Result<(), PickError> {
        if self.schema_version != PHASE_PICK_SCHEMA {
            return Err(PickError::UnsupportedSchema {
                observed: self.schema_version.to_owned(),
            });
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
        // A calibrated score is a probability and must be one. An uncalibrated
        // score is the method's own number and is not constrained here.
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
        // An S determination from one horizontal component and nothing else is
        // the failure document 08 section 5.1 names explicitly.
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

/// Why a pick record was refused.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PickError {
    #[error("schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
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
