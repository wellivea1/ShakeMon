//! Native console shell for experimental EEW replay and analysis.
//!
//! This is the application frame described by `planning/14` section 3.1: the
//! persistent claim boundary, the app bar, the three-column body, and the
//! transport bar, painted with the tokens and rhythm from `eew-viz`.
//!
//! Only the frame exists so far. Every panel states what it will hold rather
//! than showing placeholder data, because a console that displays invented
//! numbers is worse than one that admits it has none yet.

#![forbid(unsafe_code)]

mod paint;
mod scenario;

use eew_viz::{
    DISCLAIMER,
    layout::{Rect as VizRect, chrome, rhythm},
    ramp::Measure,
    tokens::{neutral, status},
};
use egui::{Color32, CornerRadius, FontFamily, FontId, RichText, Stroke, TextStyle};

/// Converts an `eew-viz` colour token into an egui colour.
///
/// The console never defines a colour of its own; every value on screen comes
/// from the token module, which is what keeps the legend and the map from
/// drifting apart.
const fn paint(colour: eew_viz::color::Rgb) -> Color32 {
    Color32::from_rgb(colour.r, colour.g, colour.b)
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([
                chrome::MAP_MIN_W + chrome::RAIL_COLLAPSED_W,
                chrome::MAP_MIN_H + chrome::DISCLAIMER_H + chrome::APP_BAR_H + chrome::TIMELINE_H,
            ])
            .with_title("EEW Console — experimental replay"),
        ..Default::default()
    };
    eframe::run_native(
        "eew-console",
        options,
        Box::new(|cc| {
            install_fonts(&cc.egui_ctx);
            apply_theme(&cc.egui_ctx);
            Ok(Box::new(Console::default()))
        }),
    )
}

/// Installs the bundled typefaces from `planning/14` section 4.
///
/// Both faces are bundled rather than taken from the system, so the console
/// looks the same on every machine and the numeric columns keep their tabular
/// figures. `default_fonts` is deliberately off in `Cargo.toml`: without this
/// function egui would have no font at all and every label would render blank,
/// which is exactly what happened before the console was first run on a
/// display.
fn install_fonts(ctx: &egui::Context) {
    use std::sync::Arc;

    let mut fonts = egui::FontDefinitions::empty();
    fonts.font_data.insert(
        "inter".to_owned(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../assets/fonts/Inter-Regular.ttf"
        ))),
    );
    fonts.font_data.insert(
        "jetbrains-mono".to_owned(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../assets/fonts/JetBrainsMono-Regular.ttf"
        ))),
    );
    fonts
        .families
        .insert(FontFamily::Proportional, vec!["inter".to_owned()]);
    fonts.families.insert(
        FontFamily::Monospace,
        // Inter is the fallback so a glyph missing from the mono face still
        // renders something rather than a blank.
        vec!["jetbrains-mono".to_owned(), "inter".to_owned()],
    );
    ctx.set_fonts(fonts);
}

/// Applies the Console palette and rhythm from `planning/14`.
fn apply_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();

    style.text_styles = [
        (
            TextStyle::Small,
            FontId::new(11.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(13.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Heading,
            FontId::new(18.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(12.0, FontFamily::Monospace),
        ),
    ]
    .into();

    let visuals = &mut style.visuals;
    visuals.dark_mode = true;
    visuals.panel_fill = paint(neutral::SURFACE_1);
    visuals.window_fill = paint(neutral::SURFACE_3);
    visuals.extreme_bg_color = paint(neutral::CANVAS);
    visuals.faint_bg_color = paint(neutral::SURFACE_2);
    visuals.override_text_color = Some(paint(neutral::TEXT_PRIMARY));
    visuals.selection.bg_fill = paint(neutral::SELECTION_BG);
    visuals.selection.stroke = Stroke::new(1.0_f32, paint(neutral::ACCENT));
    visuals.hyperlink_color = paint(neutral::ACCENT);

    // Small radii throughout: this is an instrument, not a consumer app.
    let radius = CornerRadius::same(3);
    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = radius;
        widget.bg_fill = paint(neutral::SURFACE_2);
        widget.weak_bg_fill = paint(neutral::SURFACE_2);
        widget.bg_stroke = Stroke::new(rhythm::HAIRLINE, paint(neutral::BORDER_STRONG));
        widget.fg_stroke = Stroke::new(1.0_f32, paint(neutral::TEXT_PRIMARY));
    }
    // Separators are hairlines, not borders.
    visuals.widgets.noninteractive.bg_stroke =
        Stroke::new(rhythm::HAIRLINE, paint(neutral::HAIRLINE));

    style.spacing.item_spacing = egui::vec2(rhythm::CONTROL_GAP, rhythm::CONTROL_GAP);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);

    ctx.set_style(style);
}

/// Console state.
struct Console {
    inspector_visible: bool,
    /// The bundled deterministic scenario. Built once: it is a fixture, not a
    /// live product stream.
    scenario: scenario::Bundled,
    /// Replay position in seconds.
    clock_s: f64,
    /// Whether the replay clock is advancing.
    playing: bool,
}

impl Default for Console {
    fn default() -> Self {
        Self {
            inspector_visible: true,
            scenario: scenario::Bundled::build(),
            clock_s: 0.0,
            playing: false,
        }
    }
}

/// A section header: quiet, uppercase, tracked. It labels; it does not shout.
fn section_header(ui: &mut egui::Ui, text: &str) {
    ui.add_space(rhythm::SECTION_GAP - rhythm::CONTROL_GAP);
    ui.label(
        RichText::new(text.to_uppercase())
            .size(11.0)
            .color(paint(neutral::TEXT_TERTIARY)),
    );
    ui.add_space(rhythm::LABEL_GAP);
}

