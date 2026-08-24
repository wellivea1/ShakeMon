//! Translating a [`Scene`] into egui painter calls.
//!
//! This is the second backend for the scene model. The first is the software
//! rasterizer in `eew-viz`, which the tests use. Both consume the same command
//! list, so they can differ only in fidelity — never in what is drawn, in what
//! order, or in which colour.
//!
//! Nothing here decides anything. Every colour, width, dash, and ordering
//! arrives already determined by the pure `eew_viz` rendering modules, which keeps the
//! rendered map and the tested scene the same picture.

use eew_viz::{
    color::Rgb,
    context::{CONTEXT_LABEL_FONT_PX, ContextLabel},
    raster::{Command, Point, Scene},
    tokens::context as context_colours,
};
use egui::{Align2, Color32, FontFamily, FontId, Painter, Pos2, Rect, Stroke};

/// Converts a token colour into an egui colour at full opacity.
const fn solid(colour: Rgb) -> Color32 {
    Color32::from_rgb(colour.r, colour.g, colour.b)
}

/// Converts a token colour into an egui colour at a given opacity.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the alpha is clamped to [0, 1] and scaled, so the value lies in \
              [0, 255] before conversion"
)]
fn translucent(colour: Rgb, alpha: f32) -> Color32 {
    let byte = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(colour.r, colour.g, colour.b, byte)
}

fn position(point: Point) -> Pos2 {
    Pos2::new(point.x, point.y)
}

/// Paints an entire scene, in command order.
pub fn paint_scene(painter: &Painter, scene: &Scene) {
    for command in scene.commands() {
        paint_command(painter, command);
    }
}

/// Paints only the land and water fill from an admitted context scene.
///
/// The scientific field follows this pass. Context linework is deliberately a
/// separate pass so an opaque-enough field can remain vivid without erasing
/// the coastline needed to locate it.
pub fn paint_context_base(painter: &Painter, scene: &Scene) {
    for command in scene
        .commands()
        .iter()
        .filter(|command| is_context_base(command))
    {
        paint_command(painter, command);
    }
}

/// Paints only coastline and administrative-boundary strokes from context.
///
/// Call this after the scalar field but before rupture, phase, station, site,
/// and selection marks. The exact frozen context style admits only these two
/// line hues; refusing to paint an unknown command here is safer than silently
/// putting a future context primitive above science.
pub fn paint_context_detail(painter: &Painter, scene: &Scene) {
    for command in scene
        .commands()
        .iter()
        .filter(|command| is_context_detail(command))
    {
        paint_command(painter, command);
    }
}

fn is_context_base(command: &Command) -> bool {
    matches!(
        command,
        Command::FilledRect { colour, .. }
            if *colour == context_colours::LAND || *colour == context_colours::WATER
    )
}

fn is_context_detail(command: &Command) -> bool {
    matches!(
        command,
        Command::Polyline { colour, .. }
            if *colour == context_colours::COASTLINE
                || *colour == context_colours::BOUNDARY
    )
}

/// Paints deterministic place labels between cartographic geometry and every
/// scientific layer. The pure renderer selected and collision-culled them;
/// this function only supplies the bundled monospace glyphs.
pub fn paint_context_labels(painter: &Painter, labels: &[ContextLabel]) {
    let font = FontId::new(CONTEXT_LABEL_FONT_PX, FontFamily::Monospace);
    for label in labels {
        painter.text(
            position(label.anchor),
            Align2::CENTER_CENTER,
            &label.text,
            font.clone(),
            solid(context_colours::LABEL),
        );
    }
}

fn paint_command(painter: &Painter, command: &Command) {
    match command {
        Command::FilledRect {
            x,
            y,
            width,
            height,
            colour,
            alpha,
        } => {
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(*x, *y), egui::vec2(*width, *height)),
                0.0,
                translucent(*colour, *alpha),
            );
        }
        Command::Hatch {
            x,
            y,
            width,
            height,
            colour,
            alpha,
            pitch,
            rising,
        } => {
            paint_hatch(
                painter, *x, *y, *width, *height, *colour, *alpha, *pitch, *rising,
            );
        }
        Command::Polyline {
            points,
            colour,
            width,
            dash,
        } => {
            paint_polyline(painter, points, *colour, *width, *dash);
        }
        Command::Disc {
            centre,
            radius,
            colour,
        } => {
            painter.circle_filled(position(*centre), *radius, solid(*colour));
        }
    }
}

