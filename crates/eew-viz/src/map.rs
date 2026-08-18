//! Building scenes from scientific products, `planning/14` section 6.
//!
//! This is the only place where a product becomes something drawable. Keeping
//! that translation in one function per product kind is what lets the visual
//! contract be tested: the rules about what must stay distinguishable are
//! decided here, not in a widget callback.
//!
//! Two rules from section 2 shape every function below. The renderer never
//! invents a value — it reads what the product carries and paints exactly
//! that. And absence is never zero: a missing or unsupported cell is left
//! unpainted so the canvas shows through, because a cell drawn at the bottom
//! of the ramp claims a measurement that was never made.

use eew_products::{
    arrival::{ArrivalField, Phase},
    geometry::GeoPoint,
    grid::Grid,
    ground_motion::{CellQuality, GroundMotionGrid, StationObservation},
    rupture::{FaultPatch, PatchState, patch_states},
};

use std::collections::HashMap;

use crate::{
    color::Rgb,
    layout::Rect,
    ramp::{self, Measure},
    raster::{Command, Point, Scene},
    tokens::{casing, map, neutral},
};

/// Maps geographic positions onto a viewport rectangle.
///
/// The projection is a plain linear mapping of the grid's own bounds, which
/// matches how the grid product defines its cells. Latitude increases upward
/// on the map and downward in screen coordinates, so the vertical axis is
/// inverted here once rather than at every call site.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Projection {
    min_latitude_deg: f64,
    max_latitude_deg: f64,
    min_longitude_deg: f64,
    max_longitude_deg: f64,
    /// The region the grid is drawn into, after fitting to preserve scale.
    content: Rect,
    /// The region offered by the caller. Kept so furniture can be placed
    /// against the frame the reader sees.
    viewport: Rect,
}

impl Projection {
    /// Builds a projection covering a grid's full extent, at one scale.
    ///
    /// The grid is fitted into the viewport with the *same* kilometres per
    /// pixel on both axes, and the leftover width or height is left blank.
    ///
    /// It first stretched the grid's degree extent to fill the viewport
    /// independently on each axis, which put roughly 4.6 px/km east-west
    /// against 2.6 px/km north-south on a wide window. Every wavefront came out
    /// an ellipse, the scale bar was true only horizontally, and any judgement
    /// of how far away a front was depended on which direction the reader
    /// happened to look. A map with two scales has no scale.
    #[must_use]
    pub fn for_grid(grid: &Grid, viewport: Rect) -> Self {
        let (width_km, height_km) = extent_km(grid);
        let content = if width_km > 0.0 && height_km > 0.0 && viewport.is_positive() {
            let scale =
                (f64::from(viewport.width) / width_km).min(f64::from(viewport.height) / height_km);
            let width = narrow(width_km * scale);
            let height = narrow(height_km * scale);
            Rect::new(
                viewport.x + (viewport.width - width) / 2.0,
                viewport.y + (viewport.height - height) / 2.0,
                width,
                height,
            )
        } else {
            viewport
        };
        Self {
            min_latitude_deg: grid.min_latitude_deg(),
            max_latitude_deg: grid.max_latitude_deg(),
            min_longitude_deg: grid.min_longitude_deg(),
            max_longitude_deg: grid.max_longitude_deg(),
            content,
            viewport,
        }
    }

    /// The region the grid actually occupies.
    ///
    /// Smaller than the viewport whenever the two aspect ratios differ. Map
    /// furniture that marks where the data stops belongs against this rect.
    #[must_use]
    pub const fn content(&self) -> Rect {
        self.content
    }

    /// The full region offered to the projection.
    #[must_use]
    pub const fn viewport(&self) -> Rect {
        self.viewport
    }

    /// Projects a geographic position to a screen point.
    #[must_use]
    pub fn project(&self, latitude_deg: f64, longitude_deg: f64) -> Point {
        let longitude_span = self.max_longitude_deg - self.min_longitude_deg;
        let latitude_span = self.max_latitude_deg - self.min_latitude_deg;
        let horizontal = if longitude_span == 0.0 {
            0.0
        } else {
            (longitude_deg - self.min_longitude_deg) / longitude_span
        };
        // Inverted: the northern bound is the top of the viewport.
        let vertical = if latitude_span == 0.0 {
            0.0
        } else {
            (self.max_latitude_deg - latitude_deg) / latitude_span
        };
        Point::new(
            self.content.x + narrow(horizontal) * self.content.width,
            self.content.y + narrow(vertical) * self.content.height,
        )
    }

    /// Projects a geographic point.
    #[must_use]
    pub fn project_point(&self, point: &GeoPoint) -> Point {
        self.project(point.latitude_deg(), point.longitude_deg())
    }

    /// Inverts the projection: a screen point back to a geographic position.
    ///
    /// The forward mapping is linear and total, so the inverse is too. Points
    /// outside the viewport invert to positions outside the grid bounds rather
    /// than being clamped, because clamping would let a click beside the map
    /// silently report a cell inside it.
    #[must_use]
    pub fn unproject(&self, point: Point) -> (f64, f64) {
        let horizontal = if self.content.width == 0.0 {
            0.0
        } else {
            f64::from((point.x - self.content.x) / self.content.width)
        };
        let vertical = if self.content.height == 0.0 {
            0.0
        } else {
            f64::from((point.y - self.content.y) / self.content.height)
        };
        let longitude =
            self.min_longitude_deg + horizontal * (self.max_longitude_deg - self.min_longitude_deg);
        let latitude =
            self.max_latitude_deg - vertical * (self.max_latitude_deg - self.min_latitude_deg);
        (latitude, longitude)
    }

    /// The grid cell under a screen point, if the point is over the grid.
    ///
    /// Returns `None` outside the grid. A probe that fell off the edge must
    /// report nothing rather than the nearest cell: the nearest cell is a
    /// different place, and the reader would have no way to tell.
    #[must_use]
    pub fn cell_at(&self, grid: &Grid, point: Point) -> Option<(u32, u32)> {
        let (latitude, longitude) = self.unproject(point);
        if latitude < grid.min_latitude_deg()
            || latitude > grid.max_latitude_deg()
            || longitude < grid.min_longitude_deg()
            || longitude > grid.max_longitude_deg()
        {
            return None;
        }
        let rows = f64::from(grid.rows());
        let columns = f64::from(grid.columns());
        let latitude_span = grid.max_latitude_deg() - grid.min_latitude_deg();
        let longitude_span = grid.max_longitude_deg() - grid.min_longitude_deg();
        if latitude_span <= 0.0 || longitude_span <= 0.0 {
            return None;
        }
        // Row 0 is the northern edge, matching `Grid::cell_center`.
        let row = ((grid.max_latitude_deg() - latitude) / latitude_span * rows).floor();
        let column = ((longitude - grid.min_longitude_deg()) / longitude_span * columns).floor();
        let row = clamp_index(row, grid.rows())?;
        let column = clamp_index(column, grid.columns())?;
        Some((row, column))
    }

    /// Size of one grid cell in screen pixels.
    #[must_use]
    pub fn cell_size(&self, grid: &Grid) -> (f32, f32) {
        (
            self.content.width / narrow_u32(grid.columns()),
            self.content.height / narrow_u32(grid.rows()),
        )
    }
}

/// The grid's extent in kilometres, east-west and north-south.
///
/// East-west is measured along the grid's centre parallel, which is where a
/// single-scale fit is exact. Away from that parallel a linear longitude
/// mapping compresses slightly; over a region this size the error is under a
/// percent and is the accepted cost of a rectilinear grid.
fn extent_km(grid: &Grid) -> (f64, f64) {
    let centre_latitude = f64::midpoint(grid.min_latitude_deg(), grid.max_latitude_deg());
    let west = GeoPoint::new(centre_latitude, grid.min_longitude_deg(), 0.0);
    let east = GeoPoint::new(centre_latitude, grid.max_longitude_deg(), 0.0);
    let south = GeoPoint::new(
        grid.min_latitude_deg(),
        f64::midpoint(grid.min_longitude_deg(), grid.max_longitude_deg()),
        0.0,
    );
    let north = GeoPoint::new(
        grid.max_latitude_deg(),
        f64::midpoint(grid.min_longitude_deg(), grid.max_longitude_deg()),
        0.0,
    );
    match (west, east, south, north) {
        (Ok(west), Ok(east), Ok(south), Ok(north)) => (
            eew_products::geometry::great_circle_km(&west, &east),
            eew_products::geometry::great_circle_km(&south, &north),
        ),
        // A grid whose own bounds will not construct as points cannot be
        // measured; the caller falls back to filling the viewport.
        _ => (0.0, 0.0),
    }
}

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

