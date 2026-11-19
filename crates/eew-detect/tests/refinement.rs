//! Bounded AIC onset refinement, against signals whose onset is known exactly.
//!
//! Planning document 08 section 5.1 asks for "one transparent onset-refinement
//! path" and states that "post-onset samples consumed by refinement are
//! observation wait". Both are tested here.
//!
//! The refusals get as much attention as the successes, for the reason the
//! module says: AIC has a minimum on pure noise too. A refiner that always
//! answers moves a perfectly good detector onset onto a meaningless sample, and
//! does it silently.

use std::error::Error;

use eew_detect::{
    pick::OnsetQuality,
    refine::{Config, Refused, Window, WindowPosition},
};

const RATE_HZ: f64 = 100.0;

fn window() -> Result<Window, Box<dyn Error>> {
    Ok(Window::new(&Config::unselected(), RATE_HZ)?)
}

#[test]
fn impossible_scored_capacity_is_terminal_in_both_window_modes() -> Result<(), Box<dyn Error>> {
    for (position, maximum) in [
        (WindowPosition::LatestRetained, 38),
        (WindowPosition::CrossingAligned, 39),
    ] {
        let mut config = Config::unselected();
        config.window_position = position;
        let mut window = Window::new(&config, 25.0)?;
        let refused = Err(Refused::InsufficientWindowCapacity {
            maximum,
            required: 41,
        });
        assert_eq!(window.refine(&config, 50), refused);
        for index in 0..=63_u32 {
            window.push(u64::from(index), f64::from(index));
        }
        assert_eq!(window.refine(&config, 50), refused);
        config.minimum_segment_samples = usize::MAX;
        assert_eq!(
            window.refine(&config, 50),
            Err(Refused::InsufficientWindowCapacity {
                maximum,
                required: usize::MAX,
            })
        );
    }
    Ok(())
}

/// Deterministic pseudo-noise in [-1, 1).
fn noise(seed: u64, count: usize) -> Vec<f64> {
    let mut state = seed;
    (0..count)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let bits = u32::try_from(state >> 33).unwrap_or(u32::MAX);
            f64::from(bits) / f64::from(1_u32 << 31) - 1.0
        })
        .collect()
}

/// Quiet noise, then loud noise, with the onset at a known index.
fn step(onset: usize, total: usize, amplitude: f64) -> Vec<f64> {
    let mut values = noise(0x51F0_1234, total);
    for value in values.iter_mut().skip(onset) {
        *value *= amplitude;
    }
    values
}

/// Feeds samples in and returns the window, with absolute indices from zero.
fn feed(window: &mut Window, samples: &[f64]) {
    for (index, value) in samples.iter().enumerate() {
        window.push(u64::try_from(index).unwrap_or(u64::MAX), *value);
    }
}

#[test]
fn the_window_is_bounded_and_says_how_large_it_is() -> Result<(), Box<dyn Error>> {
    // Section 5.1 property 4 in the one place it cannot mean O(1): refinement
    // needs samples on both sides of an onset. What it can mean is that the
    // retention is fixed at construction and stated.
    let window = window()?;
    let config = Config::unselected();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the placeholder configuration's durations are small constants"
    )]
    let expected = ((config.pre_seconds + config.post_seconds) * RATE_HZ).ceil() as usize;
    assert_eq!(window.capacity(), expected);

    let (pre, post) = window.capacities();
    assert_eq!(pre, 100);
    assert_eq!(post, 50);

    // And it does not grow, however much is pushed through it.
    let mut window = window;
    feed(&mut window, &noise(1, 50_000));
    assert_eq!(window.capacity(), expected);
    Ok(())
}

#[test]
fn a_known_onset_is_located_near_where_it_actually_is() -> Result<(), Box<dyn Error>> {
    // The onset is at sample 1000. A detector would have crossed some samples
    // later, once the signal was unmistakable; refinement is asked to find the
    // change itself.
    let onset = 1_000_usize;
    let samples = step(onset, 1_120, 25.0);
    let mut window = window()?;
    feed(&mut window, &samples);

    // The detector's crossing, a little after the true onset.
    let crossing = u64::try_from(onset + 20)?;
    let refinement = window.refine(&Config::unselected(), crossing)?;

    let error = i64::try_from(refinement.onset_index)? - i64::try_from(onset)?;
    assert!(
        error.abs() <= 5,
        "the refined onset was {error} samples from the true one"
    );
    assert!(
        refinement.shift_samples < 0,
        "refinement moved the onset later, which is backwards"
    );
    assert!(refinement.variance_ratio > 1.0);
    Ok(())
}

