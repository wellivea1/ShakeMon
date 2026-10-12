//! A Baer–Kradolfer-family candidate detector with bounded state.
//!
//! The second interpretable method, so that the comparison planning document 08
//! section 5.1 requires has something to compare. Like the first, **it is not
//! the selected baseline** (ADR-0044), and its thresholds carry
//! [`ThresholdBasis::Unselected`].
//!
//! ## Why this one
//!
//! Two energy-ratio methods would be near-duplicates, and a comparison between
//! near-duplicates answers nothing. This differs from recursive STA/LTA in both
//! halves of the problem:
//!
//! - **The characteristic function.** STA/LTA compares recent energy with
//!   background energy. This one combines the signal with its derivative, so a
//!   sharp onset at modest amplitude registers where a slow swell of the same
//!   energy does not. The two disagree about what "a change" means, which is
//!   the disagreement a comparison exists to measure.
//! - **The threshold.** STA/LTA's is a fixed ratio. This one standardizes the
//!   characteristic function against its own running mean and deviation, so the
//!   threshold is in units of how unusual this stream's own noise is.
//!
//! It also holds section 5.1's first property natively rather than by
//! addition: Baer and Kradolfer's original stops updating its noise statistics
//! once the characteristic function is above an update threshold, which is
//! exactly "update noise state only under explicit eligibility rules".
//!
//! ## What this is not
//!
//! It is **not** the published algorithm reproduced exactly, and the detector
//! name says so: `baer-kradolfer-recursive`. Baer and Kradolfer (1987) estimate
//! the characteristic function's variance from a preset-length buffer of
//! samples. A buffer is unbounded state in the sense section 5.1 property 4
//! cares about — it scales with the configured length rather than being a fixed
//! set of scalars — so the running mean and deviation here are recursive.
//!
//! That is a deliberate deviation, and it means results from this are not
//! comparable with published Baer–Kradolfer results. They are comparable with
//! the other method in this crate under identical inputs, which is the only
//! comparison section 5.1 asks for.

use serde::Serialize;

use crate::{
    candidate::{Eligibility, EligibilityReason},
    detector::{CandidateDetector, Onset, Phase, ResetReason, Step, ThresholdBasis},
};

/// This detector's identity, as it appears on every candidate it produces.
///
/// Named for the deviation, not just the family. A record claiming
/// `baer-kradolfer` would be claiming fidelity to a published method this does
/// not reproduce exactly.
pub const DETECTOR: &str = "baer-kradolfer-recursive";
/// This implementation's version.
pub const DETECTOR_VERSION: &str = "eew-detect/baer-kradolfer-recursive/1";

/// The thresholds in force, and where they came from.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Thresholds {
    /// Standardized characteristic value that opens a candidate.
    ///
    /// In units of the stream's own noise deviation, not of amplitude. A value
    /// of eight means "eight deviations above this stream's usual", which is a
    /// different statement at a quiet site and a noisy one -- and that is the
    /// point of standardizing.
    pub trigger: f64,
    /// Standardized value above which the noise statistics stop learning.
    ///
    /// Below the trigger on purpose. The background must stop learning *before*
    /// the detector decides anything, or the samples leading into an arrival
    /// raise the threshold that arrival then has to clear.
    pub freeze: f64,
    /// Minimum time above the trigger before a candidate is emitted.
    pub minimum_duration_seconds: f64,
    /// Time the value may spend below the trigger before an open candidate is
    /// abandoned rather than confirmed.
    ///
    /// Baer and Kradolfer's `tdownmax`. Without it a single sample dipping
    /// below the trigger discards an arrival that is still in progress.
    pub maximum_dropout_seconds: f64,
    /// Minimum time after a candidate closes before another may open.
    pub debounce_seconds: f64,
    /// How these values were arrived at.
    pub basis: ThresholdBasis,
    /// The threshold set's version, which moves independently of the code.
    pub version: String,
}

impl Thresholds {
    /// Placeholder thresholds, declared as such.
    ///
    /// Conventional values of the same order as the published ones, not values
    /// this project measured. `basis` says so, and every candidate carries it.
    #[must_use]
    pub fn unselected() -> Self {
        Self {
            trigger: 8.0,
            freeze: 6.0,
            minimum_duration_seconds: 0.05,
            maximum_dropout_seconds: 0.2,
            debounce_seconds: 1.0,
            basis: ThresholdBasis::Unselected,
            version: "unselected/1".to_owned(),
        }
    }
}

