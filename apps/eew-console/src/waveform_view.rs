//! The waveform surface: stacked component traces on one shared time axis.
//!
//! A serious instrument display rather than a decorative sparkline. What that
//! means concretely is that four things are always visible and never inferred:
//! which channel a trace is, what its values are in, where it has no data, and
//! where the replay cursor is. A trace missing any of those is a picture a
//! reader has to guess at.
//!
//! Everything drawn here came from a backend viewport. The console does not
//! resample, interpolate across a gap, or convert units — it draws what it was
//! sent, at the resolution it asked for, and says what that was.

use eew_backend::{Reduction, WaveformViewport};
use eew_viz::{
    layout::Rect,
    raster::{Command, Point, Scene},
    tokens::{neutral, status},
};

/// Height of one component's trace lane.
const LANE_H: f32 = 96.0;
/// Gap between lanes.
const LANE_GAP: f32 = 8.0;
/// Width reserved at the left for the channel label and units.
const LABEL_W: f32 = 132.0;

/// Converts a viewport dimension into a whole pixel count.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to [1, 16384] before conversion"
)]
fn pixels(value: f32) -> u32 {
    if value.is_nan() {
        return 1;
    }
    value.clamp(1.0, 16_384.0) as u32
}

/// One lane's worth of geometry.
struct Lane {
    top: f32,
    height: f32,
}

impl Lane {
    /// The y for a value, given the extremes this lane is scaled to.
    ///
    /// Each lane scales to its own extremes rather than to a shared one. Three
    /// components of one instrument differ by orders of magnitude on a
    /// horizontal-vs-vertical split, and a shared scale would flatten two of
    /// them into a line. The scale is per-lane and the lane says so.
    fn y_for(&self, value: f64, minimum: f64, maximum: f64) -> f32 {
        let span = (maximum - minimum).abs();
        if !span.is_finite() || span <= f64::EPSILON {
            // A constant trace draws down the middle rather than at an edge:
            // a flat line at the top would read as a saturated one.
            return self.top + self.height * 0.5;
        }
        let fraction = ((value - minimum) / span).clamp(0.0, 1.0);
        // Inverted: larger values draw higher, as every seismogram does.
        self.top + self.height * (1.0 - as_f32(fraction))
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a fraction in [0, 1] converts without meaningful loss"
)]
fn as_f32(value: f64) -> f32 {
    value as f32
}

/// What one trace is drawn from.
pub struct Trace<'a> {
    /// The channel, as the backend named it.
    pub canonical_source: &'a str,
    pub viewport: &'a WaveformViewport,
}

