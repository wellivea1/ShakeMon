//! Bounded AIC onset refinement.
//!
//! Planning document 08 section 5.1: "Use one transparent onset-refinement path
//! such as bounded AR-AIC or a registered change-point method. Post-onset
//! samples consumed by refinement are observation wait."
//!
//! Both halves of that sentence are implemented here. The method is Akaike's
//! information criterion applied directly to the trace (Maeda's formulation),
//! which is the transparent end of the AR-AIC family: no autoregressive model
//! is fitted, so there is no model order to choose and nothing to tune. The
//! post-onset samples are counted and returned, so a caller can put them where
//! they belong -- in observation wait, not in compute.
//!
//! ## On bounded state
//!
//! A detector holds O(1) state; a refiner cannot. Deciding *where* an onset was
//! requires looking at samples on both sides of it, so a window has to be
//! retained. What section 5.1 property 4 requires is that the retention be
//! bounded, and it is: [`Window`] is a fixed-size ring allocated once from the
//! configuration and never grown. The cost is stated rather than hidden, and it
//! does not depend on how long the detector has been running or on what it has
//! seen.
//!
//! ## What refinement is not
//!
//! It does not decide that an arrival happened. It is given a candidate's first
//! crossing and asked where, within a window around it, the signal actually
//! changed. Asked about noise it will still return an answer, because AIC always
//! has a minimum -- which is why the refusals below matter more than the
//! successes.

use serde::{Deserialize, Serialize};

use crate::{detector::ThresholdBasis, pick::OnsetQuality};

/// The refinement method's identity, as it appears on a pick.
pub const METHOD: &str = "aic-maeda";
/// This implementation's version.
pub const METHOD_VERSION: &str = "eew-detect/aic-maeda/1";
const CROSSING_ALIGNED_METHOD_VERSION: &str = "eew-detect/aic-maeda/2";

/// Which samples the AIC decision scores once right context is available.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowPosition {
    #[default]
    LatestRetained,
    CrossingAligned,
}

impl WindowPosition {
    fn is_latest(&self) -> bool {
        *self == Self::LatestRetained
    }

    #[must_use]
    pub const fn method_version(self) -> &'static str {
        match self {
            Self::LatestRetained => METHOD_VERSION,
            Self::CrossingAligned => CROSSING_ALIGNED_METHOD_VERSION,
        }
    }
}

/// How much signal to look at, and how it was chosen.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Config {
    /// Signal retained before the candidate's first crossing.
    ///
    /// The refined onset is usually *earlier* than the crossing: a detector
    /// triggers once a signal is unmistakable, which is after it began. Without
    /// samples before the crossing there is nothing earlier to find.
    pub pre_seconds: f64,
    /// Signal required after the first crossing before refining.
    ///
    /// This is observation wait. Every sample of it is time the pick does not
    /// exist, and it is reported rather than absorbed.
    pub post_seconds: f64,
    /// Smallest usable variance ratio between the two segments.
    ///
    /// Below it the window has no change in it to find, and an AIC minimum is
    /// just the lowest point of a flat curve.
    pub minimum_variance_ratio: f64,
    /// Smallest segment either side of a candidate split.
    ///
    /// A variance estimated from two samples is not a variance, and the
    /// criterion is happy to exploit that: unconstrained, its minimum lands
    /// wherever two adjacent samples happen to be close together, which on
    /// stationary noise produced a variance ratio of nearly nine hundred and an
    /// onset that was pure artifact. Splits that would leave either side
    /// shorter than this are not scored at all.
    pub minimum_segment_samples: usize,
    /// How these values were arrived at.
    pub basis: ThresholdBasis,
    pub version: String,
    /// Use an exact crossing-relative interval with one second of spare retention.
    #[serde(skip_serializing_if = "WindowPosition::is_latest")]
    pub window_position: WindowPosition,
}

impl Config {
    /// Placeholder values, declared as such.
    #[must_use]
    pub fn unselected() -> Self {
        Self {
            pre_seconds: 1.0,
            post_seconds: 0.5,
            minimum_variance_ratio: 2.0,
            minimum_segment_samples: 20,
            basis: ThresholdBasis::Unselected,
            version: "unselected/1".to_owned(),
            window_position: WindowPosition::LatestRetained,
        }
    }

