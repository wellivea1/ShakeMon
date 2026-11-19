//! The S-picking path, and its rejection path.
//!
//! Planning document 08 section 5.1:
//!
//! > For S picking, use three-component evidence where available. A
//! > reproducible baseline should combine amplitude evolution,
//! > polarization/component evidence, onset refinement, and an explicit
//! > rejection path. A horizontal-energy peak alone is insufficient.
//!
//! Four kinds of evidence, and a rejection path that is a first-class output
//! rather than an absence. All four are required together; none of them alone
//! declares an S, and the one that is most tempting on its own — horizontal
//! energy — is the one section 5.1 names as insufficient.
//!
//! ## The rejection path is the important half
//!
//! An S picker that returns `None` when it is unsure has told a consumer
//! nothing, and a consumer that receives nothing cannot tell "there was no S"
//! from "there was an S and this could not find it" from "this never ran".
//! [`Rejected`] distinguishes them, and [`Outcome::Indeterminate`] is the
//! answer for an arrival whose phase this cannot name — which document 08
//! section 3.2 requires the contract to allow, because forced labels turn
//! uncertainty into false certainty.
//!
//! ## What this does not do
//!
//! It does not associate, locate, or estimate anything. It refines one arrival
//! on one station's three components and says what phase family it can support.
//! Every threshold carries [`ThresholdBasis::Unselected`]: none was chosen
//! against data, and ADR-0044 records why none can be yet.

use serde::Serialize;

use crate::{
    detector::ThresholdBasis,
    phase_criteria::{Comparison, Criterion, PhaseCriteria},
    pick::{ComponentEvidence, OnsetQuality, PhaseFamily},
    polarization::{Polarization, Unavailable},
    refine::{self, Refinement},
};

/// This path's identity, as it appears on a pick.
pub const PICKER: &str = "three-component-s";
/// This implementation's version.
pub const PICKER_VERSION: &str = "eew-detect/three-component-s/1";

/// The evidence thresholds, and where they came from.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Thresholds {
    /// Least rectilinearity that counts as linear motion.
    ///
    /// Must exceed one half. Motion confined to a plane but sweeping around it
    /// has an analytic rectilinearity of exactly one half, so a threshold at or
    /// below that accepts planar motion as linear -- and planar horizontal
    /// motion is precisely the "horizontal-energy peak" section 5.1 rules out.
    pub minimum_rectilinearity: f64,
    /// Least horizontality of the principal direction for an S.
    pub minimum_horizontality: f64,
    /// Least growth in horizontal energy, relative to the pre-arrival level,
    /// that counts as an arrival at all.
    pub minimum_amplitude_growth: f64,
    /// Least ratio of horizontal to vertical growth for the arrival to be more
    /// S-like than P-like.
    ///
    /// A P arrival grows on all three components; an S grows preferentially on
    /// the horizontals. Comparing the *growth* rather than the level is what
    /// makes this independent of how the site is oriented or how noisy it is.
    pub minimum_horizontal_growth_ratio: f64,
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
            // Above one half by a clear margin, for the reason above.
            minimum_rectilinearity: 0.7,
            minimum_horizontality: 0.7,
            minimum_amplitude_growth: 3.0,
            minimum_horizontal_growth_ratio: 2.0,
            basis: ThresholdBasis::Unselected,
            version: "unselected/1".to_owned(),
        }
    }

    /// Whether these thresholds can separate anything.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when a threshold would accept motion that
    /// section 5.1 rules out.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.minimum_rectilinearity.is_finite() || self.minimum_rectilinearity <= 0.5 {
            return Err(ConfigError::RectilinearityAcceptsPlanarMotion);
        }
        if self.minimum_rectilinearity > 1.0 {
            return Err(ConfigError::UnreachableThreshold);
        }
        if !self.minimum_horizontality.is_finite()
            || !(0.0..=1.0).contains(&self.minimum_horizontality)
        {
            return Err(ConfigError::UnreachableThreshold);
        }
        if !self.minimum_amplitude_growth.is_finite() || self.minimum_amplitude_growth <= 1.0 {
            // Growth of one is no growth, which every window has.
            return Err(ConfigError::GrowthNotAboveUnity);
        }
        if !self.minimum_horizontal_growth_ratio.is_finite()
            || self.minimum_horizontal_growth_ratio <= 1.0
        {
            return Err(ConfigError::GrowthNotAboveUnity);
        }
        Ok(())
    }
}

/// Why a threshold set was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigError {
    #[error("a rectilinearity threshold at or below one half accepts planar motion as linear")]
    RectilinearityAcceptsPlanarMotion,
    #[error("a threshold outside its measure's range can never be met")]
    UnreachableThreshold,
    #[error("a growth threshold at or below one accepts any window")]
    GrowthNotAboveUnity,
}

/// How the energy changed across the arrival.
///
/// Growth relative to the pre-arrival level, per component group, so the
/// measure is independent of site noise level and instrument gain.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AmplitudeEvolution {
    /// Horizontal energy after, over horizontal energy before.
    pub horizontal_growth: f64,
    /// Vertical energy after, over vertical energy before.
    pub vertical_growth: f64,
}

impl AmplitudeEvolution {
    /// How much more the horizontals grew than the vertical.
    #[must_use]
    pub fn horizontal_growth_ratio(&self) -> f64 {
        if self.vertical_growth <= 0.0 {
            return f64::INFINITY;
        }
        self.horizontal_growth / self.vertical_growth
    }
}

