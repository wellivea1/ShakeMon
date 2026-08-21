//! The deterministic sample grid component windows are defined on, ADR-0034.
//!
//! A component window used to be keyed by the boundaries of whichever record
//! opened it. That made grouping depend on packetization: two records joined a
//! window only when both of their boundaries were exactly equal, and real
//! Steim2 channels never satisfy that, because how many samples fit in a record
//! depends on the signal on that channel. Measured over 1,200 real records,
//! three components shared an exact boundary pair **zero** times.
//!
//! Windows are now positions on a fixed grid anchored to the instrument's own
//! sample phase. A
//! record covers a window when it supplies every sample the window contains,
//! whatever the record's own boundaries are. Two different but legal
//! packetizations of the same ground motion therefore produce the same windows,
//! which is the property that makes replay independent of record order and
//! makes runs comparable across stations.
//!
//! The anchor is the instrument, not UTC midnight, and that is a measurement
//! rather than a preference. Across 1,200 real `CI.GSC..HN[ZNE]` records the
//! sub-second start offsets are 8.300, 8.391, 8.393 and 8.394 ms, and the
//! sample period at 100 Hz is 10 ms: not one offset is a multiple of it. A
//! digitizer free-runs at an arbitrary phase relative to UTC, so a UTC-anchored
//! grid would reject every real record. What makes a grid possible is that all
//! three components share the phase, because one clock samples all three.
//!
//! Everything here is integer arithmetic. A grid identity computed through
//! floating point would be approximate, and two packetizations could land on
//! different grids purely by rounding — which is the class of defect this
//! module exists to remove, not to relocate.

use std::fmt;

use eew_domain::UtcTimestamp;
use serde::Serialize;
use thiserror::Error;

/// Nanoseconds in one second.
const NANOS_PER_SECOND: i64 = 1_000_000_000;

/// Duration of one component window, ADR-0034 decision 2.
///
/// One second: it divides evenly at every legal rate, it is a natural detector
/// cadence, and it is short enough not to dominate latency while long enough
/// that per-window overhead stays small.
pub const WINDOW_DURATION_NANOS: i64 = NANOS_PER_SECOND;

/// The largest sample rate this grid will admit, in hertz.
///
/// The bound exists because `samples_per_window` equals the rate, and that
/// number sizes a per-window, per-channel vector: a malformed rate must not be
/// able to drive an allocation sized by its own claim. A hundred kilohertz caps
/// that at a hundred thousand entries per channel-window while still admitting
/// every rate a real digitizer produces -- seismic channels run to a few
/// kilohertz, and the acoustic-emission sensors that sit at the edge of this
/// field run to tens.
pub const MAX_SAMPLE_RATE_HZ: u32 = 100_000;

/// Why a sample rate or instant has no place on the grid.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum SampleGridError {
    /// The rate is zero, or above the admitted ceiling.
    #[error("sample rate {observed_hz} Hz is outside the admitted range 1..={MAX_SAMPLE_RATE_HZ}")]
    RateOutOfRange {
        /// The rate that was offered.
        observed_hz: u32,
    },
    /// The rate does not divide the window into whole samples.
    ///
    /// A rate that leaves a partial sample at the window edge has no exact
    /// sample grid: the last sample of one window would overlap the first of
    /// the next, and no integer index could name it.
    #[error(
        "sample rate {observed_hz} Hz does not divide a {WINDOW_DURATION_NANOS} ns window into whole samples"
    )]
    RateDoesNotDivideWindow {
        /// The rate that was offered.
        observed_hz: u32,
    },
    /// The instant is outside the range the grid can index.
    #[error("instant {unix_nanos} ns cannot be placed on the window grid")]
    InstantOutOfRange {
        /// The instant that was offered.
        unix_nanos: i64,
    },
}

/// A sample rate that has an exact place on the window grid.
///
/// Constructing one is the only way to reach the grid, so an unsupported rate
/// is rejected once at a boundary rather than producing approximate indices
/// deeper in.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct GridSampleRate {
    hertz: u32,
    period_nanos: i64,
    samples_per_window: u32,
}