    /// Whether this configuration can run at all.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when a window would leave nothing to refine.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.pre_seconds.is_finite() || self.pre_seconds <= 0.0 {
            return Err(ConfigError::UnusableWindow);
        }
        if !self.post_seconds.is_finite() || self.post_seconds <= 0.0 {
            return Err(ConfigError::UnusableWindow);
        }
        if !self.minimum_variance_ratio.is_finite() || self.minimum_variance_ratio <= 1.0 {
            // A ratio of one accepts a window with no change in it, which is
            // every window.
            return Err(ConfigError::UnusableVarianceRatio);
        }
        if self.minimum_segment_samples < 2 {
            // Below two there is no variance at all; at two there is one that
            // means nothing. Either way the criterion would be scoring noise.
            return Err(ConfigError::SegmentTooShortToEstimateVariance);
        }
        Ok(())
    }
}

/// Why a configuration was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigError {
    #[error("a refinement window is not a usable positive duration")]
    UnusableWindow,
    #[error("the minimum variance ratio must exceed one")]
    UnusableVarianceRatio,
    #[error("a segment shorter than two samples has no variance to estimate")]
    SegmentTooShortToEstimateVariance,
}

/// A refined onset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Refinement {
    /// The refined onset, as an absolute sample index.
    pub onset_index: u64,
    /// How far it moved from the candidate's first crossing.
    ///
    /// Negative means earlier, which is the usual direction and the reason
    /// refinement is worth doing.
    pub shift_samples: i64,
    /// How sharply the criterion picked it.
    pub quality: OnsetQuality,
    /// Post-onset samples consumed to reach this answer.
    ///
    /// Observation wait, per section 5.1. Reported so a caller does not record
    /// it as compute, which would make the pick look faster than it was.
    pub observation_wait_samples: u64,
    /// The separation between the two segments the onset divides, as a variance
    /// ratio. Retained because it is what the refusal threshold is applied to.
    pub variance_ratio: f64,
}

/// Exact sample indices and winning statistic used by a scored window.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct ScoredWindow {
    pub first_index: u64,
    pub last_index: u64,
    pub first_search_index: u64,
    pub last_search_index: u64,
    pub winning_index: u64,
    pub criterion: f64,
    pub before_variance: f64,
    pub following_variance: f64,
    /// Criterion, before variance and following variance.
    pub numeric_bits_le: [[u8; 8]; 3],
}

/// Why refinement produced nothing.
///
/// A first-class outcome, not an error. Section 5.1's transparency requirement
/// is not met by a refiner that always answers: AIC has a minimum on pure noise
/// too, and returning it would move a perfectly good detector onset onto a
/// meaningless sample.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, thiserror::Error)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Refused {
    /// This window configuration cannot hold a complete scored interval.
    #[error(
        "the refinement configuration can score at most {maximum} samples but needs {required}"
    )]
    InsufficientWindowCapacity { maximum: usize, required: usize },
    /// Not enough signal on one side of the crossing yet.
    #[error("the refinement window holds {have} of the {need} samples it needs")]
    WindowIncomplete { have: usize, need: usize },
    /// The requested left context is outside the current continuity.
    #[error("the refinement window cannot recover {need} pre-crossing samples from {have}")]
    LeftContextUnavailable { have: usize, need: usize },
    /// One of the two segments has no variance to speak of.
    #[error("a segment has no variance, so there is no change to locate")]
    DegenerateVariance,
    /// The window does not contain a change large enough to locate.
    #[error("the segments differ by {ratio}, under the {required} required")]
    InsufficientSeparation { ratio: f64, required: f64 },
    /// The minimum sits at a window edge, so the change is probably outside it.
    ///
    /// Refusing is honest: the answer would be the edge of the window rather
    /// than a property of the signal.
    #[error("the criterion's minimum is at a window edge, so the change is outside it")]
    MinimumAtWindowEdge,
}

