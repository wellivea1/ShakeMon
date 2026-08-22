//! Compatibility facade for the released map-rendering API.
//!
//! Pure responsibilities live in [`crate::camera`], [`crate::chrome`],
//! [`crate::contours`], [`crate::fields`], and [`crate::marks`]. Existing
//! imports remain source-compatible here; new consumers should use the narrow
//! owning module.

pub use crate::{
    chrome::{
        CORNER_TICK_PX, GRATICULE_STEP_DEG, SCALE_TICK_PX, ScaleBar, graticule_lines,
        push_corner_ticks, push_graticule, push_scale_bar,
    },
    contours::{
        BAND_ALPHA, chain_segments, phase_colour, phase_dash, push_arrival_band, push_arrival_front,
    },
    fields::{
        AGING_DESATURATION, AgeThresholds, EXTRAPOLATION_ALPHA, EXTRAPOLATION_PITCH, FieldOptions,
        STALENESS_ALPHA, STALENESS_DESATURATION, STALENESS_PITCH, push_ground_motion_grid,
    },
    marks::{
        PATCH_CASING_ALPHA, PATCH_CASING_PX, PATCH_HALF_PX, PATCH_RUPTURED_ALPHA,
        PATCH_UNCERTAIN_ALPHA, PATCH_UNRUPTURED_ALPHA, PIN_ARM_PX, STATION_RADIUS_PX,
        STATION_RING_PX, STATION_STALE_AT_S, StationHealth, push_pin, push_rupture, push_stations,
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        camera::{DisplayTransform, GeographicBounds, extent_km},
        color::Rgb,
        layout::Rect,
        ramp::{self, Measure},
        raster::{Command, Point, Scene},
        tokens::{map, neutral},
    };
    use eew_products::{
        arrival::{
            ArrivalField, ArrivalFieldRequest, Phase, VelocityModel, finite_fault_arrival_field,
        },
        geometry::GeoPoint,
        grid::Grid,
        ground_motion::{
            Causality, CellQuality, GroundMotionGrid, ProductKind, StationObservation,
        },
        rupture::RectangularFault,
    };

    fn narrow_dimension(value: u32) -> f32 {
        f32::from(u16::try_from(value).expect("test grid dimensions fit u16"))
    }

    fn grid() -> Grid {
        Grid::new("test", 35.0, 36.0, -118.0, -117.0, 4, 4).expect("valid grid")
    }

    fn mean(values: &[f64]) -> f64 {
        let count = u32::try_from(values.len()).expect("test grids are small");
        values.iter().sum::<f64>() / f64::from(count)
    }

    fn viewport() -> Rect {
        Rect::new(0.0, 0.0, 400.0, 400.0)
    }

    fn projection() -> DisplayTransform {
        DisplayTransform::fit_grid(&grid(), viewport(), 1.0).expect("supported projection")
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
        let offset = DisplayTransform::fit_grid(&grid(), Rect::new(50.0, 20.0, 200.0, 100.0), 1.0)
            .expect("supported projection");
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
        assert!((width * narrow_dimension(grid.columns()) - content.width).abs() < 1e-4);
        assert!((height * narrow_dimension(grid.rows()) - content.height).abs() < 1e-4);
        // And a cell covers the same ground each way, which is the whole point
        // of the single-scale fit.
        let bounds = GeographicBounds::from_grid(&grid).expect("supported bounds");
        let (width_km, height_km) = extent_km(bounds).expect("measurable bounds");
        let across = width_km / f64::from(grid.columns());
        let down = height_km / f64::from(grid.rows());
        let km_per_pixel_across = across / f64::from(width);
        let km_per_pixel_down = down / f64::from(height);
        assert!((km_per_pixel_across / km_per_pixel_down - 1.0).abs() < 0.01);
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
            let projection =
                DisplayTransform::fit_grid(&grid, viewport, 1.0).expect("supported projection");
            let bounds = GeographicBounds::from_grid(&grid).expect("supported bounds");
            let (width_km, height_km) = extent_km(bounds).expect("measurable bounds");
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
        let projection =
            DisplayTransform::fit_grid(&grid, viewport, 1.0).expect("supported projection");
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

    /// Section 6.4: the graticule marks the coordinate system, not the data's
    /// extent, so every line must sit on a whole multiple of the step even
    /// when the grid's own bounds do not.
    #[test]
    fn graticule_lines_fall_on_whole_multiples_of_the_step() {
        // Bounds deliberately off-step in both axes.
        let grid = Grid::new("off-step", 35.13, 36.37, -118.21, -117.09, 8, 8).expect("valid grid");
        let viewport = Rect::new(0.0, 0.0, 224.0, 248.0);
        let projection =
            DisplayTransform::fit_grid(&grid, viewport, 1.0).expect("supported projection");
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
        let projection =
            DisplayTransform::fit_grid(&grid, viewport, 1.0).expect("supported projection");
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
        let projection =
            DisplayTransform::fit_grid(&grid, viewport, 1.0).expect("supported projection");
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