#[test]
fn refinement_moves_the_onset_earlier_than_the_detector_saw_it() -> Result<(), Box<dyn Error>> {
    // The whole reason to refine. A detector triggers once a signal is
    // unmistakable, which is after it began, so the refined onset should be
    // earlier and the shift negative.
    let onset = 1_000_usize;
    let samples = step(onset, 1_120, 25.0);
    let mut window = window()?;
    feed(&mut window, &samples);

    let crossing = u64::try_from(onset + 30)?;
    let refinement = window.refine(&Config::unselected(), crossing)?;
    assert!(
        refinement.shift_samples <= -20,
        "a crossing 30 samples late refined by only {}",
        refinement.shift_samples
    );
    Ok(())
}

#[test]
fn post_onset_samples_are_reported_as_observation_wait() -> Result<(), Box<dyn Error>> {
    // Section 5.1: "Post-onset samples consumed by refinement are observation
    // wait." Reported rather than absorbed, so a caller does not record them as
    // compute and make the pick look faster than it was.
    let onset = 1_000_usize;
    let samples = step(onset, 1_120, 25.0);
    let mut window = window()?;
    feed(&mut window, &samples);

    let crossing = u64::try_from(onset + 20)?;
    let refinement = window.refine(&Config::unselected(), crossing)?;
    let latest = u64::try_from(samples.len() - 1)?;
    assert_eq!(refinement.observation_wait_samples, latest - crossing);
    assert!(
        refinement.observation_wait_samples >= 50,
        "at least the configured post-window"
    );
    Ok(())
}

#[test]
fn crossing_aligned_refinement_scores_the_same_samples_with_frame_overhang()
-> Result<(), Box<dyn Error>> {
    let mut config = Config::unselected();
    config.window_position = WindowPosition::CrossingAligned;
    let crossing = 1_020;
    let mut samples = step(1_000, 1_172, 25.0);
    let mut early = Window::new(&config, RATE_HZ)?;
    feed(&mut early, &samples[..1_071]);
    let mut early_score = None;
    let early_pick =
        early.refine_with_assessment(&config, crossing, |score| early_score = Some(score))?;
    let score = early_score.ok_or("missing scored window")?;
    assert_eq!((score.first_index, score.last_index), (920, 1_070));
    assert_eq!(early_pick.observation_wait_samples, 50);
    assert_eq!(score.winning_index, early_pick.onset_index);

    samples[1_071..].fill(-10_000.0);
    let mut delayed = Window::new(&config, RATE_HZ)?;
    feed(&mut delayed, &samples[..1_141]);
    let mut delayed_score = None;
    let delayed_pick =
        delayed.refine_with_assessment(&config, crossing, |score| delayed_score = Some(score))?;
    assert_eq!(delayed_score, early_score);
    assert_eq!(delayed_pick, early_pick);

    feed(&mut delayed, &samples);
    assert_eq!(
        delayed.refine(&config, crossing),
        Err(Refused::LeftContextUnavailable {
            have: 99,
            need: 100
        })
    );
    Ok(())
}

#[test]
fn crossing_aligned_refinement_refuses_either_scored_endpoint() -> Result<(), Box<dyn Error>> {
    let mut config = Config::unselected();
    config.window_position = WindowPosition::CrossingAligned;
    let crossing = 1_020;
    for (onset, expected_split) in [(941, 940), (1_051, 1_050)] {
        let values = (0..1_071)
            .map(|index| {
                let sign = if index % 2 == 0 { 1.0 } else { -1.0 };
                if index < onset { sign } else { 25.0 * sign }
            })
            .collect::<Vec<_>>();
        let mut window = Window::new(&config, RATE_HZ)?;
        feed(&mut window, &values);
        let mut scored = None;
        let outcome =
            window.refine_with_assessment(&config, crossing, |review| scored = Some(review));
        assert_eq!(outcome, Err(Refused::MinimumAtWindowEdge));
        assert_eq!(
            scored.ok_or("missing scored window")?.winning_index,
            expected_split
        );
    }
    Ok(())
}