/// A bounded ring of recent samples.
///
/// Fixed at construction from the configuration and never grown. This is the
/// whole of the refiner's retention, and it is what makes the cost of
/// refinement a number that can be written down.
#[derive(Clone, Debug)]
pub struct Window {
    samples: Vec<f64>,
    /// Where the next sample goes.
    next: usize,
    /// How many samples have been written, saturating at capacity.
    filled: usize,
    /// Absolute index of the most recently written sample.
    latest_index: u64,
    capacity_pre: usize,
    capacity_post: usize,
    position: WindowPosition,
}

impl Window {
    /// Builds a window for one stream at one sample rate.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the configuration or rate is unusable.
    pub fn new(config: &Config, sample_rate_hz: f64) -> Result<Self, ConfigError> {
        config.validate()?;
        if !sample_rate_hz.is_finite() || sample_rate_hz <= 0.0 {
            return Err(ConfigError::UnusableWindow);
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "validated positive durations at a validated positive rate"
        )]
        let (capacity_pre, capacity_post, frame_overhang) = (
            (config.pre_seconds * sample_rate_hz).ceil() as usize,
            (config.post_seconds * sample_rate_hz).ceil() as usize,
            sample_rate_hz.ceil() as usize,
        );
        let nominal = capacity_pre
            .checked_add(capacity_post)
            .ok_or(ConfigError::UnusableWindow)?
            .max(3);
        let capacity = match config.window_position {
            WindowPosition::LatestRetained => nominal,
            WindowPosition::CrossingAligned => nominal
                .checked_add(frame_overhang)
                .and_then(|size| size.checked_add(1))
                .ok_or(ConfigError::UnusableWindow)?,
        };
        Ok(Self {
            samples: vec![0.0; capacity],
            next: 0,
            filled: 0,
            latest_index: 0,
            capacity_pre,
            capacity_post,
            position: config.window_position,
        })
    }

    /// How many samples this window retains in total.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.samples.len()
    }

    /// Samples retained before a crossing, and required after it.
    ///
    /// Exposed because both are costs a caller has to account for: the first is
    /// memory, the second is observation wait, and neither should have to be
    /// re-derived from the configuration to be reported.
    #[must_use]
    pub const fn capacities(&self) -> (usize, usize) {
        (self.capacity_pre, self.capacity_post)
    }

    /// Records one sample at its absolute index.
    pub fn push(&mut self, index: u64, value: f64) {
        if self.position == WindowPosition::CrossingAligned
            && self.filled != 0
            && self.latest_index.checked_add(1) != Some(index)
        {
            self.clear();
        }
        let slot = self.next;
        self.samples[slot] = value;
        self.next = if slot + 1 == self.samples.len() {
            0
        } else {
            slot + 1
        };
        if self.filled < self.samples.len() {
            self.filled += 1;
        }
        self.latest_index = index;
    }

    /// Discards everything retained.
    pub const fn clear(&mut self) {
        self.next = 0;
        self.filled = 0;
        self.latest_index = 0;
    }

    /// The retained sample at one absolute index, if it is still retained.
    ///
    /// Exposed so a caller that already drives this window can read the samples
    /// it holds rather than keeping a second ring of the same values. A first-
    /// motion measurement needs exactly the samples around a refined onset,
    /// which is what this window is for; duplicating them would double the
    /// retention and let the two copies disagree.
    #[must_use]
    pub fn value_at(&self, index: u64) -> Option<f64> {
        if self.filled == 0 || index > self.latest_index || index < self.oldest_index() {
            return None;
        }
        let back = usize::try_from(self.latest_index.saturating_sub(index)).ok()?;
        let position = self.filled.checked_sub(1)?.checked_sub(back)?;
        self.ordered().get(position).copied()
    }

    /// The retained samples in time order, oldest first.
    fn ordered(&self) -> Vec<f64> {
        if self.filled < self.samples.len() {
            return self.samples[..self.filled].to_vec();
        }
        let mut ordered = Vec::with_capacity(self.filled);
        ordered.extend_from_slice(&self.samples[self.next..]);
        ordered.extend_from_slice(&self.samples[..self.next]);
        ordered
    }

    /// The absolute index of the oldest retained sample.
    fn oldest_index(&self) -> u64 {
        let retained = u64::try_from(self.filled.saturating_sub(1)).unwrap_or(u64::MAX);
        self.latest_index.saturating_sub(retained)
    }

    /// Refines a candidate's first crossing.
    ///
    /// # Errors
    ///
    /// Returns [`Refused`] when the window cannot locate an onset honestly.
    /// That is an outcome, not a fault: the caller keeps the detector's own
    /// crossing and says the onset was not refined.
    pub fn refine(
        &self,
        config: &Config,
        first_crossing_index: u64,
    ) -> Result<Refinement, Refused> {
        self.refine_with_assessment(config, first_crossing_index, |_| {})
    }

    /// Refines and records the same successful score search, even if it was
    /// declined at a decision boundary. No assessment is sent before scoring.
    ///
    /// # Errors
    /// Returns the same typed refusals as the normal refinement call.
    pub fn refine_with_assessment(
        &self,
        config: &Config,
        first_crossing_index: u64,
        assess: impl FnOnce(ScoredWindow),
    ) -> Result<Refinement, Refused> {
        let margin = config.minimum_segment_samples;
        let required = margin.saturating_mul(2).saturating_add(1).max(3);
        let maximum = match self.position {
            WindowPosition::LatestRetained => self.capacity(),
            WindowPosition::CrossingAligned => self.capacity_pre + self.capacity_post + 1,
        };
        if maximum < required {
            return Err(Refused::InsufficientWindowCapacity { maximum, required });
        }

        // Enough signal after the crossing to have something to compare
        // against. This is the observation wait: until it has elapsed there is
        // no pick, and saying so is more useful than guessing early.
        let after = self.latest_index.saturating_sub(first_crossing_index);
        let need = self.capacity_post as u64;
        if after < need {
            return Err(Refused::WindowIncomplete {
                have: usize::try_from(after).unwrap_or(usize::MAX),
                need: self.capacity_post,
            });
        }

        let retained = self.ordered();
        let oldest = self.oldest_index();
        let (ordered, start, observation_wait) = match self.position {
            WindowPosition::LatestRetained => (retained.as_slice(), oldest, after),
            WindowPosition::CrossingAligned => {
                let have = usize::try_from(first_crossing_index.saturating_sub(oldest))
                    .unwrap_or(usize::MAX);
                let need = self.capacity_pre;
                if have < need {
                    return Err(Refused::LeftContextUnavailable { have, need });
                }
                let offset = have - need;
                let len = self.capacity_pre + self.capacity_post + 1;
                let window = offset
                    .checked_add(len)
                    .and_then(|end| retained.get(offset..end))
                    .ok_or(Refused::WindowIncomplete {
                        have: retained.len().saturating_sub(offset),
                        need: len,
                    })?;
                (
                    window,
                    first_crossing_index - self.capacity_pre as u64,
                    self.capacity_post as u64,
                )
            }
        };
        if ordered.len() < required {
            return Err(Refused::WindowIncomplete {
                have: ordered.len(),
                need: required,
            });
        }
        let minimum = minimum_aic(ordered, margin).ok_or(Refused::DegenerateVariance)?;
        let best = minimum.split;
        let index = |local: usize| start.saturating_add(u64::try_from(local).unwrap_or(u64::MAX));
        assess(ScoredWindow {
            first_index: start,
            last_index: index(ordered.len() - 1),
            first_search_index: index(margin),
            last_search_index: index(ordered.len() - margin - 1),
            winning_index: index(best),
            criterion: minimum.score,
            before_variance: minimum.before,
            following_variance: minimum.after,
            numeric_bits_le: [minimum.score, minimum.before, minimum.after].map(f64::to_le_bytes),
        });
        // Reject a minimum at the edge of the searchable interval. The
        // crossing-aligned mode checks both scored endpoints. The legacy
        // configuration retains its original lower-endpoint guard.
        if best == margin
            || (self.position == WindowPosition::CrossingAligned
                && best == ordered.len() - margin - 1)
        {
            return Err(Refused::MinimumAtWindowEdge);
        }

        let ratio = minimum.after / minimum.before;
        if ratio < config.minimum_variance_ratio {
            return Err(Refused::InsufficientSeparation {
                ratio,
                required: config.minimum_variance_ratio,
            });
        }

        let onset_index = index(best);
        let shift_samples = i64::try_from(onset_index)
            .unwrap_or(i64::MAX)
            .saturating_sub(i64::try_from(first_crossing_index).unwrap_or(i64::MAX));

        Ok(Refinement {
            onset_index,
            shift_samples,
            quality: quality_of(ordered, best, minimum.score),
            observation_wait_samples: observation_wait,
            variance_ratio: ratio,
        })
    }
}