/// Narrows a grid dimension to `f32`.
#[expect(
    clippy::cast_precision_loss,
    reason = "grid dimensions are display-sized counts, exact in f32"
)]
fn narrow_u32(value: u32) -> f32 {
    value as f32
}

/// Converts a floating cell index to a valid index, or `None`.
///
/// The value arrives from a division that is in range by construction, so the
/// only work here is the final boundary: a point exactly on the far edge maps
/// to `count`, which is one past the last cell.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is bounds-checked against the axis length before conversion"
)]
fn clamp_index(value: f64, count: u32) -> Option<u32> {
    if value < 0.0 || count == 0 {
        return None;
    }
    let index = value as u32;
    Some(index.min(count - 1))
}

/// How long a cell may be before it reads as aging or stale, section 5.6.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AgeThresholds {
    /// Below this, a cell is fresh.
    pub fresh_below_s: f64,
    /// At or above this, a cell is stale.
    pub stale_at_s: f64,
}

impl Default for AgeThresholds {
    fn default() -> Self {
        Self {
            fresh_below_s: 3.0,
            stale_at_s: 10.0,
        }
    }
}

/// Which honesty overlays to draw, section 5.6.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FieldOptions {
    /// Hatch cells beyond observational support.
    pub show_extrapolation: bool,
    /// Drain chroma and hatch cells whose data has gone stale.
    pub show_age: bool,
    /// Veil cells with no contributing observation.
    pub show_support: bool,
    /// Age thresholds.
    pub ages: AgeThresholds,
}

impl Default for FieldOptions {
    fn default() -> Self {
        Self {
            show_extrapolation: true,
            show_age: true,
            show_support: false,
            ages: AgeThresholds::default(),
        }
    }
}

/// Hatch pitch for the extrapolation family, in pixels.
///
/// Chosen after rendering rather than on paper. At the specification's original
/// 6 and 5 pixel pitches, a cell that was both extrapolated and stale carried
/// two crossing families roughly four pixels apart, which filled the cell and
/// destroyed the field colour underneath. Hatching has to say "this cell is
/// qualified", not obliterate the value it qualifies.
pub const EXTRAPOLATION_PITCH: f32 = 10.0;
/// Hatch pitch for the staleness family, in pixels.
///
/// Deliberately not equal to the extrapolation pitch, so the two families beat
/// against each other rather than aligning into a single denser grid.
pub const STALENESS_PITCH: f32 = 9.0;
/// Opacity of the extrapolation hatch.
pub const EXTRAPOLATION_ALPHA: f32 = 0.30;
/// Opacity of the staleness hatch.
pub const STALENESS_ALPHA: f32 = 0.32;
/// Chroma removed from a stale cell.
///
/// Reduced from the specification's original 0.7: staleness is already carried
/// by its own hatch family, and draining most of the chroma on top of that
/// pushed the cell to a muddy grey that no longer read as a measurement.
pub const STALENESS_DESATURATION: f64 = 0.55;
/// Chroma removed from an aging cell.
pub const AGING_DESATURATION: f64 = 0.30;

/// Draws a ground-motion grid as coloured cells with honesty overlays.
///
/// Cells whose quality is not `Ok` are deliberately not drawn at all. Painting
/// them at the bottom of the ramp would assert a measurement the product
/// explicitly declines to make.
pub fn push_ground_motion_grid(
    scene: &mut Scene,
    projection: &Projection,
    grid: &GroundMotionGrid,
    measure: Measure,
    options: &FieldOptions,
) {
    let (cell_width, cell_height) = projection.cell_size(&grid.grid);
    // A half-pixel overlap prevents a seam between adjacent cells.
    let width = cell_width + 0.5;
    let height = cell_height + 0.5;

    for row in 0..grid.grid.rows() {
        for column in 0..grid.grid.columns() {
            let index = (row as usize) * (grid.grid.columns() as usize) + (column as usize);
            let Some(quality) = grid.quality.get(index) else {
                continue;
            };
            if *quality != CellQuality::Ok {
                continue;
            }
            let Some(value) = grid.values.get(index) else {
                continue;
            };

            let origin = Point::new(
                projection.content.x + narrow_u32(column) * cell_width,
                projection.content.y + narrow_u32(row) * cell_height,
            );

            let (position, _clamped) = ramp::normalise(measure, *value);
            let mut colour = ramp::field_colour(position);

            let age = grid.data_age_s.get(index).copied().unwrap_or(0.0);
            let stale = options.show_age && age >= options.ages.stale_at_s;
            let aging = options.show_age && !stale && age >= options.ages.fresh_below_s;
            if stale {
                colour = colour.desaturate(STALENESS_DESATURATION);
            } else if aging {
                colour = colour.desaturate(AGING_DESATURATION);
            }

            scene.push(Command::FilledRect {
                x: origin.x,
                y: origin.y,
                width,
                height,
                colour,
                alpha: 1.0,
            });

            if options.show_extrapolation && grid.extrapolated.get(index).copied().unwrap_or(false)
            {
                scene.push(Command::Hatch {
                    x: origin.x,
                    y: origin.y,
                    width,
                    height,
                    colour: neutral::CANVAS,
                    alpha: EXTRAPOLATION_ALPHA,
                    pitch: EXTRAPOLATION_PITCH,
                    rising: true,
                });
            }

            if stale {
                // A different angle from extrapolation, so a cell that is both
                // stale and extrapolated still reads as both.
                scene.push(Command::Hatch {
                    x: origin.x,
                    y: origin.y,
                    width,
                    height,
                    colour: neutral::CANVAS,
                    alpha: STALENESS_ALPHA,
                    pitch: STALENESS_PITCH,
                    rising: false,
                });
            }

            if options.show_support && grid.support_count.get(index).copied().unwrap_or(0) == 0 {
                scene.push(Command::FilledRect {
                    x: origin.x,
                    y: origin.y,
                    width,
                    height,
                    colour: neutral::CANVAS,
                    alpha: 0.45,
                });
            }
        }
    }
}

/// Draws the isochrone of an arrival field at the replay clock.
///
/// The field is the authoritative product; this walks it for the contour where
/// nominal arrival equals `now_s`. Evaluating a fixed field revision at a
/// continuously interpolated clock is rendering, not a new scientific
/// revision, and it creates no value the product did not already carry.
pub fn push_arrival_front(
    scene: &mut Scene,
    projection: &Projection,
    field: &ArrivalField,
    now_s: f64,
) {
    let colour = phase_colour(field.phase);
    let dash = phase_dash(field.phase);
    let segments = isochrone_segments(&field.grid, &field.nominal_s, now_s);
    let paths: Vec<Vec<Point>> = chain_segments(&segments)
        .into_iter()
        .map(|chain| {
            chain
                .into_iter()
                .map(|(latitude, longitude)| projection.project(latitude, longitude))
                .collect()
        })
        .filter(|path: &Vec<Point>| path.len() >= 2)
        .collect();

    // Every casing, then every stroke. Not cased-per-segment: marching squares
    // returns the isochrone as independent segments that abut at shared cell
    // edges, so casing each one in turn laid a four-pixel dark stroke over the
    // two-pixel coloured stroke of the segment before it. The P front came out
    // broken instead of solid, which quietly destroyed the solid-versus-dashed
    // discriminator that section 6.1 relies on to separate the phases without
    // colour.
    for path in &paths {
        scene.push(Command::Polyline {
            points: path.clone(),
            colour: neutral::CANVAS,
            width: casing::UNDER_STROKE_PX,
            dash,
        });
    }
    for path in &paths {
        scene.push(Command::Polyline {
            points: path.clone(),
            colour,
            width: casing::STROKE_PX,
            dash,
        });
    }
}

/// Draws the band between the earliest and latest arrival surfaces.
pub fn push_arrival_band(
    scene: &mut Scene,
    projection: &Projection,
    field: &ArrivalField,
    now_s: f64,
) {
    let (cell_width, cell_height) = projection.cell_size(&field.grid);
    let colour = phase_colour(field.phase);
    for row in 0..field.grid.rows() {
        for column in 0..field.grid.columns() {
            let index = (row as usize) * (field.grid.columns() as usize) + (column as usize);
            let (Some(earliest), Some(latest)) =
                (field.earliest_s.get(index), field.latest_s.get(index))
            else {
                continue;
            };
            if *earliest <= now_s && now_s <= *latest {
                scene.push(Command::FilledRect {
                    x: projection.content.x + narrow_u32(column) * cell_width,
                    y: projection.content.y + narrow_u32(row) * cell_height,
                    width: cell_width + 0.5,
                    height: cell_height + 0.5,
                    colour,
                    alpha: BAND_ALPHA,
                });
            }
        }
    }
}

/// Opacity of the arrival uncertainty band, section 6.1.
pub const BAND_ALPHA: f32 = 0.16;

