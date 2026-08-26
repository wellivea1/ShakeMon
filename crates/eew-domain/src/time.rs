use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

use crate::DomainError;

const MAX_SUPPORTED_UTC_NANOS: i64 = 4_102_444_800_000_000_000;

/// 1900-01-01T00:00:00Z in Unix-epoch nanoseconds.
///
/// Station metadata legitimately predates the Unix epoch: real FDSN documents
/// carry network and station epochs from the early twentieth century. The
/// Southern California network `CI` declares `startDate="1926-01-01"`, and
/// station `GSC` declares `1961-11-07`. A 1970 floor is an epoch-arithmetic
/// assumption, not a physical one, and applying it to instrument history
/// rejects valid provider documents.
const MIN_SUPPORTED_METADATA_UTC_NANOS: i64 = -2_208_988_800_000_000_000;

/// An external UTC/event timestamp represented as Unix-epoch nanoseconds.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct UtcTimestamp(i64);

impl<'de> Deserialize<'de> for UtcTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = i64::deserialize(deserializer)?;
        Self::from_unix_nanos(value).map_err(D::Error::custom)
    }
}

impl UtcTimestamp {
    /// Validates a UTC timestamp from 1970-01-01 through 2100-01-01 inclusive.
    pub fn from_unix_nanos(value: i64) -> Result<Self, DomainError> {
        if !(0..=MAX_SUPPORTED_UTC_NANOS).contains(&value) {
            return Err(DomainError::InvalidUtcTimestamp {
                value,
                reason: "supported range is 1970-01-01 through 2100-01-01",
            });
        }
        Ok(Self(value))
    }

    /// Validates a metadata epoch timestamp from 1900-01-01 through 2100-01-01.
    ///
    /// This is deliberately separate from [`Self::from_unix_nanos`]. Sample
    /// times must stay inside the modern range, because a pre-1970 sample time
    /// indicates a decoding fault rather than history. Only instrument-history
    /// bounds may reach back further, so the wider range is opt-in at the call
    /// site rather than granted to every timestamp in the system.
    pub fn from_metadata_epoch_unix_nanos(value: i64) -> Result<Self, DomainError> {
        if !(MIN_SUPPORTED_METADATA_UTC_NANOS..=MAX_SUPPORTED_UTC_NANOS).contains(&value) {
            return Err(DomainError::InvalidUtcTimestamp {
                value,
                reason: "supported metadata epoch range is 1900-01-01 through 2100-01-01",
            });
        }
        Ok(Self(value))
    }

    /// Returns Unix-epoch nanoseconds.
    #[must_use]
    pub const fn unix_nanos(self) -> i64 {
        self.0
    }
}

/// The server UTC time assigned once when a transport record arrives.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ServerReceiptTimestamp(UtcTimestamp);

impl<'de> Deserialize<'de> for ServerReceiptTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self::new(UtcTimestamp::deserialize(deserializer)?))
    }
}

impl ServerReceiptTimestamp {
    /// Marks a validated UTC value as a server-receipt boundary timestamp.
    #[must_use]
    pub const fn new(value: UtcTimestamp) -> Self {
        Self(value)
    }

    /// Returns the underlying UTC boundary value.
    #[must_use]
    pub const fn utc(self) -> UtcTimestamp {
        self.0
    }

    /// Computes non-negative data age in the UTC clock domain.
    pub fn data_age_since(self, event_time: UtcTimestamp) -> Result<DataAge, DomainError> {
        let receipt = self.0.unix_nanos();
        let event = event_time.unix_nanos();
        let delta = receipt
            .checked_sub(event)
            .ok_or(DomainError::ClockMovedBackwards {
                clock: "UTC",
                earlier: u64::try_from(event).unwrap_or_default(),
                later: u64::try_from(receipt).unwrap_or_default(),
            })?;
        let nanos = u64::try_from(delta).map_err(|_| DomainError::ClockMovedBackwards {
            clock: "UTC",
            earlier: u64::try_from(event).unwrap_or_default(),
            later: u64::try_from(receipt).unwrap_or_default(),
        })?;
        Ok(DataAge(DurationNanos(nanos)))
    }
}

