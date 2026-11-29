//! Bounded waveform viewports: what a client may ask for, and what it gets.
//!
//! Full-rate waveforms do not travel through the journal. A hundred samples a
//! second per channel would swamp a delta stream that exists to carry product
//! revisions, and a console cannot draw more points than it has pixels anyway.
//! Instead a client asks for a time range at a resolution it can draw, and the
//! backend answers with a bounded representation of exactly that range.
//!
//! An exact sample array needs one contiguous time grid and enough points to
//! draw it. Other ranges use a deterministic minimum/maximum envelope: one
//! pair per output column, computed from a fixed partition of the range.
//!
//! What it never does is quietly substitute one thing for another. A viewport
//! says which representation it is, how many samples went into it, where the
//! gaps are, and what it could not answer.

mod live;

pub(crate) use live::{CHANNEL_LIMIT, valid_channels as valid_live_waveform_channels};
pub use live::{
    LIVE_WAVEFORM_SUPPORT_PRODUCT_ID, LIVE_WAVEFORM_SUPPORT_SCHEMA, LiveWaveformHistory,
    LiveWaveformSupport, LiveWaveformSupportChannel,
};

use eew_domain::UtcTimestamp;
use serde::{Deserialize, Serialize};

/// The viewport response's schema version.
pub const WAVEFORM_VIEWPORT_SCHEMA: &str = "eew.product.waveform-viewport/1";

/// The decimation method, named in every response that used one.
pub const ENVELOPE_METHOD: &str = "eew.waveform.fixed-partition-min-max/1";

/// The most output columns a client may ask for.
///
/// A bound on the backend's work, not a guess at anyone's display. A request
/// for more is refused rather than silently reduced, because a client that
/// asked for ten thousand columns and drew a thousand would be drawing
/// something other than what it asked for without knowing.
pub const MAX_VIEWPORT_POINTS: u32 = 8_192;

/// One contiguous run of samples at a known start and rate.
///
/// The input side of the viewport service: whatever produced these — an
/// archive walk, a live buffer — is not this module's concern.
#[derive(Clone, Debug, PartialEq)]
pub struct SampleRun {
    /// The instant of the first sample.
    pub start_utc: UtcTimestamp,
    /// Samples per second. Must be positive and finite.
    pub sample_rate_hz: f64,
    /// The samples, in order.
    pub values: Vec<f64>,
}

impl SampleRun {
    /// The instant one sample period past the last sample.
    #[must_use]
    pub fn end_exclusive_nanos(&self) -> Option<i64> {
        let count = i64::try_from(self.values.len()).ok()?;
        let period = self.period_nanos()?;
        count
            .checked_mul(period)
            .and_then(|span| self.start_utc.unix_nanos().checked_add(span))
    }

    /// The sample period in whole nanoseconds.
    fn period_nanos(&self) -> Option<i64> {
        if !self.sample_rate_hz.is_finite() || self.sample_rate_hz <= 0.0 {
            return None;
        }
        let period = (1.0e9 / self.sample_rate_hz).round();
        if !(1.0..=1.0e18).contains(&period) {
            return None;
        }
        i64_from(period)
    }

    /// The instant of sample `index`.
    fn instant_of(&self, index: usize, period: i64) -> Option<i64> {
        i64::try_from(index)
            .ok()?
            .checked_mul(period)
            .and_then(|offset| self.start_utc.unix_nanos().checked_add(offset))
    }
}

/// Converts a bounded whole float to an integer.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is checked to be finite and within range before conversion"
)]
fn i64_from(value: f64) -> Option<i64> {
    if !value.is_finite() || value.abs() > 9.0e18 {
        return None;
    }
    Some(value as i64)
}

/// What a client asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewportRequest {
    /// Which channel, by its canonical source identity.
    pub canonical_source: String,
    /// The representation the client wants, and will be told it received.
    pub representation: Representation,
    pub start_utc: UtcTimestamp,
    pub end_exclusive_utc: UtcTimestamp,
    /// The client's drawing width, which bounds what it is sent.
    pub maximum_points: u32,
}

