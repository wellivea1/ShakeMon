//! Scientific and interaction marks drawn over map fields and contours.
//!
//! Rupture patches, station observations, and pinned-cell brackets are pure
//! scene construction. They consume accepted product geometry and the shared
//! display transform; they do not infer a source, event, value, or location.

use eew_products::{
    grid::Grid,
    ground_motion::StationObservation,
    rupture::{FaultPatch, PatchState, patch_states},
};

use crate::{
    camera::DisplayTransform,
    color::Rgb,
    ramp::{self, Measure},
    raster::{Command, Point, Scene},
    tokens::{map, neutral},
};

/// Narrows a grid dimension to `f32`.
#[expect(
    clippy::cast_precision_loss,
    reason = "grid dimensions are display-sized counts, exact in f32"
)]
fn narrow_u32(value: u32) -> f32 {
    value as f32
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
    projection: &DisplayTransform,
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
    projection: &DisplayTransform,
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

/// Length of one arm of a pin bracket, in pixels.
pub const PIN_ARM_PX: f32 = 7.0;

/// Draws the white corner brackets that mark a pinned cell, section 8.2.
///
/// Brackets rather than a filled highlight: a fill would sit between the reader
/// and the cell's own colour, which is the value they pinned it to read.
pub fn push_pin(
    scene: &mut Scene,
    projection: &DisplayTransform,
    grid: &Grid,
    row: u32,
    column: u32,
) {
    let (cell_width, cell_height) = projection.cell_size(grid);
    let left = projection.content().x + narrow_u32(column) * cell_width;
    let top = projection.content().y + narrow_u32(row) * cell_height;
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
