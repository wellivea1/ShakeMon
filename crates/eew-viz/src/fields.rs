//! Scalar scientific-field rendering, `planning/14` sections 5.4–5.6.
//!
//! A product cell becomes drawable here and nowhere in a widget callback.
//! Missing or unsupported cells remain unpainted rather than becoming false
//! zeroes, while age, extrapolation, and support stay explicit overlays.

use eew_products::ground_motion::{CellQuality, GroundMotionGrid};

use crate::{
    camera::DisplayTransform,
    ramp::{self, Measure},
    raster::{Command, Point, Scene},
    tokens::neutral,
};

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
    /// Uniform cell opacity for the chosen display surface.
    pub fill_alpha: f32,
    /// Hatch cells beyond observational support.
    pub show_extrapolation: bool,
    /// Drain chroma and hatch cells whose data has gone stale.
    pub show_age: bool,
    /// Veil cells with no contributing observation.
    pub show_support: bool,
    /// Outline the product's actual regular-grid cells when they are large
    /// enough to read without turning into a dense screen-door pattern.
    pub show_cell_boundaries: bool,
    /// Age thresholds.
    pub ages: AgeThresholds,
}

impl Default for FieldOptions {
    fn default() -> Self {
        Self {
            fill_alpha: FIELD_ALPHA,
            show_extrapolation: true,
            show_age: true,
            show_support: false,
            show_cell_boundaries: true,
            ages: AgeThresholds::default(),
        }
    }
}

/// Opacity of the scalar field over cartographic context.
///
/// The context painter restores coastline, boundary, and place detail between
/// this surface and the higher-priority scientific marks. That lets the
/// measured colour stay saturated without sacrificing geographic orientation.
/// The same alpha is used in the deterministic rasterizer and native painter.
pub const FIELD_ALPHA: f32 = 0.90;
/// Keep the face of each native field cell a single colour. Geographic
/// linework and quality marks are painted separately above this fill.
pub const MAP_FIELD_ALPHA: f32 = 1.0;
/// Smallest cell dimension at which topology boundaries remain legible.
pub const CELL_BOUNDARY_MIN_PX: f32 = 12.0;
/// Width of an actual regular-grid cell boundary in logical pixels.
pub const CELL_BOUNDARY_WIDTH_PX: f32 = 1.0;
/// Hatch pitch for the extrapolation family, in pixels.
///
/// Chosen after rendering rather than on paper. At the specification's original
/// 6 and 5 pixel pitches, a cell that was both extrapolated and stale carried
/// two crossing families roughly four pixels apart, which filled the cell and
/// destroyed the field colour underneath. Hatching has to say "this cell is
/// qualified", not obliterate the value it qualifies.
pub const EXTRAPOLATION_PITCH: f32 = 14.0;
/// Hatch pitch for the staleness family, in pixels.
///
/// Deliberately not equal to the extrapolation pitch, so the two families beat
/// against each other rather than aligning into a single denser grid.
pub const STALENESS_PITCH: f32 = 13.0;
/// Opacity of the extrapolation hatch.
pub const EXTRAPOLATION_ALPHA: f32 = 0.18;
/// Opacity of the staleness hatch.
pub const STALENESS_ALPHA: f32 = 0.20;
/// Chroma removed from a stale cell.
///
/// Reduced from the specification's original 0.7: staleness is already carried
/// by its own hatch family, and draining most of the chroma on top of that
/// pushed the cell to a muddy grey that no longer read as a measurement.
pub const STALENESS_DESATURATION: f64 = 0.55;
/// Chroma removed from an aging cell.
pub const AGING_DESATURATION: f64 = 0.30;

/// Draws a conditional source reference scenario on its original grid. SA has
/// no colour scale in this view and remains available in textual inspection.
pub fn push_source_prediction(
    scene: &mut Scene,
    projection: &DisplayTransform,
    field: &eew_products::source_prediction::SourcePredictionField,
    clock_s: f64,
    options: &FieldOptions,
) {
    if !clock_s.is_finite()
        || clock_s < field.source.generated_time_s
        || field.source.expiry_time_s.is_none_or(|t| clock_s >= t)
        || !field.source.lifecycle.may_drive_display()
    {
        return;
    }
    let stale =
        options.show_age && clock_s - field.source.generated_time_s >= options.ages.stale_at_s;
    push_source_prediction_cells(scene, projection, field, options, stale);
}

