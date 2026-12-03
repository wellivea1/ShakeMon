//! Native control surfaces, type, measurement rows, and scientific legend keys.

use eew_viz::{
    color::Rgb,
    layout::rhythm,
    legend::{Domain, Swatch},
    tokens::{casing, neutral, status},
};
use egui::{Align, Color32, FontFamily, FontId, Layout, Rect, RichText, Stroke, Ui};

// Painter-only helpers and the egui style share the active window palette.
// The frame sets it before drawing. Scientific ramps bypass the chrome colours.
thread_local! { static NIGHT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
pub(super) fn select_palette(night: bool) {
    NIGHT.set(night);
}
pub(super) fn composited_ink(base: Color32, overlay: Rgb, alpha: f32) -> Color32 {
    let relative = |under: u8, over: u8| {
        let c = (f32::from(under) * (1. - alpha) + f32::from(over) * alpha) / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let light = 0.2126 * relative(base.r(), overlay.r)
        + 0.7152 * relative(base.g(), overlay.g)
        + 0.0722 * relative(base.b(), overlay.b);
    if light > 0.179 {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}
pub fn paint(colour: Rgb) -> Color32 {
    let night = NIGHT.get();
    let role = match (colour.r, colour.g, colour.b) {
        (12, 15, 20) => Some(([247, 248, 242], [20, 31, 33])),
        (18, 22, 29) => Some(([231, 236, 230], [29, 42, 44])),
        (26, 32, 43) => Some(([222, 229, 222], [39, 54, 55])),
        (36, 44, 58) => Some(([245, 247, 240], [42, 58, 59])),
        (42, 50, 63) => Some(([192, 204, 195], [59, 75, 75])),
        (61, 71, 87) => Some(([153, 170, 160], [76, 94, 91])),
        (233, 237, 242) => Some(([32, 53, 46], [232, 239, 231])),
        (168, 178, 191) => Some(([68, 89, 78], [180, 197, 188])),
        (108, 118, 132) => Some(([86, 108, 94], [153, 173, 165])),
        (73, 82, 95) => Some(([107, 121, 111], [107, 121, 111])),
        (108, 182, 255) => Some(([27, 91, 89], [157, 215, 192])),
        (23, 50, 82) => Some(([205, 225, 214], [44, 77, 73])),
        (227, 190, 106) => Some(([119, 75, 21], [227, 190, 106])),
        (239, 98, 112) => Some(([154, 47, 52], [239, 98, 112])),
        (65, 190, 132) => Some(([31, 102, 72], [100, 209, 164])),
        (41, 33, 18) => Some(([241, 225, 196], [41, 33, 18])),
        (43, 21, 26) => Some(([240, 218, 213], [43, 21, 26])),
        (15, 36, 27) => Some(([217, 235, 217], [15, 36, 27])),
        (20, 38, 60) => Some(([212, 231, 222], [20, 38, 60])),
        _ => None,
    };
    let rgb = role.map_or([colour.r, colour.g, colour.b], |(day, dark)| {
        if night { dark } else { day }
    });
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}
/// Converts a token colour at partial opacity.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the alpha is clamped to [0, 1] and scaled, so it lies in [0, 255]"
)]
pub fn translucent(colour: Rgb, alpha: f32) -> Color32 {
    let byte = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    let rgb = paint(colour);
    Color32::from_rgba_unmultiplied(rgb.r(), rgb.g(), rgb.b(), byte)
}

/// Body text size.
pub const BODY_PT: f32 = 13.0;
/// Small text, used for labels and notes.
pub const SMALL_PT: f32 = 11.0;

/// Caption size, for the label above a standing value.
///
/// One step below small. A caption competing with its own value for weight is
/// a caption a reader keeps re-reading; this is deliberately quiet enough to
/// fall away once its position is learned.
pub const CAPTION_PT: f32 = 10.5;
/// Monospace size for values in columns.
pub const MONO_PT: f32 = 12.0;
/// Width reserved for a value column, section 2.6.
///
/// Fixed so a value changing from `—` to `1013.4` cannot reflow the row.
pub const VALUE_COL_W: f32 = 96.0;

/// Property-sheet group with a single horizontal divider.
pub fn section(ui: &mut Ui, text: &str) {
    ui.add_space(4.);
    ui.separator();
    ui.label(
        RichText::new(text)
            .strong()
            .size(12.5)
            .color(paint(neutral::TEXT_PRIMARY)),
    );
}
/// A label-and-value row with a reserved value column.
pub fn field(ui: &mut Ui, label: &str, value: &str) {
    field_coloured(ui, label, value, neutral::TEXT_PRIMARY);
}

/// A value that must remain readable without hovering in a narrow inspector.
pub fn stacked_field(ui: &mut Ui, label: &str, value: &str) {
    ui.label(
        RichText::new(label)
            .size(SMALL_PT)
            .color(paint(neutral::TEXT_SECONDARY)),
    );
    ui.add(
        egui::Label::new(
            RichText::new(value)
                .font(FontId::new(MONO_PT, FontFamily::Monospace))
                .color(paint(neutral::TEXT_PRIMARY)),
        )
        .wrap(),
    );
    ui.add_space(rhythm::LABEL_GAP);
}

/// A label-and-value row whose value carries a state colour.
///
/// The value truncates rather than overflowing. Section 2.6 forbids layout
/// shift, and a value wider than its column does not push the row wider — it
/// draws over the label beside it, which is how `synthetic_reference_attenuation_v1`
/// came to sit on top of the word "Model". The full text stays reachable on
/// hover, so truncating loses nothing.
pub fn field_coloured(ui: &mut Ui, label: &str, value: &str, colour: Rgb) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(label)
                .size(SMALL_PT)
                .color(paint(neutral::TEXT_SECONDARY)),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let width = ui
                .available_width()
                .min(VALUE_COL_W.max(ui.available_width() * 0.62));
            let response = ui.add_sized(
                egui::vec2(width, ui.spacing().interact_size.y),
                egui::Label::new(
                    RichText::new(value)
                        .font(FontId::new(MONO_PT, FontFamily::Monospace))
                        .color(paint(colour)),
                )
                .halign(Align::RIGHT)
                .truncate(),
            );
            if response.is_pointer_button_down_on() || response.hovered() {
                response.on_hover_text(value);
            }
        });
    });
}

