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
    viewport: Rect,
}

impl Projection {
    /// Builds a projection covering a grid's full extent.
    #[must_use]
    pub fn for_grid(grid: &Grid, viewport: Rect) -> Self {
        Self {
            min_latitude_deg: grid.min_latitude_deg(),
            max_latitude_deg: grid.max_latitude_deg(),
            min_longitude_deg: grid.min_longitude_deg(),
            max_longitude_deg: grid.max_longitude_deg(),
            viewport,
        }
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
            self.viewport.x + narrow(horizontal) * self.viewport.width,
            self.viewport.y + narrow(vertical) * self.viewport.height,
        )
    }

    /// Projects a geographic point.
    #[must_use]
    pub fn project_point(&self, point: &GeoPoint) -> Point {
        self.project(point.latitude_deg(), point.longitude_deg())
    }

    /// Size of one grid cell in screen pixels.
    #[must_use]
    pub fn cell_size(&self, grid: &Grid) -> (f32, f32) {
        (
            self.viewport.width / narrow_u32(grid.columns()),
            self.viewport.height / narrow_u32(grid.rows()),
        )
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
const EXTRAPOLATION_PITCH: f32 = 10.0;
/// Hatch pitch for the staleness family, in pixels.
///
/// Deliberately not equal to the extrapolation pitch, so the two families beat
/// against each other rather than aligning into a single denser grid.
const STALENESS_PITCH: f32 = 9.0;
/// Opacity of the extrapolation hatch.
const EXTRAPOLATION_ALPHA: f32 = 0.30;
/// Opacity of the staleness hatch.
const STALENESS_ALPHA: f32 = 0.32;
/// Chroma removed from a stale cell.
///
/// Reduced from the specification's original 0.7: staleness is already carried
/// by its own hatch family, and draining most of the chroma on top of that
/// pushed the cell to a muddy grey that no longer read as a measurement.
const STALENESS_DESATURATION: f64 = 0.55;
/// Chroma removed from an aging cell.
const AGING_DESATURATION: f64 = 0.30;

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
                projection.viewport.x + narrow_u32(column) * cell_width,
                projection.viewport.y + narrow_u32(row) * cell_height,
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
    for [start, end] in isochrone_segments(&field.grid, &field.nominal_s, now_s) {
        let a = projection.project(start.0, start.1);
        let b = projection.project(end.0, end.1);
        scene.push_cased_polyline(vec![a, b], colour, neutral::CANVAS, dash);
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
                    x: projection.viewport.x + narrow_u32(column) * cell_width,
                    y: projection.viewport.y + narrow_u32(row) * cell_height,
                    width: cell_width + 0.5,
                    height: cell_height + 0.5,
                    colour,
                    alpha: 0.16,
                });
            }
        }
    }
}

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

/// Half-width of a rupture patch mark, in pixels.
const PATCH_HALF_PX: f32 = 2.5;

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
    for (patch, state) in patches.iter().zip(patch_states(patches, elapsed_s)) {
        let centre = projection.project_point(&patch.center);
        let alpha = match state {
            PatchState::Ruptured => 0.95,
            PatchState::Unruptured => 0.18,
            PatchState::Uncertain => 0.5,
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

/// Radius of a station marker, in pixels.
const STATION_RADIUS_PX: f32 = 6.0;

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

        // A casing disc first, so a marker stays visible over any field.
        scene.push(Command::Disc {
            centre,
            radius: STATION_RADIUS_PX + 1.5,
            colour: neutral::CANVAS,
        });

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
    fn west_projects_to_the_left_of_the_viewport() {
        let projection = projection();
        let west = projection.project(35.5, -118.0);
        let east = projection.project(35.5, -117.0);
        assert!((west.x - 0.0).abs() < 1e-4);
        assert!((east.x - 400.0).abs() < 1e-4);
    }

    #[test]
    fn the_projection_honours_a_viewport_offset() {
        let offset = Projection::for_grid(&grid(), Rect::new(50.0, 20.0, 200.0, 100.0));
        let corner = offset.project(36.0, -118.0);
        assert!((corner.x - 50.0).abs() < 1e-4);
        assert!((corner.y - 20.0).abs() < 1e-4);
    }

    #[test]
    fn cell_size_divides_the_viewport() {
        let (width, height) = projection().cell_size(&grid());
        assert!((width - 100.0).abs() < 1e-4);
        assert!((height - 100.0).abs() < 1e-4);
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
        // Cased: commands arrive in pairs, casing first.
        assert_eq!(crossing.commands().len() % 2, 0);
        match crossing.commands() {
            [
                Command::Polyline { colour, width, .. },
                Command::Polyline { width: over, .. },
                ..,
            ] => {
                assert_eq!(*colour, neutral::CANVAS, "casing is drawn first");
                assert!(width > over);
            }
            other => unreachable!("expected cased polylines, got {other:?}"),
        }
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
        assert_eq!(scene.commands().len(), patches.len());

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
        match scene.commands() {
            [
                Command::Disc {
                    radius: outer,
                    colour: casing,
                    ..
                },
                Command::Disc { radius: inner, .. },
            ] => {
                assert!(outer > inner, "the casing disc must be larger");
                assert_eq!(*casing, neutral::CANVAS);
            }
            other => unreachable!("expected two discs, got {other:?}"),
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
                [_, Command::Disc { colour, .. }] => *colour,
                other => unreachable!("expected two discs, got {other:?}"),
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
}
