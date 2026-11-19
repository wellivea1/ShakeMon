//! The P-picking path, and its rejection path.
//!
//! The counterpart to [`crate::s_pick`], and deliberately built the same way:
//! several kinds of evidence that must agree, an explicit rejection path, and
//! [`Outcome::Indeterminate`] as a complete answer rather than a failure.
//!
//! ## Why a P still needs three components
//!
//! The tempting shortcut is that a P is whatever arrives first on the vertical.
//! It is tempting because it is usually true, and wrong for the same reason a
//! horizontal-energy peak is not an S: "first" and "on the vertical" are
//! properties of when this station happened to start listening and of which
//! channel someone wired where. Neither is a statement about the wave.
//!
//! So this asks the same four questions the S path asks, with the answers
//! inverted where the physics inverts:
//!
//! - the motion is **linear**, so there is a direction to name at all;
//! - the direction is **steep** rather than horizontal, because P particle
//!   motion is along the ray;
//! - the energy **grew on every component**, not preferentially on the
//!   horizontals;
//! - the onset was **refined**, so the time reported is the change itself and
//!   not the moment a threshold happened to be crossed.
//!
//! And one the S path has no analogue for: a P is the **first** arrival on its
//! stream since the last reset. An arrival after another arrival may be a P
//! from a second event, but this path cannot tell that from a converted or
//! later phase, so it declines to call it one.
//!
//! ## What this adds that the S path cannot
//!
//! First-motion polarity. The sign of the initial vertical motion is a genuine
//! P-wave product — it constrains the source mechanism — and it is only
//! meaningful for the first arrival, measured on the vertical, immediately
//! after a refined onset. It is reported as
//! [`Polarity::Undetermined`] when the first motion is not clearly one sign,
//! which is a different statement from not having looked.
//!
//! ## What this does not do
//!
//! It does not associate, locate, or estimate anything, and it does not select
//! a threshold. Every threshold carries [`ThresholdBasis::Unselected`]:
//! ADR-0044 records why none can be chosen against data yet.

use serde::Serialize;

use crate::{
    detector::ThresholdBasis,
    phase_criteria::{Comparison, Criterion, PhaseCriteria},
    pick::{ComponentEvidence, OnsetQuality, PhaseFamily, Polarity},
    polarization::{Polarization, Unavailable},
    refine::{self, Refinement},
    s_pick::AmplitudeEvolution,
};

/// This path's identity, as it appears on a pick.
pub const PICKER: &str = "three-component-p";
/// This implementation's version.
pub const PICKER_VERSION: &str = "eew-detect/three-component-p/1";

/// The evidence thresholds, and where they came from.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Thresholds {
    /// Least rectilinearity that counts as linear motion.
    ///
    /// Must exceed one half, for the reason [`crate::s_pick::Thresholds`]
    /// gives: planar motion has an analytic rectilinearity of exactly one half,
    /// so a threshold at or below it accepts a plane as a line.
    pub minimum_rectilinearity: f64,
    /// Greatest horizontality of the principal direction for a P.
    ///
    /// A *maximum*, where the S path takes a minimum. P particle motion is
    /// along the ray, so a P arriving from below points steeply; motion lying
    /// in the horizontal plane is the S path's evidence, not this one's.
    pub maximum_horizontality: f64,
    /// Least growth in energy, relative to the pre-arrival level, that counts
    /// as an arrival at all.
    pub minimum_amplitude_growth: f64,
    /// Greatest ratio of horizontal to vertical growth for the arrival to be
    /// more P-like than S-like.
    ///
    /// The mirror of the S path's minimum. A P grows on all three components;
    /// an S grows preferentially on the horizontals, and an arrival that did
    /// that is not this path's to name.
    pub maximum_horizontal_growth_ratio: f64,
    /// Least ratio of first-motion amplitude to pre-arrival level before a
    /// polarity is reported.
    ///
    /// Below this the sign of the first sample is the sign of the noise.
    pub minimum_polarity_amplitude_ratio: f64,
    pub basis: ThresholdBasis,
    pub version: String,
}

impl Thresholds {
    /// Placeholder values, declared as such.
    ///
    /// Conventional magnitudes, not values this project measured. `basis` says
    /// so, and it travels onto every pick.
    #[must_use]
    pub fn unselected() -> Self {
        Self {
            minimum_rectilinearity: 0.7,
            // The complement of the S path's 0.7, so an arrival cannot satisfy
            // both paths' direction tests at once.
            maximum_horizontality: 0.3,
            minimum_amplitude_growth: 3.0,
            // The reciprocal of the S path's 2.0, for the same reason.
            maximum_horizontal_growth_ratio: 0.5,
            minimum_polarity_amplitude_ratio: 3.0,
            basis: ThresholdBasis::Unselected,
            version: "unselected/1".to_owned(),
        }
    }

