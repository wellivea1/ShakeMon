//! The S path and, mostly, its rejection path.
//!
//! Planning document 08 section 5.1 requires four kinds of evidence combined
//! and "an explicit rejection path". These test the rejections at least as hard
//! as the acceptances, because a picker that declares an S whenever it is not
//! sure why not is the failure mode that matters: a wrong pick propagates into
//! association and location, where nothing downstream can tell it from a right
//! one.
//!
//! The evidence is supplied directly rather than synthesized from a waveform.
//! That is deliberate — it lets every branch of the rejection path be reached
//! exactly, including the combinations a synthetic signal would be tedious to
//! provoke — and the refinement and polarization measurements it stands in for
//! have their own tests against signals.

use std::error::Error;

use eew_detect::{
    AmplitudeEvolution, PolarizationUnavailable, SOutcome, SRejected,
    pick::{OnsetQuality, PhaseFamily},
    polarization::Polarization,
    refine::{self, Refinement},
    s_pick::{self, Thresholds},
};

fn thresholds() -> Thresholds {
    Thresholds::unselected()
}

/// A refinement that succeeded, since most cases are not about refinement.
const fn refined() -> Refinement {
    Refinement {
        onset_index: 1_000,
        shift_samples: -12,
        quality: OnsetQuality::Impulsive,
        observation_wait_samples: 50,
        variance_ratio: 9.0,
    }
}

/// Linear, horizontal motion: what an S should look like.
const fn s_like_motion() -> Polarization {
    Polarization {
        rectilinearity: 0.9,
        horizontality: 0.95,
        horizontal_energy_fraction: 0.9,
    }
}

/// Linear, steeply inclined motion: what a P should look like.
const fn p_like_motion() -> Polarization {
    Polarization {
        rectilinearity: 0.9,
        horizontality: 0.2,
        horizontal_energy_fraction: 0.3,
    }
}

const fn growth(horizontal: f64, vertical: f64) -> AmplitudeEvolution {
    AmplitudeEvolution {
        horizontal_growth: horizontal,
        vertical_growth: vertical,
    }
}

#[test]
fn the_placeholder_thresholds_are_declared_unselected() -> Result<(), Box<dyn Error>> {
    let thresholds = thresholds();
    thresholds.validate()?;
    assert_eq!(
        thresholds.basis,
        eew_detect::ThresholdBasis::Unselected,
        "no result computed with these may be reported as tuned"
    );
    Ok(())
}

#[test]
fn a_rectilinearity_threshold_at_or_below_one_half_is_refused() {
    // Planar motion has an analytic rectilinearity of exactly one half, so a
    // threshold there accepts motion sweeping around a plane as linear. Planar
    // horizontal motion is the "horizontal-energy peak" section 5.1 rules out,
    // which makes this configuration check the rule rather than a preference.
    let mut thresholds = thresholds();
    thresholds.minimum_rectilinearity = 0.5;
    assert_eq!(
        thresholds.validate(),
        Err(s_pick::ConfigError::RectilinearityAcceptsPlanarMotion)
    );

    thresholds.minimum_rectilinearity = 0.4;
    assert_eq!(
        thresholds.validate(),
        Err(s_pick::ConfigError::RectilinearityAcceptsPlanarMotion)
    );
}

#[test]
fn a_growth_threshold_at_or_below_one_is_refused() {
    // Growth of one is no growth, which every window has.
    let mut thresholds = thresholds();
    thresholds.minimum_amplitude_growth = 1.0;
    assert_eq!(
        thresholds.validate(),
        Err(s_pick::ConfigError::GrowthNotAboveUnity)
    );
}

