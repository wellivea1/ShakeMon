//! A typed scene and a deterministic software rasterizer.
//!
//! `planning/14` section 14 requires golden frames, and the reason is
//! structural: the environments this project builds in have no display, so a
//! rendered appearance that can only be produced by a GPU inside a window
//! cannot be checked at all. The browser prototype it replaces was never
//! verified for that exact reason.
//!
//! The solution is to separate *what* is drawn from *how* it reaches a screen.
//! A [`Scene`] is an ordered list of typed commands built from products. The
//! console translates that scene into painter calls; the tests here translate
//! the same scene into pixels. Backends can then only differ in fidelity, and
//! the scene itself is exactly comparable.
//!
//! Rasterization is deliberately aliased. An instrument benefits from crisp
//! cell edges, and sampling once per pixel keeps output identical on every
//! machine without depending on a filtering implementation.

use crate::color::Rgb;

/// A point in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// Horizontal position.
    pub x: f32,
    /// Vertical position.
    pub y: f32,
}

impl Point {
    /// Builds a point.
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// A dash pattern in logical pixels, as `[on, off]`.
pub type Dash = [f32; 2];

/// One drawing instruction.
///
/// The command set is intentionally small. Every map element in the
/// specification is expressible with these, which keeps the two backends
/// cheap to keep in agreement.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// An axis-aligned filled rectangle, used for grid cells and panels.
    FilledRect {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Width.
        width: f32,
        /// Height.
        height: f32,
        /// Fill colour.
        colour: Rgb,
        /// Opacity in `[0, 1]`.
        alpha: f32,
    },
    /// A published continuous physical quantity on its native grid. Row and
    /// column identify neighbours without inferring topology from screen pixels.
    FieldCell {
        /// Original grid row, north to south.
        row: u32,
        /// Original grid column, west to east.
        column: u32,
        /// Screen left edge.
        x: f32,
        /// Screen top edge.
        y: f32,
        /// Projected cell width.
        width: f32,
        /// Projected cell height.
        height: f32,
        /// Mapped display colour.
        colour: Rgb,
        /// Fill opacity.
        alpha: f32,
    },
    /// Diagonal hatching confined to a rectangle, for extrapolation and
    /// staleness. The angle is fixed to one of two values so combined states
    /// stay distinguishable.
    Hatch {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Width.
        width: f32,
        /// Height.
        height: f32,
        /// Line colour.
        colour: Rgb,
        /// Opacity in `[0, 1]`.
        alpha: f32,
        /// Distance between lines in pixels.
        pitch: f32,
        /// `true` for 45 degrees, `false` for 135 degrees.
        rising: bool,
    },
    /// A stroked polyline, used for phase fronts and the line source.
    Polyline {
        /// Ordered vertices.
        points: Vec<Point>,
        /// Stroke colour.
        colour: Rgb,
        /// Stroke width.
        width: f32,
        /// Dash pattern, or `None` for a solid stroke.
        dash: Option<Dash>,
    },
    /// A filled disc, used for station markers.
    Disc {
        /// Centre.
        centre: Point,
        /// Radius.
        radius: f32,
        /// Fill colour.
        colour: Rgb,
    },
}

/// An ordered list of drawing commands over a fixed-size frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    width: u32,
    height: u32,
    background: Rgb,
    commands: Vec<Command>,
}

impl Scene {
    /// Builds an empty scene on a background colour.
    #[must_use]
    pub const fn new(width: u32, height: u32, background: Rgb) -> Self {
        Self {
            width,
            height,
            background,
            commands: Vec::new(),
        }
    }

    /// Appends a command.
    pub fn push(&mut self, command: Command) {
        self.commands.push(command);
    }