impl GridSampleRate {
    /// Admits a rate, or reports why it has no exact grid.
    pub fn new(hertz: u32) -> Result<Self, SampleGridError> {
        if hertz == 0 || hertz > MAX_SAMPLE_RATE_HZ {
            return Err(SampleGridError::RateOutOfRange { observed_hz: hertz });
        }
        let rate = i64::from(hertz);
        if WINDOW_DURATION_NANOS % rate != 0 {
            return Err(SampleGridError::RateDoesNotDivideWindow { observed_hz: hertz });
        }
        Ok(Self {
            hertz,
            period_nanos: WINDOW_DURATION_NANOS / rate,
            samples_per_window: hertz,
        })
    }

    /// The rate in hertz.
    #[must_use]
    pub const fn hertz(self) -> u32 {
        self.hertz
    }

    /// Exact nanoseconds between consecutive samples.
    #[must_use]
    pub const fn period_nanos(self) -> i64 {
        self.period_nanos
    }

    /// How many samples one window holds at this rate.
    #[must_use]
    pub const fn samples_per_window(self) -> u32 {
        self.samples_per_window
    }
}

impl fmt::Display for GridSampleRate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} Hz", self.hertz)
    }
}

/// The exact grid one instrument's samples fall on.
///
/// A rate alone does not identify a grid: two digitizers at 100 Hz sample at
/// different instants. The phase is what makes the grid exact, and it is
/// carried rather than inferred so the same instrument yields the same windows
/// in every run.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct SampleGrid {
    rate: GridSampleRate,
    /// Offset of the sample instants within one period, in `[0, period)`.
    phase_nanos: i64,
}

impl SampleGrid {
    /// Builds the grid an instant belongs to, taking its phase from that instant.
    ///
    /// Any sample instant of the instrument identifies the same grid, so a
    /// caller can derive it from whichever record it happens to hold.
    #[must_use]
    pub fn anchored_at(instant: UtcTimestamp, rate: GridSampleRate) -> Self {
        Self {
            rate,
            phase_nanos: instant.unix_nanos().rem_euclid(rate.period_nanos()),
        }
    }

    /// The rate.
    #[must_use]
    pub const fn rate(&self) -> GridSampleRate {
        self.rate
    }

    /// The sample phase within one period.
    #[must_use]
    pub const fn phase_nanos(&self) -> i64 {
        self.phase_nanos
    }

    /// Whether an instant is exactly one of this grid's sample instants.
    #[must_use]
    pub fn contains_instant(&self, instant: UtcTimestamp) -> bool {
        instant.unix_nanos().rem_euclid(self.rate.period_nanos()) == self.phase_nanos
    }

    /// The window containing an instant.
    pub fn window_containing(&self, instant: UtcTimestamp) -> Result<WindowIndex, SampleGridError> {
        let shifted = instant.unix_nanos().checked_sub(self.phase_nanos).ok_or(
            SampleGridError::InstantOutOfRange {
                unix_nanos: instant.unix_nanos(),
            },
        )?;
        Ok(WindowIndex(shifted.div_euclid(WINDOW_DURATION_NANOS)))
    }

    /// First instant a window contains.
    pub fn window_start(&self, window: WindowIndex) -> Result<UtcTimestamp, SampleGridError> {
        let nanos = window
            .0
            .checked_mul(WINDOW_DURATION_NANOS)
            .and_then(|value| value.checked_add(self.phase_nanos))
            .ok_or(SampleGridError::InstantOutOfRange {
                unix_nanos: window.0,
            })?;
        UtcTimestamp::from_unix_nanos(nanos)
            .map_err(|_| SampleGridError::InstantOutOfRange { unix_nanos: nanos })
    }