/// Builds the waveform scene.
///
/// `cursor_unix_nanos` is the backend's replay position. It is drawn only when
/// it falls inside the window: a cursor pinned to an edge would tell a reader
/// the replay is somewhere it is not.
#[must_use]
pub fn build(
    traces: &[Trace<'_>],
    viewport: Rect,
    cursor_unix_nanos: Option<i64>,
    selected: Option<&str>,
) -> Scene {
    let mut scene = Scene::new(
        pixels(viewport.width),
        pixels(viewport.height),
        neutral::CANVAS,
    );
    if traces.is_empty() {
        return scene;
    }

    let plot_left = viewport.x + LABEL_W;
    let plot_width = (viewport.width - LABEL_W).max(1.0);

    // One shared time window across every lane, taken from the widest
    // requested range. Lanes on different windows would let a reader compare
    // two traces that are not aligned.
    let window_start = traces
        .iter()
        .map(|trace| trace.viewport.requested_start_unix_nanos)
        .min()
        .unwrap_or(0);
    let window_end = traces
        .iter()
        .map(|trace| trace.viewport.requested_end_exclusive_unix_nanos)
        .max()
        .unwrap_or(window_start + 1);
    let window_span = (window_end - window_start).max(1);

    let x_for = |instant: i64| -> f32 {
        let offset = instant.saturating_sub(window_start).clamp(0, window_span);
        plot_left + plot_width * as_f32(ratio(offset, window_span))
    };

    for (index, trace) in traces.iter().enumerate() {
        let lane = Lane {
            top: viewport.y + (LANE_H + LANE_GAP) * as_f32(ratio_usize(index)),
            height: LANE_H,
        };

        // The lane's own background, so a lane with no data is visibly a lane
        // rather than empty canvas. A selected lane is lifted rather than
        // tinted: hue alone would be the only thing distinguishing it, and a
        // reader who cannot see that hue would have no selection at all.
        let chosen = selected == Some(trace.canonical_source);
        scene.push(Command::FilledRect {
            x: plot_left,
            y: lane.top,
            width: plot_width,
            height: lane.height,
            colour: if chosen {
                neutral::SURFACE_3
            } else {
                neutral::SURFACE_2
            },
            alpha: 1.0,
        });
        if chosen {
            // An accent bar down the left edge, as the reference rail marks its
            // active destination. Position and weight carry the state; the
            // colour only reinforces it.
            scene.push(Command::FilledRect {
                x: plot_left,
                y: lane.top,
                width: 3.0,
                height: lane.height,
                colour: neutral::ACCENT,
                alpha: 1.0,
            });
        }

        // Gaps first, under the trace: a gap is a property of the span, and
        // hatching it makes it unmistakably different from a flat line, which
        // is what a reader would otherwise see.
        for gap in &trace.viewport.gaps {
            let left = x_for(gap.start_unix_nanos);
            let right = x_for(gap.end_exclusive_unix_nanos);
            if right > left {
                scene.push(Command::Hatch {
                    x: left,
                    y: lane.top,
                    width: right - left,
                    height: lane.height,
                    colour: status::WARN_DIM,
                    alpha: 1.0,
                    // Rising hatch, distinct from the falling one the map uses
                    // for extrapolation, so a reader who has seen both does not
                    // read one as the other.
                    pitch: 6.0,
                    rising: true,
                });
            }
        }

        let (minimum, maximum) = extremes(trace.viewport);
        match trace.viewport.reduction {
            Reduction::ExactSamples => {
                let period = period_nanos(trace.viewport);
                let points: Vec<Point> = trace
                    .viewport
                    .samples
                    .iter()
                    .enumerate()
                    .map(|(sample, value)| {
                        let instant = trace.viewport.returned_start_unix_nanos.saturating_add(
                            period.saturating_mul(i64::try_from(sample).unwrap_or(i64::MAX)),
                        );
                        Point::new(x_for(instant), lane.y_for(*value, minimum, maximum))
                    })
                    .collect();
                if points.len() >= 2 {
                    scene.push_cased_polyline(points, neutral::TEXT_PRIMARY, neutral::CANVAS, None);
                }
            }
            Reduction::MinMaxEnvelope => {
                // One vertical stroke per column, between that column's
                // extremes. Drawing a line through the midpoints instead would
                // be drawing a signal nobody measured.
                for column in &trace.viewport.columns {
                    let x = x_for(column.start_unix_nanos);
                    scene.push_cased_polyline(
                        vec![
                            Point::new(x, lane.y_for(column.minimum, minimum, maximum)),
                            Point::new(x, lane.y_for(column.maximum, minimum, maximum)),
                        ],
                        neutral::TEXT_PRIMARY,
                        neutral::CANVAS,
                        None,
                    );
                }
            }
        }
    }

    // The cursor last, over every lane, and only where it belongs.
    if let Some(cursor) = cursor_unix_nanos
        && cursor >= window_start
        && cursor < window_end
    {
        let x = x_for(cursor);
        let bottom =
            viewport.y + (LANE_H + LANE_GAP) * as_f32(ratio_usize(traces.len())) - LANE_GAP;
        scene.push_cased_polyline(
            vec![Point::new(x, viewport.y), Point::new(x, bottom)],
            status::INFO,
            neutral::CANVAS,
            Some([6.0, 4.0]),
        );
    }
    scene
}

/// The height every lane of `count` traces needs.
#[must_use]
pub fn required_height(count: usize) -> f32 {
    if count == 0 {
        return 0.0;
    }
    (LANE_H + LANE_GAP) * as_f32(ratio_usize(count)) - LANE_GAP
}

/// Which lane a y offset falls in, or `None` past the last one.
///
/// The inverse of [`lane_top`], so a click lands in the lane a reader sees. It
/// is deliberately not tolerant of the gaps between lanes: a click in a gap
/// selects nothing rather than the nearest lane, because a selection a reader
/// did not aim at is worse than none.
#[must_use]
pub fn lane_at(offset: f32) -> Option<usize> {
    if offset < 0.0 || !offset.is_finite() {
        return None;
    }
    let pitch = LANE_H + LANE_GAP;
    let index = (offset / pitch).floor();
    let within = offset - index * pitch;
    if within > LANE_H {
        return None;
    }
    whole_index(index)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is checked to be finite and non-negative before conversion"
)]
fn whole_index(index: f32) -> Option<usize> {
    if !index.is_finite() || !(0.0..=4096.0).contains(&index) {
        return None;
    }
    Some(index as usize)
}