    /// Appends a cased stroke: a dark under-stroke beneath a coloured stroke.
    ///
    /// This is the casing invariant from section 5.3 expressed once, so a
    /// caller cannot draw a phase front without its outline. Front legibility
    /// must never depend on what the field beneath happens to be.
    pub fn push_cased_polyline(
        &mut self,
        points: Vec<Point>,
        colour: Rgb,
        casing: Rgb,
        dash: Option<Dash>,
    ) {
        self.push(Command::Polyline {
            points: points.clone(),
            colour: casing,
            width: crate::tokens::casing::UNDER_STROKE_PX,
            dash,
        });
        self.push(Command::Polyline {
            points,
            colour,
            width: crate::tokens::casing::STROKE_PX,
            dash,
        });
    }

    /// Frame width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Frame height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The commands in draw order.
    #[must_use]
    pub fn commands(&self) -> &[Command] {
        &self.commands
    }
}

/// A rasterized frame as packed RGB triples in row-major order.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    width: u32,
    height: u32,
    pixels: Vec<Rgb>,
}

impl Frame {
    /// Frame width.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Frame height.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The colour at a pixel, or `None` when out of bounds.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> Option<Rgb> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = (y as usize) * (self.width as usize) + (x as usize);
        self.pixels.get(index).copied()
    }

    /// Mean CIE76 difference against another frame of the same size.
    ///
    /// This is the comparison the golden-frame gate uses: a single changed
    /// pixel should not fail a frame, but a shifted layer or a changed ramp
    /// moves the mean immediately.
    #[must_use]
    pub fn mean_delta_e(&self, other: &Self) -> Option<f64> {
        if self.width != other.width || self.height != other.height {
            return None;
        }
        if self.pixels.is_empty() {
            return Some(0.0);
        }
        let total: f64 = self
            .pixels
            .iter()
            .zip(other.pixels.iter())
            .map(|(a, b)| crate::color::delta_e76(*a, *b))
            .sum();
        let count = u32::try_from(self.pixels.len()).ok()?;
        Some(total / f64::from(count))
    }

    /// Largest per-channel absolute difference against another frame.
    #[must_use]
    pub fn max_channel_delta(&self, other: &Self) -> Option<u8> {
        if self.width != other.width || self.height != other.height {
            return None;
        }
        Some(
            self.pixels
                .iter()
                .zip(other.pixels.iter())
                .map(|(a, b)| {
                    a.r.abs_diff(b.r)
                        .max(a.g.abs_diff(b.g))
                        .max(a.b.abs_diff(b.b))
                })
                .max()
                .unwrap_or(0),
        )
    }

    /// A stable digest of the frame contents.
    ///
    /// Uses FNV-1a so the crate stays dependency-free. This identifies a
    /// frame for regression purposes; it is not a security hash.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut absorb = |byte: u8| {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        };
        for byte in self.width.to_be_bytes() {
            absorb(byte);
        }
        for byte in self.height.to_be_bytes() {
            absorb(byte);
        }
        for pixel in &self.pixels {
            absorb(pixel.r);
            absorb(pixel.g);
            absorb(pixel.b);
        }
        hash
    }
}

/// Renders a scene to a frame.
///
/// Deterministic by construction: commands apply in order, sampling is one
/// point per pixel centre, and no floating-point state carries between
/// pixels.
#[must_use]
pub fn rasterize(scene: &Scene) -> Frame {
    let width = scene.width;
    let height = scene.height;
    let count = (width as usize) * (height as usize);
    let mut pixels = vec![scene.background; count];

    for command in &scene.commands {
        match command {
            Command::FieldCell {
                x,
                y,
                width: w,
                height: h,
                colour,
                alpha,
                ..
            }
            | Command::FilledRect {
                x,
                y,
                width: w,
                height: h,
                colour,
                alpha,
            } => {
                fill_rect(&mut pixels, width, height, *x, *y, *w, *h, *colour, *alpha);
            }
            Command::Hatch {
                x,
                y,
                width: w,
                height: h,
                colour,
                alpha,
                pitch,
                rising,
            } => {
                hatch_rect(
                    &mut pixels,
                    width,
                    height,
                    *x,
                    *y,
                    *w,
                    *h,
                    *colour,
                    *alpha,
                    *pitch,
                    *rising,
                );
            }
            Command::Polyline {
                points,
                colour,
                width: stroke,
                dash,
            } => {
                stroke_polyline(&mut pixels, width, height, points, *colour, *stroke, *dash);
            }
            Command::Disc {
                centre,
                radius,
                colour,
            } => {
                fill_disc(&mut pixels, width, height, *centre, *radius, *colour);
            }
        }
    }

    Frame {
        width,
        height,
        pixels,
    }
}