/// Fixed-position tab row; its selection is local to this instance of the workspace.
pub(super) fn tabs(ui: &mut Ui, id: &str, labels: &[&str]) -> usize {
    let key = ui.make_persistent_id(id);
    let mut selected = ui
        .data(|d| d.get_temp::<usize>(key))
        .unwrap_or(0)
        .min(labels.len().saturating_sub(1));
    ui.horizontal_wrapped(|ui| {
        for (index, label) in labels.iter().enumerate() {
            ui.selectable_value(&mut selected, index, *label);
        }
    });
    ui.data_mut(|d| d.insert_temp(key, selected));
    ui.separator();
    selected
}
/// A de-emphasised note line.
pub fn note(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(SMALL_PT)
            .color(paint(neutral::TEXT_TERTIARY)),
    );
}

/// What a chip is reporting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Healthy or confirmed.
    Ok,
    /// Degraded, provisional, or unqualified.
    Warn,
    /// Failed or prohibited.
    Fail,
    /// Neutral notice.
    Info,
    /// No state, just a label.
    Quiet,
}

impl Tone {
    const fn colours(self) -> (Rgb, Rgb) {
        match self {
            Self::Ok => (status::OK, status::OK_DIM),
            Self::Warn => (status::WARN, status::WARN_DIM),
            Self::Fail => (status::FAIL, status::FAIL_DIM),
            Self::Info => (status::INFO, status::INFO_DIM),
            Self::Quiet => (neutral::TEXT_SECONDARY, neutral::SURFACE_2),
        }
    }

