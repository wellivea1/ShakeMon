//! Translating a [`Scene`] into egui painter calls.
//!
//! This is the second backend for the scene model. The first is the software
//! rasterizer in `eew-viz`, which the tests use. Both consume the same command
//! list. The native map shows field qualifications as individual cell marks.
//!
//! Field geometry, measurements and qualification states come from the scene.
//! The native surface and its legend share the same dot and dash geometry.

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

/// Submit native cell interiors as tessellated quads with a single colour
/// at all four vertices. Separate antialias fringes around touching cells
/// would expose the background as a spurious grid at fractional zoom or DPI.
pub fn paint_surface(painter: &Painter, scene: &Scene) {
    paint_surface_map(painter, scene, 1.0);
}
pub(super) fn paint_surface_map(painter: &Painter, scene: &Scene, opacity: f32) {
    let mut mesh = egui::Mesh::default();
    // A field has one native grid. Its overlays are confined to their cell;
    // drawing them above the batched fills preserves the quality encodings.
    let mut after_first_cell = false;
    for command in scene.commands() {
        if let Command::FieldCell {
            x,
            y,
            width,
            height,
            colour,
            alpha,
            ..
        } = command
        {
            after_first_cell = true;
            let rect = Rect::from_min_size(Pos2::new(*x, *y), egui::vec2(*width, *height));
            if painter.clip_rect().intersects(rect) {
                mesh.add_colored_rect(rect, translucent(*colour, *alpha * opacity));
            }
        } else if !after_first_cell {
            paint_command(painter, command);
        }
    }
    if after_first_cell {
        painter.add(egui::Shape::mesh(mesh));
        for command in scene
            .commands()
            .iter()
            .skip_while(|c| !matches!(c, Command::FieldCell { .. }))
        {
            match command {
                Command::FieldCell { .. } => {}
                Command::Hatch {
                    x,
                    y,
                    width,
                    height,
                    rising,
                    ..
                } => {
                    let rect = Rect::from_min_size(Pos2::new(*x, *y), egui::vec2(*width, *height));
                    paint_cell_quality(painter, rect, *rising);
                }
                other => paint_command(painter, other),
            }
        }
    }
}

/// A square cell receives exactly the class already published on its native grid.
#[expect(
    clippy::cast_precision_loss,
    reason = "Published grid indices are converted to logical display pixels for the native mesh."
)]
pub(super) fn intensity(
    p: &Painter,
    projection: eew_viz::camera::DisplayTransform,
    f: &eew_products::source_intensity::SourceIntensityField,
    opacity: f32,
    edges: bool,
) {
    let grid = &f.input_prediction.config.grid;
    let bounds = projection.grid_content(grid);
    let (w, h) = projection.cell_size(grid);
    let mut mesh = egui::Mesh::default();
    let mut outlines = Vec::new();
    for (index, c) in f.cells.iter().enumerate() {
        let Some(mmi) = c.estimate.as_ref().filter(|v| v.value.is_finite()) else {
            continue;
        };
        let row = index / grid.columns() as usize;
        let col = index % grid.columns() as usize;
        let r = Rect::from_min_max(
            egui::pos2(bounds.x + col as f32 * w, bounds.y + row as f32 * h),
            egui::pos2(
                bounds.x + (col + 1) as f32 * w,
                bounds.y + (row + 1) as f32 * h,
            ),
        );
        if !p.clip_rect().intersects(r) {
            continue;
        }
        mesh.add_colored_rect(
            r,
            translucent(eew_viz::ramp::mmi_colour(mmi.value), opacity),
        );
        if edges && w.min(h) >= eew_viz::fields::CELL_BOUNDARY_MIN_PX {
            outlines.push(r);
        }
    }
    p.add(egui::Shape::mesh(mesh));
    for r in outlines {
        p.rect_stroke(
            r,
            0.,
            Stroke::new(0.7_f32, Color32::from_black_alpha(94)),
            egui::StrokeKind::Inside,
        );
    }
}
pub(super) fn source_target(p: &Painter, at: Pos2) {
    for (color, width) in [
        (Color32::from_rgb(244, 244, 229), 3.8_f32),
        (Color32::from_rgb(37, 75, 102), 1.45_f32),
    ] {
        p.circle_stroke(at, 4.3, Stroke::new(width, color));
        for dir in [
            egui::vec2(0., 1.),
            egui::vec2(0., -1.),
            egui::vec2(1., 0.),
            egui::vec2(-1., 0.),
        ] {
            p.line_segment([at + dir * 3., at + dir * 7.5], Stroke::new(width, color));
        }
    }
}

