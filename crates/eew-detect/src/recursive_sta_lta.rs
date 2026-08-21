//! A recursive STA/LTA candidate detector with bounded state.
//!
//! **This is not the selected baseline.** Planning document 08 section 5.1
//! requires the baseline to be chosen "through a narrow development-only
//! comparison among interpretable methods", and that comparison needs the
//! primary development corpus and DSP Gate A, neither of which exists. What
//! this is, is one interpretable method implemented so that the comparison has
//! something to compare — which section 5.1 of the build plan and the
//! completion matrix's SC-SP-01 both permit in parallel with the gate.
//!
//! No threshold here was chosen by looking at real data. They are placeholders
//! with a stated basis, and the type refuses to pretend otherwise: see
//! [`Thresholds::unselected`].
//!
//! The six properties document 08 section 5.1 requires of the eventual
//! baseline are implemented and tested here:
//!
//! 1. noise state updates only under explicit eligibility rules;
//! 2. bands, thresholds, debounce, and reset behaviour are exposed;
//! 3. the first threshold crossing is retained;
//! 4. state and work per sample are bounded;
//! 5. behaviour is deterministic under equivalent chunking;
//! 6. candidates are created without declaring an event.

use serde::Serialize;

use crate::candidate::{Eligibility, EligibilityReason};

/// This detector's identity, as it appears on every candidate it produces.
pub const DETECTOR: &str = "recursive-sta-lta";
/// This implementation's version.
pub const DETECTOR_VERSION: &str = "eew-detect/recursive-sta-lta/1";

/// The averaging windows, as time constants rather than sample counts.
///
/// Seconds rather than samples so that one configuration means the same thing
/// at 50 Hz and 100 Hz. A detector configured in samples silently changes its
/// band when the sample rate changes, which is the sort of difference that
/// shows up as an unexplained result three iterations later.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Windows {
    pub short_seconds: f64,
    pub long_seconds: f64,
}

/// The thresholds in force, and where they came from.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Thresholds {
    /// The ratio that opens a candidate.
    pub trigger: f64,
    /// The ratio that closes one. Below `trigger`, so a signal hovering at the
    /// trigger does not open and close a candidate every sample.
    pub detrigger: f64,
    /// Minimum time above threshold before a candidate is emitted.
    pub minimum_duration_seconds: f64,
    /// Minimum time after a candidate closes before another may open.
    pub debounce_seconds: f64,
    /// How these values were arrived at.
    pub basis: ThresholdBasis,
    /// The threshold set's version, which moves independently of the code.
    pub version: String,
}

/// How a threshold set was arrived at.
///
/// On the record because a threshold tuned on protected data and a threshold
/// someone guessed are not the same object, and a run that could not tell them
/// apart could report a tuned result as an untuned one.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThresholdBasis {
    /// Not selected against any data. A placeholder that exists so the state
    /// machine can be exercised.
    Unselected,
    /// Chosen against synthetic fixtures only.
    Synthetic,
    /// Chosen against the development corpus, after DSP Gate A.
    Development,
    /// Frozen for a protected evaluation.
    ProtectedFrozen,
}

impl Thresholds {
    /// Placeholder thresholds, declared as such.
    ///
    /// The values are conventional STA/LTA numbers from the literature, not
    /// values this project measured. `basis` says so, and every candidate
    /// carries it, so no result computed with these can be reported as tuned.
    #[must_use]
    pub fn unselected() -> Self {
        Self {
            trigger: 4.0,
            detrigger: 2.0,
            minimum_duration_seconds: 0.05,
            debounce_seconds: 1.0,
            basis: ThresholdBasis::Unselected,
            version: "unselected/1".to_owned(),
        }
    }
}

/// The complete configuration, exposed rather than embedded.
///
/// Section 5.1 property 2: bands, thresholds, debounce, and reset behaviour are
/// all visible on one serializable value, so a candidate's configuration digest
/// covers everything that could change its answer.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Config {
    pub windows: Windows,
    pub thresholds: Thresholds,
    /// How long the long average must run before its output is trusted.
    pub warmup_seconds: f64,
    /// Whether a degraded stream may still produce candidates.
    ///
    /// It may, without updating the noise state. Excluding degraded streams
    /// outright loses arrivals; letting them teach the background is how a
    /// detector learns that a broken sensor is normal.
    pub detect_on_degraded: bool,
}

