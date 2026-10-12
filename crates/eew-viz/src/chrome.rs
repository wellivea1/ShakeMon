//! Map reference-frame and scale furniture.
//!
//! Graticules, frame ticks, and scale bars describe the client-local display
//! transform. They are presentation geometry, not scientific products, and
//! remain usable on the deterministic no-basemap path.

use eew_products::grid::Grid;

use crate::{
    camera::{DisplayTransform, GeographicBounds},
    layout::Rect,
    raster::{Command, Point, Scene},
    tokens::neutral,
};

/// Narrows a normalized fraction to `f32`.
///
/// Fractions here are bounded to roughly `[0, 1]` by construction, so the
/// conversion is exact well beyond display precision.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is a bounded fraction of a viewport, far inside f32 range"
)]
fn narrow(value: f64) -> f32 {
    value as f32
}

/// Spacing of the map graticule, in degrees.
pub const GRATICULE_STEP_DEG: f64 = 0.5;

/// Length of a frame corner tick, in pixels.
pub const CORNER_TICK_PX: f32 = 12.0;

/// Draws the graticule, section 6.4.
///
/// Lines fall on whole multiples of [`GRATICULE_STEP_DEG`] rather than on the
/// grid's own bounds, so the same parallel sits at the same latitude whatever
/// region is displayed. A graticule aligned to the data would encode the data's
/// extent rather than the coordinate system, which is the opposite of what a
/// reference frame is for.
pub fn push_graticule(scene: &mut Scene, projection: &DisplayTransform, grid: &Grid) {
    if let Ok(bounds) = GeographicBounds::from_grid(grid) {
        push_bounds_graticule(scene, projection, bounds);
    }
}

/// Draws the geographic reference frame for a point-only presentation extent.
pub fn push_bounds_graticule(
    scene: &mut Scene,
    projection: &DisplayTransform,
    bounds: GeographicBounds,
) {
    let (parallels, meridians) = bounds_graticule_lines(bounds);

    for latitude in parallels {
        scene.push(Command::Polyline {
            points: vec![
                projection.project(latitude, bounds.west_deg()),
                projection.project(latitude, bounds.east_deg()),
            ],
            colour: neutral::HAIRLINE,
            width: 1.0,
            dash: None,
        });
    }
    for longitude in meridians {
        scene.push(Command::Polyline {
            points: vec![
                projection.project(bounds.north_deg(), longitude),
                projection.project(bounds.south_deg(), longitude),
            ],
            colour: neutral::HAIRLINE,
            width: 1.0,
            dash: None,
        });
    }

    push_corner_ticks(scene, projection.content());
}

/// The parallels and meridians a graticule draws over a grid.
///
/// Returned as data so the caller can label the same lines the scene draws.
/// A label computed from a separate walk of the bounds is a second graticule.
#[must_use]
pub fn graticule_lines(grid: &Grid) -> (Vec<f64>, Vec<f64>) {
    GeographicBounds::from_grid(grid)
        .map_or_else(|_| (Vec::new(), Vec::new()), bounds_graticule_lines)
}

/// The exact parallels/meridians for validated presentation bounds.
#[must_use]
pub fn bounds_graticule_lines(bounds: GeographicBounds) -> (Vec<f64>, Vec<f64>) {
    let step = GRATICULE_STEP_DEG;
    if step <= 0.0 {
        return (Vec::new(), Vec::new());
    }
    let walk = |low: f64, high: f64| {
        let mut values = Vec::new();
        let mut value = (low / step).ceil() * step;
        // Guard the loop on a count as well as the bound: a degenerate step
        // would otherwise spin here rather than draw nothing.
        while value <= high && values.len() < MAX_GRATICULE_LINES {
            values.push(value);
            value += step;
        }
        values
    };
    (
        walk(bounds.south_deg(), bounds.north_deg()),
        walk(bounds.west_deg(), bounds.east_deg()),
    )
}

/// Upper bound on graticule lines per axis.
const MAX_GRATICULE_LINES: usize = 64;