    /// The exact instant sample `index` of a window begins at.
    pub fn sample_start(
        &self,
        window: WindowIndex,
        index: u32,
    ) -> Result<UtcTimestamp, SampleGridError> {
        let offset = i64::from(index)
            .checked_mul(self.rate.period_nanos())
            .ok_or(SampleGridError::InstantOutOfRange {
                unix_nanos: i64::from(index),
            })?;
        let nanos = self
            .window_start(window)?
            .unix_nanos()
            .checked_add(offset)
            .ok_or(SampleGridError::InstantOutOfRange { unix_nanos: offset })?;
        UtcTimestamp::from_unix_nanos(nanos)
            .map_err(|_| SampleGridError::InstantOutOfRange { unix_nanos: nanos })
    }
}

/// One position on a sample grid.
///
/// The index is the window's ordinal from the grid's own anchor, so it names
/// the same interval in every process and every run of that instrument.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct WindowIndex(i64);

impl WindowIndex {
    /// The window's ordinal from its grid's anchor.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    /// The next window.
    /// The window at an explicit ordinal on a grid.
    ///
    /// The ordinal is only meaningful together with the grid that produced it,
    /// so this is for a caller iterating a range it already obtained from one.
    #[must_use]
    pub const fn from_index(index: i64) -> Self {
        Self(index)
    }

    /// The window immediately before this one.
    ///
    /// # Errors
    ///
    /// Returns [`SampleGridError::InstantOutOfRange`] at the representable floor.
    pub fn previous(self) -> Result<Self, SampleGridError> {
        self.0
            .checked_sub(1)
            .map(Self)
            .ok_or(SampleGridError::InstantOutOfRange { unix_nanos: self.0 })
    }

    pub fn next(self) -> Result<Self, SampleGridError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(SampleGridError::InstantOutOfRange { unix_nanos: self.0 })
    }
}

impl fmt::Display for WindowIndex {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "w{}", self.0)
    }
}

/// Which windows a sample interval touches, and where it sits inside each.
///
/// A record's samples are described once here rather than at each call site, so
/// "does this record cover that window" has one answer in one place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SampleSpan {
    /// First sample's start instant.
    start: UtcTimestamp,
    /// Number of samples.
    count: u32,
    /// The grid the samples fall on.
    grid: SampleGrid,
}

/// Where a record's samples sit inside one window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowCoverage {
    /// The window covered.
    pub window: WindowIndex,
    /// Index of the first contributed sample within the source record.
    pub source_first_index: u32,
    /// Index within the window that the first contributed sample occupies.
    pub window_first_index: u32,
    /// How many samples are contributed.
    pub count: u32,
}

impl WindowCoverage {
    /// Whether this contribution supplies every sample the window holds.
    ///
    /// Partial coverage is not coverage (ADR-0034 decision 7): a frame built
    /// from a component that supplied half an interval would silently mix
    /// intervals of different lengths.
    #[must_use]
    pub const fn is_complete(&self, rate: GridSampleRate) -> bool {
        self.window_first_index == 0 && self.count == rate.samples_per_window()
    }
}

impl SampleSpan {
    /// Describes a run of samples, rejecting one that is not on the grid.
    ///
    /// A record whose first sample does not fall exactly on a grid instant has
    /// no exact window position. That is a real condition — a station whose
    /// timing is offset from the second — and it is reported rather than
    /// rounded away, because rounding is what would let two packetizations
    /// disagree.
    pub fn new(start: UtcTimestamp, count: u32, grid: SampleGrid) -> Result<Self, SampleGridError> {
        if !grid.contains_instant(start) {
            return Err(SampleGridError::InstantOutOfRange {
                unix_nanos: start.unix_nanos(),
            });
        }
        Ok(Self { start, count, grid })
    }

    /// The grid these samples fall on.
    #[must_use]
    pub const fn grid(&self) -> SampleGrid {
        self.grid
    }

    /// The rate these samples were taken at.
    #[must_use]
    pub const fn rate(&self) -> GridSampleRate {
        self.grid.rate
    }

    /// How many samples the span holds.
    #[must_use]
    pub const fn count(&self) -> u32 {
        self.count
    }