    /// Whether these thresholds can separate anything.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when a threshold would accept motion this path
    /// must refuse, or when it could never be met.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.minimum_rectilinearity.is_finite() || self.minimum_rectilinearity <= 0.5 {
            return Err(ConfigError::RectilinearityAcceptsPlanarMotion);
        }
        if self.minimum_rectilinearity > 1.0 {
            return Err(ConfigError::UnreachableThreshold);
        }
        if !self.maximum_horizontality.is_finite()
            || !(0.0..1.0).contains(&self.maximum_horizontality)
        {
            // A maximum of one accepts every direction, including the
            // horizontal plane, which is the S path's evidence.
            return Err(ConfigError::HorizontalityAcceptsEveryDirection);
        }
        if !self.minimum_amplitude_growth.is_finite() || self.minimum_amplitude_growth <= 1.0 {
            return Err(ConfigError::GrowthNotAboveUnity);
        }
        if !self.maximum_horizontal_growth_ratio.is_finite()
            || self.maximum_horizontal_growth_ratio <= 0.0
            || self.maximum_horizontal_growth_ratio >= 1.0
        {
            // At or above one, an arrival growing at least as much on the
            // horizontals as on the vertical would pass as a P.
            return Err(ConfigError::GrowthRatioAcceptsShearMotion);
        }
        if !self.minimum_polarity_amplitude_ratio.is_finite()
            || self.minimum_polarity_amplitude_ratio <= 1.0
        {
            return Err(ConfigError::PolarityRatioAcceptsNoise);
        }
        Ok(())
    }
}

/// Why a threshold set was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigError {
    #[error("a rectilinearity threshold at or below one half accepts planar motion as linear")]
    RectilinearityAcceptsPlanarMotion,
    #[error(
        "a horizontality maximum outside 0..1 accepts every direction, including the shear case"
    )]
    HorizontalityAcceptsEveryDirection,
    #[error("a threshold outside its measure's range can never be met")]
    UnreachableThreshold,
    #[error("a growth threshold at or below one accepts any window")]
    GrowthNotAboveUnity,
    #[error("a horizontal growth-ratio maximum at or above one accepts shear-dominated motion")]
    GrowthRatioAcceptsShearMotion,
    #[error("a polarity amplitude ratio at or below one reports the sign of the noise")]
    PolarityRatioAcceptsNoise,
}

/// The first vertical motion after the refined onset.
///
/// Supplied by the caller rather than measured here, for the same reason the
/// S path takes its evidence pre-measured: it makes every branch of the
/// rejection path reachable without synthesizing a waveform for each one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct FirstMotion {
    /// Signed vertical amplitude of the first motion, positive upward.
    pub vertical_amplitude: f64,
    /// The pre-arrival level the amplitude is judged against.
    pub background_amplitude: f64,
}

impl FirstMotion {
    /// How far the first motion stands above the background.
    #[must_use]
    pub fn amplitude_ratio(&self) -> f64 {
        if self.background_amplitude <= 0.0 {
            return f64::INFINITY;
        }
        self.vertical_amplitude.abs() / self.background_amplitude
    }
}

/// Why no phase was declared.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Rejected {
    /// Fewer than three components were available.
    NotThreeComponent,
    /// Polarization could not be measured.
    PolarizationUnavailable { detail: Unavailable },
    /// The onset could not be refined.
    OnsetNotRefined { detail: refine::Refused },
    /// The motion is not linear enough to have a direction worth naming.
    NotRectilinear { measured: f64, required: f64 },
    /// The energy did not grow enough for anything to have arrived.
    NoArrival { measured: f64, required: f64 },
    /// An arrival was already picked on this stream since the last reset.
    ///
    /// Not a fault, and not silence. A later arrival may be a P from a second
    /// event, a converted phase, or a coda peak, and this evidence does not
    /// separate them — so it says which of those it cannot rule out rather than
    /// picking one.
    NotFirstArrival { previous_onset_index: u64 },
}

/// What the path concluded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    /// The evidence supports a P.
    P(Support),
    /// Something arrived and this path cannot say which phase it was.
    Indeterminate(Support),
    /// No phase, with the reason.
    Rejected(Rejected),
}