/// Paint one qualification inside the original cell. The marks use opposite
/// sides of the centre so both can be read without creating crossing lines.
/// The map legend uses this same geometry.
pub(super) fn paint_cell_quality(painter: &Painter, rect: Rect, extrapolated: bool) {
    let rect = rect.intersect(painter.clip_rect());
    if !rect.is_positive() {
        return;
    }
    let size = rect.width().min(rect.height());
    let x = rect.center().x;
    let y = rect.center().y;
    let offset = (size * 0.19).min(4.0);
    // At regional zoom the marks are tightly spaced. Restore contrast as
    // individual cells become large enough for detailed inspection.
    let ink = translucent(context_colours::LABEL, (size / 60.0).clamp(0.20, 0.65));
    if extrapolated {
        painter.circle_filled(Pos2::new(x - offset, y), (size * 0.078).min(1.4), ink);
    } else {
        let half = (size * 0.112).min(2.3);
        painter.line_segment(
            [
                Pos2::new(x + offset - half, y),
                Pos2::new(x + offset + half, y),
            ],
            Stroke::new((size * 0.092).min(1.35), ink),
        );
    }
}

/// An open ring and its authority label locate an external catalogue reference.
pub(super) fn catalogue_origin(painter: &Painter, point: Point, authority: &str) -> Option<Rect> {
    let anchor = position(point);
    if !painter.clip_rect().contains(anchor) {
        return None;
    }
    let ink = crate::theme::paint(eew_viz::tokens::neutral::TEXT_PRIMARY);
    let galley = painter.layout_no_wrap(
        format!("Reviewed epicentre · {authority}"),
        FontId::proportional(12.),
        ink,
    );
    let mark = Rect::from_center_size(anchor, egui::vec2(15., 15.));
    catalogue_mark(painter, anchor);
    let Some(rect) = catalogue_caption_rect(painter.clip_rect().shrink(4.), mark, galley.size())
    else {
        return Some(mark);
    };
    painter.rect_filled(
        rect.expand(3.0),
        2.0,
        crate::theme::paint(eew_viz::tokens::neutral::SURFACE_1),
    );
    painter.galley(rect.min, galley, ink);
    Some(rect.expand(4.).union(mark))
}

fn catalogue_caption_rect(clip: Rect, mark: Rect, size: egui::Vec2) -> Option<Rect> {
    if !clip.is_positive() || size.x > clip.width() || size.y > clip.height() {
        return None;
    }
    let aligned = egui::pos2(
        (mark.center().x - size.x / 2.).clamp(clip.left(), clip.right() - size.x),
        (mark.center().y - size.y / 2.).clamp(clip.top(), clip.bottom() - size.y),
    );
    [
        egui::pos2(mark.right() + 5., aligned.y),
        egui::pos2(mark.left() - size.x - 5., aligned.y),
        egui::pos2(aligned.x, mark.top() - size.y - 5.),
        egui::pos2(aligned.x, mark.bottom() + 5.),
    ]
    .into_iter()
    .map(|p| Rect::from_min_size(p, size))
    .find(|r| clip.contains_rect(*r))
}

