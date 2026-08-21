//! Three-component polarization, from a bounded covariance.
//!
//! Planning document 08 section 5.1, on S picking: "use three-component
//! evidence where available. A reproducible baseline should combine amplitude
//! evolution, polarization/component evidence, onset refinement, and an
//! explicit rejection path. **A horizontal-energy peak alone is
//! insufficient.**"
//!
//! This is the polarization half of that. Ground motion over a short window is
//! summarized by the covariance of its three components; the eigenvalues of
//! that matrix say how linear the motion is, and the principal eigenvector says
//! which way it points. A P arrival is close to linear along the direction of
//! propagation, which at a nearby station is steeply inclined; an S arrival is
//! close to linear in a plane perpendicular to it, which reads as predominantly
//! horizontal.
//!
//! That is a statement about typical behaviour, not a law, and nothing here
//! treats it as one. What the measures below produce is evidence, weighed
//! against the other three kinds in `s_pick`, with a rejection path for the
//! cases where they disagree.
//!
//! ## Bounded, and exactly so
//!
//! The covariance accumulates in six running sums plus three means. No samples
//! are retained, so the state is nine scalars regardless of window length, and
//! section 5.1 property 4 holds for the same reason it does in the detectors.
//!
//! ## On the eigensolver
//!
//! The 3×3 symmetric eigenvalue problem has a closed form, so there is no
//! iteration to converge, no tolerance to tune, and no dependency to audit.
//! It is written out here rather than pulled in.

use serde::Serialize;

/// One three-component sample, in canonical orientation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zne {
    pub vertical: f64,
    pub north: f64,
    pub east: f64,
}

/// A bounded covariance accumulator over three components.
///
/// Exponentially weighted rather than a sliding window: a sliding window needs
/// the samples to remove them again, and retaining samples is what property 4
/// is about. The weighting makes "the last second or so" precise enough for a
/// polarization estimate without a buffer.
#[derive(Clone, Copy, Debug)]
pub struct Covariance {
    alpha: f64,
    mean: [f64; 3],
    /// Upper triangle of the second-moment matrix, row-major: zz, zn, ze, nn,
    /// ne, ee.
    moments: [f64; 6],
    samples: u64,
    warmup: u64,
}