/// A monotonic process timestamp measured from an injected clock origin.
///
/// This type intentionally has no arithmetic API accepting [`UtcTimestamp`].
///
/// ```compile_fail
/// use eew_domain::{MonotonicTimestamp, UtcTimestamp};
/// let monotonic = MonotonicTimestamp::from_nanos(10);
/// let utc = UtcTimestamp::from_unix_nanos(10)?;
/// let _invalid = monotonic.data_age_since(utc);
/// # Ok::<(), eew_domain::DomainError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct MonotonicTimestamp(u64);

impl<'de> Deserialize<'de> for MonotonicTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self::from_nanos(u64::deserialize(deserializer)?))
    }
}

impl MonotonicTimestamp {
    /// Constructs a monotonic timestamp relative to its owning process clock.
    #[must_use]
    pub const fn from_nanos(value: u64) -> Self {
        Self(value)
    }

    /// Returns nanoseconds from the owning process clock origin.
    #[must_use]
    pub const fn nanos(self) -> u64 {
        self.0
    }

    /// Computes a duration in the monotonic clock domain.
    pub fn duration_since(self, earlier: Self) -> Result<DurationNanos, DomainError> {
        self.0
            .checked_sub(earlier.0)
            .map(DurationNanos)
            .ok_or(DomainError::ClockMovedBackwards {
                clock: "monotonic",
                earlier: earlier.0,
                later: self.0,
            })
    }
}

/// A non-negative duration in nanoseconds.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct DurationNanos(u64);

impl DurationNanos {
    /// Constructs a duration.
    #[must_use]
    pub const fn from_nanos(value: u64) -> Self {
        Self(value)
    }

    /// Returns the duration in nanoseconds.
    #[must_use]
    pub const fn nanos(self) -> u64 {
        self.0
    }
}

/// Age of evidence computed exclusively from UTC values.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct DataAge(DurationNanos);

impl DataAge {
    /// Returns the underlying non-negative duration.
    #[must_use]
    pub const fn duration(self) -> DurationNanos {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};

    #[test]
    fn timestamp_readers_preserve_validation() -> Result<(), Box<dyn std::error::Error>> {
        let utc: UtcTimestamp = serde_json::from_str("123")?;
        let monotonic: MonotonicTimestamp = serde_json::from_str("456")?;
        let receipt: ServerReceiptTimestamp = serde_json::from_str("789")?;
        assert_eq!(utc.unix_nanos(), 123);
        assert_eq!(monotonic.nanos(), 456);
        assert_eq!(receipt.utc().unix_nanos(), 789);

        assert!(serde_json::from_str::<UtcTimestamp>("-1").is_err());
        assert!(serde_json::from_str::<MonotonicTimestamp>("-1").is_err());
        assert!(serde_json::from_str::<ServerReceiptTimestamp>("-1").is_err());
        Ok(())
    }

    #[test]
    fn monotonic_duration_rejects_reverse_order() {
        let earlier = MonotonicTimestamp::from_nanos(20);
        let later = MonotonicTimestamp::from_nanos(10);
        assert!(later.duration_since(earlier).is_err());
    }

    #[test]
    fn utc_data_age_uses_only_utc_domain() -> Result<(), crate::DomainError> {
        let event = UtcTimestamp::from_unix_nanos(100)?;
        let receipt = ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(125)?);
        let age = receipt.data_age_since(event)?;
        assert_eq!(age.duration().nanos(), 25);
        Ok(())
    }

    #[test]
    fn utc_timestamp_rejects_invalid_boundaries() {
        assert!(UtcTimestamp::from_unix_nanos(-1).is_err());
        assert!(UtcTimestamp::from_unix_nanos(4_102_444_800_000_000_001).is_err());
    }
}