/// Colour budgeted to a phase, section 5.3.
#[must_use]
pub const fn phase_colour(phase: Phase) -> Rgb {
    match phase {
        Phase::P => map::PHASE_P,
        Phase::S => map::PHASE_S,
    }
}

/// Dash pattern for a phase.
///
/// S is dashed so the two phases stay distinguishable without relying on hue,
/// which is what keeps the map readable in grayscale and for colour-vision
/// deficiency.
#[must_use]
pub const fn phase_dash(phase: Phase) -> Option<[f32; 2]> {
    match phase {
        Phase::P => None,
        Phase::S => Some(casing::S_DASH_PX),
    }
}

/// Contour segments where a scalar field equals `level`, by marching squares.
///
/// Returns segments as `((lat, lon), (lat, lon))` pairs.
///
/// Each crossing point is interpolated along the edge between two cell
/// centres, and the two crossings inside one cell block are joined. Connecting
/// cell centres directly instead would emit a perpendicular stub per crossing,
/// which renders as a broken staircase rather than a front — a defect that
/// only became visible once the console was run on a display.
///
/// Interpolating the position also lets the front advance smoothly with the
/// replay clock instead of snapping from one cell centre to the next. That is
/// still rendering: the field revision it reads is fixed.
fn isochrone_segments(grid: &Grid, values: &[f64], level: f64) -> Vec<[(f64, f64); 2]> {
    let mut segments = Vec::new();
    let columns = grid.columns() as usize;
    if grid.rows() < 2 || grid.columns() < 2 {
        return segments;
    }

    let node = |row: u32, column: u32| -> Option<((f64, f64), f64)> {
        let index = (row as usize) * columns + (column as usize);
        let centre = grid.cell_center(row, column).ok()?;
        let value = *values.get(index)?;
        Some(((centre.latitude_deg(), centre.longitude_deg()), value))
    };

    // Linear interpolation of the crossing point along one edge.
    let crossing = |a: ((f64, f64), f64), b: ((f64, f64), f64)| -> Option<(f64, f64)> {
        let (position_a, value_a) = a;
        let (position_b, value_b) = b;
        if (value_a - level) * (value_b - level) >= 0.0 {
            return None;
        }
        let span = value_b - value_a;
        if span == 0.0 {
            return None;
        }
        let t = (level - value_a) / span;
        Some((
            position_a.0 + (position_b.0 - position_a.0) * t,
            position_a.1 + (position_b.1 - position_a.1) * t,
        ))
    };

    for row in 0..grid.rows() - 1 {
        for column in 0..grid.columns() - 1 {
            let (Some(top_left), Some(top_right), Some(bottom_right), Some(bottom_left)) = (
                node(row, column),
                node(row, column + 1),
                node(row + 1, column + 1),
                node(row + 1, column),
            ) else {
                continue;
            };

            // Edges in ring order, so consecutive crossings are adjacent.
            let found: Vec<(f64, f64)> = [
                crossing(top_left, top_right),
                crossing(top_right, bottom_right),
                crossing(bottom_right, bottom_left),
                crossing(bottom_left, top_left),
            ]
            .into_iter()
            .flatten()
            .collect();

            match found.len() {
                2 => segments.push([found[0], found[1]]),
                // A saddle: two branches pass through the block. Pairing them
                // in ring order keeps both branches continuous.
                4 => {
                    segments.push([found[0], found[1]]);
                    segments.push([found[2], found[3]]);
                }
                _ => {}
            }
        }
    }
    segments
}

/// Quantization used to match endpoints that arithmetic left a hair apart.
///
/// Coarse enough to join what marching squares intends to be one point, fine
/// enough never to join two genuinely different crossings: cell edges are whole
/// fractions of a degree apart at any useful grid resolution.
const CHAIN_SCALE: f64 = 1e7;

/// Quantizes one coordinate to a matchable integer key.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a latitude or longitude scaled by 1e7 is at most 1.8e9, well inside i64"
)]
fn quantize(degrees: f64) -> i64 {
    if !degrees.is_finite() {
        return i64::MIN;
    }
    (degrees.clamp(-360.0, 360.0) * CHAIN_SCALE).round() as i64
}

/// Joins isochrone segments into connected contours.
///
/// Marching squares emits one segment per cell, in cell order, each of which
/// shares its endpoints with its neighbours. Drawing them as separate strokes
/// makes a dash pattern restart at every cell boundary, and at map scales where
/// a segment is shorter than the dash's "on" length every segment draws solid —
/// so the S front silently stopped being dashed, and with it went the
/// discriminator section 6.1 relies on to separate the phases without colour.
///
/// Deterministic: segments are consumed in emission order and neighbours are
/// taken in insertion order, so identical input yields an identical result.
#[must_use]
pub fn chain_segments(segments: &[[(f64, f64); 2]]) -> Vec<Vec<(f64, f64)>> {
    let key = |point: (f64, f64)| -> (i64, i64) { (quantize(point.0), quantize(point.1)) };

    let mut at_point: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    for (index, segment) in segments.iter().enumerate() {
        for end in segment {
            at_point.entry(key(*end)).or_default().push(index);
        }
    }

    let mut used = vec![false; segments.len()];
    let mut chains: Vec<Vec<(f64, f64)>> = Vec::new();

    // Walks from `point` while unused segments continue from it.
    let extend = |from: (f64, f64), used: &mut Vec<bool>| -> Vec<(f64, f64)> {
        let mut path = Vec::new();
        let mut current = from;
        while let Some(next) = at_point
            .get(&key(current))
            .and_then(|candidates| candidates.iter().copied().find(|index| !used[*index]))
        {
            used[next] = true;
            let [a, b] = segments[next];
            current = if key(a) == key(current) { b } else { a };
            path.push(current);
        }
        path
    };

    for index in 0..segments.len() {
        if used[index] {
            continue;
        }
        used[index] = true;
        let [start, end] = segments[index];

        let mut forward = extend(end, &mut used);
        let mut backward = extend(start, &mut used);

        // Backward runs away from the seed, so it is reversed onto the front.
        backward.reverse();
        let mut chain = backward;
        chain.push(start);
        chain.push(end);
        chain.append(&mut forward);
        chains.push(chain);
    }
    chains
}

/// Half-width of a rupture patch mark, in pixels.
pub const PATCH_HALF_PX: f32 = 2.5;

/// Opacity of a patch that has ruptured.
pub const PATCH_RUPTURED_ALPHA: f32 = 0.95;
/// Opacity of a patch the rupture has not reached.
///
/// The geometry is identical to a ruptured patch; only the opacity differs, so
/// the fault's full extent stays visible while its progress stays legible.
pub const PATCH_UNRUPTURED_ALPHA: f32 = 0.18;
/// Opacity of a patch whose state the model does not resolve.
pub const PATCH_UNCERTAIN_ALPHA: f32 = 0.5;

/// Draws rupture patches, filled where ruptured and outlined where not.
///
/// Rupture is drawn as area on the fault; wavefronts are drawn as cased
/// curves. The geometric class difference is deliberate, so a rupture front
/// and a seismic wavefront are never visually conflatable.
pub fn push_rupture(
    scene: &mut Scene,
    projection: &Projection,
    patches: &[FaultPatch],
    elapsed_s: f64,
) {
    // Two passes: every casing, then every fill.
    //
    // Not one pass of casing-then-fill per patch. On a steeply dipping fault
    // the patches' surface projections overlap, so a later patch's casing lands
    // on an earlier patch's fill and erases it — which it did, and the effect
    // was that no rupture appeared painted at all in the first second while the
    // command count still looked right.
    let cased = PATCH_HALF_PX + PATCH_CASING_PX;
    for patch in patches {
        let centre = projection.project_point(&patch.center);
        scene.push(Command::FilledRect {
            x: centre.x - cased,
            y: centre.y - cased,
            width: cased * 2.0,
            height: cased * 2.0,
            colour: neutral::CANVAS,
            alpha: PATCH_CASING_ALPHA,
        });
    }
    for (patch, state) in patches.iter().zip(patch_states(patches, elapsed_s)) {
        let centre = projection.project_point(&patch.center);
        let alpha = match state {
            PatchState::Ruptured => PATCH_RUPTURED_ALPHA,
            PatchState::Unruptured => PATCH_UNRUPTURED_ALPHA,
            PatchState::Uncertain => PATCH_UNCERTAIN_ALPHA,
        };
        scene.push(Command::FilledRect {
            x: centre.x - PATCH_HALF_PX,
            y: centre.y - PATCH_HALF_PX,
            width: PATCH_HALF_PX * 2.0,
            height: PATCH_HALF_PX * 2.0,
            colour: map::RUPTURE,
            alpha,
        });
    }
}

