//! Shared widget vocabulary, `planning/14` sections 3.2 and 13.
//!
//! Every panel is built from the handful of components here rather than from
//! ad-hoc `ui` calls. That is what makes the separation system a system: a
//! rule like "a section header is followed by a hairline that runs to the
//! panel edge" holds because there is exactly one function that draws one, not
//! because each panel remembered to.
//!
//! No colour is chosen in this file. Every value comes from `eew_viz::tokens`.

use eew_viz::{
    color::Rgb,
    layout::rhythm,
    legend::{Domain, Swatch},
    tokens::{casing, neutral, status},
};
use egui::{Align, Color32, CornerRadius, FontFamily, FontId, Layout, Rect, RichText, Stroke, Ui};

/// Converts an `eew-viz` colour token into an egui colour.
///
/// The console never defines a colour of its own; every value on screen comes
/// from the token module, which is what keeps the legend and the map from
/// drifting apart.
pub const fn paint(colour: Rgb) -> Color32 {
    Color32::from_rgb(colour.r, colour.g, colour.b)
}

/// Converts a token colour at partial opacity.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the alpha is clamped to [0, 1] and scaled, so it lies in [0, 255]"
)]
pub fn translucent(colour: Rgb, alpha: f32) -> Color32 {
    let byte = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(colour.r, colour.g, colour.b, byte)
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

/// A section header: quiet uppercase text, then a hairline to the panel edge.
///
/// The rule is the point. It is the cheapest of the three separation
/// mechanisms and the one the prior prototype lacked entirely, which is most
/// of why its panels read as an undifferentiated list.
pub fn section(ui: &mut Ui, text: &str) {
    ui.add_space(rhythm::SECTION_GAP - rhythm::CONTROL_GAP);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(text)
                .size(14.0)
                .strong()
                .color(paint(neutral::TEXT_PRIMARY)),
        );
        let available = ui.available_width();
        if available > rhythm::CONTROL_GAP {
            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(available, rhythm::HAIRLINE),
                egui::Sense::hover(),
            );
            let y = rect.center().y;
            ui.painter().line_segment(
                [
                    egui::pos2(rect.left() + rhythm::LABEL_GAP, y),
                    egui::pos2(rect.right(), y),
                ],
                Stroke::new(rhythm::HAIRLINE, paint(neutral::HAIRLINE)),
            );
        }
    });
    ui.add_space(rhythm::LABEL_GAP);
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

/// A small uppercase state chip.
///
/// Chips carry the console's qualifications — `development unqualified`,
/// `no warning capability`, `review only`, `extrapolated`, `not produced` — and
/// they are painted rather than built from a widget, which means they emit no
/// accessibility node of their own. Every one of them was invisible to
/// assistive technology until this function declared one: the states a reader
/// must not miss were exactly the states a screen reader could not reach.
pub fn chip(ui: &mut Ui, text: &str, tone: Tone) {
    let (foreground, background) = tone.colours();
    let galley = ui.painter().layout_no_wrap(
        text.to_uppercase(),
        FontId::new(CHIP_PT, FontFamily::Proportional),
        paint(foreground),
    );
    let padding = egui::vec2(6.0, 3.0);
    let (rect, response) =
        ui.allocate_exact_size(galley.size() + padding * 2.0, egui::Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Label,
            true,
            format!("{}: {text}", tone.word()),
        )
    });
    ui.painter()
        .rect_filled(rect, CornerRadius::same(2), paint(background));
    ui.painter()
        .galley(rect.min + padding, galley, paint(foreground));
}

/// Chip text size.
const CHIP_PT: f32 = 10.0;

/// Runs `contents` inside a bordered group box one elevation above the panel.
pub fn card<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::NONE
        .fill(paint(neutral::SURFACE_2))
        .stroke(Stroke::new(rhythm::HAIRLINE, paint(neutral::HAIRLINE)))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET - 2))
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
/// hatches use the painted pitch.
pub fn swatch(ui: &mut Ui, swatch: &Swatch) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(SWATCH_W, SWATCH_H), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    match swatch {
        Swatch::SourcePoint => {
            let centre = eew_viz::raster::Point::new(rect.center().x, rect.center().y);
            let points =
                eew_viz::marks::source_star_points(centre, eew_viz::marks::SOURCE_POINT_RADIUS_PX)
                    .into_iter()
                    .map(|point| egui::pos2(point.x, point.y))
                    .collect::<Vec<_>>();
            painter.add(egui::Shape::line(
                points.clone(),
                egui::Stroke::new(
                    eew_viz::tokens::casing::UNDER_STROKE_PX,
                    paint(neutral::CANVAS),
                ),
            ));
            painter.add(egui::Shape::line(
                points,
                egui::Stroke::new(
                    eew_viz::tokens::casing::STROKE_PX,
                    paint(neutral::TEXT_PRIMARY),
                ),
            ));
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
        Swatch::Hatch {
            colour,
            rising,
            pitch,
            alpha,
        } => {
            painter.rect_filled(rect, 1.0, paint(neutral::SURFACE_3));
            let stroke = Stroke::new(1.0_f32, translucent(*colour, *alpha));
            let span = rect.width() + rect.height();
            let mut offset = 0.0_f32;
            while offset <= span {
                let (start, end) = if *rising {
                    (
                        egui::pos2(rect.left() + offset - rect.height(), rect.bottom()),
                        egui::pos2(rect.left() + offset, rect.top()),
                    )
                } else {
                    (
                        egui::pos2(rect.left() + offset - rect.height(), rect.top()),
                        egui::pos2(rect.left() + offset, rect.bottom()),
                    )
                };
                painter.line_segment([start, end], stroke);
                offset += *pitch;
            }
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
    let Swatch::Ramp { stops } = swatch else {
        return;
    };
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 12.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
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
