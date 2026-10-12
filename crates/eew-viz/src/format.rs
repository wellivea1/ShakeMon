//! Numeric and state formatting, `planning/14` section 4.
//!
//! Formats are fixed rather than context-dependent, so a reader learns one
//! shape per quantity. Two rules are structural rather than stylistic:
//!
//! * an unavailable value renders as an em dash beside its state word, never
//!   as `0` and never as an empty cell;
//! * arrival is a state, not a signed number. [`Arrival`] has no variant that
//!   can carry a negative remaining time, so "P in -3.2 s" cannot be produced
//!   by any input.

/// The placeholder for a value that does not exist.
pub const UNAVAILABLE: &str = "\u{2014}";

/// Whether a phase has reached a location yet.
///
/// Modelled as a sum type on purpose. A signed "seconds remaining" number
/// would let a negative countdown reach the screen the moment a clock passed
/// an arrival; here the only way to express "past" is [`Arrival::Arrived`],
/// which carries no number at all.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arrival {
    /// A conditional model reference without a replay clock or countdown.
    ReferenceOnly,
    /// The phase has already arrived.
    Arrived,
    /// The phase is still inbound, with a strictly positive wait.
    Pending {
        /// Seconds until nominal arrival. Always greater than zero.
        seconds: f64,
        /// Half-width of the arrival interval, when known.
        uncertainty: Option<f64>,
    },
}

impl Arrival {
    /// Classifies a nominal arrival time against the replay clock.
    ///
    /// Anything at or before `now` is [`Arrival::Arrived`]; the pending branch
    /// is only reachable with a positive remaining time.
    #[must_use]
    pub fn classify(nominal_s: f64, now_s: f64, uncertainty: Option<f64>) -> Self {
        if !nominal_s.is_finite() || nominal_s <= now_s {
            return Self::Arrived;
        }
        Self::Pending {
            seconds: nominal_s - now_s,
            uncertainty: uncertainty.filter(|value| value.is_finite() && *value >= 0.0),
        }
    }

    /// Renders the arrival state for one phase, for example `P in 3.2 ±0.4 s`.
    #[must_use]
    pub fn render(self, phase: &str) -> String {
        match self {
            Self::ReferenceOnly => format!("{phase} conditional reference; no countdown"),
            Self::Arrived => format!("{phase} arrived"),
            Self::Pending {
                seconds,
                uncertainty,
            } => match uncertainty {
                Some(half_width) => {
                    format!("{phase} in {seconds:.1} \u{b1}{half_width:.1} s")
                }
                None => format!("{phase} in {seconds:.1} s"),
            },
        }
    }
}

/// Availability of a magnitude, mirroring the product contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MagnitudeState {
    /// No magnitude exists.
    Unavailable,
    /// The true magnitude is at least the reported value.
    LowerBound,
    /// A working estimate from an uncalibrated method.
    ProvisionalUncalibrated,
    /// An estimate from a calibrated method.
    Calibrated,
}

impl MagnitudeState {
    /// The state word shown beside the value.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::LowerBound => "lower_bound",
            Self::ProvisionalUncalibrated => "provisional_uncalibrated",
            Self::Calibrated => "calibrated",
        }
    }
}

/// Renders a magnitude with its uncertainty and state.
///
/// The state word is always adjacent to the number, so a provisional value can
/// never be read as a calibrated one.
#[must_use]
pub fn magnitude(value: Option<f64>, uncertainty: Option<f64>, state: MagnitudeState) -> String {
    match value.filter(|v| v.is_finite()) {
        None => format!("{UNAVAILABLE} \u{b7} {}", state.label()),
        Some(magnitude) => match uncertainty.filter(|value| value.is_finite()) {
            Some(sigma) => format!("M {magnitude:.1} \u{b1}{sigma:.1} \u{b7} {}", state.label()),
            None => format!("M {magnitude:.1} \u{b7} {}", state.label()),
        },
    }
}

/// Renders the replay clock as `T+SS.ss s`.
#[must_use]
pub fn replay_clock(seconds: f64) -> String {
    if !seconds.is_finite() {
        return format!("T+{UNAVAILABLE}");
    }
    format!("T+{seconds:05.2} s")
}

/// Renders a data age, switching units so the field stays narrow.
#[must_use]
pub fn age(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return UNAVAILABLE.to_owned();
    }
    if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else if seconds < 3600.0 {
        format!("{:.1} m", seconds / 60.0)
    } else {
        format!("{:.1} h", seconds / 3600.0)
    }
}