/// Which stage of processing a viewport is drawn from.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Representation {
    RawCounts,
    PhysicalScaled,
    ResponseCorrected,
}

impl Representation {
    /// The units this representation is in, when they are known from it alone.
    #[must_use]
    pub const fn nominal_units(self) -> Option<&'static str> {
        match self {
            // Counts have no physical unit, and saying "counts" is saying that.
            Self::RawCounts => Some("counts"),
            // These depend on the instrument, so the response carries them.
            Self::PhysicalScaled | Self::ResponseCorrected => None,
        }
    }
}

/// How the samples in a viewport were reduced, if they were.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reduction {
    /// Contiguous sample values at the returned start and sample rate.
    ExactSamples,
    /// One minimum/maximum pair per output column.
    MinMaxEnvelope,
}

/// One drawn column: the extremes of the samples that fell in it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnvelopeColumn {
    /// The instant this column starts at.
    pub start_unix_nanos: i64,
    pub minimum: f64,
    pub maximum: f64,
    /// How many samples were reduced into it.
    pub sample_count: u32,
}

/// A span the viewport could not answer for.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GapSpan {
    pub start_unix_nanos: i64,
    pub end_exclusive_unix_nanos: i64,
}

/// What a client received.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WaveformViewport {
    pub schema_version: String,
    pub canonical_source: String,
    pub representation: Representation,
    pub reduction: Reduction,
    /// What was asked for.
    pub requested_start_unix_nanos: i64,
    pub requested_end_exclusive_unix_nanos: i64,
    /// What was answered, which may be narrower.
    pub returned_start_unix_nanos: i64,
    pub returned_end_exclusive_unix_nanos: i64,
    /// Rate of the first returned sample's run. Column times govern envelopes.
    pub sample_rate_hz: f64,
    /// Samples that went into the answer.
    pub input_sample_count: u32,
    /// Points in the answer.
    pub output_point_count: u32,
    /// Original equal-time bin count, including empty bins omitted from columns.
    /// Earlier viewport payloads did not publish their bin width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope_bin_count: Option<u32>,
    /// Units, when the representation or the instrument names them.
    pub units: Option<String>,
    /// Present when the reduction was `ExactSamples`.
    pub samples: Vec<f64>,
    /// Present when the reduction was `MinMaxEnvelope`.
    pub columns: Vec<EnvelopeColumn>,
    /// Spans inside the requested range with no samples.
    pub gaps: Vec<GapSpan>,
    /// The method that produced the reduction, named so it can be reproduced.
    pub reduction_method: String,
}

/// Why a viewport could not be built.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ViewportError {
    #[error("the requested range ends at or before it starts")]
    EmptyRange,
    #[error("a viewport must ask for at least one point")]
    NoPoints,
    #[error("{requested} points is over the {maximum} point limit")]
    TooManyPoints { requested: u32, maximum: u32 },
    #[error("the sample rate {observed} is not usable")]
    UnusableSampleRate { observed: f64 },
    #[error("no samples cover the requested range")]
    NoCoverage,
}

/// Builds one bounded viewport over `runs`.
///
/// # Errors
///
/// Returns [`ViewportError`] when the request is unanswerable, naming which
/// part of it was.
pub fn build_viewport(
    request: &ViewportRequest,
    runs: &[SampleRun],
    units: Option<String>,
) -> Result<WaveformViewport, ViewportError> {
    build_from_runs(request, runs, units)
}

