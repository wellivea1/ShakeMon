use std::collections::BTreeMap;

use serde::Serialize;

use crate::{SeedLinkProtocol, SequenceError};

const MAX_TRACKED_STATIONS: usize = 65_536;
const MAX_STATION_ID_BYTES: usize = 255;
const SEEDLINK_V3_MAX_SEQUENCE: u64 = 0x00ff_ffff;

/// Explicit station-level interpretation of one observed transport sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SequenceDisposition {
    First {
        current: u64,
    },
    Contiguous {
        previous: u64,
        current: u64,
    },
    /// A numerical discontinuity. The protocol says this does not prove loss.
    Discontinuity {
        previous: u64,
        current: u64,
        skipped_values: u64,
    },
    Duplicate {
        sequence: u64,
    },
    Reordered {
        highest_seen: u64,
        current: u64,
    },
    /// De facto six-hex-digit SeedLink 3 rollover only.
    LegacyV3Wrap {
        previous: u64,
        current: u64,
    },
    /// The peer restarted its sequence at zero outside the v3 rollover boundary.
    Reset {
        previous: u64,
        current: u64,
    },
}

impl SequenceDisposition {
    /// Compares two validated sequence numbers from the same station in input order.
    #[must_use]
    pub fn following(protocol: SeedLinkProtocol, previous: u64, current: u64) -> Self {
        if current == previous {
            return Self::Duplicate { sequence: current };
        }
        if protocol == SeedLinkProtocol::V3 && previous == SEEDLINK_V3_MAX_SEQUENCE && current == 0
        {
            return Self::LegacyV3Wrap { previous, current };
        }
        if current == 0 {
            return Self::Reset { previous, current };
        }
        if current < previous {
            return Self::Reordered {
                highest_seen: previous,
                current,
            };
        }

        if previous.checked_add(1) == Some(current) {
            Self::Contiguous { previous, current }
        } else {
            Self::Discontinuity {
                previous,
                current,
                skipped_values: current.saturating_sub(previous).saturating_sub(1),
            }
        }
    }
}

/// Bounded deterministic sequence state for one provider endpoint/protocol.
#[derive(Clone, Debug)]
pub struct SequenceTracker {
    protocol: SeedLinkProtocol,
    capacity: usize,
    highest_by_station: BTreeMap<String, u64>,
}

impl SequenceTracker {
    /// Constructs an empty station-level tracker.
    pub fn new(protocol: SeedLinkProtocol, capacity: usize) -> Result<Self, SequenceError> {
        if !(1..=MAX_TRACKED_STATIONS).contains(&capacity) {
            return Err(SequenceError::InvalidCapacity {
                actual: capacity,
                maximum: MAX_TRACKED_STATIONS,
            });
        }
        Ok(Self {
            protocol,
            capacity,
            highest_by_station: BTreeMap::new(),
        })
    }

    /// Classifies an input against the current station frontier without
    /// accepting it. Capture admission can fail or be cancelled after this check.
    pub fn classify(
        &self,
        station_id: &str,
        current: u64,
    ) -> Result<SequenceDisposition, SequenceError> {
        validate_station_id(station_id)?;
        if self.protocol == SeedLinkProtocol::V3 && current > SEEDLINK_V3_MAX_SEQUENCE {
            return Err(SequenceError::V3SequenceOutOfRange {
                value: current,
                maximum: SEEDLINK_V3_MAX_SEQUENCE,
            });
        }

        let Some(previous) = self.highest_by_station.get(station_id).copied() else {
            if self.highest_by_station.len() == self.capacity {
                return Err(SequenceError::CapacityExceeded {
                    capacity: self.capacity,
                });
            }
            return Ok(SequenceDisposition::First { current });
        };

        Ok(SequenceDisposition::following(
            self.protocol,
            previous,
            current,
        ))
    }

    /// Records an observation. Reordered and repeated packets keep the
    /// station's existing frontier. A numerical gap alone does not establish loss.
    pub fn observe(
        &mut self,
        station_id: &str,
        current: u64,
    ) -> Result<SequenceDisposition, SequenceError> {
        let disposition = self.classify(station_id, current)?;
        match disposition {
            SequenceDisposition::First { .. } => {
                self.highest_by_station
                    .insert(station_id.to_owned(), current);
            }
            SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. } => {}
            _ => {
                *self
                    .highest_by_station
                    .get_mut(station_id)
                    .ok_or(SequenceError::InvalidStationId)? = current;
            }
        }
        Ok(disposition)
    }

    /// Highest in-order sequence retained for a station, suitable for resume state.
    #[must_use]
    pub fn highest_seen(&self, station_id: &str) -> Option<u64> {
        self.highest_by_station.get(station_id).copied()
    }

    /// Number of station identities consuming bounded state.
    #[must_use]
    pub fn station_count(&self) -> usize {
        self.highest_by_station.len()
    }
}