    /// The word a reader who cannot see the colour needs instead.
    ///
    /// A chip's tone is carried by its colour, and colour alone is not an
    /// encoding (§2.4). The word goes into the chip's accessible name so the
    /// distinction survives for a screen reader exactly as the dash carries the
    /// phase distinction for a reader without colour.
    const fn word(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warning",
            Self::Fail => "failure",
            Self::Info => "notice",
            Self::Quiet => "state",
        }
    }
}

/// Status has a text label and a small colored rule. Long reasons wrap at pane width.
pub fn chip(ui: &mut Ui, text: &str, tone: Tone) {
    let (ink, _) = tone.colours();
    let result = ui.horizontal_wrapped(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(2., 12.), egui::Sense::hover());
        ui.painter().rect_filled(rect, 0., paint(ink));
        ui.label(RichText::new(text).size(11.5).color(paint(ink)))
    });
    result.inner.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Label,
            true,
            format!("{}: {text}", tone.word()),
        )
    });
}

/// Records align to the pane edge. A divider separates subsequent records.
pub fn card<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(4, 3))
        .show(ui, contents)
        .inner
}
/// Height reserved for a legend swatch.
pub const SWATCH_H: f32 = 14.0;
/// Width reserved for a legend swatch.
pub const SWATCH_W: f32 = 34.0;

/// Draws one legend key with the same primitives the map uses.
///
/// A swatch drawn by a different code path than the map is a picture of the
/// map rather than a key to it, so each arm here mirrors the corresponding
/// renderer call: the ramp is sampled, the phase strokes are cased, the
/// field qualifications use the native cell symbols.
pub fn swatch(ui: &mut Ui, swatch: &Swatch) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(SWATCH_W, SWATCH_H), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    match swatch {
        Swatch::SourcePoint => {
            crate::paint::source_target(ui.painter(), rect.center());
        }
        Swatch::Ramp { stops } => {
            // Total conversions throughout: a ramp long enough to lose f32
            // precision is not a legend, so the count is narrowed rather than
            // cast, and a malformed one draws a single block instead of
            // dividing by zero.
            let count = u16::try_from(stops.len()).unwrap_or(u16::MAX).max(1);
            let step = rect.width() / f32::from(count);
            for (index, stop) in stops.iter().enumerate() {
                let offset = f32::from(u16::try_from(index).unwrap_or(u16::MAX)) * step;
                painter.rect_filled(
                    Rect::from_min_size(
                        egui::pos2(rect.left() + offset, rect.top()),
                        egui::vec2(step + 0.5, rect.height()),
                    ),
                    0.0,
                    paint(*stop),
                );
            }
        }
        Swatch::Fill { colour } => {
            painter.rect_filled(rect, 1.0, paint(*colour));
            painter.rect_stroke(
                rect,
                1.0,
                Stroke::new(rhythm::HAIRLINE, paint(neutral::HAIRLINE)),
                egui::StrokeKind::Inside,
            );
        }
        Swatch::Wash { colour, alpha } => {
            painter.rect_filled(rect, 1.0, paint(neutral::CANVAS));
            painter.rect_filled(rect, 1.0, translucent(*colour, *alpha));
        }
        Swatch::Line {
            colour,
            dash,
            cased,
            width,
        } => {
            let y = rect.center().y;
            let ends = [
                egui::pos2(rect.left() + 1.0, y),
                egui::pos2(rect.right() - 1.0, y),
            ];
            if *cased {
                painter.line_segment(
                    ends,
                    Stroke::new(casing::UNDER_STROKE_PX, paint(neutral::CANVAS)),
                );
            }
            if let Some([on, off]) = dash {
                let mut x = ends[0].x;
                while x < ends[1].x {
                    let end = (x + on).min(ends[1].x);
                    painter.line_segment(
                        [egui::pos2(x, y), egui::pos2(end, y)],
                        Stroke::new(*width, paint(*colour)),
                    );
                    x = end + off;
                }
            } else {
                painter.line_segment(ends, Stroke::new(*width, paint(*colour)));
            }
        }
        Swatch::Hatch { rising, .. } => {
            painter.rect_filled(rect, 1.0, paint(neutral::SURFACE_3));
            crate::paint::paint_cell_quality(&painter, rect, *rising);
        }
        Swatch::Disc { colour, radius } => {
            let centre = rect.center();
            painter.circle_filled(centre, radius + 1.5, paint(neutral::CANVAS));
            painter.circle_filled(centre, *radius, paint(*colour));
        }
        Swatch::Patch {
            colour,
            alpha,
            half,
        } => {
            let centre = rect.center();
            painter.rect_filled(
                Rect::from_center_size(centre, egui::vec2(half * 2.0, half * 2.0)),
                0.0,
                translucent(*colour, *alpha),
            );
        }
    }
}

