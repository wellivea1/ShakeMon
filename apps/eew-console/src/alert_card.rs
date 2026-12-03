//! The alert card's tiers beyond its headline (setup and alert usability
//! review, 2026-12-01; planning doc 12 §4.3).
//!
//! Timing is a range with its basis, never a single countdown, zero or a
//! negative number. Shaking names its basis. Protective wording stays
//! conditional because public warnings are disabled. The footer carries data
//! age, clock state and the pointer to official alerts.

use eew_products::site_arrival::{ConditionalArrivals, SiteReferenceClock};

pub(crate) const ACTION_NOTE: &str =
    "If you feel shaking or get an official alert: Drop, Cover, Hold On.";
pub(crate) const OFFICIAL_FIRST: &str =
    "Official alerts come first, such as Wireless Emergency Alerts or MyShake in California.";
pub(crate) const MODEL_SPREAD: &str = "Model spread, not calibrated";

/// When strong shaking (S waves) is expected at the saved location.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Timing {
    /// Expected between these many seconds from now.
    Ahead { earliest_s: f64, latest_s: f64 },
    /// The expected window has started.
    Arriving,
    /// The latest expected arrival passed this many seconds ago.
    Passed { ago_s: f64 },
    /// The alert came after the latest expected arrival.
    NoWarning,
}

impl Timing {
    /// From fast and slow model S arrivals and the elapsed time, all in
    /// seconds after the same reference. `issued_s` is when this alert first
    /// appeared on that scale, when known.
    pub(crate) fn from_window(
        fast_s: f64,
        slow_s: f64,
        elapsed_s: f64,
        issued_s: Option<f64>,
    ) -> Option<Self> {
        if !(fast_s.is_finite() && slow_s.is_finite() && elapsed_s.is_finite()) || slow_s < fast_s {
            return None;
        }
        if issued_s.is_some_and(|issued| issued.is_finite() && issued >= slow_s) {
            return Some(Self::NoWarning);
        }
        let earliest_s = fast_s - elapsed_s;
        let latest_s = slow_s - elapsed_s;
        Some(if latest_s < 0.0 {
            Self::Passed { ago_s: -latest_s }
        } else if earliest_s <= 0.0 {
            Self::Arriving
        } else {
            Self::Ahead {
                earliest_s,
                latest_s,
            }
        })
    }

    /// Whole seconds, rounded outward so the range never looks narrower.
    pub(crate) fn headline(self) -> String {
        match self {
            Self::Ahead {
                earliest_s,
                latest_s,
            } => {
                let low = earliest_s.floor().max(1.0);
                let high = latest_s.ceil().max(low);
                if high - low < 1.0 {
                    format!("Strong shaking possible in about {low:.0} s")
                } else {
                    format!("Strong shaking possible in about {low:.0}–{high:.0} s")
                }
            }
            Self::Arriving => "Strong shaking may be arriving now".to_owned(),
            Self::Passed { ago_s } => format!(
                "Expected arrival passed about {:.0} s ago; shaking may continue",
                ago_s.ceil().max(1.0)
            ),
            Self::NoWarning => {
                "Too close for advance warning: shaking may arrive with or before this alert"
                    .to_owned()
            }
        }
    }

    /// The band's large figure: a range rounded outward, or a word once the
    /// window has arrived. Never zero, a single countdown or a negative time.
    pub(crate) fn short(self) -> String {
        match self {
            Self::Ahead {
                earliest_s,
                latest_s,
            } => {
                let low = earliest_s.floor().max(1.0);
                let high = latest_s.ceil().max(low + 1.0);
                format!("≈{low:.0}–{high:.0} s")
            }
            Self::Arriving | Self::NoWarning => "NOW".to_owned(),
            Self::Passed { .. } => "PASSED".to_owned(),
        }
    }