fn build_from_runs<'a>(
    request: &ViewportRequest,
    runs: impl IntoIterator<Item = &'a SampleRun>,
    units: Option<String>,
) -> Result<WaveformViewport, ViewportError> {
    let start = request.start_utc.unix_nanos();
    let end = request.end_exclusive_utc.unix_nanos();
    if end <= start {
        return Err(ViewportError::EmptyRange);
    }
    if request.maximum_points == 0 {
        return Err(ViewportError::NoPoints);
    }
    if request.maximum_points > MAX_VIEWPORT_POINTS {
        return Err(ViewportError::TooManyPoints {
            requested: request.maximum_points,
            maximum: MAX_VIEWPORT_POINTS,
        });
    }

    // Every sample inside the range, with its instant, in time order. Runs may
    // arrive in any order and may overlap the range partially.
    let mut selected: Vec<(i64, f64)> = Vec::new();
    let mut first = None;
    let mut covered = Vec::new();
    for run in runs {
        // The rate is checked once per run, before any of its samples are
        // placed: a run whose period cannot be computed would otherwise
        // contribute nothing and look like an empty run.
        let Some(period) = run.period_nanos() else {
            return Err(ViewportError::UnusableSampleRate {
                observed: run.sample_rate_hz,
            });
        };
        let run_start = run.start_utc.unix_nanos();
        let mut covered_until = run_start;
        for (index, value) in run.values.iter().enumerate() {
            let Some(instant) = run.instant_of(index, period) else {
                break;
            };
            if instant >= end {
                break;
            }
            covered_until = instant.saturating_add(period);
            if instant >= start {
                if first.is_none_or(|(earliest, _, _)| instant < earliest) {
                    first = Some((instant, run.sample_rate_hz, period));
                }
                selected.push((instant, *value));
            }
        }
        let covered_from = run_start.max(start);
        let covered_until = covered_until.min(end);
        if covered_from < covered_until {
            covered.push((covered_from, covered_until));
        }
    }
    let Some((returned_start, sample_rate_hz, period)) = first else {
        return Err(ViewportError::NoCoverage);
    };
    selected.sort_by_key(|(instant, _)| *instant);
    // One value per instant. Where runs overlap, the first is kept, matching
    // the first-owner rule the assembler uses on records.
    selected.dedup_by_key(|(instant, _)| *instant);

    let returned_end = selected.last().map_or(end, |(instant, _)| *instant + 1);
    let input_sample_count = u32::try_from(selected.len()).unwrap_or(u32::MAX);

    let gaps = find_gaps(covered, start, end);
    let contiguous = !gaps.iter().any(|gap| {
        gap.start_unix_nanos < returned_end && gap.end_exclusive_unix_nanos > returned_start
    }) && selected
        .windows(2)
        .all(|pair| pair[0].0.checked_add(period) == Some(pair[1].0));

    let (reduction, samples, columns) =
        if contiguous && selected.len() <= request.maximum_points as usize {
            (
                Reduction::ExactSamples,
                selected.iter().map(|(_, value)| *value).collect(),
                Vec::new(),
            )
        } else {
            (
                Reduction::MinMaxEnvelope,
                Vec::new(),
                envelope(&selected, start, end, request.maximum_points),
            )
        };

    let output_point_count = if matches!(reduction, Reduction::ExactSamples) {
        u32::try_from(samples.len()).unwrap_or(u32::MAX)
    } else {
        u32::try_from(columns.len()).unwrap_or(u32::MAX)
    };

    Ok(WaveformViewport {
        schema_version: WAVEFORM_VIEWPORT_SCHEMA.to_owned(),
        canonical_source: request.canonical_source.clone(),
        representation: request.representation,
        reduction,
        requested_start_unix_nanos: start,
        requested_end_exclusive_unix_nanos: end,
        returned_start_unix_nanos: returned_start,
        returned_end_exclusive_unix_nanos: returned_end,
        sample_rate_hz,
        input_sample_count,
        output_point_count,
        envelope_bin_count: (reduction == Reduction::MinMaxEnvelope)
            .then_some(request.maximum_points),
        units: units.or_else(|| request.representation.nominal_units().map(str::to_owned)),
        samples,
        columns,
        gaps,
        reduction_method: ENVELOPE_METHOD.to_owned(),
    })
}

