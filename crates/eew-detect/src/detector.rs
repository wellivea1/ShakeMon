//! The vocabulary every candidate detector shares, and the interface a
//! comparison will drive.
//!
//! Planning document 08 section 5.1 requires the baseline to be chosen "through
//! a narrow development-only comparison among interpretable methods". A
//! comparison needs the methods to be interchangeable, and interchangeable
//! means one interface — so this exists now, when there are two methods, rather
//! than being retrofitted later when there are four and the differences have
//! hardened into three different shapes.
//!
//! [`CandidateDetector`] is deliberately narrow. It carries what section 5.1's
//! six properties need observed, including the instantiated configuration for
//! provenance. There is no tuning surface or way to ask how well it is doing. The last
//! of those is the point. A trait with a `score()` on it would be a trait that
//! invited this interface to claim performance; evaluation belongs to a
//! separately scoped driver with the required evidence gates.

use serde::Serialize;

pub use eew_products::detection::ThresholdBasis;

/// Why a detector's state was reset.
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

/// What a detector is doing right now.
///
/// Shared vocabulary rather than one enum per method: a comparison that had to
/// translate between two spellings of "triggered" would be comparing the
/// translation as much as the methods.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The background estimate has not run long enough to be trusted.
    Warmup,
    /// Below trigger, learning the background.
    Quiet,
    /// Above trigger, holding the background.
    Triggered,
    /// Recently closed a candidate, refusing to open another yet.
    Debounce,
}

/// A reportable candidate's timing and values.
///
/// Carries no location, magnitude, or severity, and section 5.1 property 6 is
/// the reason. A candidate is a threshold crossing on one stream; anything that
/// could be read as an event belongs to a later iteration behind its own gate.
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
    /// A candidate is not emitted the instant the characteristic value crosses:
    /// it must stay above for the configured minimum duration. The onset
    /// reported is still the first crossing, not the sample this fired on.
    pub candidate: Option<Onset>,
}

/// The fixed parameters and actual rate used to instantiate a detector.
/// Learned state and observation counters are excluded. The method/version
/// separately identify how these parameters produce the internal coefficients.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DetectorConfiguration {
    pub sample_rate_hz: f64,
    pub parameters: serde_json::Value,
}

/// One causal single-station candidate detector.
///
/// Every implementor must hold the six properties planning document 08 section
/// 5.1 requires. The shared invariant suite in `tests/` runs against this trait
/// rather than against a method, so a third method inherits the same checks by
/// implementing it and cannot quietly hold five of the six.
pub trait CandidateDetector {
    /// The method, named rather than implied.
    fn detector(&self) -> &'static str;
    /// The implementation version.
    fn detector_version(&self) -> &'static str;
    /// Complete, immutable configuration actually used by this instance.
    ///
    /// # Errors
    /// Returns a serialization error when the configuration cannot be retained.
    /// Implementors must include every answer-affecting parameter, without
    /// learned state. This read-only method preserves trait-object comparison.
    fn configuration(&self) -> Result<DetectorConfiguration, serde_json::Error>;
    /// How this detector's thresholds were arrived at.
    ///
    /// On the trait because it is the one thing a comparison must not be able
    /// to look past. A method whose thresholds came from the development corpus
    /// and one whose came from nowhere are not comparable, and a driver that
    /// could not see the difference would report them as though they were.
    fn threshold_basis(&self) -> ThresholdBasis;
    /// The threshold set's own version, which moves independently of the code.
    fn threshold_version(&self) -> &str;

    /// Consumes one sample.
    ///
    /// `eligibility` is the caller's rule, not the detector's guess: section 5.1
    /// property 1 requires the noise state to update only under explicit
    /// eligibility, and the health that decides it lives upstream.
    fn observe(&mut self, value: f64, eligibility: crate::candidate::Eligibility) -> Step;

    /// Discards the learned state.
    fn reset(&mut self, reason: ResetReason);

    fn phase(&self) -> Phase;
    fn samples_seen(&self) -> u64;
    /// The characteristic value, or `None` while it cannot be trusted.
    fn characteristic_value(&self) -> Option<f64>;
    fn last_reset(&self) -> ResetReason;
    /// Why this stream is not fully eligible, from the detector's own state.
    ///
    /// Only the reasons the detector owns. Health reasons belong to health and
    /// are not restated, because a detector that paraphrased them would drift
    /// from the thing it was paraphrasing.
    fn eligibility_reasons(&self) -> Vec<crate::candidate::EligibilityReason>;
}