impl Covariance {
    /// Builds an accumulator with the given time constant.
    ///
    /// # Errors
    ///
    /// Returns [`Unavailable`] when the constant or rate is unusable.
    pub fn new(seconds: f64, sample_rate_hz: f64) -> Result<Self, Unavailable> {
        if !seconds.is_finite() || seconds <= 0.0 {
            return Err(Unavailable::UnusableWindow);
        }
        if !sample_rate_hz.is_finite() || sample_rate_hz <= 0.0 {
            return Err(Unavailable::UnusableWindow);
        }
        let span = (seconds * sample_rate_hz).max(1.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a validated positive duration at a validated positive rate"
        )]
        let warmup = span.ceil() as u64;
        Ok(Self {
            alpha: 1.0 / span,
            mean: [0.0; 3],
            moments: [0.0; 6],
            samples: 0,
            warmup,
        })
    }

    /// Discards everything accumulated.
    pub const fn clear(&mut self) {
        self.mean = [0.0; 3];
        self.moments = [0.0; 6];
        self.samples = 0;
    }

    /// Records one three-component sample.
    pub fn push(&mut self, sample: Zne) {
        let values = [sample.vertical, sample.north, sample.east];
        if !values.iter().all(|value| value.is_finite()) {
            return;
        }
        self.samples = self.samples.saturating_add(1);
        for (mean, value) in self.mean.iter_mut().zip(values) {
            *mean += self.alpha * (value - *mean);
        }
        let products = [
            values[0] * values[0],
            values[0] * values[1],
            values[0] * values[2],
            values[1] * values[1],
            values[1] * values[2],
            values[2] * values[2],
        ];
        for (moment, product) in self.moments.iter_mut().zip(products) {
            *moment += self.alpha * (product - *moment);
        }
    }

    /// The polarization of the motion accumulated so far.
    ///
    /// # Errors
    ///
    /// Returns [`Unavailable`] when there is not enough motion to
    /// describe. Refusing is the point: a covariance of near-nothing has a
    /// principal direction, and it is noise.
    pub fn measure(&self) -> Result<Polarization, Unavailable> {
        if self.samples < self.warmup {
            return Err(Unavailable::Warmup {
                samples_remaining: u32::try_from(self.warmup.saturating_sub(self.samples))
                    .unwrap_or(u32::MAX),
            });
        }
        // Central moments: E[xy] - E[x]E[y].
        let [zz, zn, ze, nn, ne, ee] = self.moments;
        let matrix = [
            self.mean[0].mul_add(-self.mean[0], zz),
            self.mean[0].mul_add(-self.mean[1], zn),
            self.mean[0].mul_add(-self.mean[2], ze),
            self.mean[1].mul_add(-self.mean[1], nn),
            self.mean[1].mul_add(-self.mean[2], ne),
            self.mean[2].mul_add(-self.mean[2], ee),
        ];
        let trace = matrix[0] + matrix[3] + matrix[5];
        if !trace.is_finite() || trace <= 0.0 {
            return Err(Unavailable::NoMotion);
        }

        let eigenvalues = symmetric_eigenvalues(matrix)?;
        let [largest, middle, smallest] = eigenvalues;
        if largest <= 0.0 {
            return Err(Unavailable::NoMotion);
        }

        // Rectilinearity: one for motion along a single line, zero for motion
        // with no preferred direction at all.
        let rectilinearity = 1.0 - (middle + smallest) / (2.0 * largest);
        let direction = principal_direction(matrix, largest)?;

        // How much of the principal direction is horizontal. One is motion in
        // the horizontal plane; zero is straight up and down.
        let horizontal = direction[1].hypot(direction[2]);
        let vertical = direction[0].abs();
        let horizontality = if horizontal + vertical > 0.0 {
            horizontal / horizontal.hypot(vertical)
        } else {
            return Err(Unavailable::NoMotion);
        };

        // Energy split, which is a different statement from direction: a
        // station can have most of its energy on the horizontals while the
        // motion is not linear at all.
        let horizontal_energy = matrix[3] + matrix[5];
        let vertical_energy = matrix[0];
        let horizontal_fraction = if trace > 0.0 {
            horizontal_energy / (horizontal_energy + vertical_energy).max(f64::MIN_POSITIVE)
        } else {
            return Err(Unavailable::NoMotion);
        };

        for value in [rectilinearity, horizontality, horizontal_fraction] {
            if !value.is_finite() {
                return Err(Unavailable::NoMotion);
            }
        }
        Ok(Polarization {
            rectilinearity: rectilinearity.clamp(0.0, 1.0),
            horizontality: horizontality.clamp(0.0, 1.0),
            horizontal_energy_fraction: horizontal_fraction.clamp(0.0, 1.0),
        })
    }
}

/// What the motion looks like over the accumulated window.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Polarization {
    /// One for motion along a single line, zero for no preferred direction.
    pub rectilinearity: f64,
    /// How horizontal the principal direction is: one in the horizontal plane,
    /// zero straight up and down.
    pub horizontality: f64,
    /// The fraction of energy on the horizontal components.
    ///
    /// Deliberately separate from [`Self::horizontality`]. A station can have
    /// most of its energy on the horizontals while the motion is not linear at
    /// all, and treating the two as one number is how a horizontal-energy peak
    /// alone comes to look like evidence of an S arrival.
    pub horizontal_energy_fraction: f64,
}

/// Why a polarization could not be measured.
///
/// Data rather than a fault: it is not an error in the program that a quiet
/// station has no principal direction, and the S path treats each of these as a
/// stated reason for not declaring a phase.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, thiserror::Error)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Unavailable {
    /// The accumulator has not run long enough to describe anything.
    #[error("the polarization window needs {samples_remaining} more sample(s)")]
    Warmup { samples_remaining: u32 },
    /// There is not enough motion to have a direction.
    #[error("there is not enough motion to have a direction")]
    NoMotion,
    /// The window or rate could not produce an accumulator.
    #[error("the polarization window or sample rate is not usable")]
    UnusableWindow,
}