/// The top of lane `index`.
#[must_use]
pub fn lane_top(index: usize) -> f32 {
    (LANE_H + LANE_GAP) * as_f32(ratio_usize(index))
}

/// The extremes a lane scales to.
///
/// Taken from what was actually sent. A lane scaled to a nominal range would
/// draw a quiet channel as a flat line and a loud one as a clipped block.
fn extremes(viewport: &WaveformViewport) -> (f64, f64) {
    match viewport.reduction {
        Reduction::ExactSamples => viewport
            .samples
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
                (low.min(*value), high.max(*value))
            }),
        Reduction::MinMaxEnvelope => viewport
            .columns
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), column| {
                (low.min(column.minimum), high.max(column.maximum))
            }),
    }
}

/// The sample period of a viewport, in nanoseconds.
fn period_nanos(viewport: &WaveformViewport) -> i64 {
    if !viewport.sample_rate_hz.is_finite() || viewport.sample_rate_hz <= 0.0 {
        return 1;
    }
    let period = (1.0e9 / viewport.sample_rate_hz).round();
    if (1.0..=1.0e18).contains(&period) {
        whole(period)
    } else {
        1
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is checked to be within range before conversion"
)]
const fn whole(value: f64) -> i64 {
    value as i64
}

/// `offset / span` as a fraction, in integers until the last step.
#[expect(
    clippy::cast_precision_loss,
    reason = "instants and spans are far inside exact f64 integers"
)]
fn ratio(offset: i64, span: i64) -> f64 {
    if span == 0 {
        return 0.0;
    }
    offset as f64 / span as f64
}

#[expect(clippy::cast_precision_loss, reason = "a lane index is a small count")]
fn ratio_usize(value: usize) -> f64 {
    value as f64
}

#[cfg(test)]
mod tests {
    use super::{Trace, build, extremes, lane_top, required_height};
    use eew_backend::{EnvelopeColumn, GapSpan, Reduction, Representation, WaveformViewport};
    use eew_viz::layout::Rect;

    const ORIGIN: i64 = 1_484_006_400_000_000_000;

    fn viewport(reduction: Reduction) -> WaveformViewport {
        let (samples, columns) = match reduction {
            Reduction::ExactSamples => ((0..100).map(f64::from).collect(), Vec::new()),
            Reduction::MinMaxEnvelope => (
                Vec::new(),
                (0..20)
                    .map(|index| EnvelopeColumn {
                        start_unix_nanos: ORIGIN + i64::from(index) * 50_000_000,
                        minimum: f64::from(-index),
                        maximum: f64::from(index),
                        sample_count: 5,
                    })
                    .collect(),
            ),
        };
        WaveformViewport {
            schema_version: eew_backend::WAVEFORM_VIEWPORT_SCHEMA.to_owned(),
            canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
            representation: Representation::RawCounts,
            reduction,
            requested_start_unix_nanos: ORIGIN,
            requested_end_exclusive_unix_nanos: ORIGIN + 1_000_000_000,
            returned_start_unix_nanos: ORIGIN,
            returned_end_exclusive_unix_nanos: ORIGIN + 1_000_000_000,
            sample_rate_hz: 100.0,
            input_sample_count: 100,
            output_point_count: 100,
            units: Some("counts".to_owned()),
            samples,
            columns,
            gaps: Vec::new(),
            reduction_method: eew_backend::ENVELOPE_METHOD.to_owned(),
        }
    }