/// The complete configuration, exposed rather than embedded.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Config {
    /// Time constant of the running noise statistics.
    pub noise_seconds: f64,
    /// Time constant of the envelope smoothing applied to the characteristic
    /// function before it is standardized.
    ///
    /// Without it a single-sample spike reaches the trigger on its own, and a
    /// spike is a datalogger fault rather than an arrival.
    pub envelope_seconds: f64,
    pub thresholds: Thresholds,
    /// How long the noise statistics must run before their output is trusted.
    pub warmup_seconds: f64,
}

impl Config {
    /// A configuration with nothing selected against data.
    #[must_use]
    pub fn unselected() -> Self {
        Self {
            noise_seconds: 10.0,
            envelope_seconds: 0.05,
            thresholds: Thresholds::unselected(),
            warmup_seconds: 10.0,
        }
    }

    /// Whether this configuration can run at all.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when a constant or threshold would make the
    /// detector meaningless rather than merely badly tuned.
    pub fn validate(&self) -> Result<(), ConfigError> {
        for seconds in [
            self.noise_seconds,
            self.envelope_seconds,
            self.warmup_seconds,
        ] {
            if !seconds.is_finite() || seconds < 0.0 {
                return Err(ConfigError::UnusableDuration);
            }
        }
        if self.noise_seconds <= 0.0 || self.envelope_seconds <= 0.0 {
            return Err(ConfigError::UnusableDuration);
        }
        if self.envelope_seconds >= self.noise_seconds {
            // Smoothing the characteristic function over the same span the
            // noise statistics use would standardize a value against itself.
            return Err(ConfigError::EnvelopeNotShorterThanNoise);
        }
        if !self.thresholds.trigger.is_finite() || self.thresholds.trigger <= 0.0 {
            return Err(ConfigError::UnusableTrigger);
        }
        if !self.thresholds.freeze.is_finite() || self.thresholds.freeze <= 0.0 {
            return Err(ConfigError::UnusableFreeze);
        }
        if self.thresholds.freeze > self.thresholds.trigger {
            // The background must stop learning before the detector decides, or
            // the run-up to an arrival raises the bar that arrival must clear.
            return Err(ConfigError::FreezeAboveTrigger);
        }
        for seconds in [
            self.thresholds.minimum_duration_seconds,
            self.thresholds.maximum_dropout_seconds,
            self.thresholds.debounce_seconds,
        ] {
            if !seconds.is_finite() || seconds < 0.0 {
                return Err(ConfigError::UnusableDuration);
            }
        }
        Ok(())
    }
}

/// Why a configuration was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigError {
    #[error("a duration is not usable")]
    UnusableDuration,
    #[error("the envelope constant must be shorter than the noise constant")]
    EnvelopeNotShorterThanNoise,
    #[error("the trigger must be a positive number of deviations")]
    UnusableTrigger,
    #[error("the freeze threshold must be a positive number of deviations")]
    UnusableFreeze,
    #[error("the freeze threshold must not exceed the trigger")]
    FreezeAboveTrigger,
}

