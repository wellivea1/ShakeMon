//! Protocol time: UTC on the wire, and the replay clock the backend owns.
//!
//! The wire form is RFC 3339 with an explicit `Z`. A local-offset timestamp is
//! refused rather than converted, because a protocol that accepts both has two
//! representations of one instant and will eventually disagree with itself
//! about which one a log line meant.

use std::fmt;

use eew_domain::UtcTimestamp;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Why a protocol timestamp or rate was refused.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TimeError {
    #[error("timestamp is not RFC 3339")]
    Malformed,
    #[error("timestamp must be UTC; a local offset is not a protocol timestamp")]
    NotUtc,
    #[error("timestamp is outside the supported range")]
    OutOfRange,
    #[error("replay rate must be positive")]
    RateNotPositive,
}

/// One UTC instant, carried as RFC 3339 and compared as nanoseconds.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProtocolTimestamp(UtcTimestamp);

impl ProtocolTimestamp {
    /// Wraps a validated domain timestamp.
    #[must_use]
    pub const fn from_utc(value: UtcTimestamp) -> Self {
        Self(value)
    }

    /// The underlying domain timestamp.
    #[must_use]
    pub const fn utc(self) -> UtcTimestamp {
        self.0
    }

    #[must_use]
    pub const fn unix_nanos(self) -> i64 {
        self.0.unix_nanos()
    }

    /// Parses one RFC 3339 UTC timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`TimeError`] when the text is malformed, carries a non-UTC
    /// offset, or falls outside the supported instant range.
    pub fn parse(text: &str) -> Result<Self, TimeError> {
        let parsed = OffsetDateTime::parse(text, &Rfc3339).map_err(|_| TimeError::Malformed)?;
        if !parsed.offset().is_utc() {
            return Err(TimeError::NotUtc);
        }
        let nanos =
            i64::try_from(parsed.unix_timestamp_nanos()).map_err(|_| TimeError::OutOfRange)?;
        UtcTimestamp::from_unix_nanos(nanos)
            .map(Self)
            .map_err(|_| TimeError::OutOfRange)
    }

    /// Renders one RFC 3339 UTC timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`TimeError::OutOfRange`] when the instant cannot be formatted.
    pub fn render(self) -> Result<String, TimeError> {
        OffsetDateTime::from_unix_timestamp_nanos(i128::from(self.0.unix_nanos()))
            .map_err(|_| TimeError::OutOfRange)?
            .format(&Rfc3339)
            .map_err(|_| TimeError::OutOfRange)
    }
}

impl fmt::Display for ProtocolTimestamp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.render() {
            Ok(text) => formatter.write_str(&text),
            Err(_) => write!(formatter, "<unrenderable:{}>", self.0.unix_nanos()),
        }
    }
}

impl Serialize for ProtocolTimestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.render()
            .map_err(serde::ser::Error::custom)
            .and_then(|text| serializer.serialize_str(&text))
    }
}

impl<'de> Deserialize<'de> for ProtocolTimestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(D::Error::custom)
    }
}

/// The replay rate, as an exact ratio.
///
/// A ratio rather than a float because replay position is integer nanoseconds
/// and must be reproducible: `1/3` speed advanced by a float would drift from
/// the same replay run on another machine, and two runs of one archive that
/// disagree about where they are is exactly what replay exists to rule out.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Rate {
    pub numerator: u32,
    pub denominator: u32,
}

impl Rate {
    /// Original time: one second of replay per second of wall clock.
    pub const ORIGINAL: Self = Self {
        numerator: 1,
        denominator: 1,
    };

    /// Validates a positive rate.
    ///
    /// # Errors
    ///
    /// Returns [`TimeError::RateNotPositive`] when either term is zero.
    pub const fn new(numerator: u32, denominator: u32) -> Result<Self, TimeError> {
        if numerator == 0 || denominator == 0 {
            return Err(TimeError::RateNotPositive);
        }
        Ok(Self {
            numerator,
            denominator,
        })
    }

    /// Whether this rate is exactly original time.
    #[must_use]
    pub const fn is_original(self) -> bool {
        self.numerator == self.denominator
    }
}

/// What the backend clock is doing.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockRunState {
    Paused,
    Running,
    /// The backend has stopped advancing because it no longer trusts its input.
    Stalled,
}

/// The backend's clock, reported with every snapshot and every delta.
///
/// It travels on the delta rather than only on the snapshot because replay time
/// advances continuously and a client that learned the clock once would animate
/// against a stale one.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClockState {
    pub state: ClockRunState,
    /// When the backend observed this clock.
    pub observed_at_utc: ProtocolTimestamp,
    /// The data instant being replayed, absent in a demo with no archive time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_time_utc: Option<ProtocolTimestamp>,
    /// Position within the session, in nanoseconds from its start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_position_ns: Option<u64>,
    /// How far the client may animate before it must stop and say so.
    pub clock_uncertainty_ns: u64,
    pub rate: Rate,
}

impl ClockState {
    /// Whether a client may still animate against this clock at `elapsed`.
    ///
    /// The rule the console needs on IPC loss: animation is permitted only
    /// while the elapsed time since the clock was observed stays inside the
    /// backend's stated uncertainty. Past that the view is not merely old, it
    /// is unknown, and continuing to move it would invent scientific time.
    #[must_use]
    pub const fn may_animate_after(self, elapsed_ns: u64) -> bool {
        matches!(self.state, ClockRunState::Running) && elapsed_ns <= self.clock_uncertainty_ns
    }
}

#[cfg(test)]
mod tests {
    use super::{ClockRunState, ClockState, ProtocolTimestamp, Rate, TimeError};

    #[test]
    fn a_protocol_timestamp_round_trips_utc() {
        let parsed = ProtocolTimestamp::parse("2026-08-19T06:50:01Z").expect("valid");
        assert_eq!(parsed.render().expect("renderable"), "2026-08-19T06:50:01Z");
    }

    #[test]
    fn a_local_offset_is_not_a_protocol_timestamp() {
        // The same instant, written with an offset. It is refused rather than
        // converted: accepting it would mean the protocol has two spellings for
        // one instant, and every later comparison has to know which was used.
        assert_eq!(
            ProtocolTimestamp::parse("2026-08-19T08:50:01+02:00"),
            Err(TimeError::NotUtc)
        );
        assert_eq!(
            ProtocolTimestamp::parse("not a time"),
            Err(TimeError::Malformed)
        );
    }

    #[test]
    fn a_rate_is_an_exact_ratio() {
        assert!(Rate::new(1, 4).is_ok());
        assert_eq!(Rate::new(0, 1), Err(TimeError::RateNotPositive));
        assert_eq!(Rate::new(1, 0), Err(TimeError::RateNotPositive));
        assert!(Rate::ORIGINAL.is_original());
        assert!(Rate::new(3, 3).expect("positive").is_original());
    }

    #[test]
    fn animation_stops_when_the_clock_becomes_uncertain() {
        let clock = ClockState {
            state: ClockRunState::Running,
            observed_at_utc: ProtocolTimestamp::parse("2026-08-19T06:50:01Z").expect("valid"),
            data_time_utc: None,
            replay_position_ns: Some(0),
            clock_uncertainty_ns: 500_000_000,
            rate: Rate::ORIGINAL,
        };
        assert!(clock.may_animate_after(0));
        assert!(clock.may_animate_after(500_000_000));
        assert!(!clock.may_animate_after(500_000_001));

        // A paused clock never animates, however fresh it is.
        let paused = ClockState {
            state: ClockRunState::Paused,
            ..clock
        };
        assert!(!paused.may_animate_after(0));
    }
}