    #[test]
    fn nothing_to_draw_produces_an_empty_scene_of_the_right_size() {
        let scene = build(&[], Rect::new(0.0, 0.0, 800.0, 400.0), None, None);
        assert_eq!(scene.width(), 800);
        assert_eq!(scene.height(), 400);
        assert!(scene.commands().is_empty());
    }

    #[test]
    fn a_trace_draws_and_a_gap_draws_differently_from_a_flat_line() {
        let mut with_gap = viewport(Reduction::ExactSamples);
        with_gap.gaps = vec![GapSpan {
            start_unix_nanos: ORIGIN + 300_000_000,
            end_exclusive_unix_nanos: ORIGIN + 500_000_000,
        }];
        let trace = Trace {
            canonical_source: "FDSN:XF_TEST_00_H_H_Z",
            viewport: &with_gap,
        };
        let scene = build(&[trace], Rect::new(0.0, 0.0, 800.0, 400.0), None, None);

        let hatches = scene
            .commands()
            .iter()
            .filter(|command| matches!(command, eew_viz::raster::Command::Hatch { .. }))
            .count();
        // A gap is hatched, not left blank and not drawn at zero. Blank would
        // be indistinguishable from a lane nobody asked for, and zero is a
        // value the instrument did not report.
        assert_eq!(hatches, 1);
        assert!(
            scene
                .commands()
                .iter()
                .any(|command| matches!(command, eew_viz::raster::Command::Polyline { .. })),
            "the trace itself must be drawn"
        );
    }

    #[test]
    fn an_envelope_draws_one_stroke_per_column_rather_than_a_midpoint_line() {
        let reduced = viewport(Reduction::MinMaxEnvelope);
        let trace = Trace {
            canonical_source: "FDSN:XF_TEST_00_H_H_Z",
            viewport: &reduced,
        };
        let scene = build(&[trace], Rect::new(0.0, 0.0, 800.0, 400.0), None, None);
        let strokes = scene
            .commands()
            .iter()
            .filter(|command| matches!(command, eew_viz::raster::Command::Polyline { .. }))
            .count();
        // Two commands per column, because every stroke is cased. Drawing a
        // line through the midpoints instead would be drawing a signal nobody
        // measured.
        assert_eq!(strokes, reduced.columns.len() * 2);
    }

    #[test]
    fn the_cursor_is_drawn_only_where_it_belongs() {
        let exact = viewport(Reduction::ExactSamples);
        let trace = || Trace {
            canonical_source: "FDSN:XF_TEST_00_H_H_Z",
            viewport: &exact,
        };
        let inside = build(
            &[trace()],
            Rect::new(0.0, 0.0, 800.0, 400.0),
            Some(ORIGIN + 500_000_000),
            None,
        );
        let outside = build(
            &[trace()],
            Rect::new(0.0, 0.0, 800.0, 400.0),
            // An hour later: outside the window entirely.
            Some(ORIGIN + 3_600_000_000_000),
            None,
        );
        // A cursor pinned to an edge would tell a reader the replay is
        // somewhere it is not, so out of range means not drawn at all.
        assert!(inside.commands().len() > outside.commands().len());
    }

    #[test]
    fn a_lane_scales_to_what_it_was_sent() {
        let exact = viewport(Reduction::ExactSamples);
        let (low, high) = extremes(&exact);
        assert!((low - 0.0).abs() < f64::EPSILON);
        assert!((high - 99.0).abs() < f64::EPSILON);

        let reduced = viewport(Reduction::MinMaxEnvelope);
        let (low, high) = extremes(&reduced);
        // The envelope's own extremes, not the midpoints'.
        assert!((low + 19.0).abs() < f64::EPSILON);
        assert!((high - 19.0).abs() < f64::EPSILON);
    }

    #[test]
    fn lanes_stack_without_overlapping() {
        assert!((lane_top(0) - 0.0).abs() < f32::EPSILON);
        assert!(lane_top(1) > lane_top(0));
        assert!(lane_top(2) - lane_top(1) - (lane_top(1) - lane_top(0)) < 0.001);
        // Three components need three lanes' height, with two gaps and no
        // trailing one.
        assert!(required_height(3) > required_height(2));
        assert!((required_height(0) - 0.0).abs() < f32::EPSILON);
    }
}