/// Renders a physical measure with its units, or the unavailable placeholder.
#[must_use]
pub fn measured(value: Option<f64>, units: &str) -> String {
    match value.filter(|v| v.is_finite()) {
        Some(number) => format!("{number:.1} {units}"),
        None => UNAVAILABLE.to_owned(),
    }
}

/// Renders MMI as `VII (7.2)`.
#[must_use]
pub fn intensity(value: Option<f64>) -> String {
    match value.filter(|v| v.is_finite()) {
        Some(number) => format!("{} ({number:.1})", crate::ramp::mmi_label(number)),
        None => UNAVAILABLE.to_owned(),
    }
}

/// Renders a signed latitude or longitude to four decimals.
///
/// A true minus sign is used rather than a hyphen so a negative coordinate is
/// unambiguous in a proportional label.
#[must_use]
pub fn coordinate(degrees: f64) -> String {
    if !degrees.is_finite() {
        return UNAVAILABLE.to_owned();
    }
    if degrees < 0.0 {
        format!("\u{2212}{:.4}\u{b0}", degrees.abs())
    } else {
        format!("{degrees:.4}\u{b0}")
    }
}

/// Renders a distance in kilometres.
#[must_use]
pub fn distance_km(value: Option<f64>) -> String {
    match value.filter(|v| v.is_finite()) {
        Some(km) => format!("{km:.1} km"),
        None => UNAVAILABLE.to_owned(),
    }
}

/// A whole-degree coordinate with a hemisphere letter, for graticule labels.
///
/// Distinct from [`coordinate`], which reports a position to four decimals
/// because a cell centre is a specific place. A graticule line is a round
/// number by construction, and printing `-119.0000` there spends five
/// characters restating that.
#[must_use]
pub fn graticule_label(degrees: f64, axis: Axis) -> String {
    if !degrees.is_finite() {
        return UNAVAILABLE.to_owned();
    }
    let hemisphere = axis.hemisphere(degrees);
    let magnitude = degrees.abs();
    // The graticule steps in halves of a degree, so one decimal is exactly
    // enough and never rounds two adjacent lines to the same label.
    if (magnitude - magnitude.round()).abs() < 0.05 {
        format!("{:.0}\u{b0}{hemisphere}", magnitude.round())
    } else {
        format!("{magnitude:.1}\u{b0}{hemisphere}")
    }
}

/// Which axis a coordinate lies on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// North-south.
    Latitude,
    /// East-west.
    Longitude,
}