/// The evidence behind a determination.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Support {
    pub refinement: Refinement,
    pub polarization: Polarization,
    pub evolution: AmplitudeEvolution,
    pub quality: OnsetQuality,
    /// First-motion direction, when the first motion stood clear of the noise.
    pub polarity: Polarity,
    /// The four-way evidence record that travels onto the pick.
    pub evidence: ComponentEvidence,
    pub phase_criteria: PhaseCriteria,
}

/// Whether this stream has already produced an arrival since its last reset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArrivalHistory {
    /// Nothing has been picked since the last reset.
    First,
    /// An arrival was already picked, at this sample index.
    Subsequent { previous_onset_index: u64 },
}

/// Assesses one arrival on one station's three components.
///
/// Every argument is a measurement made elsewhere: this weighs them and does
/// not gather them.
///
/// # Errors
///
/// Does not error. A determination that cannot be made returns
/// [`Outcome::Rejected`] with the reason.
#[must_use]
pub fn assess(
    thresholds: &Thresholds,
    three_component: bool,
    history: ArrivalHistory,
    polarization: Result<Polarization, Unavailable>,
    refinement: Result<Refinement, refine::Refused>,
    evolution: AmplitudeEvolution,
    first_motion: Option<FirstMotion>,
) -> Outcome {
    if !three_component {
        return Outcome::Rejected(Rejected::NotThreeComponent);
    }
    // Checked before any measurement is weighed, because a later arrival is not
    // this path's to name however good its evidence looks.
    if let ArrivalHistory::Subsequent {
        previous_onset_index,
    } = history
    {
        return Outcome::Rejected(Rejected::NotFirstArrival {
            previous_onset_index,
        });
    }
    let polarization = match polarization {
        Ok(measured) => measured,
        Err(detail) => return Outcome::Rejected(Rejected::PolarizationUnavailable { detail }),
    };
    let refinement = match refinement {
        Ok(refined) => refined,
        Err(detail) => return Outcome::Rejected(Rejected::OnsetNotRefined { detail }),
    };

    let growth = evolution.horizontal_growth.max(evolution.vertical_growth);
    if !growth.is_finite() || growth < thresholds.minimum_amplitude_growth {
        return Outcome::Rejected(Rejected::NoArrival {
            measured: growth,
            required: thresholds.minimum_amplitude_growth,
        });
    }

    if polarization.rectilinearity < thresholds.minimum_rectilinearity {
        return Outcome::Rejected(Rejected::NotRectilinear {
            measured: polarization.rectilinearity,
            required: thresholds.minimum_rectilinearity,
        });
    }

    let polarity = first_motion.map_or(Polarity::Undetermined, |motion| {
        if motion.amplitude_ratio() < thresholds.minimum_polarity_amplitude_ratio {
            // Looked for and not determined. The sign is there; it is the
            // noise's sign, not the arrival's.
            Polarity::Undetermined
        } else if motion.vertical_amplitude > 0.0 {
            Polarity::Up
        } else if motion.vertical_amplitude < 0.0 {
            Polarity::Down
        } else {
            Polarity::Undetermined
        }
    });

    let evidence = ComponentEvidence {
        vertical_available: true,
        horizontal_available: true,
        polarization_used: true,
        amplitude_evolution_used: true,
    };
    // Two independent statements have to agree, exactly as the S path requires
    // two: the motion points steeply, *and* the horizontals did not outgrow the
    // vertical. Either alone has an innocent explanation — a vertically
    // polarized noise source, or a site that suppresses horizontals — and
    // requiring both is what the evidence rule amounts to here.
    let phase_criteria = PhaseCriteria {
        horizontality: Criterion::evaluate(
            polarization.horizontality,
            thresholds.maximum_horizontality,
            Comparison::AtMost,
        ),
        horizontal_growth_ratio: Criterion::evaluate(
            evolution.horizontal_growth_ratio(),
            thresholds.maximum_horizontal_growth_ratio,
            Comparison::AtMost,
        ),
    };
    let support = Support {
        refinement,
        polarization,
        evolution,
        quality: refinement.quality,
        polarity,
        evidence,
        phase_criteria,
    };

    if phase_criteria.passed() {
        Outcome::P(support)
    } else {
        Outcome::Indeterminate(support)
    }
}

/// The phase family an outcome supports.
#[must_use]
pub const fn family_of(outcome: &Outcome) -> Option<PhaseFamily> {
    match outcome {
        Outcome::P(_) => Some(PhaseFamily::P),
        Outcome::Indeterminate(_) => Some(PhaseFamily::Indeterminate),
        Outcome::Rejected(_) => None,
    }
}
