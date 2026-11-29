//! Arrival uncertainty and isochrone rendering, `planning/14` section 6.1.
//!
//! The arrival-time field remains authoritative. This module extracts and
//! chains display contours from one fixed revision; it does not produce or
//! revise scientific arrival values.

use std::collections::HashMap;

use eew_products::{
    arrival::{ArrivalField, Phase},
    grid::Grid,
};

use crate::{
    camera::DisplayTransform,
    color::Rgb,
    raster::{Command, Point, Scene},
    tokens::{casing, map, neutral},
};

/// Narrows a grid dimension to `f32`.
#[expect(
    clippy::cast_precision_loss,
    reason = "grid dimensions are display-sized counts, exact in f32"
)]
fn narrow_u32(value: u32) -> f32 {
    value as f32
}

/// Draws the isochrone of an arrival field at the replay clock.
///
/// The field is the authoritative product; this walks it for the contour where
/// nominal arrival equals `now_s`. Evaluating a fixed field revision at a
/// continuously interpolated clock is rendering, not a new scientific
/// revision, and it creates no value the product did not already carry.
pub fn push_arrival_front(
    scene: &mut Scene,
    projection: &DisplayTransform,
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
    projection: &DisplayTransform,
    field: &ArrivalField,
    now_s: f64,
) {
    let content = projection.grid_content(&field.grid);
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
            if earliest.is_finite()
                && latest.is_finite()
                && *earliest < f64::MAX
                && *latest < f64::MAX
                && *earliest <= now_s
                && now_s <= *latest
            {
                scene.push(Command::FilledRect {
                    x: content.x + narrow_u32(column) * cell_width,
                    y: content.y + narrow_u32(row) * cell_height,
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
        if !value.is_finite() || value >= f64::MAX {
            return None;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Rect;
    use eew_products::{
        arrival::{ArrivalFieldRequest, VelocityModel, finite_fault_arrival_field},
        geometry::GeoPoint,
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

    fn projection() -> DisplayTransform {
        DisplayTransform::fit_grid(&grid(), Rect::new(0.0, 0.0, 400.0, 400.0), 1.0)
            .expect("supported projection")
    }

    fn blank() -> Scene {
        Scene::new(400, 400, neutral::CANVAS)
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
            &DisplayTransform::fit_grid(&grid, viewport, 1.0).expect("supported projection"),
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
    fn unavailable_legacy_arrival_cells_form_neither_a_front_nor_a_band() {
        let mut field = arrival(Phase::P);
        field.grid = Grid::new("partial", 35.25, 35.75, -117.75, -117.25, 2, 2).expect("grid");
        field.earliest_s = vec![10.0; 4];
        field.nominal_s = vec![15.0, 15.0, f64::MAX, f64::MAX];
        field.latest_s = vec![20.0, 20.0, f64::MAX, f64::MAX];
        field.extrapolated = vec![false, false, true, true];
        field.controlling_patch_id = vec![None; 4];
        field.validate().expect("readable legacy field");

        let mut front = blank();
        let mut band = blank();
        push_arrival_front(&mut front, &projection(), &field, 16.0);
        push_arrival_band(&mut band, &projection(), &field, 16.0);
        assert!(front.commands().is_empty());
        assert_eq!(band.commands().len(), 2);

        field.nominal_s[2..].fill(25.0);
        field.latest_s[2..].fill(30.0);
        push_arrival_front(&mut front, &projection(), &field, 16.0);
        assert!(!front.commands().is_empty());
    }

    #[test]
    fn mixed_grid_arrival_band_keeps_native_cell_locations() {
        let mut field = arrival(Phase::P);
        field.grid =
            Grid::new("secondary", 35.25, 35.75, -117.75, -117.25, 4, 4).expect("secondary grid");
        field.earliest_s.fill(0.0);
        field.nominal_s.fill(5.0);
        field.latest_s.fill(10.0);
        let projection = projection();
        let mut scene = blank();
        push_arrival_band(&mut scene, &projection, &field, 5.0);
        assert_eq!(scene.commands().len(), 16);
        for (index, command) in scene.commands().iter().enumerate() {
            let Command::FilledRect {
                x,
                y,
                width,
                height,
                ..
            } = command
            else {
                unreachable!("bands contain arrival cells");
            };
            let row = u32::try_from(index / 4).expect("small grid");
            let column = u32::try_from(index % 4).expect("small grid");
            let centre = projection.project_point(&field.grid.cell_center(row, column).unwrap());
            // The extra half pixel is paint overlap, not geographic cell extent.
            assert!((x + (width - 0.5) / 2.0 - centre.x).abs() < 1e-4);
            assert!((y + (height - 0.5) / 2.0 - centre.y).abs() < 1e-4);
        }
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
        let projection =
            DisplayTransform::fit_grid(&grid, viewport, 1.0).expect("supported projection");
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
}