/// Width of the casing around a rupture patch, in pixels.
///
/// Reduced from 1.5 after rendering: a 1.5 px casing around a 2.5 px patch is
/// more casing than patch, and the fault trace read as a black line with a
/// suggestion of red rather than as a red rupture.
pub const PATCH_CASING_PX: f32 = 1.0;

/// Opacity of the patch casing.
///
/// Below full opacity so the fault trace reads as a dark seam over the field
/// rather than as a row of holes punched through it.
pub const PATCH_CASING_ALPHA: f32 = 0.55;

/// Radius of a station marker, in pixels.
pub const STATION_RADIUS_PX: f32 = 6.0;

/// Draws station observations above any modelled field, section 6.3.
///
/// The fill uses the same mapping as the dominant surface when the measures
/// agree, so observed and modelled values can be compared directly. When they
/// do not agree the marker falls back to a neutral fill, because a shared
/// colour scale across different measures would invite a false comparison.
pub fn push_stations(
    scene: &mut Scene,
    projection: &Projection,
    observations: &[StationObservation],
    surface_measure: Option<Measure>,
) {
    for observation in observations {
        let centre = projection.project_point(&observation.location);
        let health = StationHealth::of(observation);

        // Casing first, so a marker stays visible over any field.
        scene.push(Command::Disc {
            centre,
            radius: STATION_RADIUS_PX + STATION_RING_PX + 1.5,
            colour: neutral::CANVAS,
        });
        // Then the health ring, which is the marker's outer edge.
        scene.push(Command::Disc {
            centre,
            radius: STATION_RADIUS_PX + STATION_RING_PX,
            colour: health.ring_colour(),
        });

        if health.is_readable() {
            let fill = match surface_measure {
                Some(measure) if measures_agree(measure, &observation.measure) => {
                    let (position, _) = ramp::normalise(measure, observation.value);
                    ramp::field_colour(position)
                }
                _ => neutral::SURFACE_3,
            };
            scene.push(Command::Disc {
                centre,
                radius: STATION_RADIUS_PX,
                colour: fill,
            });
        } else {
            // Hollow: a value this old must not be read off the colour scale,
            // so the marker declines to offer one.
            scene.push(Command::Disc {
                centre,
                radius: STATION_RADIUS_PX,
                colour: neutral::CANVAS,
            });
        }

        if health == StationHealth::Clipped {
            // A notch through the ring. Geometry rather than a red ring: the
            // chrome failure hue sits within a few delta-E of the rupture hue,
            // and section 5.3 budgets that hue to rupture alone. A gap in the
            // ring is unambiguous and costs no hue at all.
            let notch = STATION_RING_PX + 1.0;
            scene.push(Command::FilledRect {
                x: centre.x - notch,
                y: centre.y - STATION_RADIUS_PX - STATION_RING_PX - 1.0,
                width: notch * 2.0,
                height: STATION_RING_PX + 2.0,
                colour: neutral::CANVAS,
                alpha: 1.0,
            });
        }
    }
}

/// Width of the station health ring, in pixels.
pub const STATION_RING_PX: f32 = 2.0;

/// Age at or beyond which a station reads as stale, in seconds.
pub const STATION_STALE_AT_S: f64 = 5.0;

/// What a station's ring reports about the instrument, section 6.3.
///
/// Health is a property of the *record*, not of the ground, which is why it is
/// carried by the ring and never by the fill. The fill is the measurement; the
/// ring is whether the measurement can be trusted to be current.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StationHealth {
    /// Reporting recently, value readable.
    Reporting,
    /// Silent long enough that the value is no longer current.
    Stale,
    /// The record clipped, so the peak is a floor and not a measurement.
    Clipped,
}

impl StationHealth {
    /// Classifies an observation.
    ///
    /// Clipping is checked first: a clipped record is wrong about its own peak
    /// regardless of how recently it arrived.
    #[must_use]
    pub fn of(observation: &StationObservation) -> Self {
        if observation.clipped {
            Self::Clipped
        } else if observation.data_age_s >= STATION_STALE_AT_S {
            Self::Stale
        } else {
            Self::Reporting
        }
    }

    /// The ring colour.
    #[must_use]
    pub const fn ring_colour(self) -> Rgb {
        match self {
            // Clipped keeps the bright ring; its notch carries the distinction.
            Self::Reporting | Self::Clipped => neutral::TEXT_PRIMARY,
            Self::Stale => neutral::TEXT_TERTIARY,
        }
    }

    /// Whether the marker may show the value on the field's colour scale.
    #[must_use]
    pub const fn is_readable(self) -> bool {
        matches!(self, Self::Reporting | Self::Clipped)
    }
}

