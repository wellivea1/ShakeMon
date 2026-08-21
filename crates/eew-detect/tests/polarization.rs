//! Three-component polarization, against motions whose answer is known.
//!
//! A closed-form cubic eigensolver is the kind of thing that is subtly wrong in
//! a way no downstream test notices, so these check it against motions with
//! analytic answers before anything is built on it.
//!
//! The case that matters most is the last one. Planning document 08 section 5.1
//! says "a horizontal-energy peak alone is insufficient" for an S pick, and
//! `circular_horizontal_motion_is_horizontal_but_not_linear` is that sentence as
//! a test: motion confined to the horizontal plane, carrying essentially all the
//! energy, that is nonetheless not an arrival. A measure that reported one
//! number for "horizontal" would call it an S.

use std::error::Error;

use eew_detect::{Covariance, PolarizationUnavailable, Zne};

const RATE_HZ: f64 = 100.0;
const WINDOW_SECONDS: f64 = 1.0;
/// Comfortably longer than the window, so the exponential weighting has settled.
const SAMPLES: usize = 2_000;

fn accumulator() -> Result<Covariance, Box<dyn Error>> {
    Ok(Covariance::new(WINDOW_SECONDS, RATE_HZ)?)
}

/// Deterministic pseudo-noise in [-1, 1).
fn noise(seed: u64) -> impl FnMut() -> f64 {
    let mut state = seed;
    move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let bits = u32::try_from(state >> 33).unwrap_or(u32::MAX);
        f64::from(bits) / f64::from(1_u32 << 31) - 1.0
    }
}

fn close(left: f64, right: f64, tolerance: f64) -> bool {
    (left - right).abs() <= tolerance
}

#[test]
fn motion_along_one_axis_is_linear() -> Result<(), Box<dyn Error>> {
    // Ground moving only up and down. Rectilinear by construction, and not
    // horizontal at all.
    let mut covariance = accumulator()?;
    let mut next = noise(0x1234_5678);
    for _ in 0..SAMPLES {
        let value = next();
        covariance.push(Zne {
            vertical: value,
            north: 0.0,
            east: 0.0,
        });
    }
    let measured = covariance.measure()?;
    assert!(
        measured.rectilinearity > 0.99,
        "vertical-only motion measured {} rectilinearity",
        measured.rectilinearity
    );
    assert!(
        measured.horizontality < 0.01,
        "vertical-only motion measured {} horizontality",
        measured.horizontality
    );
    assert!(measured.horizontal_energy_fraction < 0.01);
    Ok(())
}

#[test]
fn motion_along_a_horizontal_axis_is_linear_and_horizontal() -> Result<(), Box<dyn Error>> {
    let mut covariance = accumulator()?;
    let mut next = noise(0x8765_4321);
    for _ in 0..SAMPLES {
        let value = next();
        covariance.push(Zne {
            vertical: 0.0,
            north: value,
            east: 0.0,
        });
    }
    let measured = covariance.measure()?;
    assert!(measured.rectilinearity > 0.99, "{measured:?}");
    assert!(measured.horizontality > 0.99, "{measured:?}");
    assert!(measured.horizontal_energy_fraction > 0.99, "{measured:?}");
    Ok(())
}

#[test]
fn motion_along_a_diagonal_is_linear_and_partly_horizontal() -> Result<(), Box<dyn Error>> {
    // Equal amplitude on vertical and north. The principal direction is at
    // forty-five degrees, so horizontality should be near one over root two.
    let mut covariance = accumulator()?;
    let mut next = noise(0x0f0f_0f0f);
    for _ in 0..SAMPLES {
        let value = next();
        covariance.push(Zne {
            vertical: value,
            north: value,
            east: 0.0,
        });
    }
    let measured = covariance.measure()?;
    assert!(measured.rectilinearity > 0.99, "{measured:?}");
    assert!(
        close(
            measured.horizontality,
            std::f64::consts::FRAC_1_SQRT_2,
            0.02
        ),
        "a forty-five degree motion measured {} horizontality",
        measured.horizontality
    );
    Ok(())
}

#[test]
fn independent_motion_on_every_axis_has_no_preferred_direction() -> Result<(), Box<dyn Error>> {
    // Three uncorrelated components of equal size. The covariance is close to
    // isotropic, so there is no direction to report and rectilinearity is low.
    let mut covariance = accumulator()?;
    let (mut z, mut n, mut e) = (noise(1), noise(2), noise(3));
    for _ in 0..SAMPLES {
        covariance.push(Zne {
            vertical: z(),
            north: n(),
            east: e(),
        });
    }
    let measured = covariance.measure()?;
    assert!(
        measured.rectilinearity < 0.35,
        "isotropic noise measured {} rectilinearity",
        measured.rectilinearity
    );
    Ok(())
}