fn validate_station_id(station_id: &str) -> Result<(), SequenceError> {
    if station_id.is_empty()
        || station_id.len() > MAX_STATION_ID_BYTES
        || !station_id.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(SequenceError::InvalidStationId);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{SequenceDisposition, SequenceTracker};
    use crate::{SeedLinkProtocol, SequenceError};

    #[test]
    fn sequence_outcomes_keep_discontinuity_distinct_from_loss() -> Result<(), SequenceError> {
        let mut tracker = SequenceTracker::new(SeedLinkProtocol::V4, 2)?;
        assert_eq!(
            tracker.observe("FR_ABJF", 10)?,
            SequenceDisposition::First { current: 10 }
        );
        assert_eq!(
            tracker.observe("FR_ABJF", 11)?,
            SequenceDisposition::Contiguous {
                previous: 10,
                current: 11
            }
        );
        assert_eq!(
            tracker.observe("FR_ABJF", 14)?,
            SequenceDisposition::Discontinuity {
                previous: 11,
                current: 14,
                skipped_values: 2
            }
        );
        assert_eq!(
            tracker.observe("FR_ABJF", 14)?,
            SequenceDisposition::Duplicate { sequence: 14 }
        );
        assert_eq!(
            tracker.observe("FR_ABJF", 12)?,
            SequenceDisposition::Reordered {
                highest_seen: 14,
                current: 12
            }
        );
        assert_eq!(tracker.highest_seen("FR_ABJF"), Some(14));
        Ok(())
    }

    #[test]
    fn preview_can_be_abandoned_and_never_claims_a_station_slot_or_cursor()
    -> Result<(), SequenceError> {
        let mut tracker = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        assert_eq!(
            tracker.classify("A", 99)?,
            SequenceDisposition::First { current: 99 }
        );
        assert_eq!(tracker.station_count(), 0);
        tracker.observe("B", 7)?;
        assert!(matches!(
            tracker.classify("A", 100),
            Err(SequenceError::CapacityExceeded { .. })
        ));
        for input in [8, 15, 15, 9, 0, 1] {
            let before = tracker.highest_seen("B");
            let preview = tracker.classify("B", input)?;
            assert_eq!(tracker.highest_seen("B"), before);
            assert_eq!(tracker.observe("B", input)?, preview);
        }
        Ok(())
    }

    #[test]
    fn legacy_rollover_is_explicit() -> Result<(), SequenceError> {
        let mut tracker = SequenceTracker::new(SeedLinkProtocol::V3, 1)?;
        assert_eq!(
            tracker.observe("FR_ABJF", 0x00ff_ffff)?,
            SequenceDisposition::First {
                current: 0x00ff_ffff
            }
        );
        assert_eq!(
            tracker.observe("FR_ABJF", 0)?,
            SequenceDisposition::LegacyV3Wrap {
                previous: 0x00ff_ffff,
                current: 0
            }
        );
        Ok(())
    }

    #[test]
    fn non_rollover_zero_is_an_explicit_reset() -> Result<(), SequenceError> {
        let mut tracker = SequenceTracker::new(SeedLinkProtocol::V3, 1)?;
        assert_eq!(
            tracker.observe("FR_ABJF", 10)?,
            SequenceDisposition::First { current: 10 }
        );
        assert_eq!(
            tracker.observe("FR_ABJF", 0)?,
            SequenceDisposition::Reset {
                previous: 10,
                current: 0
            }
        );
        assert_eq!(
            tracker.observe("FR_ABJF", 1)?,
            SequenceDisposition::Contiguous {
                previous: 0,
                current: 1
            }
        );
        Ok(())
    }

    #[test]
    fn bounded_tracker_rejects_new_station_without_losing_old_state() -> Result<(), SequenceError> {
        let mut tracker = SequenceTracker::new(SeedLinkProtocol::V4, 1)?;
        let _first = tracker.observe("FR_ABJF", 1)?;
        assert_eq!(
            tracker.observe("FR_AGO", 1),
            Err(SequenceError::CapacityExceeded { capacity: 1 })
        );
        assert_eq!(tracker.station_count(), 1);
        assert_eq!(tracker.highest_seen("FR_ABJF"), Some(1));
        Ok(())
    }
}