/// Sample variance, or `None` for a segment too short or degenerate.
fn variance(segment: &[f64]) -> Option<f64> {
    if segment.len() < 2 {
        return None;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "segment lengths are bounded by the window capacity"
    )]
    let count = segment.len() as f64;
    let mean = segment.iter().sum::<f64>() / count;
    let sum_squares = segment
        .iter()
        .map(|value| (value - mean) * (value - mean))
        .sum::<f64>();
    let variance = sum_squares / count;
    variance.is_finite().then_some(variance)
}

/// The index minimising Akaike's criterion, and the value there.
///
/// `AIC(k) = k·ln(var(x[0..=k])) + (n-k-1)·ln(var(x[k+1..]))`, minimised over
/// the interior. A split with no variance on either side is skipped rather than
/// scored: `ln(0)` is negative infinity, and a criterion that rewarded silence
/// would put every onset at the quietest sample in the window.
#[derive(Clone, Copy)]
struct AicMinimum {
    split: usize,
    score: f64,
    before: f64,
    after: f64,
}

fn minimum_aic(samples: &[f64], margin: usize) -> Option<AicMinimum> {
    let mut best: Option<AicMinimum> = None;
    let last = samples.len().saturating_sub(margin);
    for split in margin..last {
        let (Some(before), Some(after)) = (
            variance(&samples[..=split]),
            variance(&samples[split + 1..]),
        ) else {
            continue;
        };
        if before <= 0.0 || after <= 0.0 {
            continue;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "indices are bounded by the window capacity"
        )]
        let value =
            (split as f64).mul_add(before.ln(), (samples.len() - split - 1) as f64 * after.ln());
        if !value.is_finite() {
            continue;
        }
        if best.is_none_or(|current| value < current.score) {
            best = Some(AicMinimum {
                split,
                score: value,
                before,
                after,
            });
        }
    }
    best
}