/// Converts a logical coordinate to a pixel index.
///
/// The rasterizer works in a bounded space: frame dimensions are `u32`, and
/// every coordinate is clipped against them before a pixel is touched. Values
/// are clamped here so a wild input becomes a far-off-screen index that clips
/// away, rather than an unspecified conversion.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is clamped to a range that fits i32 before conversion"
)]
fn to_pixel(value: f32) -> i64 {
    if value.is_nan() {
        return 0;
    }
    let clamped = value.clamp(-1.0e6, 1.0e6);
    clamped as i64
}

/// Converts a pixel index back to the coordinate of its top-left corner.
#[expect(
    clippy::cast_precision_loss,
    reason = "pixel indices come from clamped frame coordinates, far inside \
              the range f32 represents exactly"
)]
fn from_pixel(value: i64) -> f32 {
    value.clamp(-1_000_000, 1_000_000) as f32
}

/// Blends a colour into one pixel.
fn blend(pixels: &mut [Rgb], width: u32, height: u32, x: i64, y: i64, colour: Rgb, alpha: f32) {
    if x < 0 || y < 0 || x >= i64::from(width) || y >= i64::from(height) {
        return;
    }
    let Ok(column) = usize::try_from(x) else {
        return;
    };
    let Ok(row) = usize::try_from(y) else {
        return;
    };
    let index = row * (width as usize) + column;
    let Some(existing) = pixels.get_mut(index) else {
        return;
    };
    *existing = colour.over(*existing, f64::from(alpha.clamp(0.0, 1.0)));
}

/// Half-open integer bounds for pixels whose centres a rectangle covers.
///
/// Sampling the centre and using the same rounded edge for both neighbours
/// gives adjacent translucent rectangles exactly one owner per pixel. The old
/// floor/ceil extent made fractional shared edges overlap by one pixel, so a
/// uniform scalar field acquired a false dark lattice when alpha was below one.
fn bounds(x: f32, y: f32, width: f32, height: f32) -> (i64, i64, i64, i64) {
    let left = to_pixel((x - 0.5).ceil());
    let top = to_pixel((y - 0.5).ceil());
    let right = to_pixel((x + width - 0.5).ceil());
    let bottom = to_pixel((y + height - 0.5).ceil());
    (left, top, right, bottom)
}

