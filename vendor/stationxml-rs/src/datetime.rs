//! Shared UTC handling preserving the inventory's existing wire representation.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use crate::error::{Result, StationXmlError};

/// UTC metadata date with the inventory's original RFC3339 string encoding.
/// A legacy leap second retains second 59 plus a marker; its epoch folds forward
/// by one second, matching the old decoder. Scientific admission remains the
/// caller's policy, including modern leap-second and precision refusal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UtcDateTime {
    base: OffsetDateTime,
    leap_second: bool,
}

impl UtcDateTime {
    /// Current UTC for the existing optional inventory-writer default.
    #[must_use]
    pub fn now_utc() -> Self {
        Self {
            base: OffsetDateTime::now_utc(),
            leap_second: false,
        }
    }

    /// Exact epoch nanoseconds, including the legacy leap-second fold.
    #[must_use]
    pub fn unix_timestamp_nanos(&self) -> i128 {
        self.base.unix_timestamp_nanos() + if self.leap_second { 1_000_000_000 } else { 0 }
    }

    fn rfc3339(&self, fractional: bool) -> String {
        let second = if self.leap_second {
            60
        } else {
            self.base.second()
        };
        let year = if self.base.year() < 0 {
            format!("-{:04}", self.base.year().unsigned_abs())
        } else {
            format!("{:04}", self.base.year())
        };
        let mut output = format!(
            "{year}-{:02}-{:02}T{:02}:{:02}:{second:02}",
            u8::from(self.base.month()),
            self.base.day(),
            self.base.hour(),
            self.base.minute()
        );
        let nanos = self.base.nanosecond();
        if fractional && nanos != 0 {
            if nanos.is_multiple_of(1_000_000) {
                output.push_str(&format!(".{:03}", nanos / 1_000_000));
            } else if nanos.is_multiple_of(1_000) {
                output.push_str(&format!(".{:06}", nanos / 1_000));
            } else {
                output.push_str(&format!(".{nanos:09}"));
            }
        }
        output.push('Z');
        output
    }
}

impl std::str::FromStr for UtcDateTime {
    type Err = StationXmlError;
    fn from_str(value: &str) -> Result<Self> {
        parse_datetime(value)
    }
}

impl Serialize for UtcDateTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.rfc3339(true))
    }
}

impl<'de> Deserialize<'de> for UtcDateTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        parse_with_timezone_policy(&value, false).map_err(serde::de::Error::custom)
    }
}

/// Parse ISO datetime, preserving the existing timezone-free UTC convention.
pub fn parse_datetime(value: &str) -> Result<UtcDateTime> {
    parse_with_timezone_policy(value, true)
}

fn parse_with_timezone_policy(value: &str, timezone_free: bool) -> Result<UtcDateTime> {
    let leap_second = value.as_bytes().get(17..19) == Some(b"60");
    let mut adjusted = value.to_owned();
    if leap_second {
        adjusted.replace_range(17..19, "59");
    }
    // Preserve the old raw decoder's RFC3339 space-separator handling.
    if adjusted.as_bytes().get(10) == Some(&b' ') {
        adjusted.replace_range(10..11, "T");
    }
    let parsed = OffsetDateTime::parse(&adjusted, &Rfc3339)
        .or_else(|error| {
            if timezone_free {
                OffsetDateTime::parse(&format!("{adjusted}Z"), &Rfc3339)
            } else {
                Err(error)
            }
        })
        .map_err(|_| StationXmlError::InvalidData(format!("cannot parse datetime: '{value}'")))?;
    Ok(UtcDateTime {
        base: parsed.checked_to_offset(UtcOffset::UTC).ok_or_else(|| {
            StationXmlError::InvalidData(
                "UTC conversion is outside the supported calendar".to_owned(),
            )
        })?,
        leap_second,
    })
}

/// Parse an optional datetime string.
pub fn parse_datetime_opt(s: &Option<String>) -> Result<Option<UtcDateTime>> {
    match s {
        Some(s) if !s.is_empty() => Ok(Some(parse_datetime(s)?)),
        _ => Ok(None),
    }
}

/// Format UTC with the existing XML writer's whole-second precision.
pub fn format_datetime(dt: &UtcDateTime) -> String {
    dt.rfc3339(false)
}

/// Format an optional UTC date.
pub fn format_datetime_opt(dt: &Option<UtcDateTime>) -> Option<String> {
    dt.as_ref().map(format_datetime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rfc3339_z() {
        let dt = parse_datetime("2026-02-20T00:00:00Z").unwrap();
        assert_eq!(dt.base.year(), 2026);
        assert_eq!(u8::from(dt.base.month()), 2);
    }

    #[test]
    fn parse_rfc3339_offset() {
        let dt = parse_datetime("2026-02-20T00:00:00+00:00").unwrap();
        assert_eq!(dt.base.year(), 2026);
    }

    #[test]
    fn parse_no_timezone() {
        let dt = parse_datetime("2026-02-20T00:00:00").unwrap();
        assert_eq!(dt.base.year(), 2026);
    }

    #[test]
    fn parse_fractional() {
        let dt = parse_datetime("2026-02-20T12:30:45.123Z").unwrap();
        assert_eq!(dt.base.hour(), 12);
    }

    #[test]
    fn parse_fractional_no_tz() {
        let dt = parse_datetime("2026-02-20T12:30:45.123").unwrap();
        assert_eq!(dt.base.hour(), 12);
    }

    #[test]
    fn parse_microseconds() {
        let dt = parse_datetime("2026-02-20T12:30:45.0000Z").unwrap();
        assert_eq!(dt.base.hour(), 12);
    }

    #[test]
    fn parse_invalid() {
        assert!(parse_datetime("not-a-date").is_err());
    }

    #[test]
    fn parse_opt_none() {
        assert_eq!(parse_datetime_opt(&None).unwrap(), None);
    }

    #[test]
    fn parse_opt_empty() {
        assert_eq!(parse_datetime_opt(&Some("".into())).unwrap(), None);
    }

    #[test]
    fn format_roundtrip() {
        let dt = parse_datetime("2026-02-20T12:30:45Z").unwrap();
        let s = format_datetime(&dt);
        assert_eq!(s, "2026-02-20T12:30:45Z");
    }

    #[test]
    fn format_opt_none() {
        assert_eq!(format_datetime_opt(&None), None);
    }
}
