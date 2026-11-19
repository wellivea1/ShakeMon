use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use eew_domain::{
    DomainError, DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// One coherent reading from separate UTC and monotonic clock domains.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ClockReading {
    /// Server UTC boundary timestamp.
    pub utc: ServerReceiptTimestamp,
    /// Process-monotonic timestamp.
    pub monotonic: MonotonicTimestamp,
}

/// Failures obtaining or advancing a clock.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum ClockError {
    /// Host time was before the Unix epoch.
    #[error("system UTC clock is before the Unix epoch")]
    BeforeUnixEpoch,
    /// Host or manual time could not be represented by the supported domain types.
    #[error("clock value overflowed the supported nanosecond range")]
    Overflow,
    /// A validated UTC boundary rejected a value.
    #[error(transparent)]
    Domain(#[from] DomainError),
    /// The manual clock's explicit state lock was poisoned.
    #[error("manual clock state lock is poisoned")]
    Poisoned,
    /// A shared processing authority observed its monotonic source regress.
    #[error("processing authority monotonic clock moved backwards")]
    MonotonicMovedBackwards,
}

/// Injected source of coherent UTC and monotonic readings.
pub trait Clock: Send + Sync {
    /// Returns one reading without mixing clock-domain arithmetic.
    fn now(&self) -> Result<ClockReading, ClockError>;
}

/// Host clock using `SystemTime` for UTC and `Instant` for monotonic process time.
#[derive(Debug)]
pub struct SystemClock {
    monotonic_origin: Instant,
}

impl SystemClock {
    /// Creates a process-local monotonic origin.
    #[must_use]
    pub fn new() -> Self {
        Self {
            monotonic_origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        let utc_duration = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ClockError::BeforeUnixEpoch)?;
        let utc_nanos = duration_to_u64_nanos(utc_duration)?;
        let utc_nanos = i64::try_from(utc_nanos).map_err(|_| ClockError::Overflow)?;
        let monotonic_nanos = duration_to_u64_nanos(self.monotonic_origin.elapsed())?;
        Ok(ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(utc_nanos)?),
            monotonic: MonotonicTimestamp::from_nanos(monotonic_nanos),
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct ManualClockState {
    utc_nanos: i64,
    monotonic_nanos: u64,
}

/// Controllable deterministic clock used by fixtures and tests.
#[derive(Clone, Debug)]
pub struct ManualClock {
    state: Arc<Mutex<ManualClockState>>,
}

impl ManualClock {
    /// Constructs a manual clock from validated domain values.
    #[must_use]
    pub fn new(utc: ServerReceiptTimestamp, monotonic: MonotonicTimestamp) -> Self {
        Self {
            state: Arc::new(Mutex::new(ManualClockState {
                utc_nanos: utc.utc().unix_nanos(),
                monotonic_nanos: monotonic.nanos(),
            })),
        }
    }

    /// Advances both domains by the same explicit duration.
    pub fn advance(&self, duration: DurationNanos) -> Result<(), ClockError> {
        let mut state = self.state.lock().map_err(|_| ClockError::Poisoned)?;
        let delta = i64::try_from(duration.nanos()).map_err(|_| ClockError::Overflow)?;
        state.utc_nanos = state
            .utc_nanos
            .checked_add(delta)
            .ok_or(ClockError::Overflow)?;
        state.monotonic_nanos = state
            .monotonic_nanos
            .checked_add(duration.nanos())
            .ok_or(ClockError::Overflow)?;
        UtcTimestamp::from_unix_nanos(state.utc_nanos)?;
        Ok(())
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        let state = *self.state.lock().map_err(|_| ClockError::Poisoned)?;
        Ok(ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(state.utc_nanos)?),
            monotonic: MonotonicTimestamp::from_nanos(state.monotonic_nanos),
        })
    }
}

fn duration_to_u64_nanos(duration: Duration) -> Result<u64, ClockError> {
    u64::try_from(duration.as_nanos()).map_err(|_| ClockError::Overflow)
}

#[cfg(test)]
mod tests {
    use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};

    use super::{Clock, ManualClock, SystemClock};

    #[test]
    fn manual_clock_orders_without_sleeping() -> Result<(), Box<dyn std::error::Error>> {
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_000)?),
            MonotonicTimestamp::from_nanos(20),
        );
        let first = clock.now()?;
        clock.advance(DurationNanos::from_nanos(5))?;
        let second = clock.now()?;
        assert_eq!(
            second
                .utc
                .data_age_since(first.utc.utc())?
                .duration()
                .nanos(),
            5
        );
        assert_eq!(second.monotonic.duration_since(first.monotonic)?.nanos(), 5);
        Ok(())
    }

    #[test]
    fn system_monotonic_clock_is_available() -> Result<(), Box<dyn std::error::Error>> {
        let clock = SystemClock::new();
        let first = clock.now()?;
        let second = clock.now()?;
        assert!(second.monotonic >= first.monotonic);
        Ok(())
    }
}
