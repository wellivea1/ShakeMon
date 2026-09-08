//! Exact metadata dates independent of the narrower waveform/receipt clock range.

use std::{cmp::Ordering, fmt};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{Error as _, Visitor},
};

use crate::{DomainError, UtcTimestamp};

/// A metadata epoch in UTC, from 1900-01-01 through 9999-12-31 inclusive.
/// Nanosecond integers fitting i64 retain their legacy JSON representation;
/// wider values use canonical decimal strings to avoid floating-point loss.
/// This type never expands the accepted sample or receipt timestamp range.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct MetadataEpochTimestamp(i128);

impl MetadataEpochTimestamp {
    pub fn from_unix_nanos(value: i128) -> Result<Self, DomainError> {
        if !(-2_208_988_800_000_000_000..=253_402_300_799_999_999_999).contains(&value) {
            return Err(DomainError::InvalidMetadataTimestamp);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub const fn from_utc(value: UtcTimestamp) -> Self {
        Self(value.unix_nanos() as i128)
    }

    #[must_use]
    pub const fn unix_nanos(self) -> i128 {
        self.0
    }

    /// Exact conversion only; no clamping and no open-ended substitute.
    pub fn legacy_utc(self) -> Result<UtcTimestamp, DomainError> {
        let nanos = i64::try_from(self.0).map_err(|_| DomainError::InvalidMetadataTimestamp)?;
        UtcTimestamp::from_metadata_epoch_unix_nanos(nanos)
    }
}

impl Serialize for MetadataEpochTimestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match i64::try_from(self.0) {
            Ok(value) => serializer.serialize_i64(value),
            Err(_) => serializer.serialize_str(&self.0.to_string()),
        }
    }
}

impl<'de> Deserialize<'de> for MetadataEpochTimestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TimestampVisitor;
        impl Visitor<'_> for TimestampVisitor {
            type Value = MetadataEpochTimestamp;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(
                    "metadata nanoseconds as an i64 integer or a canonical wider decimal string",
                )
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
                MetadataEpochTimestamp::from_unix_nanos(i128::from(value)).map_err(E::custom)
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
                self.visit_i64(i64::try_from(value).map_err(E::custom)?)
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                if value.len() > 21 {
                    return Err(E::custom("metadata timestamp string is too long"));
                }
                let nanos: i128 = value.parse().map_err(E::custom)?;
                if i64::try_from(nanos).is_ok() || nanos.to_string() != value {
                    return Err(E::custom("metadata timestamp string is not canonical"));
                }
                MetadataEpochTimestamp::from_unix_nanos(nanos).map_err(E::custom)
            }
        }
        deserializer
            .deserialize_any(TimestampVisitor)
            .map_err(D::Error::custom)
    }
}

impl PartialEq<UtcTimestamp> for MetadataEpochTimestamp {
    fn eq(&self, other: &UtcTimestamp) -> bool {
        self.0 == i128::from(other.unix_nanos())
    }
}
impl PartialOrd<UtcTimestamp> for MetadataEpochTimestamp {
    fn partial_cmp(&self, other: &UtcTimestamp) -> Option<Ordering> {
        self.0.partial_cmp(&i128::from(other.unix_nanos()))
    }
}
impl PartialEq<MetadataEpochTimestamp> for UtcTimestamp {
    fn eq(&self, other: &MetadataEpochTimestamp) -> bool {
        other == self
    }
}
impl PartialOrd<MetadataEpochTimestamp> for UtcTimestamp {
    fn partial_cmp(&self, other: &MetadataEpochTimestamp) -> Option<Ordering> {
        i128::from(self.unix_nanos()).partial_cmp(&other.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wide_metadata_time_roundtrips_exactly_without_expanding_sample_clocks()
    -> Result<(), Box<dyn std::error::Error>> {
        let nanos = 16_756_761_599_123_456_789;
        let future = MetadataEpochTimestamp::from_unix_nanos(nanos)?;
        let json = serde_json::to_string(&future)?;
        assert_eq!(json, "\"16756761599123456789\"");
        assert_eq!(
            serde_json::from_str::<MetadataEpochTimestamp>(&json)?,
            future
        );
        assert!(future.legacy_utc().is_err());
        assert!(UtcTimestamp::from_unix_nanos(4_102_444_800_000_000_001).is_err());
        for invalid in [
            "16756761599123456789",
            "\"+16756761599123456789\"",
            "\"016756761599123456789\"",
            "\"123\"",
            "\"253402300800000000000\"",
        ] {
            assert!(serde_json::from_str::<MetadataEpochTimestamp>(invalid).is_err());
        }
        let old = MetadataEpochTimestamp::from_unix_nanos(-1)?;
        assert_eq!(serde_json::to_string(&old)?, "-1");
        assert_eq!(serde_json::from_str::<MetadataEpochTimestamp>("-1")?, old);
        Ok(())
    }
}