#[test]
fn circular_horizontal_motion_is_horizontal_but_not_linear() -> Result<(), Box<dyn Error>> {
    // The case planning document 08 section 5.1 legislates against. All the
    // energy is horizontal, and none of it is an arrival: the motion sweeps
    // around the horizontal plane rather than along a line in it.
    //
    // A single "how horizontal is this" number calls this an S. Two numbers do
    // not, which is why the measure reports both.
    let mut covariance = accumulator()?;
    // Several full cycles inside the averaging window, so the two horizontal
    // eigenvalues come out equal rather than partly elongated by a truncated
    // sweep.
    for index in 0..SAMPLES {
        #[expect(
            clippy::cast_precision_loss,
            reason = "the sample count is a small bounded constant"
        )]
        let angle = index as f64 * 0.5;
        covariance.push(Zne {
            vertical: 0.0,
            north: angle.cos(),
            east: angle.sin(),
        });
    }
    let measured = covariance.measure()?;
    assert!(
        measured.horizontal_energy_fraction > 0.99,
        "circular horizontal motion measured {} horizontal energy",
        measured.horizontal_energy_fraction
    );

    // Planar motion has an analytic rectilinearity of exactly one half: the two
    // in-plane eigenvalues are equal and the third is zero, so
    // `1 - (l2 + l3) / (2 l1)` is `1 - 1/2`. That is not a tuning choice, and it
    // is why any threshold meant to separate linear motion from planar motion
    // has to sit above one half -- a fact the S path depends on.
    assert!(
        close(measured.rectilinearity, 0.5, 0.05),
        "planar motion measured {} rectilinearity, expected one half",
        measured.rectilinearity
    );
    Ok(())
}

#[test]
fn a_still_station_has_no_polarization_rather_than_a_default_one() -> Result<(), Box<dyn Error>> {
    // A covariance of nothing still has a principal direction, and it is
    // arbitrary. Reporting it would give a dead channel a confident azimuth.
    let mut covariance = accumulator()?;
    for _ in 0..SAMPLES {
        covariance.push(Zne {
            vertical: 0.0,
            north: 0.0,
            east: 0.0,
        });
    }
    assert_eq!(covariance.measure(), Err(PolarizationUnavailable::NoMotion));
    Ok(())
}

#[test]
fn polarization_is_unavailable_until_the_window_has_filled() -> Result<(), Box<dyn Error>> {
    let mut covariance = accumulator()?;
    let mut next = noise(7);
    for _ in 0..10 {
        covariance.push(Zne {
            vertical: next(),
            north: next(),
            east: next(),
        });
    }
    // Says how much longer, rather than merely that it is not ready.
    assert_eq!(
        covariance.measure(),
        Err(PolarizationUnavailable::Warmup {
            samples_remaining: 90
        })
    );
    Ok(())
}

#[test]
fn a_reset_discards_the_accumulated_motion() -> Result<(), Box<dyn Error>> {
    let mut covariance = accumulator()?;
    let mut next = noise(11);
    for _ in 0..SAMPLES {
        covariance.push(Zne {
            vertical: next(),
            north: 0.0,
            east: 0.0,
        });
    }
    covariance.measure()?;

    covariance.clear();
    // Back to warming up: a polarization carried across a gap would describe
    // motion from before it.
    assert!(matches!(
        covariance.measure(),
        Err(PolarizationUnavailable::Warmup { .. })
    ));
    Ok(())
}

#[test]
fn a_non_finite_sample_is_ignored_rather_than_poisoning_the_covariance()
-> Result<(), Box<dyn Error>> {
    // One bad sample would otherwise make every subsequent measurement `NaN`,
    // and a detector that went permanently blind after one bad sample would be
    // worse than one that never ran.
    let mut covariance = accumulator()?;
    let mut next = noise(13);
    for index in 0..SAMPLES {
        let value = if index == 500 { f64::NAN } else { next() };
        covariance.push(Zne {
            vertical: value,
            north: 0.0,
            east: 0.0,
        });
    }
    let measured = covariance.measure()?;
    assert!(measured.rectilinearity.is_finite());
    assert!(measured.rectilinearity > 0.99, "{measured:?}");
    Ok(())
}