/// Why no phase was declared.
///
/// Each variant is a different thing to know, and collapsing them into one
/// absence is what makes a picker's silence uninterpretable.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Rejected {
    /// Fewer than three components were available.
    ///
    /// Not a failure of the signal. Section 5.1 asks for three-component
    /// evidence "where available", and where it is not, this path declines
    /// rather than falling back to a single horizontal channel.
    NotThreeComponent,
    /// Polarization could not be measured.
    PolarizationUnavailable { detail: Unavailable },
    /// The onset could not be refined.
    OnsetNotRefined { detail: refine::Refused },
    /// The motion is not linear enough to have a direction worth naming.
    NotRectilinear { measured: f64, required: f64 },
    /// The energy did not grow enough for anything to have arrived.
    NoArrival { measured: f64, required: f64 },
}

/// What the path concluded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    /// The evidence supports an S.
    S(Support),
    /// Something arrived and this path cannot say which phase it was.
    ///
    /// A complete answer. Document 08 section 3.2 requires the contract to
    /// allow one, and this is where it comes from: linear motion that grew, but
    /// not preferentially on the horizontals, is an arrival whose family this
    /// evidence does not determine.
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
    /// The four-way evidence record that travels onto the pick.
    pub evidence: ComponentEvidence,
    pub phase_criteria: PhaseCriteria,
}

/// Assesses one arrival on one station's three components.
///
/// Every argument is a measurement made elsewhere: this weighs them and does
/// not gather them. Splitting it that way is what lets the rejection path be
/// tested exhaustively without synthesizing a waveform for each case.
///
/// # Errors
///
/// Does not error. A determination that cannot be made returns
/// [`Outcome::Rejected`] with the reason, because a picker's silence has to be
/// interpretable.
#[must_use]
pub fn assess(
    thresholds: &Thresholds,
    three_component: bool,
    polarization: Result<Polarization, Unavailable>,
    refinement: Result<Refinement, refine::Refused>,
    evolution: AmplitudeEvolution,
) -> Outcome {
    if !three_component {
        return Outcome::Rejected(Rejected::NotThreeComponent);
    }
    let polarization = match polarization {
        Ok(measured) => measured,
        Err(detail) => return Outcome::Rejected(Rejected::PolarizationUnavailable { detail }),
    };
    // Onset refinement is one of the four kinds of evidence section 5.1 names,
    // so a pick without it is not this baseline's pick. Refusing here rather
    // than falling back to the detector's crossing is what keeps that true.
    let refinement = match refinement {
        Ok(refined) => refined,
        Err(detail) => return Outcome::Rejected(Rejected::OnsetNotRefined { detail }),
    };

    // Something has to have arrived. Growth is measured against the pre-arrival
    // level, so this is independent of site noise and instrument gain.
    let growth = evolution.horizontal_growth.max(evolution.vertical_growth);
    if !growth.is_finite() || growth < thresholds.minimum_amplitude_growth {
        return Outcome::Rejected(Rejected::NoArrival {
            measured: growth,
            required: thresholds.minimum_amplitude_growth,
        });
    }

    // The motion has to have a direction at all. Planar motion fails here, and
    // planar horizontal motion is exactly the horizontal-energy peak section
    // 5.1 rules out.
    if polarization.rectilinearity < thresholds.minimum_rectilinearity {
        return Outcome::Rejected(Rejected::NotRectilinear {
            measured: polarization.rectilinearity,
            required: thresholds.minimum_rectilinearity,
        });
    }

    let evidence = ComponentEvidence {
        vertical_available: true,
        horizontal_available: true,
        polarization_used: true,
        amplitude_evolution_used: true,
    };
    // Two independent statements have to agree before this is an S: the motion
    // points horizontally, *and* the horizontals grew preferentially. Either
    // one alone has an innocent explanation -- a horizontally polarized noise
    // source, or a P arrival at a site that amplifies horizontals -- and
    // requiring both is what the four-evidence rule amounts to here.
    let phase_criteria = PhaseCriteria {
        horizontality: Criterion::evaluate(
            polarization.horizontality,
            thresholds.minimum_horizontality,
            Comparison::AtLeast,
        ),
        horizontal_growth_ratio: Criterion::evaluate(
            evolution.horizontal_growth_ratio(),
            thresholds.minimum_horizontal_growth_ratio,
            Comparison::AtLeast,
        ),
    };
    let support = Support {
        refinement,
        polarization,
        evolution,
        quality: refinement.quality,
        evidence,
        phase_criteria,
    };

    if phase_criteria.passed() {
        Outcome::S(support)
    } else {
        // An arrival this evidence does not name. Said as such rather than
        // forced into P or S, and rather than discarded: association can use an
        // arrival of unknown family, and cannot use one it was never told about.
        Outcome::Indeterminate(support)
    }
}

/// The phase family an outcome supports.
#[must_use]
pub const fn family_of(outcome: &Outcome) -> Option<PhaseFamily> {
    match outcome {
        Outcome::S(_) => Some(PhaseFamily::S),
        Outcome::Indeterminate(_) => Some(PhaseFamily::Indeterminate),
        Outcome::Rejected(_) => None,
    }
}