/// Draw a live prediction already checked against its source and original lease.
/// The rendering step does not assign a replay time or a qualified age.
pub fn push_live_source_prediction(
    scene: &mut Scene,
    projection: &DisplayTransform,
    field: &eew_products::source_prediction::SourcePredictionField,
    options: &FieldOptions,
) {
    if field.source.live_timing.is_some() && field.source.lifecycle.may_drive_display() {
        push_source_prediction_cells(scene, projection, field, options, false);
    }
}

fn push_source_prediction_cells(
    scene: &mut Scene,
    projection: &DisplayTransform,
    field: &eew_products::source_prediction::SourcePredictionField,
    options: &FieldOptions,
    stale: bool,
) {
    use eew_products::source_prediction::Measure as SourceMeasure;
    let measure = match field.measure {
        SourceMeasure::Pga => Measure::Pga,
        SourceMeasure::Pgv => Measure::Pgv,
        SourceMeasure::Sa { .. } => return,
    };
    let g = &field.config.grid;
    let northwest = projection.project(g.max_latitude_deg(), g.min_longitude_deg());
    let southeast = projection.project(g.min_latitude_deg(), g.max_longitude_deg());
    let width = (southeast.x - northwest.x) / narrow_u32(g.columns());
    let height = (southeast.y - northwest.y) / narrow_u32(g.rows());
    for row in 0..g.rows() {
        for column in 0..g.columns() {
            let index = (row as usize) * (g.columns() as usize) + (column as usize);
            let Some(value) = field
                .cells
                .get(index)
                .and_then(|c| c.prediction.as_ref())
                .map(|p| p.median_si)
            else {
                continue;
            };
            let (position, _) = ramp::normalise(measure, value * 100.0);
            let mut colour = ramp::field_colour(position);
            if stale {
                colour = colour.desaturate(STALENESS_DESATURATION);
            }
            scene.push(Command::FieldCell {
                row,
                column,
                x: northwest.x + narrow_u32(column) * width,
                y: northwest.y + narrow_u32(row) * height,
                width,
                height,
                colour,
                alpha: options.fill_alpha,
            });
        }
    }
    if options.show_cell_boundaries && width.min(height) >= CELL_BOUNDARY_MIN_PX {
        push_cell_boundaries(scene, projection, g, width, height, |index| {
            field
                .cells
                .get(index)
                .is_some_and(|c| c.prediction.is_some())
        });
    }
}