#[expect(
    clippy::too_many_arguments,
    reason = "a rasterizer primitive takes a target, its extent, and a paint; \
              bundling them would obscure a hot inner loop"
)]
fn fill_rect(
    pixels: &mut [Rgb],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    colour: Rgb,
    alpha: f32,
) {
    let (left, top, right, bottom) = bounds(x, y, w, h);
    for row in top..bottom {
        for column in left..right {
            blend(pixels, width, height, column, row, colour, alpha);
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "see fill_rect: extent and paint travel together through the \
              primitive layer"
)]
fn hatch_rect(
    pixels: &mut [Rgb],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    colour: Rgb,
    alpha: f32,
    pitch: f32,
    rising: bool,
) {
    if pitch <= 0.0 {
        return;
    }
    let (left, top, right, bottom) = bounds(x, y, w, h);
    for row in top..bottom {
        for column in left..right {
            // A 45-degree family is the set of pixels where the sum or the
            // difference of the coordinates lands on a multiple of the pitch.
            let diagonal = if rising {
                column.saturating_add(row)
            } else {
                column.saturating_sub(row)
            };
            let step = to_pixel(pitch.max(1.0).round());
            if step > 0 && diagonal.rem_euclid(step) == 0 {
                blend(pixels, width, height, column, row, colour, alpha);
            }
        }
    }
}

fn stroke_polyline(
    pixels: &mut [Rgb],
    width: u32,
    height: u32,
    points: &[Point],
    colour: Rgb,
    stroke: f32,
    dash: Option<Dash>,
) {
    if points.len() < 2 || stroke <= 0.0 {
        return;
    }
    let radius = stroke / 2.0;
    let mut travelled = 0.0_f32;

    for pair in points.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let length = (end.x - start.x).hypot(end.y - start.y);
        if length <= 0.0 {
            continue;
        }
        // One sample per half pixel keeps a diagonal stroke continuous.
        let steps = (length * 2.0).ceil().max(1.0);
        let step_count = to_pixel(steps);
        for step in 0..=step_count {
            let t = f32::from(u16::try_from(step).unwrap_or(u16::MAX)) / steps;
            let along = travelled + length * t;
            if let Some([on, off]) = dash {
                let period = on + off;
                if period > 0.0 && along.rem_euclid(period) >= on {
                    continue;
                }
            }
            let cx = start.x + (end.x - start.x) * t;
            let cy = start.y + (end.y - start.y) * t;
            stamp_disc(pixels, width, height, cx, cy, radius, colour);
        }
        travelled += length;
    }
}

/// Paints a filled disc of `radius` centred on a float position.
fn stamp_disc(
    pixels: &mut [Rgb],
    width: u32,
    height: u32,
    cx: f32,
    cy: f32,
    radius: f32,
    colour: Rgb,
) {
    let (left, top, right, bottom) = bounds(cx - radius, cy - radius, radius * 2.0, radius * 2.0);
    for row in top..bottom {
        for column in left..right {
            let px = from_pixel(column) + 0.5;
            let py = from_pixel(row) + 0.5;
            if (px - cx).hypot(py - cy) <= radius {
                blend(pixels, width, height, column, row, colour, 1.0);
            }
        }
    }
}