/// One detector's bounded state for one stream.
///
/// Section 5.1 property 4: a fixed set of scalars, holding no sample history
/// and nothing whose size depends on how long it has run. The published
/// algorithm's preset-length variance buffer is what this replaces.
#[derive(Clone, Debug)]
pub struct Detector {
    config: Config,
    sample_rate_hz: f64,
    /// The previous sample, for the derivative term. One value, not a window.
    previous_value: Option<f64>,
    /// Smoothed characteristic function.
    envelope: f64,
    /// Running mean of the characteristic function.
    noise_mean: f64,
    /// Running mean of its square, from which the deviation is derived.
    ///
    /// Held rather than a running variance because the two-moment form updates
    /// with one multiply-add each and needs no branch for the first sample.
    noise_mean_square: f64,
    envelope_alpha: f64,
    noise_alpha: f64,
    phase: Phase,
    samples_seen: u64,
    warmup_samples: u64,
    debounce_remaining: u64,
    triggered_samples: u64,
    /// Samples the open candidate has spent below the trigger.
    dropout_samples: u64,
    first_crossing_index: Option<u64>,
    first_crossing_value: f64,
    peak_value: f64,
    last_reset: ResetReason,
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
            return Err(ConfigError::UnusableDuration);
        }
        let envelope_alpha = 1.0 / (config.envelope_seconds * sample_rate_hz).max(1.0);
        let noise_alpha = 1.0 / (config.noise_seconds * sample_rate_hz).max(1.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a validated non-negative duration at a validated positive rate"
        )]
        let warmup_samples = (config.warmup_seconds * sample_rate_hz).ceil() as u64;
        Ok(Self {
            config,
            sample_rate_hz,
            previous_value: None,
            envelope: 0.0,
            noise_mean: 0.0,
            noise_mean_square: 0.0,
            envelope_alpha,
            noise_alpha,
            phase: Phase::Warmup,
            samples_seen: 0,
            warmup_samples,
            debounce_remaining: 0,
            triggered_samples: 0,
            dropout_samples: 0,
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

    /// Samples in whole units of a configured duration.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a validated non-negative duration at a validated positive rate"
    )]
    fn samples_for(&self, seconds: f64) -> u64 {
        (seconds * self.sample_rate_hz).ceil() as u64
    }

    /// The standardized characteristic value, or `None` while untrusted.
    ///
    /// How many deviations above its own usual this stream's smoothed
    /// characteristic function currently is.
    fn standardized(&self) -> Option<f64> {
        if self.phase == Phase::Warmup {
            return None;
        }
        let variance = self.noise_mean_square - self.noise_mean * self.noise_mean;
        if !variance.is_finite() || variance <= 0.0 {
            // A perfectly constant background has no scale to measure against.
            // Refusing is right: dividing by it would make any change infinite.
            return None;
        }
        let value = (self.envelope - self.noise_mean) / variance.sqrt();
        value.is_finite().then_some(value)
    }
}

impl CandidateDetector for Detector {
    fn configuration(&self) -> Result<crate::DetectorConfiguration, serde_json::Error> {
        Ok(crate::DetectorConfiguration {
            sample_rate_hz: self.sample_rate_hz,
            parameters: serde_json::to_value(&self.config)?,
        })
    }