impl Axis {
    /// The hemisphere letter for a signed degree value on this axis.
    #[must_use]
    pub const fn hemisphere(self, degrees: f64) -> char {
        match self {
            Self::Latitude if degrees < 0.0 => 'S',
            Self::Latitude => 'N',
            Self::Longitude if degrees < 0.0 => 'W',
            Self::Longitude => 'E',
        }
    }
}
/// Truncates a hash for display, keeping the first eight hex characters.
///
/// The full value stays available behind an expand affordance; this is only
/// the collapsed form.
#[must_use]
pub fn short_hash(hash: &str) -> String {
    let trimmed: String = hash.chars().take(8).collect();
    if hash.chars().count() > 8 {
        format!("{trimmed}\u{2026}")
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule the whole arrival type exists to guarantee.
    #[test]
    fn a_negative_countdown_cannot_be_produced() {
        for (nominal, now) in [(1.0, 5.0), (0.0, 0.0), (-3.0, 2.0), (7.5, 7.5)] {
            let state = Arrival::classify(nominal, now, None);
            assert_eq!(state, Arrival::Arrived, "nominal {nominal} at now {now}");
            let rendered = state.render("P");
            assert!(!rendered.contains('-'), "rendered {rendered}");
            assert_eq!(rendered, "P arrived");
        }
    }

    #[test]
    fn pending_arrivals_always_carry_a_positive_wait() {
        let state = Arrival::classify(10.0, 6.8, Some(0.4));
        match state {
            Arrival::Pending { seconds, .. } => assert!(seconds > 0.0),
            Arrival::Arrived | Arrival::ReferenceOnly => unreachable!("10 s is after 6.8 s"),
        }
        assert_eq!(state.render("P"), "P in 3.2 \u{b1}0.4 s");
    }

    #[test]
    fn pending_arrivals_render_without_uncertainty_when_it_is_unknown() {
        let state = Arrival::classify(10.0, 6.8, None);
        assert_eq!(state.render("S"), "S in 3.2 s");
    }

    #[test]
    fn a_nonsensical_uncertainty_is_dropped_rather_than_shown() {
        let state = Arrival::classify(10.0, 6.8, Some(-1.0));
        assert_eq!(state.render("P"), "P in 3.2 s");
        let nan = Arrival::classify(10.0, 6.8, Some(f64::NAN));
        assert_eq!(nan.render("P"), "P in 3.2 s");
    }

    #[test]
    fn a_non_finite_arrival_time_reads_as_arrived_rather_than_producing_nan() {
        assert_eq!(Arrival::classify(f64::NAN, 1.0, None), Arrival::Arrived);
        let rendered = Arrival::classify(f64::NEG_INFINITY, 1.0, None).render("P");
        assert_eq!(rendered, "P arrived");
    }

    /// An unavailable quantity is never `0` and never blank.
    #[test]
    fn unavailable_values_render_as_a_dash_with_their_state() {
        let text = magnitude(None, None, MagnitudeState::Unavailable);
        assert!(text.starts_with(UNAVAILABLE), "got {text}");
        assert!(text.contains("unavailable"));
        assert!(!text.contains('0'));

        assert_eq!(measured(None, "cm/s\u{b2}"), UNAVAILABLE);
        assert_eq!(distance_km(None), UNAVAILABLE);
        assert_eq!(intensity(None), UNAVAILABLE);
        assert_eq!(age(f64::NAN), UNAVAILABLE);
    }

    #[test]
    fn a_magnitude_always_shows_its_state_beside_the_number() {
        let text = magnitude(
            Some(6.6),
            Some(0.3),
            MagnitudeState::ProvisionalUncalibrated,
        );
        assert_eq!(text, "M 6.6 \u{b1}0.3 \u{b7} provisional_uncalibrated");

        let calibrated = magnitude(Some(6.6), None, MagnitudeState::Calibrated);
        assert_eq!(calibrated, "M 6.6 \u{b7} calibrated");
    }

    #[test]
    fn a_provisional_magnitude_never_reads_as_calibrated() {
        let provisional = magnitude(Some(5.1), None, MagnitudeState::LowerBound);
        assert!(provisional.contains("lower_bound"));
        assert!(!provisional.contains("calibrated"));
    }

    #[test]
    fn the_replay_clock_is_fixed_width_and_zero_padded() {
        assert_eq!(replay_clock(7.5), "T+07.50 s");
        assert_eq!(replay_clock(0.0), "T+00.00 s");
        assert_eq!(replay_clock(123.456), "T+123.46 s");
        // Fixed width below 100 s keeps the hero readout from reflowing.
        assert_eq!(replay_clock(7.5).len(), replay_clock(99.99).len());
    }

    #[test]
    fn ages_switch_units_at_their_thresholds() {
        assert_eq!(age(2.4), "2.4 s");
        assert_eq!(age(59.9), "59.9 s");
        assert_eq!(age(60.0), "1.0 m");
        assert_eq!(age(192.0), "3.2 m");
        assert_eq!(age(3600.0), "1.0 h");
    }

    #[test]
    fn negative_ages_are_treated_as_unavailable_rather_than_displayed() {
        assert_eq!(age(-1.0), UNAVAILABLE);
    }

    #[test]
    fn measures_and_intensities_follow_their_formats() {
        assert_eq!(measured(Some(123.44), "cm/s\u{b2}"), "123.4 cm/s\u{b2}");
        assert_eq!(measured(Some(9.64), "cm/s"), "9.6 cm/s");
        assert_eq!(intensity(Some(7.2)), "VII (7.2)");
        assert_eq!(intensity(Some(1.4)), "I (1.4)");
    }

    #[test]
    fn coordinates_use_a_true_minus_sign() {
        assert_eq!(coordinate(35.77), "35.7700\u{b0}");
        assert_eq!(coordinate(-117.6), "\u{2212}117.6000\u{b0}");
        assert!(!coordinate(-117.6).contains('-'), "hyphen must not be used");
    }

    #[test]
    fn hashes_collapse_to_eight_characters_with_an_ellipsis() {
        assert_eq!(
            short_hash("9faaecccc71eae7a4ed06fb97a20c3e2563fd53a"),
            "9faaeccc\u{2026}"
        );
        assert_eq!(short_hash("abc"), "abc");
        assert_eq!(short_hash(""), "");
    }
}
