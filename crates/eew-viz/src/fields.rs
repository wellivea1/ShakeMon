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

/// Opacity of the scalar field over cartographic context.
///
/// The field remains the dominant surface, but it must not erase the coastline,
/// boundary, and place geometry that locates that surface. The same alpha is
/// used in the deterministic rasterizer and the native painter.
pub const FIELD_ALPHA: f32 = 0.80;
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
                projection.content().x + narrow_u32(column) * cell_width,
                projection.content().y + narrow_u32(row) * cell_height,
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
                alpha: FIELD_ALPHA,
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
            Some(Command::FilledRect { alpha, .. }) => {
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
        push_ground_motion_grid(
            &mut scene,
            &projection(),
            &product,
            Measure::Pga,
            &FieldOptions::default(),
        );
        let frame = crate::raster::rasterize(&scene);
        let interior = frame.pixel(99, 50).expect("inside the first cell");
        let shared_edge = frame.pixel(100, 50).expect("inside the second cell");
        assert_eq!(
            shared_edge, interior,
            "a shared edge must not receive the field alpha twice"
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
}