#[test]
fn four_agreeing_kinds_of_evidence_declare_an_s() -> Result<(), Box<dyn Error>> {
    let outcome = s_pick::assess(
        &thresholds(),
        true,
        Ok(s_like_motion()),
        Ok(refined()),
        growth(20.0, 4.0),
    );
    let SOutcome::S(support) = outcome else {
        return Err(format!("agreeing evidence did not declare an S: {outcome:?}").into());
    };
    assert_eq!(s_pick::family_of(&outcome), Some(PhaseFamily::S));

    // The record of which evidence was used travels with it, so the pick
    // contract's own check -- that an S is not asserted from a horizontal peak
    // alone -- has something true to verify against.
    assert!(support.evidence.polarization_used);
    assert!(support.evidence.amplitude_evolution_used);
    assert!(support.evidence.vertical_available);
    assert!(support.evidence.horizontal_available);
    Ok(())
}

#[test]
fn a_horizontal_energy_peak_alone_does_not_declare_an_s() {
    // Section 5.1, in the sentence this whole path exists to honour: "A
    // horizontal-energy peak alone is insufficient."
    //
    // Here the energy is overwhelmingly horizontal and it grew a great deal --
    // but the motion sweeps around the horizontal plane rather than along a
    // line in it, so there is no arrival direction to name.
    let planar_horizontal = Polarization {
        // Exactly what circular horizontal motion measures.
        rectilinearity: 0.5,
        horizontality: 0.99,
        horizontal_energy_fraction: 0.99,
    };
    let outcome = s_pick::assess(
        &thresholds(),
        true,
        Ok(planar_horizontal),
        Ok(refined()),
        growth(50.0, 1.0),
    );
    assert!(
        matches!(
            outcome,
            SOutcome::Rejected(SRejected::NotRectilinear { .. })
        ),
        "a horizontal-energy peak was accepted as an S: {outcome:?}"
    );
}

#[test]
fn a_p_like_arrival_is_indeterminate_rather_than_forced_into_a_label() {
    // Linear motion that grew, pointing steeply rather than horizontally, and
    // growing on all components. This path's evidence does not determine the
    // family, and document 08 section 3.2 requires it to say so rather than
    // guess: "Forced P/S labels turn uncertainty into false certainty."
    let outcome = s_pick::assess(
        &thresholds(),
        true,
        Ok(p_like_motion()),
        Ok(refined()),
        growth(8.0, 9.0),
    );
    assert!(
        matches!(outcome, SOutcome::Indeterminate(_)),
        "a P-like arrival was not reported as indeterminate: {outcome:?}"
    );
    assert_eq!(
        s_pick::family_of(&outcome),
        Some(PhaseFamily::Indeterminate)
    );
}

#[test]
fn horizontal_direction_without_horizontal_growth_is_indeterminate() {
    // The motion points horizontally, but every component grew equally. A
    // horizontally polarized noise source looks like this, and so does a P
    // arrival at a site that amplifies horizontals. Requiring both statements
    // to agree is what the four-evidence rule amounts to.
    let outcome = s_pick::assess(
        &thresholds(),
        true,
        Ok(s_like_motion()),
        Ok(refined()),
        growth(10.0, 10.0),
    );
    let SOutcome::Indeterminate(support) = outcome else {
        unreachable!("one agreeing statement was enough to declare an S: {outcome:?}");
    };
    assert!(support.phase_criteria.horizontality.passed);
    assert!(!support.phase_criteria.horizontal_growth_ratio.passed);
}

#[test]
fn horizontal_growth_without_horizontal_direction_is_indeterminate() {
    // The mirror case: the horizontals grew preferentially, but the motion
    // still points steeply. Also not enough on its own.
    let outcome = s_pick::assess(
        &thresholds(),
        true,
        Ok(p_like_motion()),
        Ok(refined()),
        growth(30.0, 3.0),
    );
    let SOutcome::Indeterminate(support) = outcome else {
        unreachable!("one agreeing statement was enough to declare an S: {outcome:?}");
    };
    assert!(!support.phase_criteria.horizontality.passed);
    assert!(support.phase_criteria.horizontal_growth_ratio.passed);
}