    /// The small line under the band's figure.
    pub(crate) const fn caption(self) -> &'static str {
        match self {
            Self::Ahead { .. } => "uncalibrated estimate",
            Self::Arriving => "shaking may be arriving",
            Self::Passed { .. } => "window passed; shaking may continue",
            Self::NoWarning => "too close for warning",
        }
    }

    /// The expected window as fractions of a 0–30 s fuse, while ahead.
    pub(crate) fn fuse(self) -> Option<(f32, f32)> {
        let Self::Ahead {
            earliest_s,
            latest_s,
        } = self
        else {
            return None;
        };
        #[allow(
            clippy::cast_possible_truncation,
            reason = "fractions of a 30 s scale map to screen points"
        )]
        let fraction = |s: f64| (s.clamp(0.0, 30.0) / 30.0) as f32;
        Some((
            fraction(earliest_s),
            fraction(latest_s).max(fraction(earliest_s)),
        ))
    }

    /// A coarse horizon that does not depend on reading the numbers.
    pub(crate) fn horizon(self) -> Option<&'static str> {
        match self {
            Self::Ahead { earliest_s, .. } if earliest_s <= 10.0 => Some("Seconds away"),
            Self::Ahead { earliest_s, .. } if earliest_s <= 30.0 => Some("Within half a minute"),
            Self::Ahead { .. } => Some("About a minute or more"),
            _ => None,
        }
    }
}

/// Timing from one site-arrival reference at the given wall time.
///
/// Live references use the host UTC clock, which stays unqualified; replay
/// references map the replay position through their recorded evaluation.
pub(crate) fn timing_from_reference(
    clock: &SiteReferenceClock,
    arrivals: &ConditionalArrivals,
    now_unix_nanos: i64,
    replay_position_ns: Option<u64>,
) -> Option<(Timing, &'static str)> {
    let (now, basis) = match clock {
        SiteReferenceClock::Live { .. } => (now_unix_nanos, "host clock unqualified"),
        SiteReferenceClock::Replay {
            evaluated_replay_nanos,
            evaluated_unix_nanos,
        } => {
            let position = i64::try_from(replay_position_ns?).ok()?;
            let evaluated = i64::try_from(*evaluated_replay_nanos).ok()?;
            (
                evaluated_unix_nanos.checked_add(position.checked_sub(evaluated)?)?,
                "replay clock",
            )
        }
    };
    let delta = now.checked_sub(arrivals.source_session_start_unix_nanos)?;
    let whole = i32::try_from(delta.div_euclid(1_000_000_000)).ok()?;
    let fraction = u32::try_from(delta.rem_euclid(1_000_000_000)).ok()?;
    let elapsed_s = f64::from(whole) + f64::from(fraction) / 1_000_000_000.0;
    let [fast, _, slow] = arrivals.s_sensitivity_s;
    Timing::from_window(fast, slow, elapsed_s, None).map(|timing| (timing, basis))
}

/// Optional tiers drawn under the card headline.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Facts {
    pub(crate) timing: Option<Timing>,
    pub(crate) timing_basis: Option<String>,
    pub(crate) shaking: Option<String>,
    pub(crate) action: bool,
    pub(crate) source: Option<String>,
    pub(crate) footer: Option<String>,
    /// Expected intensity range, only when a producer supplied one.
    pub(crate) intensity: Option<(u8, u8)>,
    /// A few words for the band: the shaking basis or expected strength.
    pub(crate) shaking_short: Option<String>,
    pub(crate) revision: Option<u64>,
}