#[test]
fn refinement_waits_rather_than_guessing_before_the_window_has_filled() -> Result<(), Box<dyn Error>>
{
    // Until the post-onset samples exist there is nothing to compare against.
    // Saying how many are missing is more useful than an early guess.
    let onset = 1_000_usize;
    // Only ten samples past the crossing, against a fifty-sample requirement.
    let samples = step(onset, onset + 10, 25.0);
    let mut window = window()?;
    feed(&mut window, &samples);

    let refused = window
        .refine(&Config::unselected(), u64::try_from(onset)?)
        .expect_err("an incomplete window cannot be refined");
    assert_eq!(refused, Refused::WindowIncomplete { have: 9, need: 50 });
    Ok(())
}

#[test]
fn pure_noise_is_refused_rather_than_given_an_onset() -> Result<(), Box<dyn Error>> {
    // The refusal that matters most. AIC has a minimum on stationary noise, and
    // returning it would attach a confident onset to a sample where nothing
    // happened.
    let samples = noise(0xABCD, 1_120);
    let mut window = window()?;
    feed(&mut window, &samples);

    let refused = window
        .refine(&Config::unselected(), 1_000)
        .expect_err("stationary noise has no onset to find");
    assert!(
        matches!(
            refused,
            Refused::InsufficientSeparation { .. } | Refused::MinimumAtWindowEdge
        ),
        "noise produced {refused:?} rather than a refusal about separation"
    );
    Ok(())
}

#[test]
fn a_silent_channel_is_refused_rather_than_refined() -> Result<(), Box<dyn Error>> {
    // Constant samples have no variance on either side of any split, so every
    // AIC term is a logarithm of zero. Refusing is the only honest answer.
    let mut window = window()?;
    feed(&mut window, &vec![0.0; 1_120]);

    let refused = window
        .refine(&Config::unselected(), 1_000)
        .expect_err("a silent channel has no onset");
    assert_eq!(refused, Refused::DegenerateVariance);
    Ok(())
}

#[test]
fn a_configuration_that_could_not_refine_is_refused_rather_than_run() {
    let mut config = Config::unselected();
    config.pre_seconds = 0.0;
    assert!(Window::new(&config, RATE_HZ).is_err());

    let mut config = Config::unselected();
    config.post_seconds = 0.0;
    assert!(Window::new(&config, RATE_HZ).is_err());

    // A ratio of one accepts a window with no change in it, which is every
    // window.
    let mut config = Config::unselected();
    config.minimum_variance_ratio = 1.0;
    assert!(Window::new(&config, RATE_HZ).is_err());
}

#[test]
fn a_sharper_onset_is_reported_as_more_impulsive() -> Result<(), Box<dyn Error>> {
    // A step is about as impulsive as a synthetic onset gets. The category is
    // reported rather than the criterion's own number, because that number's
    // units are the criterion's and not seismology's.
    let onset = 1_000_usize;
    let samples = step(onset, 1_120, 60.0);
    let mut window = window()?;
    feed(&mut window, &samples);

    let refinement = window.refine(&Config::unselected(), u64::try_from(onset + 20)?)?;
    assert_eq!(refinement.quality, OnsetQuality::Impulsive);
    Ok(())
}

#[test]
fn a_reset_window_refuses_until_it_has_filled_again() -> Result<(), Box<dyn Error>> {
    // Retaining samples across a gap would refine an onset using signal from
    // before the discontinuity.
    let onset = 1_000_usize;
    let samples = step(onset, 1_120, 25.0);
    let mut window = window()?;
    feed(&mut window, &samples);
    window.refine(&Config::unselected(), u64::try_from(onset + 20)?)?;

    window.clear();
    let refused = window
        .refine(&Config::unselected(), u64::try_from(onset + 20)?)
        .expect_err("a cleared window has nothing to refine with");
    assert!(matches!(refused, Refused::WindowIncomplete { .. }));
    Ok(())
}