pub(super) fn catalogue_mark(p: &Painter, at: Pos2) {
    let ink = crate::theme::paint(eew_viz::tokens::neutral::TEXT_PRIMARY);
    let back = crate::theme::paint(eew_viz::tokens::neutral::SURFACE_1);
    let corners = vec![
        at + egui::vec2(0., -6.),
        at + egui::vec2(6., 0.),
        at + egui::vec2(0., 6.),
        at + egui::vec2(-6., 0.),
    ];
    p.add(egui::Shape::convex_polygon(
        corners.clone(),
        back,
        Stroke::new(4_f32, back),
    ));
    p.add(egui::Shape::convex_polygon(
        corners,
        back,
        Stroke::new(1.6_f32, ink),
    ));
    p.circle_filled(at, 1.4, ink);
}
pub(super) fn station_motion_mark(
    p: &Painter,
    at: Pos2,
    available: bool,
    clipped: bool,
    selected: bool,
) {
    let r = Rect::from_center_size(at, egui::vec2(7.6, 7.6));
    let ink = crate::theme::paint(eew_viz::tokens::neutral::ACCENT);
    let casing = crate::theme::paint(eew_viz::tokens::neutral::CANVAS);
    let mut vertices = vec![r.left_top()];
    if clipped {
        vertices.extend([
            r.right_top() - egui::vec2(3., 0.),
            r.right_top() + egui::vec2(0., 3.),
        ]);
    } else {
        vertices.push(r.right_top());
    }
    vertices.extend([r.right_bottom(), r.left_bottom()]);
    p.add(egui::Shape::convex_polygon(
        vertices.clone(),
        casing,
        Stroke::new(3.6_f32, casing),
    ));
    p.add(egui::Shape::convex_polygon(
        vertices,
        if available { ink } else { casing },
        Stroke::new(1.35_f32, ink),
    ));
    if selected {
        p.rect_stroke(
            r.expand(3.),
            1.,
            Stroke::new(1.3_f32, ink),
            egui::StrokeKind::Outside,
        );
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
    paint_visible_context_labels(painter, labels, &[]);
}

pub fn paint_visible_context_labels(
    painter: &Painter,
    labels: &[ContextLabel],
    occupied: &[egui::Rect],
) {
    let font = FontId::new(CONTEXT_LABEL_FONT_PX, FontFamily::Monospace);
    for label in labels {
        let rect = egui::Rect::from_center_size(
            position(label.anchor),
            egui::vec2(label.bounds.width, label.bounds.height),
        );
        if !painter.clip_rect().contains_rect(rect) || occupied.iter().any(|r| r.intersects(rect)) {
            continue;
        }
        painter.text(
            position(label.anchor),
            Align2::CENTER_CENTER,
            &label.text,
            font.clone(),
            solid(context_colours::LABEL),
        );
    }
}

pub(super) fn paint_command(painter: &Painter, command: &Command) {
    match command {
        Command::FieldCell {
            x,
            y,
            width,
            height,
            colour,
            alpha,
            ..
        }
        | Command::FilledRect {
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
    let clip = clip.intersect(painter.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let painter = painter.with_clip_rect(clip);
    let stroke = Stroke::new(1.0_f32, translucent(colour, alpha));
    // Align the hatch phase across adjacent cells. Bound work by the visible
    // rectangle even when a single zoomed cell extends beyond the window.
    let (low, high) = if rising {
        (clip.left() + clip.top(), clip.right() + clip.bottom())
    } else {
        (clip.left() - clip.bottom(), clip.right() - clip.top())
    };
    let mut intercept = (low / pitch).ceil() * pitch;
    while intercept <= high {
        let x_at = |y| if rising { intercept - y } else { intercept + y };
        painter.line_segment(
            [
                Pos2::new(x_at(clip.top()), clip.top()),
                Pos2::new(x_at(clip.bottom()), clip.bottom()),
            ],
            stroke,
        );
        intercept += pitch;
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

#[cfg(test)]
mod catalogue_layout_tests {
    use super::*;
    #[test]
    fn origin_caption_fits_at_each_edge_and_preserves_the_marker() {
        let clip = Rect::from_min_size(egui::pos2(20., 10.), egui::vec2(240., 160.));
        for p in [
            egui::pos2(24., 12.),
            egui::pos2(255., 82.),
            clip.center(),
            egui::pos2(140., 166.),
        ] {
            let mark = Rect::from_center_size(p, egui::vec2(15., 15.));
            let r = catalogue_caption_rect(clip, mark, egui::vec2(150., 16.))
                .expect("room for an origin caption");
            assert!(clip.contains_rect(r));
            assert!(!r.expand(3.).intersects(mark));
            assert!(catalogue_caption_rect(clip, mark, egui::vec2(320., 16.)).is_none());
        }
    }
}