#[test]
fn two_components_decline_rather_than_falling_back_to_one_horizontal() {
    // Section 5.1 asks for three-component evidence "where available". Where it
    // is not, this path declines: a single horizontal channel is the
    // horizontal-energy peak the same sentence rules out.
    let outcome = s_pick::assess(
        &thresholds(),
        false,
        Ok(s_like_motion()),
        Ok(refined()),
        growth(20.0, 4.0),
    );
    assert_eq!(outcome, SOutcome::Rejected(SRejected::NotThreeComponent));
    assert_eq!(s_pick::family_of(&outcome), None);
}

#[test]
fn an_unrefined_onset_declines_rather_than_using_the_detector_crossing() {
    // Onset refinement is one of the four kinds of evidence section 5.1 names.
    // Falling back to the detector's crossing would produce a pick this
    // baseline did not actually make, under this baseline's name.
    let outcome = s_pick::assess(
        &thresholds(),
        true,
        Ok(s_like_motion()),
        Err(refine::Refused::MinimumAtWindowEdge),
        growth(20.0, 4.0),
    );
    assert_eq!(
        outcome,
        SOutcome::Rejected(SRejected::OnsetNotRefined {
            detail: refine::Refused::MinimumAtWindowEdge
        })
    );
}

#[test]
fn an_unmeasurable_polarization_declines_and_says_which_way() {
    // Two different situations that a bare `None` would flatten: the window has
    // not filled yet, and the station is not moving. The first will resolve on
    // its own; the second will not.
    for detail in [
        PolarizationUnavailable::Warmup {
            samples_remaining: 40,
        },
        PolarizationUnavailable::NoMotion,
    ] {
        let outcome = s_pick::assess(
            &thresholds(),
            true,
            Err(detail),
            Ok(refined()),
            growth(20.0, 4.0),
        );
        assert_eq!(
            outcome,
            SOutcome::Rejected(SRejected::PolarizationUnavailable { detail })
        );
    }
}

#[test]
fn nothing_arriving_is_rejected_before_any_direction_is_considered() {
    // Perfectly linear, perfectly horizontal, and nothing happened. Ordering
    // matters here: reporting "not rectilinear" for a quiet station would send
    // a reader looking at the wrong thing.
    let outcome = s_pick::assess(
        &thresholds(),
        true,
        Ok(s_like_motion()),
        Ok(refined()),
        growth(1.1, 1.0),
    );
    assert!(
        matches!(outcome, SOutcome::Rejected(SRejected::NoArrival { .. })),
        "a quiet station was rejected for the wrong reason: {outcome:?}"
    );
}

#[test]
fn a_vanished_vertical_does_not_make_the_growth_ratio_meaningless() {
    // A vertical component that dropped to nothing gives an infinite growth
    // ratio. Infinity is a real answer here -- the horizontals grew and the
    // vertical did not -- and it must not become a `NaN` that silently fails
    // every comparison.
    let evolution = growth(20.0, 0.0);
    assert!(evolution.horizontal_growth_ratio().is_infinite());

    let outcome = s_pick::assess(
        &thresholds(),
        true,
        Ok(s_like_motion()),
        Ok(refined()),
        evolution,
    );
    assert!(
        matches!(outcome, SOutcome::S(_)),
        "an infinite growth ratio was not treated as horizontal growth: {outcome:?}"
    );
}

#[test]
fn every_rejection_says_something_different() {
    // The point of the rejection path. If two rejections rendered the same, a
    // consumer counting them could not tell which problem it had.
    let rejections = [
        SRejected::NotThreeComponent,
        SRejected::PolarizationUnavailable {
            detail: PolarizationUnavailable::NoMotion,
        },
        SRejected::OnsetNotRefined {
            detail: refine::Refused::MinimumAtWindowEdge,
        },
        SRejected::NotRectilinear {
            measured: 0.4,
            required: 0.7,
        },
        SRejected::NoArrival {
            measured: 1.1,
            required: 3.0,
        },
    ];
    let rendered: std::collections::BTreeSet<_> = rejections
        .iter()
        .map(|rejection| format!("{rejection:?}"))
        .collect();
    assert_eq!(
        rendered.len(),
        rejections.len(),
        "two rejections are indistinguishable"
    );
}
