//! Bounded client-side map input orchestration.
//!
//! `eew-viz::camera` owns pure geographic geometry. This module translates the
//! console's keyboard, pointer, and wheel vocabulary into ordered camera
//! operations. It owns no backend request, product mutation, file/network I/O,
//! clock, or scientific value.

use eew_viz::{
    camera::{
        CameraError, CameraInteractionOutcome, GeographicBounds, MapCameraState,
        UserInteractionSequence,
    },
    keymap::Action,
    layout::Rect,
    raster::Point,
};

/// Fraction of the current viewport crossed by one keyboard pan.
pub const KEYBOARD_PAN_FRACTION: f32 = 0.10;
/// Multiplicative scale change for one keyboard zoom.
pub const KEYBOARD_ZOOM_FACTOR: f64 = 1.25;
/// Largest wheel delta consumed in one frame.
pub const MAX_WHEEL_DELTA_POINTS: f32 = 240.0;
/// Exponential wheel sensitivity; 120 points is approximately 1.35×.
pub const WHEEL_ZOOM_EXPONENT_PER_POINT: f64 = 0.0025;

/// One presentation-only command after toolkit input has been interpreted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MapCommand {
    /// Drag the map content by logical pixels.
    Pan {
        /// Horizontal content movement; positive is right.
        delta_x: f32,
        /// Vertical content movement; positive is down.
        delta_y: f32,
    },
    /// Zoom around a logical screen anchor.
    Zoom {
        /// Above one zooms in.
        factor: f64,
        /// Screen point retained under the pointer.
        anchor: Point,
        /// Toolkit input was clamped before it reached the pure camera.
        input_limited: bool,
    },
    /// Fit current product geometry and resume all-products follow.
    FitAll,
}

impl MapCommand {
    fn is_noop(self) -> bool {
        match self {
            Self::Pan { delta_x, delta_y } => delta_x == 0.0 && delta_y == 0.0,
            Self::Zoom { factor, .. } => factor == 1.0,
            Self::FitAll => false,
        }
    }
}

/// Ordered bounded state for interaction dispatch and visible feedback.
#[derive(Clone, Copy, Debug)]
pub struct Controller {
    next_sequence: Option<u64>,
    last_limited: bool,
    last_error: Option<CameraError>,
}

impl Default for Controller {
    fn default() -> Self {
        Self {
            next_sequence: Some(1),
            last_limited: false,
            last_error: None,
        }
    }
}

impl Controller {
    /// Applies one command atomically and advances the presentation-only order
    /// only after the camera accepts it.
    pub fn apply(
        &mut self,
        camera: &mut MapCameraState,
        bounds: GeographicBounds,
        command: MapCommand,
    ) -> Result<CameraInteractionOutcome, CameraError> {
        if command.is_noop() {
            return Ok(CameraInteractionOutcome::default());
        }
        let Some(sequence) = self.next_sequence else {
            let error = CameraError::InteractionSequenceExhausted;
            self.last_error = Some(error);
            return Err(error);
        };
        let sequence = UserInteractionSequence::new(sequence);
        let result = match command {
            MapCommand::Pan { delta_x, delta_y } => {
                camera.pan_by_logical_pixels(delta_x, delta_y, sequence)
            }
            MapCommand::Zoom {
                factor,
                anchor,
                input_limited,
            } => camera
                .zoom_at_logical_point(factor, anchor, sequence)
                .map(|mut outcome| {
                    outcome.limited |= input_limited;
                    outcome
                }),
            MapCommand::FitAll => {
                camera.fit_bounds_from_user(bounds, camera.viewport(), camera.dpi_scale(), sequence)
            }
        };
        match result {
            Ok(outcome) => {
                self.next_sequence = sequence.get().checked_add(1);
                self.last_limited = outcome.limited;
                self.last_error = None;
                Ok(outcome)
            }
            Err(error) => {
                self.last_error = Some(error);
                Err(error)
            }
        }
    }

    /// Whether the latest accepted input reached a camera or event bound.
    #[must_use]
    pub const fn last_limited(self) -> bool {
        self.last_limited
    }

    /// Latest typed input refusal, if any.
    #[must_use]
    pub const fn last_error(self) -> Option<CameraError> {
        self.last_error
    }
}

/// Resolves one declared keyboard action against the current viewport.
#[must_use]
pub fn command_for_action(action: Action, viewport: Rect) -> Option<MapCommand> {
    let horizontal = viewport.width * KEYBOARD_PAN_FRACTION;
    let vertical = viewport.height * KEYBOARD_PAN_FRACTION;
    let anchor = Point::new(
        viewport.x + viewport.width / 2.0,
        viewport.y + viewport.height / 2.0,
    );
    match action {
        // Panning the view west/north means dragging the map content right/down.
        Action::MapPanNorth => Some(MapCommand::Pan {
            delta_x: 0.0,
            delta_y: vertical,
        }),
        Action::MapPanSouth => Some(MapCommand::Pan {
            delta_x: 0.0,
            delta_y: -vertical,
        }),
        Action::MapPanWest => Some(MapCommand::Pan {
            delta_x: horizontal,
            delta_y: 0.0,
        }),
        Action::MapPanEast => Some(MapCommand::Pan {
            delta_x: -horizontal,
            delta_y: 0.0,
        }),
        Action::MapZoomIn => Some(MapCommand::Zoom {
            factor: KEYBOARD_ZOOM_FACTOR,
            anchor,
            input_limited: false,
        }),
        Action::MapZoomOut => Some(MapCommand::Zoom {
            factor: KEYBOARD_ZOOM_FACTOR.recip(),
            anchor,
            input_limited: false,
        }),
        Action::MapFitAll => Some(MapCommand::FitAll),
        _ => None,
    }
}