fn fill_disc(pixels: &mut [Rgb], width: u32, height: u32, centre: Point, radius: f32, colour: Rgb) {
    stamp_disc(pixels, width, height, centre.x, centre.y, radius, colour);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ramp,
        tokens::{map, neutral},
    };

    fn blank(width: u32, height: u32) -> Scene {
        Scene::new(width, height, neutral::CANVAS)
    }

    #[test]
    fn an_empty_scene_is_the_background() {
        let frame = rasterize(&blank(4, 3));
        assert_eq!(frame.width(), 4);
        assert_eq!(frame.height(), 3);
        for y in 0..3 {
            for x in 0..4 {
                assert_eq!(frame.pixel(x, y), Some(neutral::CANVAS));
            }
        }
    }

    #[test]
    fn out_of_bounds_pixels_are_absent_rather_than_wrapping() {
        let frame = rasterize(&blank(4, 3));
        assert_eq!(frame.pixel(4, 0), None);
        assert_eq!(frame.pixel(0, 3), None);
    }

    #[test]
    fn a_filled_rectangle_covers_exactly_its_extent() {
        let mut scene = blank(8, 8);
        scene.push(Command::FilledRect {
            x: 2.0,
            y: 3.0,
            width: 3.0,
            height: 2.0,
            colour: map::RUPTURE,
            alpha: 1.0,
        });
        let frame = rasterize(&scene);
        for y in 0..8 {
            for x in 0..8 {
                let inside = (2..5).contains(&x) && (3..5).contains(&y);
                let expected = if inside {
                    map::RUPTURE
                } else {
                    neutral::CANVAS
                };
                assert_eq!(frame.pixel(x, y), Some(expected), "at ({x}, {y})");
            }
        }
    }

    #[test]
    fn drawing_outside_the_frame_is_clipped_rather_than_panicking() {
        let mut scene = blank(4, 4);
        scene.push(Command::FilledRect {
            x: -10.0,
            y: -10.0,
            width: 100.0,
            height: 100.0,
            colour: map::RUPTURE,
            alpha: 1.0,
        });
        let frame = rasterize(&scene);
        assert_eq!(frame.pixel(0, 0), Some(map::RUPTURE));
        assert_eq!(frame.pixel(3, 3), Some(map::RUPTURE));
    }

    #[test]
    fn alpha_composites_toward_the_layer_beneath() {
        let mut scene = blank(2, 1);
        scene.push(Command::FilledRect {
            x: 0.0,
            y: 0.0,
            width: 2.0,
            height: 1.0,
            colour: map::MARKER,
            alpha: 0.5,
        });
        let frame = rasterize(&scene);
        let blended = frame.pixel(0, 0).expect("in bounds");
        assert_ne!(blended, neutral::CANVAS);
        assert_ne!(blended, map::MARKER);
        assert!(blended.r > neutral::CANVAS.r);
    }

    #[test]
    fn fractional_neighbour_edges_have_exactly_one_translucent_owner() {
        let mut scene = blank(12, 2);
        for (x, width) in [(0.0, 6.4), (6.4, 5.6)] {
            scene.push(Command::FilledRect {
                x,
                y: 0.0,
                width,
                height: 2.0,
                colour: map::MARKER,
                alpha: 0.5,
            });
        }
        let frame = rasterize(&scene);
        let expected = frame.pixel(5, 0).expect("left neighbour");
        assert_eq!(
            frame.pixel(6, 0),
            Some(expected),
            "the fractional shared edge must not be double-composited"
        );
        assert_eq!(frame.pixel(7, 0), Some(expected));
    }

    #[test]
    fn commands_apply_in_order() {
        let mut scene = blank(2, 2);
        for colour in [map::PHASE_P, map::RUPTURE] {
            scene.push(Command::FilledRect {
                x: 0.0,
                y: 0.0,
                width: 2.0,
                height: 2.0,
                colour,
                alpha: 1.0,
            });
        }
        let frame = rasterize(&scene);
        assert_eq!(frame.pixel(0, 0), Some(map::RUPTURE), "last command wins");
    }

    /// The casing invariant, section 5.3, checked in pixels rather than in
    /// prose: a phase front laid over the brightest field colour must still be
    /// bounded by the dark casing, so its legibility does not depend on what
    /// is underneath.
    #[test]
    fn a_phase_front_keeps_its_casing_over_a_bright_field() {
        let mut scene = blank(40, 21);
        // A field at the top of the ramp: the worst case for a light stroke.
        scene.push(Command::FilledRect {
            x: 0.0,
            y: 0.0,
            width: 40.0,
            height: 21.0,
            colour: ramp::field_colour(1.0),
            alpha: 1.0,
        });
        scene.push_cased_polyline(
            vec![Point::new(0.0, 10.5), Point::new(40.0, 10.5)],
            map::PHASE_P,
            neutral::CANVAS,
            None,
        );
        let frame = rasterize(&scene);

        let mut hue_rows = Vec::new();
        for y in 0..21 {
            if frame.pixel(20, y) == Some(map::PHASE_P) {
                hue_rows.push(y);
            }
        }
        assert!(!hue_rows.is_empty(), "the front must be drawn");

        // Directly above and below the hue band there must be casing, not field.
        let top = hue_rows[0];
        let bottom = hue_rows[hue_rows.len() - 1];
        assert_eq!(
            frame.pixel(20, top - 1),
            Some(neutral::CANVAS),
            "casing must sit above the hue"
        );
        assert_eq!(
            frame.pixel(20, bottom + 1),
            Some(neutral::CANVAS),
            "casing must sit below the hue"
        );
    }

    #[test]
    fn a_dashed_stroke_leaves_gaps_and_a_solid_one_does_not() {
        let line = vec![Point::new(0.0, 5.0), Point::new(60.0, 5.0)];

        let mut solid = blank(60, 11);
        solid.push(Command::Polyline {
            points: line.clone(),
            colour: map::PHASE_S,
            width: 2.0,
            dash: None,
        });
        let solid_frame = rasterize(&solid);

        let mut dashed = blank(60, 11);
        dashed.push(Command::Polyline {
            points: line,
            colour: map::PHASE_S,
            width: 2.0,
            dash: Some(crate::tokens::casing::S_DASH_PX),
        });
        let dashed_frame = rasterize(&dashed);

        let count = |frame: &Frame| -> usize {
            (0..60)
                .filter(|x| frame.pixel(*x, 5) == Some(map::PHASE_S))
                .count()
        };
        let solid_count = count(&solid_frame);
        let dashed_count = count(&dashed_frame);
        assert!(solid_count > 55, "solid stroke covered {solid_count} of 60");
        assert!(
            dashed_count < solid_count,
            "dashed {dashed_count} should be shorter than solid {solid_count}"
        );
        assert!(dashed_count > 0, "the dashed stroke must still be visible");
    }

    #[test]
    fn hatching_marks_some_pixels_and_leaves_others() {
        let mut scene = blank(20, 20);
        scene.push(Command::FilledRect {
            x: 0.0,
            y: 0.0,
            width: 20.0,
            height: 20.0,
            colour: ramp::field_colour(0.7),
            alpha: 1.0,
        });
        scene.push(Command::Hatch {
            x: 0.0,
            y: 0.0,
            width: 20.0,
            height: 20.0,
            colour: neutral::CANVAS,
            alpha: 1.0,
            pitch: 6.0,
            rising: true,
        });
        let frame = rasterize(&scene);
        let hatched = (0..20)
            .flat_map(|y| (0..20).map(move |x| (x, y)))
            .filter(|(x, y)| frame.pixel(*x, *y) == Some(neutral::CANVAS))
            .count();
        assert!(hatched > 0, "hatching must mark something");
        assert!(hatched < 400, "hatching must not cover the whole cell");
    }

    /// The two hatch families must differ, or a cell that is both stale and
    /// extrapolated would be indistinguishable from one that is only stale.
    #[test]
    fn the_two_hatch_directions_produce_different_patterns() {
        let render = |rising: bool| {
            let mut scene = blank(16, 16);
            scene.push(Command::Hatch {
                x: 0.0,
                y: 0.0,
                width: 16.0,
                height: 16.0,
                colour: map::MARKER,
                alpha: 1.0,
                pitch: 5.0,
                rising,
            });
            rasterize(&scene)
        };
        assert_ne!(render(true).digest(), render(false).digest());
    }

    #[test]
    fn a_disc_is_round_and_centred() {
        let mut scene = blank(21, 21);
        scene.push(Command::Disc {
            centre: Point::new(10.5, 10.5),
            radius: 6.0,
            colour: map::MARKER,
        });
        let frame = rasterize(&scene);
        assert_eq!(frame.pixel(10, 10), Some(map::MARKER), "centre is filled");
        assert_eq!(frame.pixel(0, 0), Some(neutral::CANVAS), "corner is clear");
        assert_eq!(frame.pixel(10, 0), Some(neutral::CANVAS), "outside radius");
    }

    /// The property the whole golden-frame gate rests on.
    #[test]
    fn rasterizing_the_same_scene_twice_is_identical() {
        let mut scene = blank(64, 48);
        scene.push(Command::FilledRect {
            x: 4.0,
            y: 4.0,
            width: 30.0,
            height: 20.0,
            colour: ramp::field_colour(0.35),
            alpha: 1.0,
        });
        scene.push(Command::Hatch {
            x: 4.0,
            y: 4.0,
            width: 30.0,
            height: 20.0,
            colour: neutral::CANVAS,
            alpha: 0.45,
            pitch: 6.0,
            rising: true,
        });
        scene.push_cased_polyline(
            vec![
                Point::new(2.0, 40.0),
                Point::new(20.0, 12.0),
                Point::new(60.0, 30.0),
            ],
            map::PHASE_P,
            neutral::CANVAS,
            None,
        );
        scene.push(Command::Disc {
            centre: Point::new(48.0, 20.0),
            radius: 5.0,
            colour: map::MARKER,
        });

        let first = rasterize(&scene);
        let second = rasterize(&scene);
        assert_eq!(first, second);
        assert_eq!(first.digest(), second.digest());
        assert_eq!(first.mean_delta_e(&second), Some(0.0));
        assert_eq!(first.max_channel_delta(&second), Some(0));
    }

    #[test]
    fn comparison_reports_a_difference_when_one_layer_moves() {
        let build = |offset: f32| {
            let mut scene = blank(32, 32);
            scene.push(Command::FilledRect {
                x: offset,
                y: 8.0,
                width: 12.0,
                height: 12.0,
                colour: ramp::field_colour(0.8),
                alpha: 1.0,
            });
            rasterize(&scene)
        };
        let reference = build(8.0);
        let shifted = build(11.0);
        let mean = reference.mean_delta_e(&shifted).expect("same size");
        assert!(
            mean > 1.0,
            "a shifted layer must exceed the gate, got {mean}"
        );
        assert!(reference.max_channel_delta(&shifted).is_some_and(|d| d > 3));
    }

    #[test]
    fn comparison_refuses_frames_of_different_sizes() {
        let small = rasterize(&blank(4, 4));
        let large = rasterize(&blank(8, 8));
        assert_eq!(small.mean_delta_e(&large), None);
        assert_eq!(small.max_channel_delta(&large), None);
    }

    #[test]
    fn the_digest_changes_when_any_pixel_changes() {
        let plain = rasterize(&blank(8, 8));
        let mut altered = blank(8, 8);
        altered.push(Command::FilledRect {
            x: 3.0,
            y: 3.0,
            width: 1.0,
            height: 1.0,
            colour: map::MARKER,
            alpha: 1.0,
        });
        assert_ne!(plain.digest(), rasterize(&altered).digest());
    }

    #[test]
    fn cased_strokes_always_emit_the_under_stroke_first() {
        let mut scene = blank(8, 8);
        scene.push_cased_polyline(
            vec![Point::new(0.0, 4.0), Point::new(8.0, 4.0)],
            map::PHASE_P,
            neutral::CANVAS,
            None,
        );
        match scene.commands() {
            [
                Command::Polyline {
                    colour: first,
                    width: under,
                    ..
                },
                Command::Polyline {
                    colour: second,
                    width: over,
                    ..
                },
            ] => {
                assert_eq!(*first, neutral::CANVAS);
                assert_eq!(*second, map::PHASE_P);
                assert!(under > over, "the casing must be the wider stroke");
            }
            other => unreachable!("expected two polylines, got {other:?}"),
        }
    }

    #[test]
    fn degenerate_geometry_is_ignored_rather_than_drawn() {
        let mut scene = blank(8, 8);
        scene.push(Command::Polyline {
            points: vec![Point::new(1.0, 1.0)],
            colour: map::MARKER,
            width: 2.0,
            dash: None,
        });
        scene.push(Command::Polyline {
            points: vec![Point::new(1.0, 1.0), Point::new(7.0, 7.0)],
            colour: map::MARKER,
            width: 0.0,
            dash: None,
        });
        scene.push(Command::Hatch {
            x: 0.0,
            y: 0.0,
            width: 8.0,
            height: 8.0,
            colour: map::MARKER,
            alpha: 1.0,
            pitch: 0.0,
            rising: true,
        });
        assert_eq!(rasterize(&scene), rasterize(&blank(8, 8)));
    }
}