/// Draws crossing ticks at the four corners of the map frame.
///
/// They mark where the displayed region actually ends. Without them the map
/// bleeds into the panel edge and the reader cannot tell whether the data
/// stops at the border or is merely clipped by it.
pub fn push_corner_ticks(scene: &mut Scene, viewport: Rect) {
    let tick = CORNER_TICK_PX;
    let corners = [
        (viewport.x, viewport.y, 1.0_f32, 1.0_f32),
        (viewport.right(), viewport.y, -1.0, 1.0),
        (viewport.x, viewport.bottom(), 1.0, -1.0),
        (viewport.right(), viewport.bottom(), -1.0, -1.0),
    ];
    for (x, y, horizontal, vertical) in corners {
        scene.push(Command::Polyline {
            points: vec![Point::new(x, y), Point::new(x + horizontal * tick, y)],
            colour: neutral::BORDER_STRONG,
            width: 1.0,
            dash: None,
        });
        scene.push(Command::Polyline {
            points: vec![Point::new(x, y), Point::new(x, y + vertical * tick)],
            colour: neutral::BORDER_STRONG,
            width: 1.0,
            dash: None,
        });
    }
}

/// A drawn scale bar and the distance it represents.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScaleBar {
    /// The distance the bar spans, in kilometres.
    pub length_km: f64,
    /// The bar's length on screen, in pixels.
    pub pixels: f32,
    /// Left end of the bar.
    pub left: f32,
    /// Baseline of the bar.
    pub baseline: f32,
}

/// Round distances a scale bar is allowed to represent, in kilometres.
///
/// A bar labelled 137 km is a bar the reader has to do arithmetic against, so
/// the length is chosen from this list and the pixel width follows.
const SCALE_STEPS_KM: [f64; 12] = [
    1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0,
];

/// Fraction of the map width a scale bar aims to occupy.
const SCALE_TARGET_FRACTION: f32 = 0.18;

/// Draws a scale bar in the map's lower-right corner, section 6.4.
///
/// Returns what it drew so the caller can label it; the geometry lives in the
/// scene, and only the text is left to the windowing layer.
pub fn push_scale_bar(scene: &mut Scene, projection: &DisplayTransform) -> Option<ScaleBar> {
    let viewport = projection.content();
    if !viewport.is_positive() {
        return None;
    }
    // The pure display transform owns scale. Measuring the product grid again
    // here would make the bar disagree as soon as the camera pans or zooms.
    let km_per_pixel = projection.kilometres_per_logical_pixel();
    if !km_per_pixel.is_finite() || km_per_pixel <= 0.0 {
        return None;
    }

    let target_km = f64::from(viewport.width * SCALE_TARGET_FRACTION) * km_per_pixel;
    let length_km = *SCALE_STEPS_KM
        .iter()
        .rev()
        .find(|step| **step <= target_km)
        .unwrap_or(&SCALE_STEPS_KM[0]);
    let pixels = narrow(length_km / km_per_pixel);

    // Bottom-right, per section 6.4. It was first drawn bottom-left, where it
    // ran straight through the EXPERIMENTAL watermark.
    let left = viewport.right() - rhythm_inset() - pixels;
    let baseline = viewport.bottom() - rhythm_inset();
    let bar = [
        Point::new(left, baseline),
        Point::new(left + pixels, baseline),
    ];

    // Cased, so the bar reads over a bright field as well as over canvas.
    scene.push(Command::Polyline {
        points: bar.to_vec(),
        colour: neutral::CANVAS,
        width: 4.0,
        dash: None,
    });
    scene.push(Command::Polyline {
        points: bar.to_vec(),
        colour: neutral::TEXT_PRIMARY,
        width: 2.0,
        dash: None,
    });
    for x in [left, left + pixels] {
        scene.push(Command::Polyline {
            points: vec![
                Point::new(x, baseline - SCALE_TICK_PX),
                Point::new(x, baseline),
            ],
            colour: neutral::CANVAS,
            width: 4.0,
            dash: None,
        });
        scene.push(Command::Polyline {
            points: vec![
                Point::new(x, baseline - SCALE_TICK_PX),
                Point::new(x, baseline),
            ],
            colour: neutral::TEXT_PRIMARY,
            width: 2.0,
            dash: None,
        });
    }

    Some(ScaleBar {
        length_km,
        pixels,
        left,
        baseline,
    })
}

/// Height of a scale bar end tick, in pixels.
pub const SCALE_TICK_PX: f32 = 6.0;

/// Inset of map-corner furniture from the viewport edge.
const fn rhythm_inset() -> f32 {
    crate::layout::rhythm::SECTION_GAP
}