impl Config {
    /// A configuration with nothing selected against data.
    #[must_use]
    pub fn unselected() -> Self {
        Self {
            windows: Windows {
                short_seconds: 0.5,
                long_seconds: 10.0,
            },
            thresholds: Thresholds::unselected(),
            warmup_seconds: 10.0,
            detect_on_degraded: true,
        }
    }

    /// Whether this configuration can run at all.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when a window, threshold, or duration would make
    /// the detector meaningless rather than merely badly tuned.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.windows.short_seconds.is_finite() || self.windows.short_seconds <= 0.0 {
            return Err(ConfigError::UnusableWindow);
        }
        if !self.windows.long_seconds.is_finite() || self.windows.long_seconds <= 0.0 {
            return Err(ConfigError::UnusableWindow);
        }
        if self.windows.long_seconds <= self.windows.short_seconds {
            // A long average that is not longer than the short one measures the
            // signal against itself and the ratio never leaves one.
            return Err(ConfigError::LongWindowNotLonger);
        }
        if !self.thresholds.trigger.is_finite() || self.thresholds.trigger <= 1.0 {
            // A trigger at or below one fires on any signal at all, including
            // pure noise, because the ratio's expected value is one.
            return Err(ConfigError::TriggerNotAboveUnity);
        }
        if !self.thresholds.detrigger.is_finite() || self.thresholds.detrigger <= 0.0 {
            return Err(ConfigError::UnusableDetrigger);
        }
        if self.thresholds.detrigger >= self.thresholds.trigger {
            // Without hysteresis a signal sitting at the trigger opens and
            // closes a candidate on alternating samples.
            return Err(ConfigError::DetriggerNotBelowTrigger);
        }
        if !self.thresholds.minimum_duration_seconds.is_finite()
            || self.thresholds.minimum_duration_seconds < 0.0
        {
            return Err(ConfigError::UnusableDuration);
        }
        if !self.thresholds.debounce_seconds.is_finite() || self.thresholds.debounce_seconds < 0.0 {
            return Err(ConfigError::UnusableDuration);
        }
        if !self.warmup_seconds.is_finite() || self.warmup_seconds < 0.0 {
            return Err(ConfigError::UnusableDuration);
        }
        Ok(())
    }
}

/// Why a configuration was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigError {
    #[error("a window is not a usable positive duration")]
    UnusableWindow,
    #[error("the long window must be longer than the short one")]
    LongWindowNotLonger,
    #[error("the trigger ratio must exceed one")]
    TriggerNotAboveUnity,
    #[error("the detrigger ratio is not usable")]
    UnusableDetrigger,
    #[error("the detrigger must be below the trigger")]
    DetriggerNotBelowTrigger,
    #[error("a duration is not usable")]
    UnusableDuration,
}

/// Why the detector's state was reset.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetReason {
    /// Nothing has been observed yet.
    FirstObservation,
    /// The samples are not continuous with the previous ones.
    Discontinuity,
    /// The sample rate changed, so the windows mean something different.
    SampleRateChanged,
    /// The metadata epoch changed underneath the stream.
    MetadataEpochChanged,
    /// The caller asked.
    Requested,
}

/// What the detector is doing right now.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The long average has not run long enough to be trusted.
    Warmup,
    /// Below trigger, learning the background.
    Quiet,
    /// Above trigger, holding the background.
    Triggered,
    /// Recently closed a candidate, refusing to open another yet.
    Debounce,
}

/// One detector's bounded state for one stream.
///
/// Section 5.1 property 4: the state is a fixed set of scalars. It holds no
/// sample history, no growing buffer, and nothing whose size depends on how
/// long the detector has been running or on what it has seen. A detector that
/// retained its inputs would be one that could not run for a day.
#[derive(Clone, Debug)]
pub struct Detector {
    config: Config,
    sample_rate_hz: f64,
    /// Recursive short-term average of the squared signal.
    short: f64,
    /// Recursive long-term average of the squared signal.
    long: f64,
    /// Smoothing coefficients, derived once from the rate and the windows.
    short_alpha: f64,
    long_alpha: f64,
    phase: Phase,
    /// Samples seen since the last reset, saturating.
    samples_seen: u64,
    /// Samples needed before the long average is trusted.
    warmup_samples: u64,
    /// Samples remaining in the current debounce.
    debounce_remaining: u64,
    /// Samples the current trigger has been open for.
    triggered_samples: u64,
    /// The sample index of the first crossing of the open trigger.
    ///
    /// Section 5.1 property 3. Set when the trigger opens and never revised
    /// while it stays open.
    first_crossing_index: Option<u64>,
    /// The characteristic value at that first crossing.
    first_crossing_value: f64,
    /// The largest value seen since the trigger opened.
    peak_value: f64,
    /// Why the state was last reset.
    last_reset: ResetReason,
}