    fn detector(&self) -> &'static str {
        DETECTOR
    }

    fn detector_version(&self) -> &'static str {
        DETECTOR_VERSION
    }

    fn threshold_basis(&self) -> ThresholdBasis {
        self.config.thresholds.basis
    }

    fn threshold_version(&self) -> &str {
        &self.config.thresholds.version
    }

    fn observe(&mut self, value: f64, eligibility: Eligibility) -> Step {
        if eligibility == Eligibility::Excluded || !value.is_finite() {
            // Nothing learned and nothing decided. An excluded sample is not a
            // quiet sample, and treating it as one would pull the background
            // toward zero and make the next real sample look enormous.
            return Step {
                characteristic_value: self.standardized().unwrap_or(0.0),
                phase: self.phase,
                noise_updated: false,
                candidate: None,
            };
        }

        let index = self.samples_seen;
        self.samples_seen = self.samples_seen.saturating_add(1);

        // The characteristic function: the signal and its rate of change
        // together. The derivative term is what makes a sharp onset at modest
        // amplitude register where a slow swell of the same energy does not.
        let derivative = self
            .previous_value
            .map_or(0.0, |previous| (value - previous) * self.sample_rate_hz);
        self.previous_value = Some(value);
        let characteristic = value.mul_add(value, derivative * derivative);

        // Smoothed, so a single-sample spike cannot reach the trigger alone. A
        // spike is a datalogger fault, and health already has an opinion about
        // those.
        self.envelope += self.envelope_alpha * (characteristic - self.envelope);

        if self.samples_seen >= self.warmup_samples && self.phase == Phase::Warmup {
            self.phase = Phase::Quiet;
        }
        if self.debounce_remaining > 0 {
            self.debounce_remaining -= 1;
            if self.debounce_remaining == 0 && self.phase == Phase::Debounce {
                self.phase = Phase::Quiet;
            }
        }

        // The noise statistics are read before they are updated, so the phase
        // for this sample is decided against the background as it stood before
        // the sample. The same ordering the other method needed, for the same
        // reason: otherwise the sample that opens a trigger teaches the
        // background it is about to be measured against.
        let Some(standardized) = self.standardized() else {
            // Still warming. Learning is permitted by eligibility alone,
            // because there is no characteristic value yet to freeze on.
            let learning = eligibility == Eligibility::Eligible;
            if learning {
                self.noise_mean += self.noise_alpha * (self.envelope - self.noise_mean);
                self.noise_mean_square += self.noise_alpha
                    * self
                        .envelope
                        .mul_add(self.envelope, -self.noise_mean_square);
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
                if standardized >= self.config.thresholds.trigger {
                    // Property 3: this index is the onset, recorded now and not
                    // revised when the signal grows.
                    self.phase = Phase::Triggered;
                    self.triggered_samples = 0;
                    self.dropout_samples = 0;
                    self.first_crossing_index = Some(index);
                    self.first_crossing_value = standardized;
                    self.peak_value = standardized;
                }
            }
            Phase::Triggered => {
                self.triggered_samples = self.triggered_samples.saturating_add(1);
                self.peak_value = self.peak_value.max(standardized);

                if standardized >= self.config.thresholds.trigger {
                    self.dropout_samples = 0;
                } else {
                    // Baer and Kradolfer's `tdownmax`: a sample or two below the
                    // trigger is an arrival still in progress, not the end of
                    // one. Only a sustained drop abandons it.
                    self.dropout_samples = self.dropout_samples.saturating_add(1);
                }

                let minimum = self.samples_for(self.config.thresholds.minimum_duration_seconds);
                if self.triggered_samples == minimum
                    && let Some(first_crossing_index) = self.first_crossing_index
                {
                    candidate = Some(Onset {
                        first_crossing_index,
                        first_crossing_value: self.first_crossing_value,
                        peak_value: self.peak_value,
                        threshold: self.config.thresholds.trigger,
                    });
                }

                if self.dropout_samples
                    > self.samples_for(self.config.thresholds.maximum_dropout_seconds)
                {
                    self.phase = Phase::Debounce;
                    let debounce = self.samples_for(self.config.thresholds.debounce_seconds);
                    self.debounce_remaining = debounce;
                    if debounce == 0 {
                        self.phase = Phase::Quiet;
                    }
                    self.first_crossing_index = None;
                    self.triggered_samples = 0;
                    self.dropout_samples = 0;
                }
            }
        }

        // Now that the phase is settled, the noise statistics may learn -- and
        // only below the freeze threshold. This is section 5.1 property 1, and
        // it is the rule the published algorithm already had.
        let learning = eligibility == Eligibility::Eligible
            && self.phase != Phase::Triggered
            && standardized < self.config.thresholds.freeze;
        if learning {
            self.noise_mean += self.noise_alpha * (self.envelope - self.noise_mean);
            self.noise_mean_square += self.noise_alpha
                * self
                    .envelope
                    .mul_add(self.envelope, -self.noise_mean_square);
        }

        Step {
            characteristic_value: standardized,
            phase: self.phase,
            noise_updated: learning,
            candidate,
        }
    }

    fn reset(&mut self, reason: ResetReason) {
        self.previous_value = None;
        self.envelope = 0.0;
        self.noise_mean = 0.0;
        self.noise_mean_square = 0.0;
        self.phase = Phase::Warmup;
        self.samples_seen = 0;
        self.debounce_remaining = 0;
        self.triggered_samples = 0;
        self.dropout_samples = 0;
        self.first_crossing_index = None;
        self.first_crossing_value = 0.0;
        self.peak_value = 0.0;
        self.last_reset = reason;
    }

    fn phase(&self) -> Phase {
        self.phase
    }

    fn samples_seen(&self) -> u64 {
        self.samples_seen
    }

    fn characteristic_value(&self) -> Option<f64> {
        self.standardized()
    }

    fn last_reset(&self) -> ResetReason {
        self.last_reset
    }

    fn eligibility_reasons(&self) -> Vec<EligibilityReason> {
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