/// A row stating a capability that does not exist yet.
///
/// Written as an explicit state rather than a blank space, so the console
/// reports honestly what it can and cannot currently show.
fn pending_row(ui: &mut egui::Ui, name: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(name).color(paint(neutral::TEXT_SECONDARY)));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new("not implemented")
                    .size(11.0)
                    .color(paint(neutral::TEXT_TERTIARY)),
            );
        });
    });
}

impl eframe::App for Console {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.playing {
            // Rendering advances the clock; it never advances a product.
            let step = f64::from(ctx.input(|input| input.stable_dt)).min(0.1);
            self.clock_s = (self.clock_s + step).min(scenario::DURATION_S);
            if self.clock_s >= scenario::DURATION_S {
                // Replay stops at the end. A silent restart would read as new
                // activity.
                self.playing = false;
            }
            ctx.request_repaint();
        }

        // Section 8.5: always visible, never dismissable.
        egui::TopBottomPanel::top("disclaimer")
            .exact_height(chrome::DISCLAIMER_H)
            .frame(
                egui::Frame::NONE
                    .fill(paint(status::WARN_DIM))
                    .inner_margin(egui::Margin::symmetric(rhythm::PANEL_PADDING_INSET, 0)),
            )
            .show(ctx, |ui| {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new(DISCLAIMER)
                            .size(11.0)
                            .color(paint(status::WARN)),
                    );
                });
            });

        egui::TopBottomPanel::top("app_bar")
            .exact_height(chrome::APP_BAR_H)
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::symmetric(rhythm::PANEL_PADDING_INSET, 0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(RichText::new(scenario::NAME).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new("REPLAY")
                                .size(11.0)
                                .color(paint(status::INFO)),
                        );
                    });
                });
            });

        egui::TopBottomPanel::bottom("timeline")
            .exact_height(chrome::TIMELINE_H)
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Reset").clicked() {
                        self.clock_s = 0.0;
                        self.playing = false;
                    }
                    let label = if self.playing { "Pause" } else { "Play" };
                    if ui.button(label).clicked() {
                        // Restarting from the end rewinds explicitly, so the
                        // clock never appears to jump backwards on its own.
                        if !self.playing && self.clock_s >= scenario::DURATION_S {
                            self.clock_s = 0.0;
                        }
                        self.playing = !self.playing;
                    }
                    for (caption, delta) in [
                        ("-1 s", -1.0),
                        ("-0.1 s", -0.1),
                        ("+0.1 s", 0.1),
                        ("+1 s", 1.0),
                    ] {
                        if ui.button(caption).clicked() {
                            self.playing = false;
                            self.clock_s = (self.clock_s + delta).clamp(0.0, scenario::DURATION_S);
                        }
                    }

                    ui.add_space(rhythm::SECTION_GAP);
                    ui.label(
                        RichText::new(eew_viz::format::replay_clock(self.clock_s))
                            .font(FontId::new(22.0, FontFamily::Monospace)),
                    );
                });

                ui.add_space(rhythm::LABEL_GAP);
                // Scrubbing pauses playback; releasing does not resume it.
                let scrubber = ui.add(
                    egui::Slider::new(&mut self.clock_s, 0.0..=scenario::DURATION_S)
                        .show_value(false),
                );
                if scrubber.dragged() {
                    self.playing = false;
                }

                ui.label(
                    RichText::new(
                        "Bundled deterministic scenario \u{b7} \
                         source prediction from a project-authored synthetic relation \
                         \u{b7} development-unqualified",
                    )
                    .size(11.0)
                    .color(paint(neutral::TEXT_TERTIARY)),
                );
            });

        egui::SidePanel::left("status_rail")
            .default_width(chrome::RAIL_W)
            .min_width(chrome::RAIL_MIN_W)
            .resizable(true)
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET)),
            )
            .show(ctx, |ui| {
                section_header(ui, "Pipeline");
                for stage in [
                    "Acquisition",
                    "Admission",
                    "Continuity",
                    "DSP",
                    "Detection",
                    "Association",
                    "Products",
                ] {
                    pending_row(ui, stage);
                }
                section_header(ui, "Events");
                ui.label(
                    RichText::new("No event hypotheses")
                        .size(12.0)
                        .color(paint(neutral::TEXT_TERTIARY)),
                );
            });

        if self.inspector_visible {
            egui::SidePanel::right("inspector")
                .default_width(chrome::INSPECTOR_W)
                .min_width(chrome::INSPECTOR_MIN_W)
                .resizable(true)
                .frame(
                    egui::Frame::NONE
                        .fill(paint(neutral::SURFACE_1))
                        .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET)),
                )
                .show(ctx, |ui| {
                    section_header(ui, "Target");
                    ui.label(
                        RichText::new("Hover the map to inspect a cell")
                            .size(12.0)
                            .color(paint(neutral::TEXT_TERTIARY)),
                    );
                });
        }

        // The map sits on canvas, one elevation level below the panels.
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(paint(neutral::CANVAS)))
            .show(ctx, |ui| {
                let available = ui.available_rect_before_wrap();
                let viewport = VizRect::new(
                    available.min.x,
                    available.min.y,
                    available.width(),
                    available.height(),
                );
                let scene = self.scenario.scene(viewport, self.clock_s, Measure::Pga);
                paint::paint_scene(ui.painter(), &scene);
            });
    }
}