impl Facts {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// A clearly labelled sample of a full alert for display tests.
    pub(crate) fn sample() -> Self {
        Self {
            timing: Some(Timing::Ahead {
                earliest_s: 9.0,
                latest_s: 14.0,
            }),
            timing_basis: Some(format!("{MODEL_SPREAD} · sample clock")),
            shaking: Some(
                "Expected shaking: moderate to strong (intensity V–VI), uncalibrated".to_owned(),
            ),
            action: true,
            source: Some(
                "M 5.1 preliminary local magnitude (±0.4) · 38 km SE of you · revision 3"
                    .to_owned(),
            ),
            footer: Some(format!("Updated 2 s ago · {OFFICIAL_FIRST}")),
            intensity: Some((5, 6)),
            shaking_short: Some("Moderate to strong".to_owned()),
            revision: Some(3),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_is_a_range_and_never_zero_or_negative() {
        let ahead = Timing::from_window(20.0, 26.0, 11.2, None).expect("timing");
        assert_eq!(
            ahead,
            Timing::Ahead {
                earliest_s: 20.0 - 11.2,
                latest_s: 26.0 - 11.2
            }
        );
        assert_eq!(ahead.headline(), "Strong shaking possible in about 8–15 s");
        assert_eq!(ahead.horizon(), Some("Seconds away"));
        let arriving = Timing::from_window(20.0, 26.0, 21.0, None).expect("timing");
        assert_eq!(arriving, Timing::Arriving);
        assert!(!arriving.headline().contains("0 s"));
        let passed = Timing::from_window(20.0, 26.0, 30.4, None).expect("timing");
        assert_eq!(
            passed.headline(),
            "Expected arrival passed about 5 s ago; shaking may continue"
        );
        assert_eq!(
            Timing::from_window(20.0, 26.0, 5.0, Some(27.0)),
            Some(Timing::NoWarning)
        );
        let narrow = Timing::Ahead {
            earliest_s: 0.2,
            latest_s: 0.9,
        };
        assert_eq!(narrow.headline(), "Strong shaking possible in about 1 s");
        assert_eq!(
            Timing::from_window(26.0, 20.0, 1.0, None),
            None,
            "slow < fast"
        );
        assert_eq!(Timing::from_window(f64::NAN, 20.0, 1.0, None), None);
        assert_eq!(
            Timing::Ahead {
                earliest_s: 45.0,
                latest_s: 60.0
            }
            .horizon(),
            Some("About a minute or more")
        );
    }

    #[test]
    fn references_use_their_own_clock() {
        let arrivals = ConditionalArrivals {
            source_session_start_unix_nanos: 1_000_000_000_000,
            model_id: "test".to_owned(),
            source_configuration_sha256: "0".repeat(64),
            slant_distance_km: 40.0,
            p_sensitivity_s: [6.0, 7.0, 8.0],
            s_sensitivity_s: [10.0, 12.0, 14.0],
        };
        let live = SiteReferenceClock::Live {
            evaluation_utc: eew_domain::UtcTimestamp::from_unix_nanos(1_000_000_000_000)
                .expect("utc"),
            evaluation_monotonic: eew_domain::MonotonicTimestamp::from_nanos(1),
            published_utc: eew_domain::UtcTimestamp::from_unix_nanos(1_000_000_000_000)
                .expect("utc"),
            published_monotonic: eew_domain::MonotonicTimestamp::from_nanos(2),
            expiry_monotonic: None,
            clock_basis: "test".to_owned(),
            data_age_qualified: false,
        };
        let (timing, basis) =
            timing_from_reference(&live, &arrivals, 1_004_000_000_000, None).expect("live");
        assert_eq!(basis, "host clock unqualified");
        assert_eq!(
            timing,
            Timing::Ahead {
                earliest_s: 6.0,
                latest_s: 10.0
            }
        );
        let replay = SiteReferenceClock::Replay {
            evaluated_replay_nanos: 2_000_000_000,
            evaluated_unix_nanos: 1_002_000_000_000,
        };
        assert_eq!(
            timing_from_reference(&replay, &arrivals, 0, None),
            None,
            "a replay reference needs the replay position"
        );
        let (timing, basis) =
            timing_from_reference(&replay, &arrivals, 0, Some(13_000_000_000)).expect("replay");
        assert_eq!(basis, "replay clock");
        assert_eq!(timing, Timing::Arriving);
    }

    #[test]
    fn the_sample_is_complete_and_conditional() {
        let sample = Facts::sample();
        assert!(!sample.is_empty() && Facts::default().is_empty());
        assert!(sample.action && ACTION_NOTE.starts_with("If you feel shaking"));
        assert!(
            sample
                .timing_basis
                .as_deref()
                .is_some_and(|basis| basis.contains("not calibrated"))
        );
        assert!(
            sample
                .footer
                .as_deref()
                .is_some_and(|footer| footer.contains("Official alerts come first"))
        );
    }
}