/// Converts wheel motion into a bounded zoom around the pointer.
#[must_use]
pub fn command_for_wheel(delta_y: f32, anchor: Point) -> Option<MapCommand> {
    if !delta_y.is_finite() || delta_y == 0.0 {
        return None;
    }
    let bounded = delta_y.clamp(-MAX_WHEEL_DELTA_POINTS, MAX_WHEEL_DELTA_POINTS);
    let factor = (f64::from(bounded) * WHEEL_ZOOM_EXPONENT_PER_POINT).exp();
    Some(MapCommand::Zoom {
        factor,
        anchor,
        input_limited: bounded != delta_y,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_products::grid::Grid;
    use eew_viz::camera::FollowMode;

    fn grid() -> Grid {
        Grid::new("interaction", 34.0, 38.0, -120.0, -116.0, 16, 16).expect("grid")
    }

    fn viewport() -> Rect {
        Rect::new(10.0, 20.0, 1000.0, 600.0)
    }

    #[test]
    fn every_declared_map_action_resolves_to_a_bounded_command() {
        for action in [
            Action::MapPanNorth,
            Action::MapPanSouth,
            Action::MapPanWest,
            Action::MapPanEast,
            Action::MapZoomIn,
            Action::MapZoomOut,
            Action::MapFitAll,
        ] {
            assert!(command_for_action(action, viewport()).is_some());
        }
        assert!(command_for_action(Action::PlayPause, viewport()).is_none());
    }

    #[test]
    fn ordered_pan_zoom_and_fit_suspend_then_resume_follow() {
        let grid = grid();
        let mut camera = MapCameraState::fit_grid(&grid, viewport(), 1.0).expect("camera");
        let mut controller = Controller::default();
        controller
            .apply(
                &mut camera,
                GeographicBounds::from_grid(&grid).unwrap(),
                command_for_action(Action::MapPanWest, viewport()).expect("pan"),
            )
            .expect("pan accepted");
        assert_eq!(camera.follow_mode(), FollowMode::None);
        assert_eq!(
            camera.last_user_interaction().map(|value| value.get()),
            Some(1)
        );

        controller
            .apply(
                &mut camera,
                GeographicBounds::from_grid(&grid).unwrap(),
                command_for_action(Action::MapZoomIn, viewport()).expect("zoom"),
            )
            .expect("zoom accepted");
        assert_eq!(
            camera.last_user_interaction().map(|value| value.get()),
            Some(2)
        );

        controller
            .apply(
                &mut camera,
                GeographicBounds::from_grid(&grid).unwrap(),
                MapCommand::FitAll,
            )
            .expect("fit accepted");
        assert_eq!(camera.follow_mode(), FollowMode::AllProducts);
        assert_eq!(
            camera.last_user_interaction().map(|value| value.get()),
            Some(3)
        );
        assert!(camera.is_fitted_for(&grid, viewport(), 1.0));
    }

    #[test]
    fn wheel_zoom_is_finite_bounded_and_reports_input_clamping()
    -> Result<(), Box<dyn std::error::Error>> {
        let command = command_for_wheel(f32::MAX, Point::new(20.0, 30.0)).ok_or("wheel")?;
        let MapCommand::Zoom {
            factor,
            input_limited,
            ..
        } = command
        else {
            return Err(format!("wheel produced {command:?} rather than a zoom").into());
        };
        assert!(factor.is_finite());
        assert!(factor > 1.0);
        assert!(input_limited);
        assert!(command_for_wheel(0.0, Point::new(0.0, 0.0)).is_none());
        assert!(command_for_wheel(f32::NAN, Point::new(0.0, 0.0)).is_none());
        Ok(())
    }

    #[test]
    fn refused_input_is_atomic_and_does_not_advance_order() {
        let grid = grid();
        let mut camera = MapCameraState::fit_grid(&grid, viewport(), 1.0).expect("camera");
        let original = camera;
        let mut controller = Controller::default();
        assert_eq!(
            controller.apply(
                &mut camera,
                GeographicBounds::from_grid(&grid).unwrap(),
                MapCommand::Zoom {
                    factor: 0.0,
                    anchor: Point::new(0.0, 0.0),
                    input_limited: false,
                },
            ),
            Err(CameraError::InvalidZoomFactor)
        );
        assert_eq!(camera, original);
        assert_eq!(
            controller.last_error(),
            Some(CameraError::InvalidZoomFactor)
        );

        controller
            .apply(
                &mut camera,
                GeographicBounds::from_grid(&grid).unwrap(),
                MapCommand::FitAll,
            )
            .expect("the first sequence remains available");
        assert_eq!(
            camera.last_user_interaction().map(|value| value.get()),
            Some(1)
        );
    }
}