impl WaveformViewport {
    /// Half-open time support of a published envelope bin, independent of the screen width.
    #[must_use]
    pub fn envelope_interval(&self, column: &EnvelopeColumn) -> Option<(i64, i64)> {
        let count = i128::from(self.envelope_bin_count?);
        let start = i128::from(self.requested_start_unix_nanos);
        let span = i128::from(self.requested_end_exclusive_unix_nanos) - start;
        let offset = i128::from(column.start_unix_nanos) - start;
        if count == 0 || span <= 0 || offset < 0 || offset >= span {
            return None;
        }
        let index = (offset * count + span - 1) / span;
        if index >= count || index * span / count != offset {
            return None;
        }
        let end = i64::try_from(start + (index + 1) * span / count).ok()?;
        (end > column.start_unix_nanos).then_some((column.start_unix_nanos, end))
    }
}

/// Complement of the clipped run coverage inside the requested range.
fn find_gaps(mut covered: Vec<(i64, i64)>, start: i64, end: i64) -> Vec<GapSpan> {
    let mut gaps = Vec::new();
    covered.sort_unstable();
    let mut cursor = start;
    for (covered_from, covered_until) in covered {
        if covered_from > cursor {
            gaps.push(GapSpan {
                start_unix_nanos: cursor,
                end_exclusive_unix_nanos: covered_from,
            });
        }
        cursor = cursor.max(covered_until);
    }
    if cursor < end {
        gaps.push(GapSpan {
            start_unix_nanos: cursor,
            end_exclusive_unix_nanos: end,
        });
    }
    gaps
}