/// Draws a ramp across the full panel width, with its domain endpoints.
///
/// The endpoints are the ones the legend reports, which are the fixed display
/// domain from `planning/14` section 5.4. They are printed under the bar rather
/// than in prose because a scale without stated ends is not a scale.
pub fn wide_ramp(ui: &mut Ui, swatch: &Swatch, domain: Option<&Domain>) {
    wide_ramp_over(ui, swatch, domain, Color32::TRANSPARENT, 1.);
}
pub(super) fn wide_ramp_over(
    ui: &mut Ui,
    swatch: &Swatch,
    domain: Option<&Domain>,
    back: Color32,
    opacity: f32,
) {
    let Swatch::Ramp { stops } = swatch else {
        return;
    };
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 12.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0., back);
    let count = u16::try_from(stops.len()).unwrap_or(u16::MAX).max(1);
    let step = rect.width() / f32::from(count);
    for (index, stop) in stops.iter().enumerate() {
        let offset = f32::from(u16::try_from(index).unwrap_or(u16::MAX)) * step;
        painter.rect_filled(
            Rect::from_min_size(
                egui::pos2(rect.left() + offset, rect.top()),
                egui::vec2(step + 0.5, rect.height()),
            ),
            0.0,
            translucent(*stop, opacity),
        );
    }
    painter.rect_stroke(
        rect,
        1.0,
        Stroke::new(rhythm::HAIRLINE, paint(neutral::HAIRLINE)),
        egui::StrokeKind::Inside,
    );

    if let Some(domain) = domain {
        let width = ui.available_width();
        ui.allocate_ui_with_layout(
            egui::vec2(width, 14.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(
                    RichText::new(number(domain.low))
                        .font(FontId::new(10.0, FontFamily::Monospace))
                        .color(paint(neutral::TEXT_SECONDARY)),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{} {}", number(domain.high), domain.units))
                            .font(FontId::new(10.0, FontFamily::Monospace))
                            .color(paint(neutral::TEXT_SECONDARY)),
                    );
                });
            },
        );
    }
}

/// Formats a domain endpoint without trailing zeros.
fn number(value: f64) -> String {
    if (value - value.round()).abs() < 1e-9 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

/// Draws a horizontal hairline across the available width.
/// How much a button stands out, in the alert visual language (the GPT 6.2
/// Astra reference boards, refined in the alert sketch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emphasis {
    /// A surface with a 1 px edge: every ordinary action.
    Plain,
    /// A 2 px ink outline, bold: the one way forward on a surface.
    Strong,
}

/// The focus ring colour of the alert visual language.
pub fn focus_ring() -> Color32 {
    if NIGHT.get() {
        Color32::from_rgb(0x5F, 0xD3, 0xE6)
    } else {
        Color32::from_rgb(0x0B, 0x72, 0x85)
    }
}