/// Eigenvalues of a symmetric 3x3 matrix, largest first.
///
/// Closed form via the trigonometric solution of the characteristic cubic. No
/// iteration, so no tolerance to tune and no convergence to fail.
///
/// `matrix` is the upper triangle, row-major: `[a00, a01, a02, a11, a12, a22]`.
fn symmetric_eigenvalues(matrix: [f64; 6]) -> Result<[f64; 3], Unavailable> {
    let [a00, a01, a02, a11, a12, a22] = matrix;
    let trace = a00 + a11 + a22;
    let mean = trace / 3.0;

    // The deviatoric part, whose eigenvalues are the originals less the mean.
    let (b00, b11, b22) = (a00 - mean, a11 - mean, a22 - mean);
    let second_invariant = a01.mul_add(
        a01,
        a02.mul_add(
            a02,
            a12.mul_add(a12, (b00 * b00 + b11 * b11 + b22 * b22) / 2.0),
        ),
    );
    let scale = (second_invariant / 3.0).sqrt();
    if !scale.is_finite() || scale <= 0.0 {
        // Isotropic: every direction is principal, so there is no polarization
        // to report.
        return Ok([mean, mean, mean]);
    }

    let determinant = b00.mul_add(
        b11.mul_add(b22, -(a12 * a12)),
        a01.mul_add(
            -a01.mul_add(b22, -(a02 * a12)),
            a02 * a01.mul_add(a12, -(b11 * a02)),
        ),
    );
    let normalized = (determinant / (2.0 * scale * scale * scale)).clamp(-1.0, 1.0);
    let angle = normalized.acos() / 3.0;

    let largest = mean + 2.0 * scale * angle.cos();
    let smallest = mean + 2.0 * scale * (angle - 2.0 * std::f64::consts::FRAC_PI_3 * 2.0).cos();
    let middle = trace - largest - smallest;
    if ![largest, middle, smallest].iter().all(|v| v.is_finite()) {
        return Err(Unavailable::NoMotion);
    }
    let mut sorted = [largest, middle, smallest];
    sorted.sort_by(|left, right| right.total_cmp(left));
    Ok(sorted)
}

/// The principal eigenvector, normalized.
///
/// For a symmetric matrix, the columns of `(A - λ2 I)(A - λ3 I)` are multiples
/// of the eigenvector for λ1. Rather than compute the other two eigenvalues,
/// this uses the equivalent and simpler route: the null space of `A - λ1 I`,
/// found as a cross product of two of its rows. The longest cross product is
/// taken, which is the numerically best-conditioned of the three.
fn principal_direction(matrix: [f64; 6], largest: f64) -> Result<[f64; 3], Unavailable> {
    let [a00, a01, a02, a11, a12, a22] = matrix;
    let rows = [
        [a00 - largest, a01, a02],
        [a01, a11 - largest, a12],
        [a02, a12, a22 - largest],
    ];
    let pairs = [(0, 1), (0, 2), (1, 2)];
    let mut best: Option<([f64; 3], f64)> = None;
    for (left, right) in pairs {
        let candidate = cross(rows[left], rows[right]);
        let length = candidate
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if length.is_finite() && best.is_none_or(|(_, best_length)| length > best_length) {
            best = Some((candidate, length));
        }
    }
    let (vector, length) = best.ok_or(Unavailable::NoMotion)?;
    if length <= 0.0 || !length.is_finite() {
        return Err(Unavailable::NoMotion);
    }
    Ok([vector[0] / length, vector[1] / length, vector[2] / length])
}

const fn cross(left: [f64; 3], right: [f64; 3]) -> [f64; 3] {
    [
        left[1] * right[2] - left[2] * right[1],
        left[2] * right[0] - left[0] * right[2],
        left[0] * right[1] - left[1] * right[0],
    ]
}