    /// Every window this span touches, with its position inside each.
    ///
    /// Windows are produced in ascending order, and the contributions tile the
    /// span exactly: every sample appears in exactly one window.
    pub fn coverage(&self) -> Result<Vec<WindowCoverage>, SampleGridError> {
        let mut covered = Vec::new();
        let mut remaining = self.count;
        let mut source_index = 0_u32;
        let mut instant = self.start;

        while remaining > 0 {
            let window = self.grid.window_containing(instant)?;
            let window_start = self.grid.window_start(window)?;
            let offset_nanos = instant
                .unix_nanos()
                .checked_sub(window_start.unix_nanos())
                .ok_or(SampleGridError::InstantOutOfRange {
                    unix_nanos: instant.unix_nanos(),
                })?;
            // Exact by construction: `new` rejected any start that is not on a
            // sample instant, and every step below advances by whole samples.
            let window_first_index = u32::try_from(offset_nanos / self.grid.rate.period_nanos())
                .map_err(|_| SampleGridError::InstantOutOfRange {
                    unix_nanos: offset_nanos,
                })?;
            let room = self
                .grid
                .rate
                .samples_per_window()
                .saturating_sub(window_first_index);
            let take = remaining.min(room.max(1));

            covered.push(WindowCoverage {
                window,
                source_first_index: source_index,
                window_first_index,
                count: take,
            });

            remaining -= take;
            source_index = source_index.saturating_add(take);
            let advance = i64::from(take)
                .checked_mul(self.grid.rate.period_nanos())
                .ok_or(SampleGridError::InstantOutOfRange {
                    unix_nanos: i64::from(take),
                })?;
            let next_nanos = instant.unix_nanos().checked_add(advance).ok_or(
                SampleGridError::InstantOutOfRange {
                    unix_nanos: advance,
                },
            )?;
            instant = UtcTimestamp::from_unix_nanos(next_nanos).map_err(|_| {
                SampleGridError::InstantOutOfRange {
                    unix_nanos: next_nanos,
                }
            })?;
        }
        Ok(covered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The measured sample phase of `CI.GSC..HN[ZNE]` on 2017-010.
    const REAL_PHASE_NANOS: i64 = 8_393_000;
    /// A real record start from that corpus.
    const REAL_START_NANOS: i64 = 1_484_006_400_008_393_000;

    fn utc(nanos: i64) -> UtcTimestamp {
        UtcTimestamp::from_unix_nanos(nanos).expect("a valid instant")
    }

    fn rate(hertz: u32) -> GridSampleRate {
        GridSampleRate::new(hertz).expect("an admitted rate")
    }

    /// A grid anchored to the UTC second, which real instruments do not use.
    fn utc_grid(hertz: u32) -> SampleGrid {
        SampleGrid::anchored_at(utc(0), rate(hertz))
    }

    #[test]
    fn a_rate_must_divide_the_window_into_whole_samples() {
        for admitted in [1, 2, 4, 5, 10, 20, 25, 40, 50, 100, 200, 250, 500, 1_000] {
            assert!(GridSampleRate::new(admitted).is_ok(), "{admitted} Hz");
        }
        // 3 Hz leaves a partial sample at the window edge, so no integer index
        // can name the boundary sample.
        for refused in [0, 3, 7, 9, 11, 13] {
            assert!(GridSampleRate::new(refused).is_err(), "{refused} Hz");
        }
        assert!(GridSampleRate::new(MAX_SAMPLE_RATE_HZ + 1).is_err());
    }

    #[test]
    fn a_rate_reports_its_exact_period_and_window_population() {
        assert_eq!(rate(100).period_nanos(), 10_000_000);
        assert_eq!(rate(100).samples_per_window(), 100);
        assert_eq!(rate(50).period_nanos(), 20_000_000);
        assert_eq!(rate(50).samples_per_window(), 50);
    }

    /// The correction this module was rebuilt for. Real digitizers free-run at
    /// an arbitrary phase, and a UTC-anchored grid rejects every real record.
    #[test]
    fn a_real_instrument_phase_is_not_on_the_utc_grid_but_is_on_its_own() {
        let real_start = utc(REAL_START_NANOS);

        let utc_anchored = utc_grid(100);
        assert!(
            !utc_anchored.contains_instant(real_start),
            "a UTC-anchored grid must not silently accept an off-phase instant"
        );
        assert!(SampleSpan::new(real_start, 686, utc_anchored).is_err());

        let instrument = SampleGrid::anchored_at(real_start, rate(100));
        assert_eq!(instrument.phase_nanos(), REAL_PHASE_NANOS);
        assert!(instrument.contains_instant(real_start));
        assert!(SampleSpan::new(real_start, 686, instrument).is_ok());
    }

    /// The physical fact that makes a grid possible at all: three components
    /// share one digitizer clock, so any of them identifies the same grid.
    #[test]
    fn every_component_of_one_instrument_derives_the_same_grid() {
        let hundred = rate(100);
        let z = SampleGrid::anchored_at(utc(REAL_START_NANOS), hundred);
        // The other two components start at different records, whole samples
        // away from the first, exactly as real interleaved channels do.
        let n = SampleGrid::anchored_at(
            utc(REAL_START_NANOS + 184 * hundred.period_nanos()),
            hundred,
        );
        let e = SampleGrid::anchored_at(
            utc(REAL_START_NANOS + 438 * hundred.period_nanos()),
            hundred,
        );
        assert_eq!(z, n);
        assert_eq!(z, e);
    }

    #[test]
    fn a_windows_identity_is_the_instant_alone() {
        let grid = utc_grid(100);
        let first = grid
            .window_containing(utc(1_484_006_400_000_000_000))
            .expect("in range");
        let again = grid
            .window_containing(utc(1_484_006_400_990_000_000))
            .expect("in range");
        assert_eq!(first, again, "both instants are inside the same window");

        let next = grid
            .window_containing(utc(1_484_006_401_000_000_000))
            .expect("in range");
        assert_eq!(next, first.next().expect("in range"));
    }

    #[test]
    fn window_bounds_are_exact_and_contiguous() {
        let grid = SampleGrid::anchored_at(utc(REAL_START_NANOS), rate(100));
        let window = grid
            .window_containing(utc(REAL_START_NANOS))
            .expect("in range");
        let start = grid.window_start(window).expect("in range");
        let next_start = grid
            .window_start(window.next().expect("in range"))
            .expect("in range");
        assert_eq!(
            next_start.unix_nanos() - start.unix_nanos(),
            WINDOW_DURATION_NANOS
        );
        assert!(grid.contains_instant(start), "a window starts on a sample");
    }

    #[test]
    fn sample_instants_are_computed_in_integers() {
        let grid = SampleGrid::anchored_at(utc(REAL_START_NANOS), rate(100));
        let window = grid
            .window_containing(utc(REAL_START_NANOS))
            .expect("in range");
        let base = grid.window_start(window).expect("in range").unix_nanos();
        for index in 0..100_u32 {
            let instant = grid.sample_start(window, index).expect("in range");
            assert_eq!(instant.unix_nanos(), base + i64::from(index) * 10_000_000);
        }
    }

    /// One record spanning several windows: the ordinary case for a real
    /// archive record of several seconds.
    #[test]
    fn a_span_tiles_every_window_it_touches() {
        let grid = SampleGrid::anchored_at(utc(REAL_START_NANOS), rate(100));
        // 686 samples at 100 Hz is 6.86 s, the measured GSC record length.
        let span = SampleSpan::new(utc(REAL_START_NANOS), 686, grid).expect("on the grid");
        let coverage = span.coverage().expect("in range");

        assert_eq!(coverage.len(), 7, "6.86 s touches seven one-second windows");
        let total: u32 = coverage.iter().map(|entry| entry.count).sum();
        assert_eq!(total, 686, "every sample appears exactly once");
        for entry in &coverage[..6] {
            assert!(entry.is_complete(rate(100)), "{entry:?} should be whole");
        }
        assert_eq!(coverage[6].count, 86);
        assert!(!coverage[6].is_complete(rate(100)));
    }

    #[test]
    fn coverage_entries_are_consecutive_and_index_the_source_exactly() {
        let grid = SampleGrid::anchored_at(utc(REAL_START_NANOS), rate(100));
        let span = SampleSpan::new(utc(REAL_START_NANOS), 250, grid).expect("on the grid");
        let coverage = span.coverage().expect("in range");
        let mut expected_source = 0_u32;
        for (position, entry) in coverage.iter().enumerate() {
            assert_eq!(entry.source_first_index, expected_source);
            expected_source += entry.count;
            if position > 0 {
                assert_eq!(
                    entry.window.get(),
                    coverage[position - 1].window.get() + 1,
                    "windows advance by exactly one"
                );
                assert_eq!(entry.window_first_index, 0, "later windows start at zero");
            }
        }
        assert_eq!(expected_source, 250);
    }

    #[test]
    fn a_span_starting_mid_window_reports_its_offset() {
        let grid = SampleGrid::anchored_at(utc(REAL_START_NANOS), rate(100));
        let midway = utc(REAL_START_NANOS + 50 * 10_000_000);
        let span = SampleSpan::new(midway, 100, grid).expect("on the grid");
        let coverage = span.coverage().expect("in range");
        assert_eq!(coverage.len(), 2);
        assert_eq!(coverage[0].window_first_index, 50);
        assert_eq!(coverage[0].count, 50);
        assert!(!coverage[0].is_complete(rate(100)));
        assert_eq!(coverage[1].window_first_index, 0);
        assert_eq!(coverage[1].count, 50);
    }

    /// The defect this module removes, stated as the property that replaces it:
    /// two different legal packetizations of one signal cover the same windows
    /// with the same samples. This is what the old boundary key could not do.
    #[test]
    fn different_packetizations_of_one_signal_cover_identical_windows() {
        let hundred = rate(100);
        let grid = SampleGrid::anchored_at(utc(REAL_START_NANOS), hundred);

        let single = SampleSpan::new(utc(REAL_START_NANOS), 300, grid)
            .expect("on the grid")
            .coverage()
            .expect("in range");

        // The same three seconds as uneven records, which is what compression
        // actually produces.
        let mut split = Vec::new();
        let mut offset = 0_u32;
        for chunk in [137_u32, 41, 90, 32] {
            let instant = utc(REAL_START_NANOS + i64::from(offset) * hundred.period_nanos());
            let mut coverage = SampleSpan::new(instant, chunk, grid)
                .expect("on the grid")
                .coverage()
                .expect("in range");
            for entry in &mut coverage {
                entry.source_first_index += offset;
            }
            split.append(&mut coverage);
            offset += chunk;
        }

        let totals = |entries: &[WindowCoverage]| {
            let mut totals: std::collections::BTreeMap<i64, u32> =
                std::collections::BTreeMap::new();
            for entry in entries {
                *totals.entry(entry.window.get()).or_default() += entry.count;
            }
            totals
        };
        assert_eq!(totals(&single), totals(&split));
    }

    /// An instant off the grid is refused rather than rounded. Rounding is how
    /// two packetizations would come to disagree.
    #[test]
    fn a_start_off_the_sample_grid_is_refused() {
        let grid = SampleGrid::anchored_at(utc(REAL_START_NANOS), rate(100));
        assert!(SampleSpan::new(utc(REAL_START_NANOS + 1), 10, grid).is_err());
        assert!(SampleSpan::new(utc(REAL_START_NANOS + 10_000_000), 10, grid).is_ok());
    }

    #[test]
    fn an_empty_span_covers_nothing() {
        let grid = SampleGrid::anchored_at(utc(REAL_START_NANOS), rate(100));
        let span = SampleSpan::new(utc(REAL_START_NANOS), 0, grid).expect("valid");
        assert!(span.coverage().expect("in range").is_empty());
    }
}