/// A button in the alert visual language: 6 px corners, a hover tint and a
/// 2 px focus ring. Plain buttons are 30 px tall unless `size` asks for more;
/// strong ones are 38 px. A selected toggle, not a button, is what fills with
/// the accent.
pub fn button(
    ui: &mut Ui,
    label: &str,
    emphasis: Emphasis,
    size: egui::Vec2,
    enabled: bool,
) -> egui::Response {
    let ink = paint(neutral::TEXT_PRIMARY);
    let (text, fill, stroke, height) = match emphasis {
        Emphasis::Plain => (
            RichText::new(label).size(12.5).color(ink),
            paint(neutral::SURFACE_1),
            Stroke::new(1_f32, paint(neutral::HAIRLINE)),
            30_f32,
        ),
        Emphasis::Strong => (
            RichText::new(label).size(13.).strong().color(ink),
            Color32::TRANSPARENT,
            Stroke::new(2_f32, ink),
            38_f32,
        ),
    };
    let response = ui
        .scope(|ui| {
            ui.spacing_mut().button_padding = egui::vec2(12., 7.);
            ui.add_enabled(
                enabled,
                egui::Button::new(text)
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(6)
                    .min_size(egui::vec2(size.x, size.y.max(height))),
            )
        })
        .inner;
    if response.hovered() && enabled {
        ui.painter()
            .rect_filled(response.rect, 6, translucent(neutral::TEXT_PRIMARY, 0.07));
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect.expand(2.),
            8,
            Stroke::new(2_f32, focus_ring()),
            egui::StrokeKind::Outside,
        );
    }
    response
}

/// A square plain button with a drawn cross, named `name` for screen readers.
pub fn close_button(ui: &mut Ui, name: &str) -> egui::Response {
    let response = button(ui, "", Emphasis::Plain, egui::vec2(30., 30.), true);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
    let c = response.rect.center();
    let pen = Stroke::new(1.8_f32, paint(neutral::TEXT_PRIMARY));
    let s = 5.;
    ui.painter()
        .line_segment([c + egui::vec2(-s, -s), c + egui::vec2(s, s)], pen);
    ui.painter()
        .line_segment([c + egui::vec2(s, -s), c + egui::vec2(-s, s)], pen);
    response
}

pub fn rule(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), rhythm::HAIRLINE),
        egui::Sense::hover(),
    );
    ui.painter().line_segment(
        [
            egui::pos2(rect.left(), rect.center().y),
            egui::pos2(rect.right(), rect.center().y),
        ],
        Stroke::new(rhythm::HAIRLINE, paint(neutral::HAIRLINE)),
    );
}

/// Names overflowing text for keyboard navigation and keeps focus visible.
pub fn keyboard_scroll<R>(
    ui: &mut egui::Ui,
    values: &mut egui::scroll_area::ScrollAreaOutput<R>,
    label: &str,
) {
    if values.content_size.y > values.inner_rect.height() {
        let focus = ui.interact(
            values.inner_rect,
            values.id.with("keyboard"),
            egui::Sense::focusable_noninteractive(),
        );
        focus.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Panel,
                true,
                format!("{label}; use arrow keys or Page Up and Page Down to scroll"),
            )
        });
        if focus.has_focus() {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    focus.id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
            ui.painter().rect_stroke(
                values.inner_rect,
                0.0,
                ui.visuals().selection.stroke,
                egui::StrokeKind::Inside,
            );
            let delta = ui.input_mut(|input| {
                let mut delta = 0.0;
                let step = ui
                    .spacing()
                    .interact_size
                    .y
                    .min(values.inner_rect.height() / 2.0);
                for (key, distance) in [
                    (egui::Key::ArrowDown, step),
                    (egui::Key::ArrowUp, -step),
                    (egui::Key::PageDown, values.inner_rect.height()),
                    (egui::Key::PageUp, -values.inner_rect.height()),
                ] {
                    if input.consume_key(egui::Modifiers::NONE, key) {
                        delta += distance;
                    }
                }
                delta
            });
            if delta != 0.0 {
                values.state.offset.y = (values.state.offset.y + delta)
                    .clamp(0.0, values.content_size.y - values.inner_rect.height());
                values.state.store(ui.ctx(), values.id);
                ui.ctx().request_repaint();
            }
        }
    }
}