/// Whether an observation's measure matches the dominant surface.
fn measures_agree(measure: Measure, label: &str) -> bool {
    let expected = match measure {
        Measure::Pga => "PGA",
        Measure::Pgv => "PGV",
    };
    label.eq_ignore_ascii_case(expected)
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
pub fn push_graticule(scene: &mut Scene, projection: &Projection, grid: &Grid) {
    let (parallels, meridians) = graticule_lines(grid);

    for latitude in parallels {
        scene.push(Command::Polyline {
            points: vec![
                projection.project(latitude, grid.min_longitude_deg()),
                projection.project(latitude, grid.max_longitude_deg()),
            ],
            colour: neutral::HAIRLINE,
            width: 1.0,
            dash: None,
        });
    }
    for longitude in meridians {
        scene.push(Command::Polyline {
            points: vec![
                projection.project(grid.max_latitude_deg(), longitude),
                projection.project(grid.min_latitude_deg(), longitude),
            ],
            colour: neutral::HAIRLINE,
            width: 1.0,
            dash: None,
        });
    }

    push_corner_ticks(scene, projection.content);
}

/// The parallels and meridians a graticule draws over a grid.
///
/// Returned as data so the caller can label the same lines the scene draws.
/// A label computed from a separate walk of the bounds is a second graticule.
#[must_use]
pub fn graticule_lines(grid: &Grid) -> (Vec<f64>, Vec<f64>) {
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
        walk(grid.min_latitude_deg(), grid.max_latitude_deg()),
        walk(grid.min_longitude_deg(), grid.max_longitude_deg()),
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

/// Draws a scale bar in the map's lower-left corner, section 6.4.
///
/// Returns what it drew so the caller can label it; the geometry lives in the
/// scene, and only the text is left to the windowing layer.
pub fn push_scale_bar(scene: &mut Scene, projection: &Projection, grid: &Grid) -> Option<ScaleBar> {
    let viewport = projection.content;
    if !viewport.is_positive() {
        return None;
    }
    // Kilometres per pixel, measured along the grid's centre parallel.
    let centre_latitude = f64::midpoint(grid.min_latitude_deg(), grid.max_latitude_deg());
    let west = GeoPoint::new(centre_latitude, grid.min_longitude_deg(), 0.0).ok()?;
    let east = GeoPoint::new(centre_latitude, grid.max_longitude_deg(), 0.0).ok()?;
    let span_km = great_circle(&west, &east);
    if span_km <= 0.0 {
        return None;
    }
    let km_per_pixel = span_km / f64::from(viewport.width);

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

/// Great-circle distance, re-exported locally so the scale bar does not need
/// the products crate's path at every use.
fn great_circle(a: &GeoPoint, b: &GeoPoint) -> f64 {
    eew_products::geometry::great_circle_km(a, b)
}

/// Length of one arm of a pin bracket, in pixels.
pub const PIN_ARM_PX: f32 = 7.0;

/// Draws the white corner brackets that mark a pinned cell, section 8.2.
///
/// Brackets rather than a filled highlight: a fill would sit between the reader
/// and the cell's own colour, which is the value they pinned it to read.
pub fn push_pin(scene: &mut Scene, projection: &Projection, grid: &Grid, row: u32, column: u32) {
    let (cell_width, cell_height) = projection.cell_size(grid);
    let left = projection.content.x + narrow_u32(column) * cell_width;
    let top = projection.content.y + narrow_u32(row) * cell_height;
    let right = left + cell_width;
    let bottom = top + cell_height;
    let arm = PIN_ARM_PX.min(cell_width / 2.0).min(cell_height / 2.0);

    let corners = [
        (left, top, 1.0_f32, 1.0_f32),
        (right, top, -1.0, 1.0),
        (left, bottom, 1.0, -1.0),
        (right, bottom, -1.0, -1.0),
    ];
    for (x, y, horizontal, vertical) in corners {
        // One polyline per corner so the bracket reads as a right angle rather
        // than two crossing strokes.
        let points = vec![
            Point::new(x + horizontal * arm, y),
            Point::new(x, y),
            Point::new(x, y + vertical * arm),
        ];
        scene.push_cased_polyline(points, map::MARKER, neutral::CANVAS, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_products::{
        arrival::{ArrivalFieldRequest, VelocityModel, finite_fault_arrival_field},
        ground_motion::{Causality, ProductKind},
        rupture::RectangularFault,
    };

    fn grid() -> Grid {
        Grid::new("test", 35.0, 36.0, -118.0, -117.0, 4, 4).expect("valid grid")
    }

    /// A radial field on a grid fine enough for contour topology to be
    /// meaningful. On a coarse grid nearly every segment touches the boundary,
    /// so connectivity says more about the grid than about the algorithm.
    fn radial_field(side: u32) -> (Grid, Vec<f64>) {
        let grid = Grid::new("fine", 35.0, 36.0, -118.0, -117.0, side, side).expect("valid grid");
        let centre = GeoPoint::new(35.5, -117.5, 0.0).expect("centre");
        let values = grid
            .cell_centers()
            .expect("centres")
            .iter()
            .map(|point| eew_products::geometry::great_circle_km(&centre, point))
            .collect();
        (grid, values)
    }

    /// Mean of a surface, used to pick a clock the front actually crosses.
    fn mean(values: &[f64]) -> f64 {
        let count = u32::try_from(values.len()).expect("test grids are small");
        values.iter().sum::<f64>() / f64::from(count)
    }

    fn viewport() -> Rect {
        Rect::new(0.0, 0.0, 400.0, 400.0)
    }

    fn projection() -> Projection {
        Projection::for_grid(&grid(), viewport())
    }

    fn blank() -> Scene {
        Scene::new(400, 400, neutral::CANVAS)
    }

    fn motion_grid(kind: ProductKind, values: Vec<f64>) -> GroundMotionGrid {
        let count = values.len();
        GroundMotionGrid {
            schema_version: GroundMotionGrid::SCHEMA.to_owned(),
            product_id: "p".to_owned(),
            product_kind: kind,
            measure: "PGA".to_owned(),
            units: "cm/s^2".to_owned(),
            source_revision_id: Some("r".to_owned()),
            grid: grid(),
            values,
            sigma_ln: vec![0.5; count],
            support_count: vec![1; count],
            nearest_observation_km: vec![Some(5.0); count],
            data_age_s: vec![1.0; count],
            extrapolated: vec![false; count],
            quality: vec![CellQuality::Ok; count],
            model_id: "m".to_owned(),
            qualification: "development_unqualified".to_owned(),
            expiry_time_s: None,
        }
    }

    /// The northern bound must land at the top of the viewport, or every field
    /// product would be mirrored without a single value changing.
    #[test]
    fn north_projects_to_the_top_of_the_viewport() {
        let projection = projection();
        let north = projection.project(36.0, -118.0);
        let south = projection.project(35.0, -118.0);
        assert!((north.y - 0.0).abs() < 1e-4, "north at y={}", north.y);
        assert!((south.y - 400.0).abs() < 1e-4, "south at y={}", south.y);
        assert!(north.y < south.y);
    }

    #[test]
    fn west_projects_to_the_left_of_the_content() {
        let projection = projection();
        let content = projection.content();
        let west = projection.project(35.5, -118.0);
        let east = projection.project(35.5, -117.0);
        // Against the fitted content, not the viewport: a degree of longitude
        // is shorter than a degree of latitude here, so a square viewport
        // leaves a margin at each side rather than stretching the grid into it.
        assert!((west.x - content.x).abs() < 1e-4);
        assert!((east.x - content.right()).abs() < 1e-4);
    }

    #[test]
    fn the_projection_honours_a_viewport_offset() {
        let offset = Projection::for_grid(&grid(), Rect::new(50.0, 20.0, 200.0, 100.0));
        let content = offset.content();
        let corner = offset.project(36.0, -118.0);
        assert!((corner.x - content.x).abs() < 1e-4);
        assert!((corner.y - content.y).abs() < 1e-4);
        // The offered origin is still respected: the content sits inside it.
        assert!(content.x >= 50.0 && content.y >= 20.0);
    }

    #[test]
    fn cell_size_divides_the_content() {
        let projection = projection();
        let grid = grid();
        let (width, height) = projection.cell_size(&grid);
        let content = projection.content();
        assert!((width * narrow_u32(grid.columns()) - content.width).abs() < 1e-4);
        assert!((height * narrow_u32(grid.rows()) - content.height).abs() < 1e-4);
        // And a cell covers the same ground each way, which is the whole point
        // of the single-scale fit.
        let (width_km, height_km) = extent_km(&grid);
        let across = width_km / f64::from(grid.columns());
        let down = height_km / f64::from(grid.rows());
        let km_per_pixel_across = across / f64::from(width);
        let km_per_pixel_down = down / f64::from(height);
        assert!((km_per_pixel_across / km_per_pixel_down - 1.0).abs() < 0.01);
    }

    #[test]
    fn a_field_draws_one_cell_per_supported_value() {
        let mut scene = blank();
        push_ground_motion_grid(
            &mut scene,
            &projection(),
            &motion_grid(ProductKind::SourcePrediction, vec![10.0; 16]),
            Measure::Pga,
            &FieldOptions::default(),
        );
        assert_eq!(scene.commands().len(), 16);
    }

    /// Absence is not zero: an unsupported cell must be left unpainted.
    #[test]
    fn missing_and_unsupported_cells_are_not_drawn() {
        let mut product = motion_grid(ProductKind::SourcePrediction, vec![10.0; 16]);
        product.quality[0] = CellQuality::Missing;
        product.quality[1] = CellQuality::Unsupported;

        let mut scene = blank();
        push_ground_motion_grid(
            &mut scene,
            &projection(),
            &product,
            Measure::Pga,
            &FieldOptions::default(),
        );
        assert_eq!(scene.commands().len(), 14, "two cells must stay unpainted");

        // And the canvas must actually show through at that corner.
        let frame = crate::raster::rasterize(&scene);
        assert_eq!(frame.pixel(5, 5), Some(neutral::CANVAS));
    }

    #[test]
    fn a_higher_value_paints_a_lighter_cell() {
        let render = |value: f64| {
            let mut scene = blank();
            push_ground_motion_grid(
                &mut scene,
                &projection(),
                &motion_grid(ProductKind::SourcePrediction, vec![value; 16]),
                Measure::Pga,
                &FieldOptions::default(),
            );
            let frame = crate::raster::rasterize(&scene);
            crate::color::lightness(frame.pixel(50, 50).expect("in bounds"))
        };
        assert!(
            render(500.0) > render(1.0),
            "brightness must read as intensity"
        );
    }

    /// Fixed domains mean the same value paints the same colour regardless of
    /// what else is in the frame. This is the property auto-scaling destroys.
    #[test]
    fn a_value_paints_the_same_colour_regardless_of_its_neighbours() {
        let sample = |mut values: Vec<f64>| {
            values[0] = 10.0;
            let mut scene = blank();
            push_ground_motion_grid(
                &mut scene,
                &projection(),
                &motion_grid(ProductKind::SourcePrediction, values),
                Measure::Pga,
                &FieldOptions::default(),
            );
            crate::raster::rasterize(&scene)
                .pixel(50, 50)
                .expect("in bounds")
        };
        let quiet = sample(vec![1.0; 16]);
        let loud = sample(vec![900.0; 16]);
        assert_eq!(quiet, loud, "cell colour must not depend on the frame");
    }

    #[test]
    fn extrapolated_cells_carry_a_hatch() {
        let mut product = motion_grid(ProductKind::ObservationUpdated, vec![10.0; 16]);
        product.extrapolated[0] = true;

        let mut scene = blank();
        push_ground_motion_grid(
            &mut scene,
            &projection(),
            &product,
            Measure::Pga,
            &FieldOptions::default(),
        );
        let hatches = scene
            .commands()
            .iter()
            .filter(|command| matches!(command, Command::Hatch { .. }))
            .count();
        assert_eq!(hatches, 1);
    }

    #[test]
    fn stale_cells_lose_chroma_and_gain_the_other_hatch_direction() {
        let mut product = motion_grid(ProductKind::ObservationUpdated, vec![10.0; 16]);
        product.data_age_s[0] = 30.0;

        let mut scene = blank();
        push_ground_motion_grid(
            &mut scene,
            &projection(),
            &product,
            Measure::Pga,
            &FieldOptions::default(),
        );

        match scene.commands() {
            [
                Command::FilledRect { colour, .. },
                Command::Hatch { rising, .. },
                ..,
            ] => {
                let fresh = ramp::field_colour(ramp::normalise(Measure::Pga, 10.0).0);
                assert_ne!(*colour, fresh, "a stale cell must not look fresh");
                assert!(!rising, "staleness uses the falling hatch family");
            }
            other => unreachable!("expected a cell then a hatch, got {other:?}"),
        }
    }

    /// A cell that is both stale and extrapolated must show both families, or
    /// one state would silently mask the other.
    #[test]
    fn a_stale_and_extrapolated_cell_shows_both_hatch_families() {
        let mut product = motion_grid(ProductKind::ObservationUpdated, vec![10.0; 16]);
        product.data_age_s[0] = 30.0;
        product.extrapolated[0] = true;

        let mut scene = blank();
        push_ground_motion_grid(
            &mut scene,
            &projection(),
            &product,
            Measure::Pga,
            &FieldOptions::default(),
        );
        let directions: Vec<bool> = scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                Command::Hatch { rising, .. } => Some(*rising),
                _ => None,
            })
            .collect();
        assert!(directions.contains(&true) && directions.contains(&false));
    }

    fn arrival(phase: Phase) -> ArrivalField {
        let fault = RectangularFault::new(
            GeoPoint::new(35.5, -117.5, 8.0).expect("valid centre"),
            320.0,
            85.0,
            20.0,
            10.0,
            0.5,
            0.5,
            2.8,
        )
        .expect("valid fault");
        let patches = fault.discretize(6, 3).expect("patches");
        let model = VelocityModel::new("m", 6.1, 3.55, 0.06).expect("model");
        let grid = grid();
        finite_fault_arrival_field(
            ArrivalFieldRequest {
                product_id: "a".to_owned(),
                source_revision_id: "r".to_owned(),
                phase,
                origin_time_s: 0.0,
                model: &model,
                grid: &grid,
                evidence_class: "synthetic_reference".to_owned(),
            },
            &patches,
        )
        .expect("field")
    }

    #[test]
    fn a_front_is_drawn_cased_and_only_where_the_clock_crosses_the_field() {
        let field = arrival(Phase::P);
        let midpoint = mean(&field.nominal_s);

        let mut early = blank();
        push_arrival_front(&mut early, &projection(), &field, -100.0);
        assert!(early.commands().is_empty(), "no crossing before the field");

        let mut crossing = blank();
        push_arrival_front(&mut crossing, &projection(), &field, midpoint);
        assert!(!crossing.commands().is_empty(), "a front must appear");

        // Every casing first, then every stroke — not casing/stroke in pairs.
        //
        // The pairwise order is what broke the P front: adjacent isochrone
        // segments share an endpoint, so a later segment's four-pixel casing
        // overdrew the two-pixel colour of the segment before it and a solid
        // front rendered as a dashed one. Asserting the block structure is what
        // makes that arrangement unrepresentable rather than merely fixed.
        assert_eq!(crossing.commands().len() % 2, 0);
        let (casings, strokes) = crossing.commands().split_at(crossing.commands().len() / 2);
        assert_eq!(casings.len(), strokes.len());
        for command in casings {
            let Command::Polyline { colour, width, .. } = command else {
                unreachable!("a casing is a polyline: {command:?}");
            };
            assert_eq!(*colour, neutral::CANVAS, "casings come first, all of them");
            assert!((*width - casing::UNDER_STROKE_PX).abs() < f32::EPSILON);
        }
        for command in strokes {
            let Command::Polyline { colour, width, .. } = command else {
                unreachable!("a stroke is a polyline: {command:?}");
            };
            assert_eq!(*colour, phase_colour(Phase::P));
            assert!((*width - casing::STROKE_PX).abs() < f32::EPSILON);
        }
    }

    /// The property the block order exists to protect: a solid front paints a
    /// connected run of its own colour, and is not chopped up by its neighbours'
    /// casings.
    ///
    /// Measured on the raster rather than on the command list, because the
    /// command list looked correct the whole time the front was broken.
    #[test]
    fn a_solid_front_paints_an_unbroken_run_of_its_own_colour() {
        let (grid, values) = radial_field(24);
        let level = mean(&values) * 0.8;
        let field = ArrivalField {
            schema_version: ArrivalField::SCHEMA.to_owned(),
            product_id: "p".to_owned(),
            source_revision_id: "r".to_owned(),
            phase: Phase::P,
            source_representation: "finite_fault".to_owned(),
            velocity_model_id: "m".to_owned(),
            grid: grid.clone(),
            earliest_s: values.clone(),
            nominal_s: values.clone(),
            latest_s: values.clone(),
            controlling_patch_id: vec![None; values.len()],
            extrapolated: vec![false; values.len()],
            evidence_class: "synthetic".to_owned(),
        };

        let viewport = Rect::new(0.0, 0.0, 240.0, 240.0);
        let mut scene = Scene::new(240, 240, neutral::CANVAS);
        push_arrival_front(
            &mut scene,
            &Projection::for_grid(&grid, viewport),
            &field,
            level,
        );
        let frame = crate::raster::rasterize(&scene);

        // The longest horizontal run of phase-coloured pixels. A front cut into
        // pieces by casing leaves short runs separated by canvas.
        let mut longest = 0_usize;
        let mut phase_pixels = 0_usize;
        for y in 0..frame.height() {
            let mut run = 0_usize;
            for x in 0..frame.width() {
                let is_phase = frame.pixel(x, y).is_some_and(|pixel| {
                    crate::color::delta_e76(pixel, phase_colour(Phase::P)) < 6.0
                });
                if is_phase {
                    run += 1;
                    phase_pixels += 1;
                    longest = longest.max(run);
                } else {
                    run = 0;
                }
            }
        }
        assert!(phase_pixels > 100, "the front must be painted at all");
        // Threshold measured, not guessed: 32 pixels with the casings drawn as
        // a block, 9 with the defective per-segment order. Twenty separates the
        // two with room on either side.
        assert!(
            longest >= 20,
            "the longest unbroken run of front colour is {longest} pixels, so the              solid front is being chopped up by casing"
        );
    }

    /// The defect that only rendering exposed: joining cell centres emitted a
    /// perpendicular stub per crossing, so the front read as a broken
    /// staircase. A real contour is continuous, so almost every endpoint is
    /// shared with a neighbouring segment.
    #[test]
    fn a_front_is_continuous_rather_than_a_row_of_stubs() {
        let (grid, values) = radial_field(24);
        let level = mean(&values) * 0.8;
        let segments = isochrone_segments(&grid, &values, level);
        assert!(
            segments.len() > 4,
            "expected a real contour, got {segments:?}"
        );

        let close =
            |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9;
        let endpoints: Vec<(f64, f64)> = segments
            .iter()
            .flat_map(|pair| [pair[0], pair[1]])
            .collect();

        let shared = endpoints
            .iter()
            .filter(|point| {
                endpoints
                    .iter()
                    .filter(|other| close(**point, **other))
                    .count()
                    >= 2
            })
            .count();
        let count = u32::try_from(endpoints.len()).expect("test contours are small");
        let joined = u32::try_from(shared).expect("test contours are small");
        let fraction = f64::from(joined) / f64::from(count);
        assert!(
            fraction > 0.75,
            "only {:.0}% of endpoints join another segment; the contour is broken",
            fraction * 100.0
        );
    }

    /// Crossings are interpolated along an edge, so a front advances smoothly
    /// with the clock instead of snapping between cell centres.
    #[test]
    fn crossings_are_interpolated_rather_than_snapped_to_cell_centres() {
        let (grid, values) = radial_field(24);
        let level = mean(&values) * 0.8;
        let segments = isochrone_segments(&grid, &values, level);

        let centres: Vec<(f64, f64)> = grid
            .cell_centers()
            .expect("centres")
            .iter()
            .map(|point| (point.latitude_deg(), point.longitude_deg()))
            .collect();

        let on_a_centre = segments
            .iter()
            .flat_map(|pair| [pair[0], pair[1]])
            .filter(|point| {
                centres.iter().any(|centre| {
                    (centre.0 - point.0).abs() < 1e-12 && (centre.1 - point.1).abs() < 1e-12
                })
            })
            .count();
        assert_eq!(
            on_a_centre, 0,
            "crossings must lie between centres, not on them"
        );
    }

    /// A front that moves with the clock must actually move.
    #[test]
    fn the_front_advances_as_the_clock_advances() {
        let (grid, values) = radial_field(24);
        let early = mean(&values) * 0.7;
        let late = mean(&values) * 1.1;
        let first = isochrone_segments(&grid, &values, early);
        let second = isochrone_segments(&grid, &values, late);
        assert!(!first.is_empty() && !second.is_empty());
        assert_ne!(first, second, "the contour must move with the level");
    }

    #[test]
    fn the_two_phases_differ_by_dash_as_well_as_hue() {
        assert_eq!(phase_colour(Phase::P), map::PHASE_P);
        assert_eq!(phase_colour(Phase::S), map::PHASE_S);
        assert!(phase_dash(Phase::P).is_none());
        assert!(phase_dash(Phase::S).is_some());
    }

    #[test]
    fn an_uncertainty_band_covers_cells_the_clock_is_inside() {
        let field = arrival(Phase::S);
        let midpoint = mean(&field.nominal_s);
        let mut scene = blank();
        push_arrival_band(&mut scene, &projection(), &field, midpoint);
        assert!(!scene.commands().is_empty());
        for command in scene.commands() {
            match command {
                Command::FilledRect { alpha, colour, .. } => {
                    assert!(*alpha < 0.3, "a band must not hide the field");
                    assert_eq!(*colour, map::PHASE_S);
                }
                other => unreachable!("bands are filled rects, got {other:?}"),
            }
        }
    }

    #[test]
    fn rupture_marks_are_area_and_distinguish_ruptured_from_not() {
        let fault = RectangularFault::new(
            GeoPoint::new(35.5, -117.5, 8.0).expect("centre"),
            320.0,
            85.0,
            40.0,
            12.0,
            0.3,
            0.55,
            2.8,
        )
        .expect("fault");
        let patches = fault.discretize(20, 6).expect("patches");

        let mut scene = blank();
        push_rupture(&mut scene, &projection(), &patches, 7.5);
        // Two commands per patch: the casing, then the patch itself.
        assert_eq!(scene.commands().len(), patches.len() * 2);

        // Casings first, then fills. The order matters: patches overlap on a
        // dipping fault, so interleaving them lets one patch's casing erase the
        // neighbour it was drawn after.
        let (casings, fills) = scene.commands().split_at(patches.len());
        for command in casings {
            let Command::FilledRect { colour, width, .. } = command else {
                unreachable!("a casing is a rect: {command:?}");
            };
            assert_eq!(*colour, neutral::CANVAS);
            assert!(
                *width > PATCH_HALF_PX * 2.0,
                "a casing is wider than a patch"
            );
        }
        for command in fills {
            let Command::FilledRect { colour, width, .. } = command else {
                unreachable!("a fill is a rect: {command:?}");
            };
            assert_eq!(*colour, map::RUPTURE);
            assert!((*width - PATCH_HALF_PX * 2.0).abs() < f32::EPSILON);
        }

        let alphas: Vec<f32> = scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                // Rupture is area, never a stroke: that is what keeps it from
                // being confused with a wavefront.
                Command::FilledRect { alpha, colour, .. } if *colour == map::RUPTURE => {
                    Some(*alpha)
                }
                _ => None,
            })
            .collect();
        assert_eq!(alphas.len(), patches.len());
        assert!(
            alphas.iter().any(|a| *a > 0.9),
            "some patches have ruptured"
        );
        assert!(alphas.iter().any(|a| *a < 0.5), "and some have not");
    }

    fn observation(measure: &str, value: f64) -> StationObservation {
        StationObservation {
            observation_id: "o".to_owned(),
            station_id: "SYN01".to_owned(),
            location: GeoPoint::new(35.5, -117.5, 0.0).expect("location"),
            measure: measure.to_owned(),
            units: "cm/s^2".to_owned(),
            component: "geometric_mean_horizontal".to_owned(),
            value,
            sigma_ln: 0.35,
            causality: Causality::Causal,
            data_age_s: 1.0,
            clipped: false,
            quality: "ok".to_owned(),
        }
    }

    #[test]
    fn a_station_is_cased_so_it_stays_visible_over_any_field() {
        let mut scene = blank();
        push_stations(
            &mut scene,
            &projection(),
            &[observation("PGA", 50.0)],
            Some(Measure::Pga),
        );
        // Three concentric discs, largest first: casing, health ring, then the
        // fill that carries the value.
        match scene.commands() {
            [
                Command::Disc {
                    radius: casing_radius,
                    colour: casing,
                    ..
                },
                Command::Disc {
                    radius: ring_radius,
                    colour: ring,
                    ..
                },
                Command::Disc {
                    radius: fill_radius,
                    ..
                },
            ] => {
                assert!(
                    casing_radius > ring_radius && ring_radius > fill_radius,
                    "the discs must nest outward: casing {casing_radius} > ring                      {ring_radius} > fill {fill_radius}"
                );
                assert_eq!(*casing, neutral::CANVAS);
                assert_eq!(
                    *ring,
                    StationHealth::Reporting.ring_colour(),
                    "a fresh observation reports as reporting"
                );
            }
            other => unreachable!("expected three nested discs, got {other:?}"),
        }
    }

    /// Section 6.3: the ring reports the record's health and the fill reports
    /// the value, so a stale station must withhold its fill rather than offer a
    /// colour that would be read off the scale.
    #[test]
    fn a_stale_station_is_hollow_and_a_clipped_one_is_notched() {
        let stale = StationObservation {
            data_age_s: STATION_STALE_AT_S + 1.0,
            ..observation("PGA", 50.0)
        };
        let mut scene = blank();
        push_stations(&mut scene, &projection(), &[stale], Some(Measure::Pga));
        let fills: Vec<Rgb> = scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                Command::Disc { colour, .. } => Some(*colour),
                _ => None,
            })
            .collect();
        assert_eq!(fills.len(), 3);
        assert_eq!(fills[1], StationHealth::Stale.ring_colour());
        assert_eq!(
            fills[2],
            neutral::CANVAS,
            "a stale marker must be hollow, not filled with a readable value"
        );

        let clipped = StationObservation {
            clipped: true,
            ..observation("PGA", 50.0)
        };
        let mut scene = blank();
        push_stations(&mut scene, &projection(), &[clipped], Some(Measure::Pga));
        let notches = scene
            .commands()
            .iter()
            .filter(|command| matches!(command, Command::FilledRect { .. }))
            .count();
        assert_eq!(notches, 1, "a clipped station carries one notch");
        // And the notch is geometry, not a new hue: no command may introduce a
        // colour outside the ones the marker already uses.
        for command in scene.commands() {
            let colour = match command {
                Command::Disc { colour, .. } | Command::FilledRect { colour, .. } => *colour,
                _ => continue,
            };
            assert!(
                colour == neutral::CANVAS
                    || colour == StationHealth::Clipped.ring_colour()
                    || colour != map::RUPTURE,
                "the clipped marker must not reach for the rupture hue"
            );
        }
    }

    /// Sharing a colour scale across different measures would invite a false
    /// comparison, so the marker falls back to a neutral fill instead.
    #[test]
    fn a_station_only_shares_the_field_scale_when_the_measure_agrees() {
        let fill = |measure: &str, surface: Option<Measure>| {
            let mut scene = blank();
            push_stations(
                &mut scene,
                &projection(),
                &[observation(measure, 50.0)],
                surface,
            );
            match scene.commands() {
                [_, _, Command::Disc { colour, .. }] => *colour,
                other => unreachable!("expected three nested discs, got {other:?}"),
            }
        };
        let matching = fill("PGA", Some(Measure::Pga));
        assert_ne!(
            matching,
            neutral::SURFACE_3,
            "a matching measure uses the ramp"
        );
        assert_eq!(fill("PGV", Some(Measure::Pga)), neutral::SURFACE_3);
        assert_eq!(fill("PGA", None), neutral::SURFACE_3);
    }

    /// Section 6.3: observed values must never be buried under a modelled
    /// surface, so the station layer is drawn last.
    #[test]
    fn stations_survive_being_drawn_over_a_full_field() {
        let mut scene = blank();
        push_ground_motion_grid(
            &mut scene,
            &projection(),
            &motion_grid(ProductKind::SourcePrediction, vec![900.0; 16]),
            Measure::Pga,
            &FieldOptions::default(),
        );
        push_stations(
            &mut scene,
            &projection(),
            &[observation("PGA", 1.0)],
            Some(Measure::Pga),
        );
        let frame = crate::raster::rasterize(&scene);
        // The station sits at the grid centre; a quiet observation over a loud
        // field must still be its own dark colour, not the field's.
        let centre = frame.pixel(200, 200).expect("in bounds");
        let field = ramp::field_colour(ramp::normalise(Measure::Pga, 900.0).0);
        assert_ne!(centre, field, "the marker must remain visible");
    }

    #[test]
    fn a_whole_map_renders_deterministically() {
        let build = || {
            let mut scene = blank();
            let projection = projection();
            push_ground_motion_grid(
                &mut scene,
                &projection,
                &motion_grid(ProductKind::ObservationUpdated, vec![25.0; 16]),
                Measure::Pga,
                &FieldOptions::default(),
            );
            let field = arrival(Phase::P);
            let midpoint = mean(&field.nominal_s);
            push_arrival_band(&mut scene, &projection, &field, midpoint);
            push_arrival_front(&mut scene, &projection, &field, midpoint);
            push_stations(
                &mut scene,
                &projection,
                &[observation("PGA", 40.0)],
                Some(Measure::Pga),
            );
            crate::raster::rasterize(&scene)
        };
        let first = build();
        let second = build();
        assert_eq!(first.digest(), second.digest());
        assert_eq!(first.mean_delta_e(&second), Some(0.0));
    }
    /// The property the fit exists to guarantee: one scale, both axes.
    ///
    /// Measured as kilometres per pixel in each direction at the grid's centre.
    /// Before the fit these differed by about 1.8 on a wide window, which made
    /// every wavefront an ellipse and the scale bar true in one direction only.
    #[test]
    fn the_projection_uses_one_scale_on_both_axes() {
        let grid = Grid::new("square", 34.3, 37.3, -119.1, -116.1, 30, 30).expect("valid grid");
        for viewport in [
            Rect::new(0.0, 0.0, 1255.0, 860.0),
            Rect::new(0.0, 0.0, 400.0, 900.0),
            Rect::new(12.0, 34.0, 640.0, 640.0),
        ] {
            let projection = Projection::for_grid(&grid, viewport);
            let (width_km, height_km) = extent_km(&grid);
            let content = projection.content();
            let horizontal = width_km / f64::from(content.width);
            let vertical = height_km / f64::from(content.height);
            let ratio = horizontal / vertical;
            assert!(
                (ratio - 1.0).abs() < 0.01,
                "km per pixel differs by {ratio:.4} between the axes for {viewport:?}:                  {horizontal:.4} east-west against {vertical:.4} north-south"
            );
        }
    }

    /// The fitted content must sit inside the viewport it was offered, and be
    /// centred in it, so the leftover space reads as margin rather than as a
    /// map that has slipped.
    #[test]
    fn the_fitted_content_is_centred_inside_the_viewport() {
        let grid = Grid::new("square", 34.3, 37.3, -119.1, -116.1, 30, 30).expect("valid grid");
        let viewport = Rect::new(20.0, 40.0, 1200.0, 600.0);
        let projection = Projection::for_grid(&grid, viewport);
        let content = projection.content();
        assert!(content.width <= viewport.width + 0.01);
        assert!(content.height <= viewport.height + 0.01);
        let left_margin = content.x - viewport.x;
        let right_margin = viewport.right() - content.right();
        assert!(
            (left_margin - right_margin).abs() < 0.01,
            "left margin {left_margin} against right {right_margin}"
        );
        let top_margin = content.y - viewport.y;
        let bottom_margin = viewport.bottom() - content.bottom();
        assert!((top_margin - bottom_margin).abs() < 0.01);
    }

    /// A round wavefront must render round. This is the visible consequence of
    /// the single-scale fit, and it is the thing a reader actually judges.
    #[test]
    fn a_circular_wavefront_renders_circular() {
        let grid = Grid::new("square", 34.3, 37.3, -119.1, -116.1, 40, 40).expect("valid grid");
        let centre = grid.cell_center(20, 20).expect("valid cell");
        // A radial distance field: its isochrones are circles on the ground.
        let values: Vec<f64> = grid
            .cell_centers()
            .expect("centres")
            .iter()
            .map(|site| eew_products::geometry::great_circle_km(&centre, site))
            .collect();

        let viewport = Rect::new(0.0, 0.0, 1255.0, 860.0);
        let projection = Projection::for_grid(&grid, viewport);
        let segments = isochrone_segments(&grid, &values, 100.0);
        assert!(!segments.is_empty(), "the level must cross the field");

        let mut min = Point::new(f32::MAX, f32::MAX);
        let mut max = Point::new(f32::MIN, f32::MIN);
        for [start, end] in &segments {
            for (latitude, longitude) in [*start, *end] {
                let point = projection.project(latitude, longitude);
                min = Point::new(min.x.min(point.x), min.y.min(point.y));
                max = Point::new(max.x.max(point.x), max.y.max(point.y));
            }
        }
        let width = f64::from(max.x - min.x);
        let height = f64::from(max.y - min.y);
        let aspect = width / height;
        assert!(
            (aspect - 1.0).abs() < 0.05,
            "a circle of constant distance rendered with aspect {aspect:.3}              ({width:.1} by {height:.1} px)"
        );
    }

    /// Section 6.4: the graticule marks the coordinate system, not the data's
    /// extent, so every line must sit on a whole multiple of the step even
    /// when the grid's own bounds do not.
    #[test]
    fn graticule_lines_fall_on_whole_multiples_of_the_step() {
        // Bounds deliberately off-step in both axes.
        let grid = Grid::new("off-step", 35.13, 36.37, -118.21, -117.09, 8, 8).expect("valid grid");
        let viewport = Rect::new(0.0, 0.0, 224.0, 248.0);
        let projection = Projection::for_grid(&grid, viewport);
        let mut scene = Scene::new(224, 248, neutral::CANVAS);
        push_graticule(&mut scene, &projection, &grid);

        let mut parallels = 0;
        for command in scene.commands() {
            let Command::Polyline { points, colour, .. } = command else {
                continue;
            };
            if *colour != neutral::HAIRLINE || points.len() != 2 {
                continue;
            }
            // A parallel is horizontal on screen; recover its latitude and
            // check it lands on the step.
            if (points[0].y - points[1].y).abs() < f32::EPSILON {
                let (latitude, _) = projection.unproject(points[0]);
                let remainder = (latitude / GRATICULE_STEP_DEG).fract().abs();
                assert!(
                    remainder < 1e-6 || (1.0 - remainder) < 1e-6,
                    "parallel at {latitude} is not a multiple of {GRATICULE_STEP_DEG}"
                );
                parallels += 1;
            }
        }
        assert!(
            parallels >= 2,
            "an off-step grid still spans whole parallels"
        );
    }

    #[test]
    fn the_frame_carries_two_ticks_at_each_of_its_four_corners() {
        let viewport = Rect::new(10.0, 20.0, 200.0, 150.0);
        let mut scene = Scene::new(300, 300, neutral::CANVAS);
        push_corner_ticks(&mut scene, viewport);
        let ticks = scene
            .commands()
            .iter()
            .filter(|command| matches!(command, Command::Polyline { colour, .. } if *colour == neutral::BORDER_STRONG))
            .count();
        assert_eq!(ticks, 8);
    }

    /// The pin must be cased like every other mark on the data plane, or it
    /// would vanish over a light field exactly when the reader is looking at
    /// the cell they just chose.
    #[test]
    fn the_pin_is_drawn_as_four_cased_brackets() {
        let grid = Grid::new("pin", 35.0, 36.0, -118.0, -117.0, 10, 10).expect("valid grid");
        let viewport = Rect::new(0.0, 0.0, 200.0, 200.0);
        let projection = Projection::for_grid(&grid, viewport);
        let mut scene = Scene::new(200, 200, neutral::CANVAS);
        push_pin(&mut scene, &projection, &grid, 3, 4);

        let strokes: Vec<(Rgb, f32)> = scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                Command::Polyline { colour, width, .. } => Some((*colour, *width)),
                _ => None,
            })
            .collect();
        assert_eq!(strokes.len(), 8, "four brackets, each cased");
        for pair in strokes.chunks(2) {
            assert_eq!(pair[0].0, neutral::CANVAS, "the under-stroke is the casing");
            assert_eq!(pair[1].0, map::MARKER, "the bracket is the marker hue");
            assert!(
                pair[0].1 > pair[1].1,
                "the casing must be wider than the stroke it cases"
            );
        }
    }

    /// A pinned cell is identified by its brackets, so they have to sit on the
    /// cell the inspector reports rather than near it.
    #[test]
    fn the_pin_brackets_enclose_the_cell_they_name() {
        let grid = Grid::new("pin", 35.0, 36.0, -118.0, -117.0, 10, 10).expect("valid grid");
        let viewport = Rect::new(0.0, 0.0, 200.0, 200.0);
        let projection = Projection::for_grid(&grid, viewport);
        let (row, column) = (3, 4);
        let mut scene = Scene::new(200, 200, neutral::CANVAS);
        push_pin(&mut scene, &projection, &grid, row, column);

        let centre = projection.project_point(&grid.cell_center(row, column).expect("valid cell"));
        let mut min = Point::new(f32::MAX, f32::MAX);
        let mut max = Point::new(f32::MIN, f32::MIN);
        for command in scene.commands() {
            let Command::Polyline { points, .. } = command else {
                continue;
            };
            for point in points {
                min = Point::new(min.x.min(point.x), min.y.min(point.y));
                max = Point::new(max.x.max(point.x), max.y.max(point.y));
            }
        }
        assert!(
            min.x < centre.x && centre.x < max.x,
            "brackets straddle the cell horizontally"
        );
        assert!(
            min.y < centre.y && centre.y < max.y,
            "brackets straddle the cell vertically"
        );
        let (cell_width, cell_height) = projection.cell_size(&grid);
        assert!((max.x - min.x - cell_width).abs() < 0.5);
        assert!((max.y - min.y - cell_height).abs() < 0.5);
    }
}