/// What one sample did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    /// The characteristic value after this sample.
    pub characteristic_value: f64,
    /// The detector's phase after this sample.
    pub phase: Phase,
    /// Whether the noise state learned from this sample.
    pub noise_updated: bool,
    /// Set on the sample a candidate becomes reportable.
    ///
    /// A candidate is not emitted the instant the ratio crosses: it must stay
    /// above for the configured minimum duration. The onset reported is still
    /// the first crossing, not the sample this fired on.
    pub candidate: Option<Onset>,
}

/// A reportable candidate's timing and values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Onset {
    /// The sample index of the first threshold crossing.
    pub first_crossing_index: u64,
    /// The characteristic value at that crossing.
    pub first_crossing_value: f64,
    /// The peak value seen between the crossing and this sample.
    pub peak_value: f64,
    /// The threshold that was crossed.
    pub threshold: f64,
}

impl Detector {
    /// Builds a detector for one stream at one sample rate.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the configuration or rate is unusable.
    pub fn new(config: Config, sample_rate_hz: f64) -> Result<Self, ConfigError> {
        config.validate()?;
        if !sample_rate_hz.is_finite() || sample_rate_hz <= 0.0 {
            return Err(ConfigError::UnusableWindow);
        }
        // One-pole smoothing coefficients. A window of `n` samples gives
        // `alpha = 1/n`, which is the standard recursive equivalent of a boxcar
        // of that length and costs one multiply-add per sample instead of a
        // buffer.
        let short_alpha = 1.0 / (config.windows.short_seconds * sample_rate_hz).max(1.0);
        let long_alpha = 1.0 / (config.windows.long_seconds * sample_rate_hz).max(1.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the warmup is a validated non-negative duration at a validated positive rate"
        )]
        let warmup_samples = (config.warmup_seconds * sample_rate_hz).ceil() as u64;
        Ok(Self {
            config,
            sample_rate_hz,
            short: 0.0,
            long: 0.0,
            short_alpha,
            long_alpha,
            phase: Phase::Warmup,
            samples_seen: 0,
            warmup_samples,
            debounce_remaining: 0,
            triggered_samples: 0,
            first_crossing_index: None,
            first_crossing_value: 0.0,
            peak_value: 0.0,
            last_reset: ResetReason::FirstObservation,
        })
    }

    #[must_use]
    pub const fn config(&self) -> &Config {
        &self.config
    }

    #[must_use]
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    #[must_use]
    pub const fn last_reset(&self) -> ResetReason {
        self.last_reset
    }

    #[must_use]
    pub const fn samples_seen(&self) -> u64 {
        self.samples_seen
    }

    /// Discards the learned state.
    ///
    /// Section 5.1 property 2 requires reset behaviour to be exposed rather
    /// than implicit. A detector that carried its background across a gap would
    /// be measuring a new signal against an old quiet.
    pub const fn reset(&mut self, reason: ResetReason) {
        self.short = 0.0;
        self.long = 0.0;
        self.phase = Phase::Warmup;
        self.samples_seen = 0;
        self.debounce_remaining = 0;
        self.triggered_samples = 0;
        self.first_crossing_index = None;
        self.first_crossing_value = 0.0;
        self.peak_value = 0.0;
        self.last_reset = reason;
    }

    /// The characteristic value, or `None` while it cannot be trusted.
    #[must_use]
    pub fn characteristic_value(&self) -> Option<f64> {
        if self.phase == Phase::Warmup || self.long <= 0.0 {
            return None;
        }
        let ratio = self.short / self.long;
        ratio.is_finite().then_some(ratio)
    }

    /// Consumes one sample.
    ///
    /// `eligibility` is the caller's rule, not this detector's guess: section
    /// 5.1 property 1 requires the noise state to update only under explicit
    /// eligibility, and the health that decides it lives upstream.
    ///
    /// Work is constant: a handful of multiply-adds and comparisons, with no
    /// allocation and no loop over history. That is section 5.1 property 4.
    pub fn observe(&mut self, value: f64, eligibility: Eligibility) -> Step {
        if eligibility == Eligibility::Excluded || !value.is_finite() {
            // Nothing learned and nothing decided. An excluded sample is not a
            // quiet sample, and treating it as one would pull the background
            // toward zero and make the next real sample look enormous.
            return Step {
                characteristic_value: self.characteristic_value().unwrap_or(0.0),
                phase: self.phase,
                noise_updated: false,
                candidate: None,
            };
        }

        let index = self.samples_seen;
        self.samples_seen = self.samples_seen.saturating_add(1);
        let power = value * value;

        // The short average always follows the signal: it is the signal.
        self.short += self.short_alpha * (power - self.short);

        // The long average is deliberately *not* updated yet. The phase this
        // sample lands in is decided below against the background as it stood
        // before the sample, and only then is the background allowed to learn.
        // Updating it here would let the very sample that opens a trigger teach
        // the background it is about to be measured against -- which is the
        // property this ordering exists to hold, and it does not hold if the
        // two steps are the other way round.

        if self.samples_seen >= self.warmup_samples && self.phase == Phase::Warmup {
            self.phase = Phase::Quiet;
        }
        if self.debounce_remaining > 0 {
            self.debounce_remaining -= 1;
            if self.debounce_remaining == 0 && self.phase == Phase::Debounce {
                self.phase = Phase::Quiet;
            }
        }

        let Some(ratio) = self.characteristic_value() else {
            // Still warming, so there is no ratio to judge and nothing above
            // threshold. Learning is permitted by eligibility alone.
            let learning = eligibility == Eligibility::Eligible;
            if learning {
                self.long += self.long_alpha * (power - self.long);
            }
            return Step {
                characteristic_value: 0.0,
                phase: self.phase,
                noise_updated: learning,
                candidate: None,
            };
        };

        let mut candidate = None;
        match self.phase {
            Phase::Warmup | Phase::Debounce => {}
            Phase::Quiet => {
                if ratio >= self.config.thresholds.trigger {
                    // Property 3: this index is the onset, recorded now and not
                    // revised when the signal grows.
                    self.phase = Phase::Triggered;
                    self.triggered_samples = 0;
                    self.first_crossing_index = Some(index);
                    self.first_crossing_value = ratio;
                    self.peak_value = ratio;
                }
            }
            Phase::Triggered => {
                self.triggered_samples = self.triggered_samples.saturating_add(1);
                self.peak_value = self.peak_value.max(ratio);
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "a validated non-negative duration at a validated positive rate"
                )]
                let minimum = (self.config.thresholds.minimum_duration_seconds
                    * self.sample_rate_hz)
                    .ceil() as u64;
                if self.triggered_samples == minimum
                    && let Some(first_crossing_index) = self.first_crossing_index
                {
                    // Reportable now, onset still the first crossing.
                    candidate = Some(Onset {
                        first_crossing_index,
                        first_crossing_value: self.first_crossing_value,
                        peak_value: self.peak_value,
                        threshold: self.config.thresholds.trigger,
                    });
                }
                if ratio < self.config.thresholds.detrigger {
                    self.phase = Phase::Debounce;
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "a validated non-negative duration at a validated positive rate"
                    )]
                    let debounce = (self.config.thresholds.debounce_seconds * self.sample_rate_hz)
                        .ceil() as u64;
                    self.debounce_remaining = debounce;
                    if debounce == 0 {
                        self.phase = Phase::Quiet;
                    }
                    self.first_crossing_index = None;
                    self.triggered_samples = 0;
                }
            }
        }

        // Now that the phase for this sample is settled, the background may
        // learn from it -- and only if this sample did not land in a trigger.
        // This single condition is the whole of property 1.
        let learning = eligibility == Eligibility::Eligible && self.phase != Phase::Triggered;
        if learning {
            self.long += self.long_alpha * (power - self.long);
        }

        Step {
            characteristic_value: ratio,
            phase: self.phase,
            noise_updated: learning,
            candidate,
        }
    }

    /// Why a stream is not fully eligible, from this detector's own state.
    ///
    /// Only the reasons this detector owns. Health reasons belong to health and
    /// are not restated here, because a detector that paraphrased them would
    /// drift from the thing it was paraphrasing.
    #[must_use]
    pub fn eligibility_reasons(&self) -> Vec<EligibilityReason> {
        let mut reasons = Vec::new();
        if self.phase == Phase::Warmup {
            let remaining = self.warmup_samples.saturating_sub(self.samples_seen);
            reasons.push(EligibilityReason::NoiseWarmup {
                samples_remaining: u32::try_from(remaining).unwrap_or(u32::MAX),
            });
        }
        if self.phase == Phase::Triggered {
            reasons.push(EligibilityReason::AboveThreshold);
        }
        reasons
    }
}