/// Reduces samples to one minimum/maximum pair per output column.
///
/// The partition is fixed by the *requested* range and column count, not by
/// where the samples happen to be. That is what makes it deterministic: the
/// same request over the same data always produces the same columns, whatever
/// order the runs arrived in and whichever ones were missing.
fn envelope(selected: &[(i64, f64)], start: i64, end: i64, columns: u32) -> Vec<EnvelopeColumn> {
    let start = i128::from(start);
    let span = i128::from(end) - start;
    let count = i128::from(columns);
    let mut built: Vec<Option<EnvelopeColumn>> = vec![None; columns as usize];

    for (instant, value) in selected {
        let offset = i128::from(*instant) - start;
        // Both products fit even for the full i64 clock range and the maximum
        // column count. Widen before multiplying so late samples keep their bin.
        let bin = offset * count / span;
        let Ok(index) = usize::try_from(bin) else {
            continue;
        };
        let Some(slot) = built.get_mut(index) else {
            continue;
        };
        match slot {
            Some(column) => {
                column.minimum = column.minimum.min(*value);
                column.maximum = column.maximum.max(*value);
                column.sample_count = column.sample_count.saturating_add(1);
            }
            None => {
                let Ok(column_start) = i64::try_from(start + bin * span / count) else {
                    continue;
                };
                *slot = Some(EnvelopeColumn {
                    start_unix_nanos: column_start,
                    minimum: *value,
                    maximum: *value,
                    sample_count: 1,
                });
            }
        }
    }
    // Empty columns are dropped rather than sent as zero: a column nothing fell
    // into is a column with no value, and zero is a value.
    built.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_VIEWPORT_POINTS, Reduction, Representation, SampleRun, ViewportError, ViewportRequest,
        build_viewport,
    };
    use eew_domain::UtcTimestamp;

    const ORIGIN: i64 = 1_484_006_400_000_000_000;

    fn utc(offset_ns: i64) -> UtcTimestamp {
        UtcTimestamp::from_unix_nanos(ORIGIN + offset_ns).expect("a valid fixture instant")
    }

    fn run(offset_ns: i64, values: Vec<f64>) -> SampleRun {
        SampleRun {
            start_utc: utc(offset_ns),
            sample_rate_hz: 100.0,
            values,
        }
    }

    fn request(span_ns: i64, points: u32) -> ViewportRequest {
        ViewportRequest {
            canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
            representation: Representation::RawCounts,
            start_utc: utc(0),
            end_exclusive_utc: utc(span_ns),
            maximum_points: points,
        }
    }

    #[test]
    fn a_range_that_fits_is_sent_exactly() {
        let samples: Vec<f64> = (0..50).map(f64::from).collect();
        let viewport = build_viewport(&request(500_000_000, 100), &[run(0, samples)], None)
            .expect("a viewport");
        assert_eq!(viewport.reduction, Reduction::ExactSamples);
        assert_eq!(viewport.output_point_count, 50);
        assert_eq!(viewport.input_sample_count, 50);
        assert!(viewport.columns.is_empty());
        // Counts name their own unit, and saying "counts" is saying there is no
        // physical one.
        assert_eq!(viewport.units.as_deref(), Some("counts"));
    }

    #[test]
    fn viewport_edges_and_exact_rate_follow_the_runs_in_the_requested_range() {
        let outside = SampleRun {
            sample_rate_hz: 20.0,
            ..run(-1_000_000_000, vec![20.0])
        };
        let req = ViewportRequest {
            start_utc: utc(3_000_000),
            ..request(30_000_000, 10)
        };
        let viewport = build_viewport(&req, &[outside, run(0, vec![10.0, 11.0, 12.0])], None)
            .expect("a viewport");
        assert_eq!(viewport.reduction, Reduction::ExactSamples);
        assert_eq!(viewport.sample_rate_hz.to_bits(), 100.0_f64.to_bits());
        assert_eq!(viewport.returned_start_unix_nanos, ORIGIN + 10_000_000);
        assert_eq!(viewport.samples, vec![11.0, 12.0]);
        assert!(viewport.gaps.is_empty());
    }

    #[test]
    fn a_range_that_does_not_fit_is_reduced_to_columns() {
        let samples: Vec<f64> = (0..1000).map(f64::from).collect();
        let viewport = build_viewport(&request(10_000_000_000, 100), &[run(0, samples)], None)
            .expect("a viewport");
        assert_eq!(viewport.reduction, Reduction::MinMaxEnvelope);
        assert_eq!(viewport.input_sample_count, 1000);
        assert!(viewport.output_point_count <= 100);
        assert!(viewport.samples.is_empty());
        // Every sample is accounted for in exactly one column.
        let counted: u32 = viewport
            .columns
            .iter()
            .map(|column| column.sample_count)
            .sum();
        assert_eq!(counted, viewport.input_sample_count);
    }

    #[test]
    fn the_same_request_always_produces_the_same_columns() {
        let samples: Vec<f64> = (0..1000).map(|index| f64::from(index % 37)).collect();
        let first = build_viewport(
            &request(10_000_000_000, 64),
            &[run(0, samples.clone())],
            None,
        )
        .expect("a viewport");
        // The same data delivered as three runs instead of one. A partition
        // fixed by the request rather than by the data is what makes these
        // agree.
        let split = vec![
            run(0, samples[..300].to_vec()),
            run(3_000_000_000, samples[300..700].to_vec()),
            run(7_000_000_000, samples[700..].to_vec()),
        ];
        let second =
            build_viewport(&request(10_000_000_000, 64), &split, None).expect("a viewport");
        assert_eq!(first.columns, second.columns);
        assert_eq!(first.output_point_count, second.output_point_count);
    }

    #[test]
    fn an_extreme_survives_the_reduction() {
        // A single spike among a thousand flat samples. An envelope that lost
        // it would be a waveform display that hides the one thing a reader is
        // looking for.
        let mut samples = vec![0.0; 1000];
        samples[617] = 4242.0;
        samples[300] = -999.0;
        let viewport = build_viewport(&request(10_000_000_000, 50), &[run(0, samples)], None)
            .expect("a viewport");
        let highest = viewport
            .columns
            .iter()
            .map(|column| column.maximum)
            .fold(f64::NEG_INFINITY, f64::max);
        let lowest = viewport
            .columns
            .iter()
            .map(|column| column.minimum)
            .fold(f64::INFINITY, f64::min);
        assert!((highest - 4242.0).abs() < f64::EPSILON);
        assert!((lowest + 999.0).abs() < f64::EPSILON);
    }

    #[test]
    fn a_gap_is_reported_rather_than_drawn_as_zero() {
        // Samples for the first and last second of a three-second window.
        let head: Vec<f64> = vec![1.0; 100];
        let tail: Vec<f64> = vec![2.0; 100];
        let viewport = build_viewport(
            &request(3_000_000_000, 300),
            &[run(0, head), run(2_000_000_000, tail)],
            None,
        )
        .expect("a viewport");
        assert_eq!(viewport.reduction, Reduction::MinMaxEnvelope);
        assert!(viewport.samples.is_empty());
        assert_eq!(viewport.input_sample_count, 200);
        assert_eq!(viewport.envelope_bin_count, Some(300));
        assert_eq!(
            viewport.envelope_interval(&viewport.columns[100]),
            Some((ORIGIN + 2_000_000_000, ORIGIN + 2_010_000_000))
        );
        assert_eq!(
            viewport.gaps,
            vec![super::GapSpan {
                start_unix_nanos: ORIGIN + 1_000_000_000,
                end_exclusive_unix_nanos: ORIGIN + 2_000_000_000,
            }]
        );
    }

    #[test]
    fn a_request_that_cannot_be_answered_says_which_part() {
        assert_eq!(
            build_viewport(&request(0, 100), &[run(0, vec![1.0])], None),
            Err(ViewportError::EmptyRange)
        );
        assert_eq!(
            build_viewport(&request(1_000_000_000, 0), &[run(0, vec![1.0])], None),
            Err(ViewportError::NoPoints)
        );
        assert_eq!(
            build_viewport(
                &request(1_000_000_000, MAX_VIEWPORT_POINTS + 1),
                &[run(0, vec![1.0])],
                None
            ),
            Err(ViewportError::TooManyPoints {
                requested: MAX_VIEWPORT_POINTS + 1,
                maximum: MAX_VIEWPORT_POINTS,
            })
        );
        // A range with no data is refused, not answered with an empty picture:
        // an empty plot and a plot of nothing look the same.
        assert_eq!(
            build_viewport(
                &request(1_000_000_000, 100),
                &[run(60_000_000_000, vec![1.0; 10])],
                None
            ),
            Err(ViewportError::NoCoverage)
        );
    }

    #[test]
    fn overlapping_runs_keep_the_first_value_for_an_instant() {
        // The same instants delivered twice with different values, as two
        // records covering one span would. The first owns it, matching the
        // assembler's rule, so the answer does not depend on delivery order.
        let viewport = build_viewport(
            &request(1_000_000_000, 500),
            &[run(0, vec![1.0; 100]), run(0, vec![9.0; 100])],
            None,
        )
        .expect("a viewport");
        assert_eq!(viewport.input_sample_count, 100);
        assert!(viewport.samples.iter().all(|value| *value < 5.0));
    }

    #[test]
    fn the_returned_range_states_what_was_answered_not_what_was_asked() {
        // Asked for three seconds, data for one. Both are reported, so a client
        // can see it received less than it requested.
        let viewport = build_viewport(
            &request(3_000_000_000, 500),
            &[run(0, vec![1.0; 100])],
            None,
        )
        .expect("a viewport");
        assert_eq!(viewport.requested_start_unix_nanos, ORIGIN);
        assert_eq!(
            viewport.requested_end_exclusive_unix_nanos,
            ORIGIN + 3_000_000_000
        );
        assert!(
            viewport.returned_end_exclusive_unix_nanos
                < viewport.requested_end_exclusive_unix_nanos
        );
    }
}