/// How sharply the criterion picked its minimum.
///
/// A deep, narrow minimum is an impulsive onset; a shallow one is emergent.
/// Reported as a category rather than a number because the number's units are
/// the criterion's, not seismology's, and a consumer comparing two methods'
/// numbers would be comparing two different things.
fn quality_of(samples: &[f64], best: usize, aic_at_best: f64) -> OnsetQuality {
    // The criterion a few samples either side, as a measure of how much worse
    // a nearby choice would have been.
    let span = 3_usize;
    let neighbours = [best.saturating_sub(span), (best + span).min(samples.len())];
    let mut worst_nearby = aic_at_best;
    for neighbour in neighbours {
        if neighbour == best || neighbour == 0 || neighbour + 1 >= samples.len() {
            continue;
        }
        let (Some(before), Some(after)) = (
            variance(&samples[..=neighbour]),
            variance(&samples[neighbour + 1..]),
        ) else {
            continue;
        };
        if before <= 0.0 || after <= 0.0 {
            continue;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "indices are bounded by the window capacity"
        )]
        let value = (neighbour as f64).mul_add(
            before.ln(),
            (samples.len() - neighbour - 1) as f64 * after.ln(),
        );
        if value.is_finite() {
            worst_nearby = worst_nearby.max(value);
        }
    }
    let depth = worst_nearby - aic_at_best;
    if !depth.is_finite() || depth <= 0.0 {
        return OnsetQuality::Questionable;
    }
    if depth >= 1.0 {
        OnsetQuality::Impulsive
    } else {
        OnsetQuality::Emergent
    }
}