/// Paints diagonal hatching clipped to a rectangle.
///
/// The lines follow the same 45-degree families the rasterizer uses, so a
/// stale cell and an extrapolated cell stay distinguishable in both backends.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the rasterizer primitive so the two backends stay comparable"
)]
fn paint_hatch(
    painter: &Painter,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    colour: Rgb,
    alpha: f32,
    pitch: f32,
    rising: bool,
) {
    if pitch <= 0.0 || width <= 0.0 || height <= 0.0 {
        return;
    }
    let clip = Rect::from_min_size(Pos2::new(x, y), egui::vec2(width, height));
    let painter = painter.with_clip_rect(clip);
    let stroke = Stroke::new(1.0_f32, translucent(colour, alpha));

    // Sweep the diagonal offset across the rectangle's full extent.
    let span = width + height;
    let mut offset = 0.0_f32;
    while offset <= span {
        let (start, end) = if rising {
            (
                Pos2::new(x + offset - height, y + height),
                Pos2::new(x + offset, y),
            )
        } else {
            (
                Pos2::new(x + offset - height, y),
                Pos2::new(x + offset, y + height),
            )
        };
        painter.line_segment([start, end], stroke);
        offset += pitch;
    }
}

/// Paints a stroked polyline, honouring a dash pattern when present.
fn paint_polyline(
    painter: &Painter,
    points: &[Point],
    colour: Rgb,
    width: f32,
    dash: Option<[f32; 2]>,
) {
    if points.len() < 2 || width <= 0.0 {
        return;
    }
    let stroke = Stroke::new(width, solid(colour));

    let Some([on, off]) = dash else {
        for pair in points.windows(2) {
            painter.line_segment([position(pair[0]), position(pair[1])], stroke);
        }
        return;
    };

    let period = on + off;
    if period <= 0.0 {
        return;
    }
    // Walk each segment, emitting only the "on" spans. Distance carries across
    // vertices so the pattern stays continuous around a corner.
    let mut travelled = 0.0_f32;
    for pair in points.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let length = (end.x - start.x).hypot(end.y - start.y);
        if length <= 0.0 {
            continue;
        }
        let mut walked = 0.0_f32;
        while walked < length {
            let phase = (travelled + walked).rem_euclid(period);
            let remaining = if phase < on {
                on - phase
            } else {
                period - phase
            };
            let step = remaining.min(length - walked).max(0.01);
            if phase < on {
                let a = lerp_point(start, end, walked / length);
                let b = lerp_point(start, end, ((walked + step) / length).min(1.0));
                painter.line_segment([position(a), position(b)], stroke);
            }
            walked += step;
        }
        travelled += length;
    }
}

fn lerp_point(start: Point, end: Point, t: f32) -> Point {
    Point::new(
        start.x + (end.x - start.x) * t,
        start.y + (end.y - start.y) * t,
    )
}

#[cfg(test)]
mod tests {
    use super::{is_context_base, is_context_detail};
    use eew_viz::{
        color::Rgb,
        raster::{Command, Point},
        tokens::context,
    };

    fn rectangle(colour: Rgb) -> Command {
        Command::FilledRect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            colour,
            alpha: 1.0,
        }
    }

    fn line(colour: Rgb) -> Command {
        Command::Polyline {
            points: vec![Point::new(0.0, 0.0), Point::new(10.0, 10.0)],
            colour,
            width: 1.0,
            dash: None,
        }
    }

    #[test]
    fn exact_context_style_splits_fill_from_geographic_detail() {
        for command in [rectangle(context::LAND), rectangle(context::WATER)] {
            assert!(is_context_base(&command));
            assert!(!is_context_detail(&command));
        }
        for command in [line(context::COASTLINE), line(context::BOUNDARY)] {
            assert!(!is_context_base(&command));
            assert!(is_context_detail(&command));
        }
    }

    #[test]
    fn scientific_colours_do_not_enter_either_context_pass() {
        let field = rectangle(Rgb::new(0x19, 0x83, 0x6F));
        let front = line(Rgb::new(0x00, 0xB7, 0xFF));
        for command in [field, front] {
            assert!(!is_context_base(&command));
            assert!(!is_context_detail(&command));
        }
    }
}
