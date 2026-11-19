//! The P path and, mostly, its rejection path.
//!
//! Built to the same rule as the S path's tests: the rejections get at least as
//! much attention as the acceptances, because a picker that declares a P
//! whenever it is not sure why not is the failure mode that matters. A wrong
//! pick propagates into association and location, where nothing downstream can
//! tell it from a right one.
//!
//! The pair of paths is tested against each other as well as separately. A P
//! and an S are not two independent yes/no questions: an arrival that satisfied
//! both would mean the thresholds do not separate anything, and that is a
//! property of the two threshold sets rather than of either one.

use std::error::Error;

use eew_detect::{
    AmplitudeEvolution, ArrivalHistory, FirstMotion, POutcome, PRejected, PolarizationUnavailable,
    p_pick::{self, Thresholds},
    pick::{OnsetQuality, PhaseFamily, Polarity},
    polarization::Polarization,
    refine::{self, Refinement},
    s_pick,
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

/// Linear, steeply inclined motion: what a P should look like.
const fn p_like_motion() -> Polarization {
    Polarization {
        rectilinearity: 0.92,
        horizontality: 0.15,
        horizontal_energy_fraction: 0.25,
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

const fn growth(horizontal: f64, vertical: f64) -> AmplitudeEvolution {
    AmplitudeEvolution {
        horizontal_growth: horizontal,
        vertical_growth: vertical,
    }
}

const fn motion(vertical_amplitude: f64, background_amplitude: f64) -> FirstMotion {
    FirstMotion {
        vertical_amplitude,
        background_amplitude,
    }
}

fn assess_first(
    polarization: Polarization,
    evolution: AmplitudeEvolution,
    first_motion: Option<FirstMotion>,
) -> POutcome {
    p_pick::assess(
        &thresholds(),
        true,
        ArrivalHistory::First,
        Ok(polarization),
        Ok(refined()),
        evolution,
        first_motion,
    )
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
fn agreeing_evidence_declares_a_p() -> Result<(), Box<dyn Error>> {
    let outcome = assess_first(p_like_motion(), growth(4.0, 20.0), Some(motion(5.0, 1.0)));
    let POutcome::P(support) = outcome else {
        return Err(format!("agreeing evidence did not declare a P: {outcome:?}").into());
    };
    assert_eq!(p_pick::family_of(&outcome), Some(PhaseFamily::P));
    assert_eq!(support.polarity, Polarity::Up);
    assert!(support.evidence.polarization_used);
    assert!(support.evidence.amplitude_evolution_used);
    Ok(())
}

#[test]
fn a_first_arrival_on_the_vertical_alone_does_not_declare_a_p() {
    // The mirror of "a horizontal-energy peak alone is insufficient". Motion
    // sweeping around a vertical plane has energy overwhelmingly on the
    // vertical and grew a great deal, and still has no arrival direction.
    let planar_vertical = Polarization {
        rectilinearity: 0.5,
        horizontality: 0.01,
        horizontal_energy_fraction: 0.02,
    };
    let outcome = assess_first(planar_vertical, growth(1.0, 50.0), Some(motion(9.0, 1.0)));
    assert!(
        matches!(
            outcome,
            POutcome::Rejected(PRejected::NotRectilinear { .. })
        ),
        "a vertical-energy peak was accepted as a P: {outcome:?}"
    );
}

#[test]
fn an_s_like_arrival_is_indeterminate_rather_than_forced_into_a_label() {
    // Linear motion that grew, pointing horizontally and growing preferentially
    // on the horizontals. This path's evidence does not make it a P, and
    // document 08 section 3.2 requires saying so rather than guessing.
    let outcome = assess_first(s_like_motion(), growth(30.0, 3.0), Some(motion(2.0, 1.0)));
    assert!(
        matches!(outcome, POutcome::Indeterminate(_)),
        "an S-like arrival was not reported as indeterminate: {outcome:?}"
    );
    assert_eq!(
        p_pick::family_of(&outcome),
        Some(PhaseFamily::Indeterminate)
    );
}

#[test]
fn steep_direction_without_vertical_growth_is_indeterminate() {
    // The motion points steeply, but the horizontals outgrew the vertical. One
    // agreeing statement is not enough, exactly as on the S path.
    let outcome = assess_first(p_like_motion(), growth(30.0, 4.0), Some(motion(5.0, 1.0)));
    let POutcome::Indeterminate(support) = outcome else {
        unreachable!("one agreeing statement was enough to declare a P: {outcome:?}");
    };
    assert!(support.phase_criteria.horizontality.passed);
    assert!(!support.phase_criteria.horizontal_growth_ratio.passed);
}

#[test]
fn vertical_growth_without_a_steep_direction_is_indeterminate() {
    let outcome = assess_first(s_like_motion(), growth(4.0, 20.0), Some(motion(5.0, 1.0)));
    let POutcome::Indeterminate(support) = outcome else {
        unreachable!("one agreeing statement was enough to declare a P: {outcome:?}");
    };
    assert!(!support.phase_criteria.horizontality.passed);
    assert!(support.phase_criteria.horizontal_growth_ratio.passed);
}

#[test]
fn a_later_arrival_is_declined_before_its_evidence_is_weighed() {
    // A P is the first arrival. A later one may be a P from a second event, a
    // converted phase, or a coda peak; this evidence does not separate them, so
    // it declines rather than choosing.
    let outcome = p_pick::assess(
        &thresholds(),
        true,
        ArrivalHistory::Subsequent {
            previous_onset_index: 640,
        },
        Ok(p_like_motion()),
        Ok(refined()),
        growth(4.0, 20.0),
        Some(motion(9.0, 1.0)),
    );
    assert_eq!(
        outcome,
        POutcome::Rejected(PRejected::NotFirstArrival {
            previous_onset_index: 640
        })
    );
    assert_eq!(p_pick::family_of(&outcome), None);
}

#[test]
fn two_components_decline_rather_than_reading_the_vertical_alone() {
    let outcome = p_pick::assess(
        &thresholds(),
        false,
        ArrivalHistory::First,
        Ok(p_like_motion()),
        Ok(refined()),
        growth(4.0, 20.0),
        Some(motion(9.0, 1.0)),
    );
    assert_eq!(outcome, POutcome::Rejected(PRejected::NotThreeComponent));
}

#[test]
fn an_unrefined_onset_declines_rather_than_using_the_detector_crossing() {
    let outcome = p_pick::assess(
        &thresholds(),
        true,
        ArrivalHistory::First,
        Ok(p_like_motion()),
        Err(refine::Refused::MinimumAtWindowEdge),
        growth(4.0, 20.0),
        Some(motion(9.0, 1.0)),
    );
    assert_eq!(
        outcome,
        POutcome::Rejected(PRejected::OnsetNotRefined {
            detail: refine::Refused::MinimumAtWindowEdge
        })
    );
}

#[test]
fn an_unmeasurable_polarization_declines_and_says_which_way() {
    for detail in [
        PolarizationUnavailable::Warmup {
            samples_remaining: 40,
        },
        PolarizationUnavailable::NoMotion,
    ] {
        let outcome = p_pick::assess(
            &thresholds(),
            true,
            ArrivalHistory::First,
            Err(detail),
            Ok(refined()),
            growth(4.0, 20.0),
            Some(motion(9.0, 1.0)),
        );
        assert_eq!(
            outcome,
            POutcome::Rejected(PRejected::PolarizationUnavailable { detail })
        );
    }
}

#[test]
fn nothing_arriving_is_rejected_before_any_direction_is_considered() {
    let outcome = assess_first(p_like_motion(), growth(1.0, 1.1), Some(motion(2.0, 1.0)));
    assert!(
        matches!(outcome, POutcome::Rejected(PRejected::NoArrival { .. })),
        "a quiet station was rejected for the wrong reason: {outcome:?}"
    );
}

#[test]
fn a_first_motion_inside_the_noise_is_undetermined_rather_than_guessed()
-> Result<(), Box<dyn Error>> {
    // The sign of a sample barely above the background is the sign of the
    // background. Reporting it would put a fabricated source constraint into
    // every pick from a marginal station.
    let outcome = assess_first(p_like_motion(), growth(4.0, 20.0), Some(motion(1.5, 1.0)));
    let POutcome::P(support) = outcome else {
        return Err(format!("expected a P: {outcome:?}").into());
    };
    assert_eq!(support.polarity, Polarity::Undetermined);
    Ok(())
}

#[test]
fn a_downward_first_motion_is_reported_as_such() -> Result<(), Box<dyn Error>> {
    let outcome = assess_first(p_like_motion(), growth(4.0, 20.0), Some(motion(-7.0, 1.0)));
    let POutcome::P(support) = outcome else {
        return Err(format!("expected a P: {outcome:?}").into());
    };
    assert_eq!(support.polarity, Polarity::Down);
    Ok(())
}

#[test]
fn no_first_motion_measurement_is_undetermined_rather_than_absent() -> Result<(), Box<dyn Error>> {
    // `Undetermined` says the method looked; there is no way to express "did
    // not look" on a path whose whole point is to look.
    let outcome = assess_first(p_like_motion(), growth(4.0, 20.0), None);
    let POutcome::P(support) = outcome else {
        return Err(format!("expected a P: {outcome:?}").into());
    };
    assert_eq!(support.polarity, Polarity::Undetermined);
    Ok(())
}

#[test]
fn a_horizontality_maximum_of_one_is_refused() {
    // A maximum of one accepts every direction including the horizontal plane,
    // which is the S path's evidence. The two paths would then both accept the
    // same arrival.
    let mut thresholds = thresholds();
    thresholds.maximum_horizontality = 1.0;
    assert_eq!(
        thresholds.validate(),
        Err(p_pick::ConfigError::HorizontalityAcceptsEveryDirection)
    );
}

#[test]
fn a_growth_ratio_maximum_of_one_is_refused() {
    let mut thresholds = thresholds();
    thresholds.maximum_horizontal_growth_ratio = 1.0;
    assert_eq!(
        thresholds.validate(),
        Err(p_pick::ConfigError::GrowthRatioAcceptsShearMotion)
    );
}

#[test]
fn a_polarity_ratio_of_one_is_refused() {
    let mut thresholds = thresholds();
    thresholds.minimum_polarity_amplitude_ratio = 1.0;
    assert_eq!(
        thresholds.validate(),
        Err(p_pick::ConfigError::PolarityRatioAcceptsNoise)
    );
}

#[test]
fn no_arrival_can_satisfy_both_paths_at_once() -> Result<(), Box<dyn Error>> {
    // The property that makes the pair of paths mean something. If one arrival
    // could be declared both a P and an S, the two threshold sets would not be
    // separating anything, and each path's individual tests could still pass.
    //
    // Swept across the whole measurable range rather than at a few points,
    // because the failure would be a narrow overlap between two boundaries.
    let p_thresholds = Thresholds::unselected();
    let s_thresholds = s_pick::Thresholds::unselected();
    p_thresholds.validate()?;
    s_thresholds.validate()?;

    for horizontality_step in 0..=20 {
        for ratio_step in 0..=20 {
            let horizontality = f64::from(horizontality_step) / 20.0;
            // A geometric sweep of the growth ratio from 1/16 to 16.
            let ratio = 2.0_f64.powf(f64::from(ratio_step) / 2.5 - 4.0);
            let polarization = Polarization {
                rectilinearity: 0.95,
                horizontality,
                horizontal_energy_fraction: horizontality,
            };
            let evolution = growth(20.0 * ratio, 20.0);

            let p = p_pick::assess(
                &p_thresholds,
                true,
                ArrivalHistory::First,
                Ok(polarization),
                Ok(refined()),
                evolution,
                Some(motion(9.0, 1.0)),
            );
            let s = s_pick::assess(
                &s_thresholds,
                true,
                Ok(polarization),
                Ok(refined()),
                evolution,
            );
            let declared_p = matches!(p, POutcome::P(_));
            let declared_s = matches!(s, s_pick::Outcome::S(_));
            assert!(
                !(declared_p && declared_s),
                "one arrival was declared both P and S at horizontality {horizontality}, \
                 growth ratio {ratio}"
            );
        }
    }
    Ok(())
}

#[test]
fn the_sweep_reaches_both_declarations_so_it_is_not_vacuous() -> Result<(), Box<dyn Error>> {
    // Without this, the test above would pass on two paths that never declare
    // anything at all.
    let p = assess_first(p_like_motion(), growth(4.0, 20.0), Some(motion(9.0, 1.0)));
    assert!(matches!(p, POutcome::P(_)));
    let s = s_pick::assess(
        &s_pick::Thresholds::unselected(),
        true,
        Ok(s_like_motion()),
        Ok(refined()),
        growth(20.0, 4.0),
    );
    assert!(matches!(s, s_pick::Outcome::S(_)));
    Ok(())
}

#[test]
fn every_rejection_says_something_different() {
    let rejections = [
        PRejected::NotThreeComponent,
        PRejected::PolarizationUnavailable {
            detail: PolarizationUnavailable::NoMotion,
        },
        PRejected::OnsetNotRefined {
            detail: refine::Refused::MinimumAtWindowEdge,
        },
        PRejected::NotRectilinear {
            measured: 0.4,
            required: 0.7,
        },
        PRejected::NoArrival {
            measured: 1.1,
            required: 3.0,
        },
        PRejected::NotFirstArrival {
            previous_onset_index: 12,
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