/// Draws backend-authored local envelopes without inventing known uncertainty.
/// SI-to-centimetre scaling and display-age advancement are presentation only.
#[expect(
    clippy::cast_precision_loss,
    reason = "display-only conversion of bounded UTC differences; original integers remain in the payload"
)]
pub fn push_direct_motion_nowcast(
    scene: &mut Scene,
    projection: &DisplayTransform,
    frame: &eew_products::direct_motion::DirectMotionNowcast,
    clock_s: f64,
    options: &FieldOptions,
) {
    use eew_products::direct_motion::MotionMeasure;
    let northwest = projection.project(
        frame.config.grid.max_latitude_deg(),
        frame.config.grid.min_longitude_deg(),
    );
    let southeast = projection.project(
        frame.config.grid.min_latitude_deg(),
        frame.config.grid.max_longitude_deg(),
    );
    let width = (southeast.x - northwest.x) / narrow_u32(frame.config.grid.columns());
    let height = (southeast.y - northwest.y) / narrow_u32(frame.config.grid.rows());
    let measure = match frame.measure {
        MotionMeasure::Pga => Measure::Pga,
        MotionMeasure::Pgv => Measure::Pgv,
    };
    let expiry = (i128::from(frame.expiry_unix_nanos) - i128::from(frame.session_start_unix_nanos))
        as f64
        / 1e9;
    let available = (i128::from(frame.available_at_unix_nanos)
        - i128::from(frame.session_start_unix_nanos)) as f64
        / 1e9;
    if frame.live_timing.is_none() && !(clock_s >= available && clock_s < expiry) {
        return;
    }
    for row in 0..frame.config.grid.rows() {
        for column in 0..frame.config.grid.columns() {
            let index = (row as usize) * (frame.config.grid.columns() as usize) + (column as usize);
            let Some(cell) = frame.cells.get(index) else {
                continue;
            };
            let Some(value) = cell.value_si else {
                continue;
            };
            let origin = Point::new(
                northwest.x + narrow_u32(column) * width,
                northwest.y + narrow_u32(row) * height,
            );
            let (position, _clamp) = ramp::normalise(measure, value * 100.0);
            let mut colour = ramp::field_colour(position);
            let age = cell.oldest_data_age_nanos.map_or(0.0, |v| v as f64 / 1e9)
                + (clock_s - available).max(0.0);
            let stale =
                frame.live_timing.is_none() && options.show_age && age >= options.ages.stale_at_s;
            let aging = frame.live_timing.is_none()
                && options.show_age
                && !stale
                && age >= options.ages.fresh_below_s;
            if stale {
                colour = colour.desaturate(STALENESS_DESATURATION);
            } else if aging {
                colour = colour.desaturate(AGING_DESATURATION);
            }
            scene.push(Command::FieldCell {
                row,
                column,
                x: origin.x,
                y: origin.y,
                width,
                height,
                colour,
                alpha: options.fill_alpha,
            });
            if options.show_extrapolation && cell.extrapolated {
                scene.push(Command::Hatch {
                    x: origin.x,
                    y: origin.y,
                    width,
                    height,
                    colour: neutral::TEXT_SECONDARY,
                    alpha: EXTRAPOLATION_ALPHA,
                    pitch: EXTRAPOLATION_PITCH,
                    rising: true,
                });
            }
            if stale {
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
        }
    }
    if options.show_cell_boundaries && width.min(height) >= CELL_BOUNDARY_MIN_PX {
        push_cell_boundaries(
            scene,
            projection,
            &frame.config.grid,
            width,
            height,
            |index| frame.cells.get(index).is_some_and(|c| c.value_si.is_some()),
        );
    }
}

/// Draws a ground-motion grid as coloured cells with honesty overlays.
///
/// Cells whose quality is not `Ok` are deliberately not drawn at all. Painting
/// them at the bottom of the ramp would assert a measurement the product
/// explicitly declines to make.
pub fn push_ground_motion_grid(
    scene: &mut Scene,
    projection: &DisplayTransform,
    grid: &GroundMotionGrid,
    measure: Measure,
    options: &FieldOptions,
) {
    let Some(scale) = measure.legacy_unit_scale(&grid.measure, &grid.units) else {
        return;
    };
    let content = projection.grid_content(&grid.grid);
    let (cell_width, cell_height) = projection.cell_size(&grid.grid);
    // Adjacent cells share their exact edge. The rasterizer samples pixel
    // centres and the native painter follows the same half-open rectangle
    // convention, so an overlap would composite translucent cells twice and
    // manufacture a dark grid that the product did not contain.
    let width = cell_width;
    let height = cell_height;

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
                content.x + narrow_u32(column) * cell_width,
                content.y + narrow_u32(row) * cell_height,
            );

            let (position, _clamped) = ramp::normalise(measure, *value * scale);
            let mut colour = ramp::field_colour(position);

            let age = grid.data_age_s.get(index).copied().unwrap_or(0.0);
            let stale = options.show_age && age >= options.ages.stale_at_s;
            let aging = options.show_age && !stale && age >= options.ages.fresh_below_s;
            if stale {
                colour = colour.desaturate(STALENESS_DESATURATION);
            } else if aging {
                colour = colour.desaturate(AGING_DESATURATION);
            }

            scene.push(Command::FieldCell {
                row,
                column,
                x: origin.x,
                y: origin.y,
                width,
                height,
                colour,
                alpha: options.fill_alpha,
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

    // The product declares a regular EPSG:4326 grid, so its honest topology is
    // rectangular. At a readable scale, outline those actual cells after all
    // fills and qualification hatches. This makes the sampling support
    // explicit without cosmetically resampling it onto the hexagons used by
    // some design references. At thumbnail scales the boundaries disappear
    // before they can collapse into moire-like clutter.
    if options.show_cell_boundaries && cell_width.min(cell_height) >= CELL_BOUNDARY_MIN_PX {
        push_cell_boundaries(
            scene,
            projection,
            &grid.grid,
            cell_width,
            cell_height,
            |index| {
                grid.quality.get(index) == Some(&CellQuality::Ok)
                    && grid.values.get(index).is_some()
            },
        );
    }
}

/// Emits each visible regular-grid edge exactly once, coalescing adjacent
/// edges into bounded runs rather than sending one closed path per cell.
fn push_cell_boundaries(
    scene: &mut Scene,
    projection: &DisplayTransform,
    grid: &eew_products::grid::Grid,
    cell_width: f32,
    cell_height: f32,
    available: impl Fn(usize) -> bool,
) {
    let content = projection.grid_content(grid);
    let rows = grid.rows();
    let columns = grid.columns();
    let drawable_cell =
        |row: u32, col: u32| available(row as usize * columns as usize + col as usize);
    for edge_row in 0..=rows {
        let mut run_start = None;
        for column in 0..=columns {
            let active = column < columns
                && ((edge_row > 0 && drawable_cell(edge_row - 1, column))
                    || (edge_row < rows && drawable_cell(edge_row, column)));
            if active && run_start.is_none() {
                run_start = Some(column);
            } else if !active && let Some(start) = run_start.take() {
                let y = content.y + narrow_u32(edge_row) * cell_height;
                scene.push(Command::Polyline {
                    points: vec![
                        Point::new(content.x + narrow_u32(start) * cell_width, y),
                        Point::new(content.x + narrow_u32(column) * cell_width, y),
                    ],
                    colour: neutral::GRID_LINE,
                    width: CELL_BOUNDARY_WIDTH_PX,
                    dash: None,
                });
            }
        }
    }

    for edge_column in 0..=columns {
        let mut run_start = None;
        for row in 0..=rows {
            let active = row < rows
                && ((edge_column > 0 && drawable_cell(row, edge_column - 1))
                    || (edge_column < columns && drawable_cell(row, edge_column)));
            if active && run_start.is_none() {
                run_start = Some(row);
            } else if !active && let Some(start) = run_start.take() {
                let x = content.x + narrow_u32(edge_column) * cell_width;
                scene.push(Command::Polyline {
                    points: vec![
                        Point::new(x, content.y + narrow_u32(start) * cell_height),
                        Point::new(x, content.y + narrow_u32(row) * cell_height),
                    ],
                    colour: neutral::GRID_LINE,
                    width: CELL_BOUNDARY_WIDTH_PX,
                    dash: None,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Rect;
    use eew_products::{grid::Grid, ground_motion::ProductKind};

    fn grid() -> Grid {
        Grid::new("test", 35.0, 36.0, -118.0, -117.0, 4, 4).expect("valid grid")
    }

    fn projection() -> DisplayTransform {
        DisplayTransform::fit_grid(&grid(), Rect::new(0.0, 0.0, 400.0, 400.0), 1.0)
            .expect("supported projection")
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
    #[test]
    fn legacy_field_respects_quantity_and_converts_only_explicit_units() {
        let mut grid = motion_grid(ProductKind::SourcePrediction, vec![100.0; 16]);
        let draw = |grid: &GroundMotionGrid, measure| {
            let mut scene = blank();
            push_ground_motion_grid(
                &mut scene,
                &projection(),
                grid,
                measure,
                &FieldOptions::default(),
            );
            scene
        };
        let cgs = draw(&grid, Measure::Pga);
        assert!(!cgs.commands().is_empty());
        assert!(draw(&grid, Measure::Pgv).commands().is_empty());
        grid.units = "m/s²".to_owned();
        grid.values.fill(1.0);
        assert_eq!(cgs.commands(), draw(&grid, Measure::Pga).commands());
        grid.units.clear();
        assert!(draw(&grid, Measure::Pga).commands().is_empty());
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
        assert_eq!(
            scene
                .commands()
                .iter()
                .filter(|command| matches!(command, Command::FieldCell { .. }))
                .count(),
            16
        );
        assert_eq!(
            scene
                .commands()
                .iter()
                .filter(|command| matches!(command, Command::Polyline { .. }))
                .count(),
            10,
            "a complete 4 by 4 grid needs five coalesced lines per axis"
        );
    }

    #[test]
    fn mixed_grid_motion_cells_and_boundaries_keep_native_locations() {
        let mut product = motion_grid(ProductKind::SourcePrediction, vec![10.0; 16]);
        product.grid =
            Grid::new("secondary", 35.25, 35.75, -117.75, -117.25, 4, 4).expect("secondary grid");
        let projection = projection();
        let mut scene = blank();
        push_ground_motion_grid(
            &mut scene,
            &projection,
            &product,
            Measure::Pga,
            &FieldOptions::default(),
        );
        let cells = scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                Command::FieldCell {
                    x,
                    y,
                    width,
                    height,
                    ..
                } => Some((*x, *y, *width, *height)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(cells.len(), 16);
        for (index, (x, y, width, height)) in cells.into_iter().enumerate() {
            let row = u32::try_from(index / 4).expect("small grid");
            let column = u32::try_from(index % 4).expect("small grid");
            let centre = projection.project_point(&product.grid.cell_center(row, column).unwrap());
            assert!((x + width / 2.0 - centre.x).abs() < 1e-4);
            assert!((y + height / 2.0 - centre.y).abs() < 1e-4);
        }
        let top_edge = scene
            .commands()
            .iter()
            .find_map(|command| match command {
                Command::Polyline { points, colour, .. } if *colour == neutral::GRID_LINE => {
                    Some(points)
                }
                _ => None,
            })
            .expect("native grid boundary");
        let northwest = projection.project(35.75, -117.75);
        let northeast = projection.project(35.75, -117.25);
        assert!((top_edge[0].x - northwest.x).abs() < 1e-4);
        assert!((top_edge[0].y - northwest.y).abs() < 1e-4);
        assert!((top_edge[1].x - northeast.x).abs() < 1e-4);
        assert!((top_edge[1].y - northeast.y).abs() < 1e-4);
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
        assert_eq!(
            scene
                .commands()
                .iter()
                .filter(|command| matches!(command, Command::FieldCell { .. }))
                .count(),
            14,
            "two cells must stay unpainted"
        );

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
    fn field_cells_preserve_the_context_beneath_them() {
        let product = motion_grid(ProductKind::SourcePrediction, vec![10.0; 16]);
        let mut scene = blank();
        push_ground_motion_grid(
            &mut scene,
            &projection(),
            &product,
            Measure::Pga,
            &FieldOptions::default(),
        );

        match scene.commands().first() {
            Some(Command::FieldCell { alpha, .. }) => {
                assert_eq!(*alpha, FIELD_ALPHA);
                assert!(*alpha < 1.0, "an opaque field would erase map context");
                assert!(
                    *alpha >= 0.75,
                    "the scientific surface must remain dominant"
                );
            }
            other => unreachable!("expected a field cell first, got {other:?}"),
        }
    }

    #[test]
    fn equal_translucent_cells_do_not_manufacture_boundary_lines() {
        let product = motion_grid(ProductKind::SourcePrediction, vec![10.0; 16]);
        let mut scene = blank();
        let options = FieldOptions {
            show_cell_boundaries: false,
            ..FieldOptions::default()
        };
        push_ground_motion_grid(&mut scene, &projection(), &product, Measure::Pga, &options);
        let frame = crate::raster::rasterize(&scene);
        let interior = frame.pixel(99, 50).expect("inside the first cell");
        let shared_edge = frame.pixel(100, 50).expect("inside the second cell");
        assert_eq!(
            shared_edge, interior,
            "a shared edge must not receive the field alpha twice"
        );
    }

    #[test]
    fn readable_cells_carry_the_products_regular_grid_topology() {
        let product = motion_grid(ProductKind::SourcePrediction, vec![10.0; 16]);
        let projection = projection();
        let mut scene = blank();
        push_ground_motion_grid(
            &mut scene,
            &projection,
            &product,
            Measure::Pga,
            &FieldOptions::default(),
        );
        let (cell_width, cell_height) = projection.cell_size(&product.grid);
        let boundaries: Vec<_> = scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                Command::Polyline {
                    points,
                    colour,
                    width,
                    dash,
                } => Some((points, colour, width, dash)),
                _ => None,
            })
            .collect();
        assert_eq!(boundaries.len(), 10);
        let horizontal_span = cell_width * narrow_u32(product.grid.columns());
        let vertical_span = cell_height * narrow_u32(product.grid.rows());
        assert!(boundaries.iter().any(|(points, ..)| {
            points.len() == 2
                && (points[1].x - points[0].x - horizontal_span).abs() < 0.01
                && (points[1].y - points[0].y).abs() < f32::EPSILON
        }));
        assert!(boundaries.iter().any(|(points, ..)| {
            points.len() == 2
                && (points[1].y - points[0].y - vertical_span).abs() < 0.01
                && (points[1].x - points[0].x).abs() < f32::EPSILON
        }));
        for (_, colour, width, dash) in boundaries {
            assert_eq!(*colour, neutral::GRID_LINE);
            assert_eq!(*width, CELL_BOUNDARY_WIDTH_PX);
            assert_eq!(*dash, None);
        }
    }

    #[test]
    fn cell_boundaries_withdraw_before_they_become_screen_door_clutter() {
        let tiny = DisplayTransform::fit_grid(&grid(), Rect::new(0.0, 0.0, 40.0, 40.0), 1.0)
            .expect("supported projection");
        let mut scene = Scene::new(40, 40, neutral::CANVAS);
        push_ground_motion_grid(
            &mut scene,
            &tiny,
            &motion_grid(ProductKind::SourcePrediction, vec![10.0; 16]),
            Measure::Pga,
            &FieldOptions::default(),
        );
        assert!(
            scene
                .commands()
                .iter()
                .all(|command| !matches!(command, Command::Polyline { .. }))
        );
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
                Command::FieldCell { colour, .. },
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
}
