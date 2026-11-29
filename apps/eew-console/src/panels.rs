//! The console's panels, `planning/14` sections 6.4, 8.1, 8.2, and 9.
//!
//! Each panel here renders a model built in `eew-viz` — the legend from
//! `legend::legend`, the inspector from `inspect::probe`, the shortcut overlay
//! from `keymap::BINDINGS`. Nothing in this file decides what is true; it
//! decides where things sit. That split is what lets the rules be tested
//! headlessly while the pixels are reviewed on a display.

use crate::{
    client::{BackendView, Connection},
    glyphs,
    projection::Projected,
    theme::{self, Tone, chip, field, field_coloured, note, paint, rule, section, swatch},
};
use eew_backend::{ClockQuality, LatencyBasis, LinkState, SourceKind};
use eew_products::ground_motion::{CellQuality, ProductKind};
use eew_viz::{
    camera::DisplayTransform,
    chrome::{SCALE_TICK_PX, ScaleBar, bounds_graticule_lines},
    color::Rgb,
    format,
    inspect::{CellValue, Inspection, ProductRow, StationRow, compass},
    keymap::{Action, Group, bindings_in},
    layers::{Basis, Layer, LayerSet},
    layout::rhythm,
    legend::Legend,
    ramp::Measure,
    tokens::{neutral, status},
};
use egui::{Align, FontFamily, FontId, Layout, RichText, Ui};

/// Width of one standing metric in the application bar.
///
/// A vertical child inside a right-to-left row otherwise claims the whole
/// remaining row before laying its labels out. The first metric then starts at
/// the left edge while every later metric is squeezed into the same few
/// pixels. A fixed column is both the visual alignment rule and the bound that
/// prevents that greedy allocation.
const APP_BAR_METRIC_W: f32 = 84.0;
/// Requested height of the caption-over-value stack inside the compact bar.
/// Text metrics may expand it by one point, still inside the 34-point shell.
const APP_BAR_METRIC_H: f32 = 28.0;

/// Width reserved for the functional map-control stack.
pub const MAP_CONTROLS_W: f32 = 46.0;
/// Height reserved for north, zoom, and fit controls.
pub const MAP_CONTROLS_H: f32 = 160.0;
/// Preferred width of the always-visible dominant-surface key.
pub const MAP_SURFACE_KEY_W: f32 = 312.0;
/// Minimum height for identity plus the dominant-surface key; wrapped text expands it.
pub const MAP_SURFACE_KEY_H: f32 = 90.0;

/// Renders the layer control, section 6.4.
///
/// Each row carries the layer's basis under its name. That subtitle is the
/// reason this is a list of rows rather than a strip of checkboxes: a control
/// that says only "P-wave field" invites the reader to treat a modelled curve
/// and a measured value as the same class of claim, and the two are not.
pub fn layers(ui: &mut Ui, set: &mut LayerSet, dominant: Option<ProductKind>) {
    for layer in Layer::all() {
        let mut on = set.is_on(layer);
        let basis = match (layer, dominant) {
            (Layer::Field, Some(dominant)) => Basis::for_product(dominant),
            // No product has been published, so the field row states no basis
            // for one. Naming a basis here would describe a claim the console
            // has not been sent.
            (Layer::Field, None) => Basis::Modelled,
            _ => layer.basis(),
        };

        let response = ui
            .horizontal(|ui| {
                // The hue the layer paints, as a leading mark, so the row and
                // the map agree before the reader reaches the legend.
                let (mark, _) = ui.allocate_exact_size(egui::vec2(3.0, 26.0), egui::Sense::hover());
                if let Some(hue) = layer.hue() {
                    ui.painter().rect_filled(
                        mark,
                        0.0,
                        theme::translucent(hue.colour(), if on { 1.0 } else { 0.35 }),
                    );
                }
                ui.add_space(rhythm::LABEL_GAP);

                // The box carries the layer's name even though the name is
                // also drawn beside it. An empty label here made every one of
                // these announce as "checkbox" with nothing to identify it,
                // which is the same defect as a map with no legend.
                let box_response = ui.checkbox(&mut on, "");
                box_response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Checkbox,
                        true,
                        on,
                        format!("{} \u{2014} {}", layer.label(), basis.label()),
                    )
                });
                let toggled = box_response.changed();
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(
                        RichText::new(layer.label())
                            .size(theme::BODY_PT)
                            .color(paint(if on {
                                neutral::TEXT_PRIMARY
                            } else {
                                neutral::TEXT_DISABLED
                            })),
                    );
                    note(ui, basis.label());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(key) = layer.shortcut() {
                        note(ui, &key.to_string());
                    }
                });
                toggled
            })
            .inner;

        if response {
            set.set(layer, on);
        }
        ui.add_space(2.0);
    }
}

/// Persistent path-free status for the optional offline cartographic plane.
pub fn context_status(ui: &mut Ui, text: &str, unavailable: bool) {
    ui.label(
        RichText::new(text)
            .size(theme::SMALL_PT)
            .color(paint(if unavailable {
                status::WARN
            } else {
                neutral::TEXT_SECONDARY
            })),
    );
}

/// Persistent map attribution/status with a contrast-stable canvas backing.
pub fn context_map_status(ui: &mut Ui, text: &str, unavailable: bool) {
    egui::Frame::NONE
        .fill(theme::translucent(neutral::CANVAS, 0.78))
        .corner_radius(egui::CornerRadius::same(2))
        .inner_margin(egui::Margin::symmetric(5, 2))
        .show(ui, |ui| context_status(ui, text, unavailable));
}

/// Persistent camera/follow state with the same contrast-stable map backing.
pub fn camera_map_status(ui: &mut Ui, text: &str, limited_or_refused: bool) {
    egui::Frame::NONE
        .fill(theme::translucent(neutral::CANVAS, 0.78))
        .corner_radius(egui::CornerRadius::same(2))
        .inner_margin(egui::Margin::symmetric(5, 2))
        .show(ui, |ui| context_status(ui, text, limited_or_refused));
}

/// Keeps the experimental label visible and overflowing notices below map controls.
pub fn map_notices(
    ui: &mut Ui,
    chrome: egui::Rect,
    occupied_bottom: f32,
    contents: impl FnOnce(&mut Ui),
) -> egui::scroll_area::ScrollAreaOutput<()> {
    let footer = ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(chrome)
            .layout(Layout::bottom_up(Align::LEFT)),
        watermark,
    );
    let bottom = footer.response.rect.top() - rhythm::CONTROL_GAP;
    let top = (occupied_bottom + rhythm::CONTROL_GAP).min(bottom);
    let height_id = ui.id().with("map-notice-content-height");
    let measured_height = ui.data(|data| data.get_temp::<f32>(height_id));
    let height = measured_height.unwrap_or(bottom - top).min(bottom - top);
    let notices = egui::Rect::from_min_max(
        egui::pos2(chrome.left(), bottom - height),
        egui::pos2(chrome.right(), bottom),
    );
    let output = ui
        .scope_builder(
            egui::UiBuilder::new()
                .max_rect(notices)
                .layout(Layout::top_down(Align::LEFT)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(notices));
                let mut output = egui::ScrollArea::vertical()
                    .id_salt("map-notices")
                    .min_scrolled_height(0.0)
                    .max_height(notices.height())
                    .auto_shrink([false, true])
                    .show(ui, contents);
                theme::keyboard_scroll(ui, &mut output, "Map notices");
                output
            },
        )
        .inner;
    if measured_height != Some(output.content_size.y) {
        ui.data_mut(|data| data.insert_temp(height_id, output.content_size.y));
        ui.ctx().request_repaint();
    }
    output
}

/// States station products the map is holding but cannot place.
///
/// The map is right to draw nothing for a detection whose station has no
/// authoritative geometry -- planning 16 and the campaign's own rule allow a
/// station mark only when the geometry is authoritative, and a synthetic
/// coordinate would be a fabricated observation. But drawing nothing and saying
/// nothing are different: a reader looking at candidates in the Products view
/// and an empty map cannot tell "the map is missing these" from "these cannot
/// be placed", and the first reading makes the console look broken while the
/// second is the truth.
pub fn unplaced_products_status(ui: &mut Ui, detections: usize, picks: usize) {
    if detections == 0 && picks == 0 {
        return;
    }
    let text = format!(
        "{detections} DETECTION(S) \u{b7} {picks} PICK(S) UNPLACED \u{b7} NO AUTHORITATIVE \
         STATION GEOMETRY"
    );
    egui::Frame::NONE
        .fill(theme::translucent(neutral::CANVAS, 0.78))
        .corner_radius(egui::CornerRadius::same(2))
        .inner_margin(egui::Margin::symmetric(5, 2))
        .show(ui, |ui| context_status(ui, &text, true));
}

/// A standing quantity: its caption above, its value below.
///
/// The shape the reference designs use for numbers that are always on screen —
/// latency, station counts, a clock. Stacking is what makes them readable at a
/// glance: the caption names the quantity once, and after the first look a
/// reader is scanning values in a fixed position rather than re-reading labels.
///
/// The value is monospace so a changing number does not reflow the ones beside
/// it. A metric whose value jitters horizontally is one a reader has to
/// re-find every time it updates.
#[must_use = "the metric column rectangle is useful when verifying bar layout"]
pub fn app_bar_metric(ui: &mut Ui, caption: &str, value: &str, tone: Option<Rgb>) -> egui::Rect {
    ui.allocate_ui_with_layout(
        egui::vec2(APP_BAR_METRIC_W, APP_BAR_METRIC_H),
        Layout::top_down(Align::LEFT),
        |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.add(
                egui::Label::new(
                    RichText::new(caption.to_uppercase())
                        .size(theme::CAPTION_PT)
                        .color(paint(neutral::TEXT_TERTIARY)),
                )
                .wrap_mode(egui::TextWrapMode::Extend),
            );
            ui.label(
                RichText::new(value)
                    .font(FontId::new(theme::MONO_PT, FontFamily::Monospace))
                    .color(paint(tone.unwrap_or(neutral::TEXT_PRIMARY))),
            );
        },
    )
    .response
    .rect
}

/// The product identity, over what it is currently doing.
///
/// Two lines rather than one, as the references put the console's name over a
/// subtitle. The second line is the mode, not a tagline: a reader who looks up
/// at the top of the window should learn what this console is showing them,
/// and "experimental replay" is the single most important thing about it.
pub fn app_bar_identity(ui: &mut Ui, name: &str, mode: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.label(
            RichText::new(name)
                .size(21.0)
                .strong()
                .color(paint(neutral::TEXT_PRIMARY)),
        );
        ui.label(
            RichText::new(mode.to_uppercase())
                .size(theme::CAPTION_PT)
                .color(paint(neutral::TEXT_TERTIARY)),
        );
    });
}

/// Header control for the optional map or station inspector.
pub fn side_column_toggle(ui: &mut Ui, expanded: bool) -> bool {
    let name = if expanded {
        "Collapse layers and inspector"
    } else {
        "Show layers and inspector"
    };
    let response = ui.selectable_label(expanded, "Inspector");
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, expanded, name));
    response.on_hover_text(name).clicked()
}

/// Renders the generated legend, section 6.4.
pub fn legend(ui: &mut Ui, legend: &Legend) {
    if legend.sections.is_empty() {
        note(ui, "No layers are drawn.");
        return;
    }
    for entry in &legend.sections {
        section(ui, &entry.title);
        note(ui, entry.basis.label());
        if let Some(domain) = &entry.domain {
            note(
                ui,
                &format!(
                    "{} to {} {}{}",
                    trim_number(domain.low),
                    trim_number(domain.high),
                    domain.units,
                    if domain.logarithmic {
                        " \u{b7} logarithmic, fixed"
                    } else {
                        ""
                    }
                ),
            );
        }
        ui.add_space(rhythm::LABEL_GAP);
        for key in &entry.entries {
            // A ramp is a scale the reader measures against, so it spans the
            // panel with its endpoints beneath it. At swatch width its
            // thirty-two stops were one pixel each and it read as a smear.
            if matches!(key.swatch, eew_viz::legend::Swatch::Ramp { .. }) {
                theme::wide_ramp(ui, &key.swatch, entry.domain.as_ref());
                ui.label(
                    RichText::new(&key.label)
                        .size(theme::SMALL_PT)
                        .color(paint(neutral::TEXT_PRIMARY)),
                );
                if let Some(text) = &key.note {
                    note(ui, text);
                }
                ui.add_space(rhythm::LABEL_GAP);
                continue;
            }
            ui.horizontal(|ui| {
                swatch(ui, &key.swatch);
                ui.add_space(rhythm::CONTROL_GAP);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(
                        RichText::new(&key.label)
                            .size(theme::SMALL_PT)
                            .color(paint(neutral::TEXT_PRIMARY)),
                    );
                    if let Some(text) = &key.note {
                        note(ui, text);
                    }
                });
            });
            ui.add_space(2.0);
        }
    }
}

/// Formats a domain endpoint without trailing zeros.
fn trim_number(value: f64) -> String {
    if (value - value.round()).abs() < 1e-9 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

/// Renders the inspector, section 8.2.
///
/// Reading order follows section 2.8 exactly: where, then what state, then
/// what value, then how uncertain, then where it came from.
pub fn inspector(ui: &mut Ui, inspection: Option<&Inspection>, surface: Measure) {
    let Some(inspection) = inspection else {
        section(ui, "Target");
        note(ui, "Point at the map to inspect a cell.");
        note(ui, "Click to hold it. Esc releases.");
        return;
    };

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("TARGET")
                .size(theme::SMALL_PT)
                .color(paint(neutral::TEXT_TERTIARY)),
        );
        note(ui, inspection.hold.label());
    });
    ui.add_space(rhythm::LABEL_GAP);

    let target = &inspection.target;
    field(
        ui,
        "Latitude",
        &format::coordinate(target.location.latitude_deg()),
    );
    field(
        ui,
        "Longitude",
        &format::coordinate(target.location.longitude_deg()),
    );
    field(ui, "Cell", &target.cell_id());
    match (target.distance_km, target.azimuth_deg) {
        (Some(distance), Some(azimuth)) => {
            field(ui, "From source", &format::distance_km(Some(distance)));
            field(
                ui,
                "Azimuth",
                &format!("{azimuth:.0}\u{b0} {}", compass(azimuth)),
            );
        }
        _ => field(ui, "From source", format::UNAVAILABLE),
    }

    section(ui, "Arrivals");
    if inspection.arrivals.is_empty() {
        note(ui, "No arrival field covers this cell.");
    }
    for row in &inspection.arrivals {
        let phase = row.phase.label();
        let arrived = row.state == format::Arrival::Arrived;
        field_coloured(
            ui,
            phase,
            &row.state.render(phase),
            if arrived {
                neutral::TEXT_SECONDARY
            } else {
                neutral::TEXT_PRIMARY
            },
        );
        let window = format!(
            "{:.2}\u{2013}{:.2} s \u{b7} width {:.2} s",
            row.earliest_s,
            row.latest_s,
            row.interval_s()
        );
        note(ui, &window);
        match &row.controlling_patch {
            Some(patch) => note(ui, &format!("controlling patch {patch}")),
            None => note(ui, "no controlling patch recorded"),
        }
        if row.extrapolated {
            ui.horizontal(|ui| chip(ui, "extrapolated", Tone::Warn));
        }
        ui.add_space(rhythm::LABEL_GAP);
    }

    section(ui, "Products at this cell");
    note(
        ui,
        "Every kind is listed. An empty row means that kind produced nothing.",
    );
    ui.add_space(rhythm::LABEL_GAP);
    for row in &inspection.products {
        product_row(ui, row);
    }

    if let Some(station) = &inspection.station {
        section(ui, "Station");
        station_detail(ui, station, surface);
    }

    section(ui, "Provenance");
    ui.horizontal(|ui| {
        chip(ui, &inspection.qualification.replace('_', " "), Tone::Warn);
    });
    ui.add_space(rhythm::LABEL_GAP);
    for entry in &inspection.provenance {
        field(ui, &entry.name, &entry.value);
        if let Some(full) = &entry.full {
            note(ui, full);
        }
    }
}

fn product_row(ui: &mut Ui, row: &ProductRow) {
    let title = row.kind.label().replace('_', " ");
    let Some(present) = row.availability.present() else {
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(title)
                        .size(theme::SMALL_PT)
                        .color(paint(neutral::TEXT_DISABLED)),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    chip(
                        ui,
                        if row.availability == eew_viz::inspect::Availability::DifferentGrid {
                            "unavailable at this cell: different native grid"
                        } else {
                            "not produced"
                        },
                        Tone::Quiet,
                    );
                });
            });
        });
        ui.add_space(2.0);
        return;
    };

    let frame = egui::Frame::NONE
        .fill(paint(if present.dominant {
            neutral::SELECTION_BG
        } else {
            neutral::SURFACE_2
        }))
        .stroke(egui::Stroke::new(
            rhythm::HAIRLINE,
            paint(if present.dominant {
                neutral::ACCENT
            } else {
                neutral::HAIRLINE
            }),
        ))
        .corner_radius(egui::CornerRadius::same(3))
        .inner_margin(egui::Margin::same(8));

    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(title)
                    .size(theme::SMALL_PT)
                    .color(paint(neutral::TEXT_PRIMARY)),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if present.review_only {
                    chip(ui, "review only", Tone::Fail);
                }
                if present.dominant {
                    chip(ui, "on map", Tone::Info);
                }
            });
        });
        ui.add_space(rhythm::LABEL_GAP);

        match present.value {
            CellValue::Reported { value, sigma_ln } => {
                field(
                    ui,
                    &present.measure,
                    &format!("{value:.2} {}", present.units),
                );
                field(ui, "sigma ln", &format!("{sigma_ln:.2}"));
            }
            CellValue::ReportedUnknownUncertainty { value } => {
                field(
                    ui,
                    &present.measure,
                    &format!("{value:.2} {}", present.units),
                );
                field(ui, "sigma ln", "unknown");
            }
            CellValue::Withheld { quality } => {
                field_coloured(
                    ui,
                    &present.measure,
                    format::UNAVAILABLE,
                    neutral::TEXT_TERTIARY,
                );
                note(ui, &format!("withheld \u{2014} {}", quality_word(quality)));
            }
        }
        field(ui, "Support", &present.support_count.to_string());
        field(ui, "Age", &format::age(present.age_s));
        ui.horizontal(|ui| {
            if present.extrapolated && present.value.value().is_some() {
                chip(ui, "extrapolated", Tone::Warn);
            }
            if present.support_count == 0 {
                chip(ui, "no support", Tone::Warn);
            }
        });
        note(ui, &present.product_id);
    });
    ui.add_space(2.0);
}

const fn quality_word(quality: CellQuality) -> &'static str {
    match quality {
        CellQuality::Ok => "reported",
        CellQuality::Missing => "no value at this cell",
        CellQuality::Unsupported => "outside the model's supported region",
    }
}

fn station_detail(ui: &mut Ui, station: &StationRow, surface: Measure) {
    field(ui, "Station", &station.station_id);
    field(
        ui,
        &station.measure,
        &format!("{:.2} {}", station.value, station.units),
    );
    field(ui, "sigma ln", &format!("{:.2}", station.sigma_ln));
    field(ui, "Age", &format::age(station.age_s));
    field(
        ui,
        "From cell",
        &format::distance_km(Some(station.distance_km)),
    );
    note(ui, &station.component);
    ui.horizontal(|ui| {
        chip(
            ui,
            &station.quality,
            if station.quality == "ok" {
                Tone::Ok
            } else {
                Tone::Warn
            },
        );
        if station.clipped {
            chip(ui, "clipped", Tone::Fail);
        }
        // Section 6.3: a station only shares the field's colour scale when it
        // reports the same measure, so the panel states which case this is.
        if !measure_matches(&station.measure, surface) {
            chip(ui, "different measure", Tone::Warn);
        }
    });
    note(ui, &station.observation_id);
}

fn measure_matches(label: &str, measure: Measure) -> bool {
    let expected = match measure {
        Measure::Pga => "PGA",
        Measure::Pgv => "PGV",
    };
    label.eq_ignore_ascii_case(expected)
}

/// What the transport row is showing and what the reader did to it.
pub struct Transport<'a> {
    /// The replay position, which the scrubber writes to directly.
    pub clock_s: &'a mut f64,
    /// Whether the last reported clock was running, which decides the play caption.
    pub playing: bool,
    /// Whether the position is retained from a preceding clock observation.
    pub last_observed: bool,
    /// Whether the displayed replay can accept controls.
    pub controls_enabled: bool,
    /// Length of the replay.
    pub duration_s: f64,
    /// A one-line statement of what the replay is, shown beneath the scrubber.
    pub caption: &'a str,
}

/// What one frame of the transport row reported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransportEvent {
    /// The action a button requested.
    pub action: Option<Action>,
    /// Whether pointer, keyboard or accessibility input changed the scrubber.
    pub scrubbed: bool,
}

/// Renders the transport row and scrubber, section 7.
///
/// A free function rather than a method on the console so a test can drive it
/// without a window: section 10 requires the chrome to be reachable by
/// assistive technology, and that claim is only worth making if it is asserted.
pub fn transport(ui: &mut Ui, state: Transport<'_>) -> TransportEvent {
    let mut event = TransportEvent::default();
    // Read before any row is opened; inside a horizontal layout this reports
    // what is left in that row rather than the panel's width.
    let panel_width = ui.available_width();

    ui.horizontal(|ui| {
        let playback = if state.playing {
            glyphs::PAUSE
        } else {
            glyphs::PLAY
        };
        for (caption, action) in [
            (glyphs::RESET, Action::JumpStart),
            (glyphs::BACK_LARGE, Action::StepBackLarge),
            (glyphs::BACK_SMALL, Action::StepBackSmall),
            (playback, Action::PlayPause),
            (glyphs::FORWARD_SMALL, Action::StepForwardSmall),
            (glyphs::FORWARD_LARGE, Action::StepForwardLarge),
            (glyphs::END, Action::JumpEnd),
        ] {
            if ui
                .add_enabled(state.controls_enabled, egui::Button::new(caption))
                .clicked()
            {
                event.action = Some(action);
            }
        }

        ui.add_space(rhythm::SECTION_GAP);
        if state.last_observed {
            chip(ui, "Last observed", Tone::Warn);
        }
        ui.label(
            RichText::new(format::replay_clock(*state.clock_s))
                .font(FontId::new(HERO_CLOCK_PT, FontFamily::Monospace)),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(format!("of {:.0} s", state.duration_s))
                    .size(theme::SMALL_PT)
                    .color(paint(neutral::TEXT_TERTIARY)),
            );
        });
    });

    ui.add_space(rhythm::LABEL_GAP);
    // The track spans the bar: a scrubber a fifth of the width cannot be aimed
    // at one second of a forty-second replay.
    ui.spacing_mut().slider_width = (panel_width - rhythm::SECTION_GAP).max(MIN_TRACK_W);
    let enabled = state.controls_enabled && ui.is_enabled();
    let slider = egui::Slider::from_get_set(0.0..=state.duration_s, |value| {
        // egui also routes direct accessibility value requests to disabled sliders.
        if enabled && let Some(value) = value {
            *state.clock_s = value;
        }
        *state.clock_s
    });
    let scrubber = ui.add_enabled(enabled, slider.show_value(false));
    // Named on the node rather than on screen. `Slider::text` would give the
    // scrubber an accessible name by *drawing* a caption beside it, which
    // overflowed the bar; the hero clock above already states the position, so
    // the caption is redundant visually and required only for a reader who
    // cannot see it.
    scrubber.widget_info(|| {
        egui::WidgetInfo::slider(
            scrubber.enabled(),
            *state.clock_s,
            format!(
                "{}replay position, seconds after origin, of {:.0}",
                if state.last_observed {
                    "last observed "
                } else {
                    ""
                },
                state.duration_s
            ),
        )
    });
    if !enabled {
        ui.ctx().accesskit_node_builder(scrubber.id, |node| {
            use egui::accesskit::Action;
            node.set_read_only();
            for action in [Action::SetValue, Action::Increment, Action::Decrement] {
                node.remove_action(action);
            }
        });
    }
    event.scrubbed = enabled && scrubber.changed();

    ui.label(
        RichText::new(state.caption)
            .size(theme::SMALL_PT)
            .color(paint(neutral::TEXT_TERTIARY)),
    );
    event
}

/// Size of the hero clock readout, section 4.
const HERO_CLOCK_PT: f32 = 22.0;
/// Smallest scrubber track that can still be aimed.
const MIN_TRACK_W: f32 = 120.0;

/// Renders the status rail, section 8.1.
pub fn status_rail(ui: &mut Ui, backend: &BackendView, projected: &Projected) {
    // Lead with the running service, then report the historical processing
    // state separately from its scientific and operational qualification.
    section(ui, "Run state");
    theme::card(ui, |ui| {
        ui.horizontal(|ui| {
            let tone = if backend.connection.is_current() {
                Tone::Info
            } else {
                Tone::Warn
            };
            chip(ui, backend.connection.label(), tone);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(
                        backend
                            .position_s()
                            .map_or_else(|| format::UNAVAILABLE.to_owned(), format::replay_clock),
                    )
                    .font(FontId::new(theme::MONO_PT, FontFamily::Monospace))
                    .color(paint(neutral::TEXT_PRIMARY)),
                );
            });
        });
        ui.add_space(rhythm::LABEL_GAP);
        field(
            ui,
            "Products / observations",
            &format!(
                "{} / {}",
                backend.products.len(),
                projected.observation_count()
            ),
        );
        if let Some(feed) = projected.feed() {
            field(ui, "Input", &format!("{:?}", feed.link_state));
            field(
                ui,
                "Data age",
                &feed_age(feed.newest_data_utc.as_deref(), feed.clock_quality, backend),
            );
        }
        if let Some(health) = projected.development_station_health() {
            field(ui, "Capture link", &format!("{:?}", health.transport_link));
            field(
                ui,
                "Capture",
                if health.finished {
                    "Finite capture finished"
                } else {
                    "Development shadow"
                },
            );
            field(
                ui,
                "Known loss / discarded batches",
                &format!(
                    "{} / {}",
                    health.known_loss_events, health.discarded_batches
                ),
            );
            if let Some(reason) = &health.failure_category {
                note(ui, reason);
            }
        }
        if projected.is_live_shadow() {
            field(ui, "Clocks", "Host UTC / source accuracy unqualified");
        }
        egui::CollapsingHeader::new("Connection identities")
            .id_salt("run-identities")
            .show(ui, |ui| {
                field(
                    ui,
                    "Service",
                    backend
                        .service_instance_id
                        .as_deref()
                        .unwrap_or(format::UNAVAILABLE),
                );
                field(ui, "Sequence", &backend.sequence.to_string());
                if let Some(key) = backend.authentication_sha256 {
                    field(ui, "Verified development sender", &key.to_hex());
                }
                field(
                    ui,
                    "Stream",
                    backend
                        .stream_epoch
                        .as_deref()
                        .unwrap_or(format::UNAVAILABLE),
                );
                let queued = backend
                    .deliveries
                    .iter()
                    .filter(|delivery| delivery.phase == crate::client::delivery::Phase::Queued)
                    .count();
                if queued > 0 {
                    field(ui, "Queued", &queued.to_string());
                }
                if backend.pending_commands > 0 {
                    field(ui, "Awaiting reply", &backend.pending_commands.to_string());
                }
            });
    });
    let detail = match &backend.connection {
        Connection::Incompatible { detail } | Connection::BackendFailed { detail } => {
            Some(detail.as_str())
        }
        _ => backend
            .last_connection_error
            .as_deref()
            .or(backend.last_command_error.as_deref()),
    };
    if let Some(detail) = detail {
        note(ui, detail);
    }
    if projected.undecodable_count() > 0 {
        // Drawn less than was sent, and saying so. Silence here would look
        // like a backend that published less.
        note(
            ui,
            &format!(
                "{} product(s) could not be decoded and are not drawn.",
                projected.undecodable_count()
            ),
        );
    }
    track_summary(ui, projected);
    egui::CollapsingHeader::new("Processing and product details")
        .id_salt("status-processing-details")
        .show(ui, |ui| {
            status_details(ui, backend, projected);
        });
}

/// Compact original-track inventory. Counts describe published product windows,
/// never station coverage, source agreement or calibrated availability.
pub(crate) fn track_summary(ui: &mut Ui, projected: &Projected) {
    section(ui, "Independent tracks");
    theme::card(ui, |ui| {
        for (label, count) in [
            ("Station observations", projected.observation_count()),
            ("Source estimates", projected.source_estimates().len()),
            ("Conditional P / S fields", projected.arrival_fields().len()),
            (
                "Direct motion fields",
                projected.direct_nowcasts().len()
                    + projected
                        .motions()
                        .iter()
                        .filter(|m| m.product_kind == ProductKind::DirectObservedNowcast)
                        .count(),
            ),
            (
                "Source prediction fields",
                projected.source_predictions().len()
                    + projected
                        .motions()
                        .iter()
                        .filter(|m| m.product_kind == ProductKind::SourcePrediction)
                        .count(),
            ),
            (
                "Saved-site arrival references",
                projected.site_arrival_count(),
            ),
        ] {
            field(ui, label, &count.to_string());
        }
        field(
            ui,
            "Withheld live products",
            &projected.display_withheld_count().to_string(),
        );
        note(
            ui,
            "Counts are displayed original products, not coverage. Live display leases withhold values; uncertainty remains in each track.",
        );
    });
}

pub(crate) fn status_details(ui: &mut Ui, backend: &BackendView, projected: &Projected) {
    live_shadow(ui, projected, backend);
    if let Some(summary) = projected
        .session()
        .and_then(|session| session.get("scientific_run"))
        && summary
            .get("station_processing")
            .and_then(serde_json::Value::as_str)
            == Some("compensated_anchor_v5_development")
    {
        section(ui, "Historical station processing");
        theme::card(ui, |ui| {
            field(ui, "Input profile", "Compensated development");
            if summary
                .get("scientific_path_available")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                field(ui, "Representation", "0.5–20 Hz; 50 Hz canonical Z/N/E");
                for (label, key) in [
                    ("Frames consumed", "frames_consumed"),
                    ("Candidates", "candidates"),
                    ("Picks", "picks"),
                ] {
                    if let Some(value) = summary.get(key).and_then(serde_json::Value::as_u64) {
                        field(ui, label, &value.to_string());
                    }
                }
            } else {
                field(ui, "Processing", "Unavailable for this session");
                if let Some(reason) = summary
                    .get("scientific_path_unavailable_reason")
                    .and_then(serde_json::Value::as_str)
                {
                    note(ui, reason);
                }
            }
            note(
                ui,
                "Unselected detector/picker thresholds. Admission covers only the declared development inputs. Historical availability; clock accuracy unknown.",
            );
        });
    }
    let undrawn = projected.undrawn().len();
    if undrawn > 0 {
        // A kind this console holds but has no view for. Distinct from the
        // line above: nothing failed, there is simply no panel yet, and a
        // reader comparing the map with the product count needs to know which
        // of the two it is.
        note(
            ui,
            &format!("{undrawn} held product(s) have no view yet. See Products."),
        );
    }

    section(ui, "Science pipeline");
    theme::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for stage in [
            "Acquisition",
            "Admission",
            "Continuity",
            "DSP",
            "Detection",
            "Association",
            "Observed motion",
            "Products",
        ] {
            pipeline_stage(ui, stage, historical_stage_state(projected, stage));
        }
    });

    section(ui, "Event hypotheses");
    theme::card(ui, |ui| {
        if let Some(summary) = projected
            .session()
            .and_then(|session| session.get("system_source_development"))
        {
            field(ui, "System source track", "Unselected station picks");
            for (label, key) in [
                ("Admitted system onsets", "admitted_observations"),
                ("Onsets without metadata", "metadata_unavailable"),
                ("Onsets outside fitting scope", "out_of_scope_observations"),
            ] {
                if let Some(count) = summary.get(key).and_then(serde_json::Value::as_u64) {
                    field(ui, label, &count.to_string());
                }
            }
            if let Some(onsets) = summary.get("system_onsets") {
                field(
                    ui,
                    "Indeterminate interpretation",
                    if onsets
                        .get("indeterminate_phase")
                        .and_then(serde_json::Value::as_str)
                        == Some("assume_p")
                    {
                        "Conditional P; assessment preserved"
                    } else {
                        "Excluded"
                    },
                );
                for (label, key) in [
                    ("Original S assessments", "s_assessments"),
                    ("Indeterminate assumed P", "indeterminate_assumed_p"),
                    ("Indeterminate excluded", "indeterminate_excluded"),
                    ("Picks without candidates", "missing_candidate"),
                ] {
                    if let Some(count) = onsets.get(key).and_then(serde_json::Value::as_u64) {
                        field(ui, label, &count.to_string());
                    }
                }
                if let Some(reason) = onsets
                    .get("scientific_path_unavailable_reason")
                    .and_then(serde_json::Value::as_str)
                {
                    note(ui, reason);
                }
            }
        }
        if let Some(summary) = projected
            .session()
            .and_then(|session| session.get("source_development"))
        {
            for (label, key) in [
                ("Admitted external references", "admitted_observations"),
                (
                    "References without metadata support",
                    "metadata_unavailable",
                ),
                ("Unsupported phases", "unsupported_phase"),
                (
                    "References outside fitting scope",
                    "out_of_scope_observations",
                ),
            ] {
                field(
                    ui,
                    label,
                    &summary
                        .get(key)
                        .and_then(serde_json::Value::as_u64)
                        .map_or_else(|| format::UNAVAILABLE.to_owned(), |count| count.to_string()),
                );
            }
        }
        if projected.hypotheses().is_empty() {
            ui.horizontal(|ui| chip(ui, "none current", Tone::Quiet));
        }
        for hypothesis in projected.hypotheses() {
            field(ui, "Hypothesis", &hypothesis.hypothesis_id);
            let basis = backend
                .products
                .iter()
                .find(|product| {
                    product.product_kind == eew_protocol::ProductKind::EventHypothesis
                        && product
                            .payload
                            .get("hypothesis_id")
                            .and_then(serde_json::Value::as_str)
                            == Some(hypothesis.hypothesis_id.as_str())
                })
                .and_then(|product| product.payload.get("observation_basis"))
                .and_then(serde_json::Value::as_str);
            if let Some(basis) = basis {
                field(
                    ui,
                    "Input basis",
                    match basis {
                        "unselected_system_phase_pick" => "Unselected system picks",
                        "external_uncertain_phase_reference" => "External phase references",
                        _ => "Unspecified",
                    },
                );
            }
            field(
                ui,
                "Assigned onsets",
                &hypothesis.assigned_pick_ids.len().to_string(),
            );
            field(ui, "State", &format!("{:?}", hypothesis.lifecycle));
        }
        ui.add_space(rhythm::LABEL_GAP);
        note(
            ui,
            "Development hypotheses remain uncalibrated. External references and system picks retain separate tracks; conditional phase interpretations preserve original assessments.",
        );
    });

    section(ui, "Geographic products");
    theme::card(ui, |ui| {
        match projected.grid() {
            Some(grid) => field(
                ui,
                "Grid",
                &format!("{}\u{d7}{} cells", grid.rows(), grid.columns()),
            ),
            None => field(ui, "Grid", format::UNAVAILABLE),
        }
        field(ui, "Fault patches", &projected.patches().len().to_string());
        field(
            ui,
            "Observations",
            &(projected.stations().len() + projected.station_motion().len()).to_string(),
        );
        match projected.hypocenter() {
            Some(source) => {
                field(ui, "Hypocentre", &format::coordinate(source.latitude_deg()));
                field(ui, "", &format::coordinate(source.longitude_deg()));
                field(ui, "Depth", &format::distance_km(Some(source.depth_km())));
            }
            None => field(ui, "Hypocentre", format::UNAVAILABLE),
        }
    });
    if !projected.source_estimates().is_empty() {
        section(ui, "Development source estimates");
        note(
            ui,
            "Cased stars mark modelled point estimates. Arrival bands show declared velocity sensitivity; source and clock uncertainty are excluded. They have no calibrated coverage or warning countdown.",
        );
        for source in projected.source_estimates() {
            theme::card(ui, |ui| {
                field(ui, "Source", &source.product_id);
                field(ui, "Revision", &source.revision.to_string());
                if let Some(timing) = &source.live_timing {
                    field(ui, "Clock basis", &timing.clock_basis);
                    field(
                        ui,
                        "Source publication UTC",
                        &eew_protocol::ProtocolTimestamp::from_utc(timing.published_utc)
                            .to_string(),
                    );
                    field(
                        ui,
                        "Fit calculation",
                        if timing.fitting_performed {
                            "Computed from original unselected inputs"
                        } else {
                            "Retained fit; lifecycle bookkeeping"
                        },
                    );
                    note(
                        ui,
                        "Source/host UTC and delivery accuracy remain unqualified; display lease is not calibrated warning timing.",
                    );
                }
                field(
                    ui,
                    "Origin relative to session",
                    &format!("{:.3} s", source.origin_time.nominal_s),
                );
                field(
                    ui,
                    "Calibrated origin interval",
                    if source.origin_time.earliest_s.is_none() {
                        format::UNAVAILABLE
                    } else {
                        "See source product"
                    },
                );
                if let Some(point) = source.geometry.hypocenter() {
                    field(ui, "Latitude", &format::coordinate(point.latitude_deg()));
                    field(ui, "Longitude", &format::coordinate(point.longitude_deg()));
                    field(
                        ui,
                        "Assumed depth",
                        &format::distance_km(Some(point.depth_km())),
                    );
                } else {
                    field(ui, "Location", format::UNAVAILABLE);
                }
                field(
                    ui,
                    "Calibrated horizontal uncertainty",
                    &format::distance_km(source.horizontal_uncertainty_km),
                );
                field(
                    ui,
                    "Calibrated depth uncertainty",
                    &format::distance_km(source.depth_uncertainty_km),
                );
                note(ui, &source.qualification);
            });
        }
    }

    section(ui, "Dominant surface");
    if let Some(product) = projected.direct_nowcasts().first() {
        theme::card(ui, |ui| {
            field(ui, "Basis", "Local envelope from station observations");
            field(ui, "Model", &product.payload.model_id);
            field(ui, "Uncertainty", "unknown spatial and total uncertainty");
            if let Some(timing) = &product.payload.live_timing {
                field(ui, "Clock basis", &timing.clock_basis);
                field(
                    ui,
                    "Evaluation UTC",
                    &eew_protocol::ProtocolTimestamp::from_utc(timing.evaluation_utc).to_string(),
                );
                field(
                    ui,
                    "Completion UTC",
                    &eew_protocol::ProtocolTimestamp::from_utc(timing.completed_utc).to_string(),
                );
                note(
                    ui,
                    "Conditional sample ages use unqualified host/source UTC. Live leases use server monotonic time; replay animation does not age this field.",
                );
            }
            note(ui, &product.payload.qualification);
        });
        return;
    }
    theme::card(ui, |ui| match projected.dominant_motion() {
        Some(motion) => {
            ui.horizontal(|ui| {
                chip(
                    ui,
                    &motion.product_kind.label().replace('_', " "),
                    Tone::Quiet,
                );
            });
            ui.add_space(rhythm::LABEL_GAP);
            field(ui, "Measure", &motion.measure);
            field(ui, "Model", &motion.model_id);
            ui.horizontal(|ui| {
                chip(ui, &motion.qualification.replace('_', " "), Tone::Warn);
            });
            note(
                ui,
                "Project-authored synthetic relation; no regional validity.",
            );
        }
        // No product, so no claim about one. The console does not name a model
        // it has not been sent.
        None => note(ui, "No ground-motion product has been published."),
    });
}

/// Historical engineering state, separate from scientific qualification.
fn historical_stage_state(projected: &Projected, stage: &str) -> &'static str {
    if let Some(health) = projected.development_station_health() {
        return match stage {
            "Acquisition" if health.finished => "Finite capture finished",
            "Acquisition" => "Bounded development capture",
            "Admission" => "Development; refusals retained",
            "Continuity" => "Loss/receipt state; age unqualified",
            "DSP" | "Detection" => "Development; unselected",
            "Association" if health.source.is_some() => "Development; support required",
            "Observed motion" if health.motion.is_some() => "Independent development windows",
            "Products" => "Native revisions; display leases",
            _ => "Unavailable",
        };
    }
    let Some(session) = projected.session() else {
        return if projected.is_live_shadow() {
            "Waiting for live state"
        } else {
            "No historical session"
        };
    };
    let scientific = session.get("scientific_run");
    let available = scientific
        .and_then(|run| run.get("scientific_path_available"))
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    let canonical = scientific
        .and_then(|run| run.get("frames_available"))
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|frames| frames > 0);
    match stage {
        "Acquisition" => "Archive objects",
        "Admission" => "Verified; refusals recorded",
        "Continuity" if available => "Replay coverage",
        "DSP" if canonical => "Development",
        "Detection" if canonical => "Unselected",
        "Association"
            if session.get("source_development").is_some()
                || session.get("system_source_development").is_some() =>
        {
            "Development; support required"
        }
        "Observed motion" if session.get("station_motion_development").is_some() => {
            "Development; validity/health required"
        }
        "Products" => "Published",
        _ => "Unavailable",
    }
}

fn pipeline_stage(ui: &mut Ui, stage: &str, state: &str) {
    ui.columns(2, |columns| {
        columns[0].horizontal(|ui| {
            let (mark, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
            ui.painter().rect_stroke(
                mark,
                egui::CornerRadius::same(1),
                egui::Stroke::new(rhythm::HAIRLINE, paint(neutral::TEXT_DISABLED)),
                egui::StrokeKind::Inside,
            );
            ui.add_space(rhythm::LABEL_GAP);
            ui.add(
                egui::Label::new(
                    RichText::new(stage)
                        .size(theme::SMALL_PT)
                        .color(paint(neutral::TEXT_SECONDARY)),
                )
                .wrap(),
            );
        });
        columns[1].with_layout(Layout::top_down(Align::LEFT), |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(state)
                        .size(theme::SMALL_PT)
                        .color(paint(neutral::TEXT_TERTIARY)),
                )
                .wrap(),
            );
        });
    });
}

/// Local decision presentation and delivery availability.
///
/// Campaign section 9.3. Acknowledgement affects local presentation.
pub fn alerts(
    ui: &mut Ui,
    router: &crate::alerts::Router,
    presentations: &[crate::alerts::Presentation],
) -> Option<eew_protocol::OpaqueId> {
    use crate::alerts::Gate;

    section(ui, "Alerts");
    if router.gate() == Gate::Inert {
        // Said before anything else on the panel. A user who took this for a
        // working alerting system would be relying on something that is
        // deliberately not delivering.
        note(
            ui,
            "Local alert delivery is inert. It is enabled only after L1 and the \
             applicable C3 decision profile pass.",
        );
    }
    note(
        ui,
        "Desktop notifications, sound and speech are unavailable in this build.",
    );

    let mut acknowledged = None;
    if presentations.is_empty() {
        note(ui, "No decision products have been published.");
    }
    for presentation in presentations {
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(presentation.level.label().to_uppercase())
                        .size(theme::SMALL_PT)
                        .color(paint(neutral::TEXT_PRIMARY)),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if presentation.feed_stale {
                        chip(ui, "input not current", Tone::Warn);
                    }
                });
            });
            // Never optional, never a preference. A local notification that
            // reached a user without saying what produced it would be
            // indistinguishable from an official warning.
            note(ui, presentation.label);
            ui.add_space(rhythm::LABEL_GAP);
            ui.label(
                RichText::new(&presentation.headline)
                    .size(theme::BODY_PT)
                    .color(paint(neutral::TEXT_PRIMARY)),
            );
            ui.add_space(rhythm::LABEL_GAP);
            field(ui, "Revision", &presentation.revision.get().to_string());
            if router.is_acknowledged(&presentation.id) {
                note(ui, "Acknowledged on this machine.");
            } else if ui.button("Acknowledge").clicked() {
                acknowledged = Some(presentation.id.clone());
            }
        });
        ui.add_space(rhythm::LABEL_GAP);
    }

    acknowledged
}

/// The input link, and the ages measured against it.
///
/// Campaign section 9.2: provider state, data age, processing age, clock
/// quality, latency decomposition, and station eligibility, visible before
/// there is live input rather than after. What it shows today is that nothing
/// is attached, which is a state a reader can act on; an empty panel is not.
///
/// Ages are computed against the **backend's** clock, never the host's. An age
/// derived from a different clock than the data is this process's opinion, not
/// a measurement, and ADR-0043 put the clock on the backend for that reason.
fn live_shadow(ui: &mut Ui, projected: &Projected, backend: &BackendView) {
    section(ui, "Input");
    theme::card(ui, |ui| {
        let Some(feed) = projected.feed() else {
            // Distinct from "not configured": the backend has not spoken yet.
            note(ui, "The backend has not described its input.");
            return;
        };

        let (link, tone) = match feed.link_state {
            LinkState::Connected => ("connected", Tone::Info),
            LinkState::Reconnecting => ("reconnecting", Tone::Warn),
            LinkState::Lost => ("lost", Tone::Fail),
            // Not a failure. This system has no live provider, and a warning
            // chip here would report a fault where there is a design boundary.
            LinkState::NotConfigured => ("no live provider", Tone::Warn),
        };
        ui.horizontal(|ui| {
            chip(ui, link, tone);
        });
        ui.add_space(rhythm::LABEL_GAP);
        field(
            ui,
            "Source",
            match feed.source_kind {
                SourceKind::None => "none",
                SourceKind::BundledFixture => "bundled fixture",
                SourceKind::Archive => "verified archive",
                SourceKind::LiveStream => "live stream",
            },
        );

        field(
            ui,
            "Data age",
            &feed_age(feed.newest_data_utc.as_deref(), feed.clock_quality, backend),
        );
        field(
            ui,
            "Product age",
            &feed_age(
                feed.newest_product_utc.as_deref(),
                feed.clock_quality,
                backend,
            ),
        );
        field(
            ui,
            "Clock",
            match feed.clock_quality {
                ClockQuality::ReplayExact => "replay, exact",
                ClockQuality::Disciplined => "disciplined",
                ClockQuality::HostUnqualified => "host, unqualified",
            },
        );

        // Every component, named, whether or not it has a value. A
        // decomposition that hid its absent parts would look complete.
        field(
            ui,
            "Latency basis",
            match feed.latency_basis {
                LatencyBasis::Unavailable => "not measured",
                LatencyBasis::Captured => "captured",
                LatencyBasis::Modeled => "modeled",
            },
        );
        for (label, value) in [
            ("Transport", feed.latency.transport_ms),
            ("Recordization", feed.latency.recordization_ms),
            ("Admission", feed.latency.admission_ms),
            ("Processing", feed.latency.processing_ms),
        ] {
            field(
                ui,
                label,
                &value.map_or_else(
                    || format::UNAVAILABLE.to_owned(),
                    |milliseconds| format!("{milliseconds:.1} ms"),
                ),
            );
        }

        let census = feed.stations;
        field(
            ui,
            "Channels",
            // Short, because the rail is narrow and a truncated value hides
            // the number it exists to show. The label already carries the noun.
            &format!("{} of {}", census.delivering, census.named),
        );
        if census.silent > 0 {
            note(
                ui,
                &format!("{} named channel(s) delivered nothing.", census.silent),
            );
        }
        if census.degraded > 0 {
            note(
                ui,
                &format!("{} channel(s) are delivering degraded.", census.degraded),
            );
        }
        if let Some(health) = projected.development_station_health() {
            if let Some(motion) = &health.motion {
                field(
                    ui,
                    "Independent motion windows",
                    &motion.windows.to_string(),
                );
                field(
                    ui,
                    "PGA / PGV supported windows",
                    &format!("{} / {}", motion.pga_available, motion.pgv_available),
                );
                field(
                    ui,
                    "Motion withdrawals",
                    &motion.expiry_products.to_string(),
                );
                note(
                    ui,
                    "Causal development-band PGA/PGV; unknown calibrated uncertainty and source-clock accuracy.",
                );
            }
            field(
                ui,
                "Station processing",
                if health.finished {
                    "finite capture finished"
                } else {
                    "development shadow"
                },
            );
            if let Some(nowcast) = &health.nowcast {
                field(
                    ui,
                    "Direct motion fields / withdrawals",
                    &format!("{} / {}", nowcast.window_products, nowcast.expiry_products),
                );
                field(
                    ui,
                    "Direct PGA / PGV supported cells",
                    &format!(
                        "{} / {}",
                        nowcast.pga_supported_cells, nowcast.pgv_supported_cells
                    ),
                );
                field(
                    ui,
                    "Original direct config SHA-256",
                    &nowcast.original_config_sha256,
                );
                note(
                    ui,
                    "Source-independent authored spatial envelope; conditional age, unknown spatial applicability and total uncertainty. Warning delivery remains disabled.",
                );
            }
            if let Some(source) = &health.source {
                field(
                    ui,
                    "Source hypotheses / updates",
                    &format!("{} / {}", source.active_hypotheses, source.source.updates),
                );
                field(
                    ui,
                    "Original P / S assessments",
                    &format!(
                        "{} / {}",
                        source.onsets.p_assessments, source.onsets.s_assessments
                    ),
                );
                field(
                    ui,
                    "Indeterminate excluded / assumed P",
                    &format!(
                        "{} / {}",
                        source.onsets.indeterminate_excluded, source.onsets.indeterminate_assumed_p
                    ),
                );
                field(
                    ui,
                    "Original source config SHA-256",
                    &source.original_config_sha256,
                );
                note(
                    ui,
                    "Unselected development fit; original phase assessments retained. Calibrated location, timing and magnitude remain unavailable.",
                );
            }
            field(
                ui,
                "Records consumed",
                &health.processing.records_consumed.to_string(),
            );
            field(
                ui,
                "Supported frames",
                &format!(
                    "{} of {}",
                    health.processing.frames_available, health.processing.frames_consumed
                ),
            );
            field(
                ui,
                "Unselected candidates / picks",
                &format!(
                    "{} / {}",
                    health.processing.candidates, health.processing.picks
                ),
            );
            field(
                ui,
                "Known loss events",
                &health.known_loss_events.to_string(),
            );
            field(
                ui,
                "Discarded batches",
                &health.discarded_batches.to_string(),
            );
            field(
                ui,
                "Continuity resets",
                &health.processing.continuity_resets.to_string(),
            );
            field(
                ui,
                "Receipt silence limit",
                &format!("{} ms", health.receipt_stale_after_nanos / 1_000_000),
            );
            if let Some(failure) = health
                .failure_category
                .as_ref()
                .or(health.processing.failure.as_ref())
            {
                field(ui, "Processing failure", failure);
            }
            for channel in &health.channels {
                ui.collapsing(&channel.canonical_source, |ui| {
                    field(
                        ui,
                        "Provider / endpoint",
                        &format!("{} / {}", channel.provider, channel.endpoint),
                    );
                    field(ui, "Transport session", &channel.transport_session);
                    field(ui, "Capture record", &channel.capture_record_id);
                    field(
                        ui,
                        "Station location",
                        &format!(
                            "{:.5}, {:.5}; {:.1} m",
                            channel.latitude_degrees,
                            channel.longitude_degrees,
                            channel.elevation_meters
                        ),
                    );
                    field(
                        ui,
                        "Last sample UTC",
                        &eew_protocol::ProtocolTimestamp::from_utc(channel.sample_end_utc)
                            .render()
                            .unwrap_or_else(|_| format::UNAVAILABLE.to_owned()),
                    );
                    field(
                        ui,
                        "Host receipt UTC",
                        &eew_protocol::ProtocolTimestamp::from_utc(channel.receipt_utc.utc())
                            .render()
                            .unwrap_or_else(|_| format::UNAVAILABLE.to_owned()),
                    );
                    field(ui, "Metadata snapshot", &channel.snapshot_sha256);
                    field(ui, "Metadata epoch", &channel.epoch_sha256);
                });
            }
            note(
                ui,
                "Unselected development processing. Host UTC, source-clock accuracy and waveform age are unqualified; warning delivery remains disabled.",
            );
        }
    });
}

/// Whole nanoseconds as seconds, for display.
///
/// Ages are read to a tenth of a second, so the conversion is exact for any
/// span this panel can show. It is bounded rather than trusted: a clock and a
/// data instant that disagree by centuries would otherwise print a number with
/// no meaning instead of being clamped to one.
#[expect(
    clippy::cast_precision_loss,
    reason = "the span is clamped to a displayable range before conversion"
)]
fn seconds(nanos: i64) -> f64 {
    nanos.clamp(-86_400_000_000_000, 86_400_000_000_000) as f64 / 1.0e9
}

/// How far an instant is from the backend's clock, and on which side.
///
/// A replay cursor starts before all of its material, so the newest sample is
/// routinely *ahead* of the clock. That is not an age, and printing it as a
/// negative one would invite a reader to compare it with a live feed's age as
/// though the two meant the same thing. Which side it is on is said in words.
///
/// `None` for either side gives "unavailable" rather than a number: an age
/// against a clock nobody stated is not an age.
fn feed_age(
    instant: Option<&str>,
    quality: eew_backend::ClockQuality,
    backend: &BackendView,
) -> String {
    if quality == eew_backend::ClockQuality::HostUnqualified {
        return "unqualified".to_owned();
    }
    age(instant, backend)
}

fn age(instant: Option<&str>, backend: &BackendView) -> String {
    let Some(text) = instant else {
        return format::UNAVAILABLE.to_owned();
    };
    let (Some(clock), Ok(parsed)) = (
        backend.clock.and_then(|clock| clock.data_time_utc),
        eew_protocol::ProtocolTimestamp::parse(text),
    ) else {
        return format::UNAVAILABLE.to_owned();
    };
    let Some(nanos) = clock.unix_nanos().checked_sub(parsed.unix_nanos()) else {
        return format::UNAVAILABLE.to_owned();
    };
    let elapsed = seconds(nanos);
    if elapsed < 0.0 {
        format!("{:.1} s ahead", -elapsed)
    } else {
        format!("{elapsed:.1} s old")
    }
}

/// States a reviewed catalogue entry as what it is, and what it is not.
///
/// Two lines, both required, from campaign section 8.6:
///
/// ```text
/// external historical reference
/// system detection unavailable
/// ```
///
/// The second line is not decoration. Every other event panel in this console
/// is empty because the detector does not exist, and a populated event card
/// beside them would read as the detector having produced something. Saying so
/// in the same card is the only place a reader is certain to be looking.
pub fn external_reference(ui: &mut Ui, projected: &Projected) {
    let Some(reference) = projected.external_reference() else {
        return;
    };
    theme::card(ui, |ui| {
        // Stacked, not side by side. This card lives in the status rail, which
        // is narrow enough that a chip and a caption on one row overlapped --
        // and two statements printed over each other is worse than either
        // alone, because a reader cannot tell which one they are reading.
        //
        // The authority goes in the chip, as the reference designs put
        // "EVENT ORIGIN (USGS AUTOMATED)" in their panel titles: whose answer
        // this is should be the first thing about it, not a row further down.
        chip(
            ui,
            &projected.external_authority().map_or_else(
                || "EXTERNAL HISTORICAL REFERENCE".to_owned(),
                |authority| format!("EXTERNAL REFERENCE ({authority})"),
            ),
            Tone::Info,
        );
        // Deliberately not a chip: a project detection would be one, and this
        // must not be mistaken for one at a glance.
        //
        // This line said "SYSTEM DETECTION UNAVAILABLE" as a constant, which
        // was true while no detector existed and became a denial of products
        // the console was holding the moment one did. What it must never say is
        // that the system's detections are *this* event: station candidates are
        // not events, nothing associates them, and a count printed beside a
        // catalogue entry is close enough to an association to be read as one.
        // So it states the counts and says plainly that they are unrelated.
        let detections = projected.detections().len();
        let picks = projected.picks().len();
        ui.label(
            RichText::new(if detections == 0 && picks == 0 {
                "NO SYSTEM DETECTION PUBLISHED".to_owned()
            } else {
                format!(
                    "SYSTEM HAS {detections} STATION DETECTION(S), {picks} PICK(S) \u{b7} \
                     NOT ASSOCIATED WITH THIS EVENT"
                )
            })
            .size(theme::SMALL_PT)
            .color(paint(neutral::TEXT_SECONDARY)),
        );
        ui.add_space(rhythm::LABEL_GAP);

        // The authority's own identifier, without the composite prefix this
        // system built around it. The authority is already in the title, and a
        // truncated identifier is one a reader cannot quote back to whoever
        // published it.
        field(
            ui,
            "Event",
            projected.external_authority().map_or_else(
                || reference.product_id.as_str(),
                |authority| {
                    reference
                        .product_id
                        .strip_prefix(&format!("external.{authority}."))
                        .unwrap_or(reference.product_id.as_str())
                },
            ),
        );
        if let Some(hypocenter) = reference.geometry.hypocenter() {
            field(
                ui,
                "Hypocentre",
                &format::coordinate(hypocenter.latitude_deg()),
            );
            field(ui, "", &format::coordinate(hypocenter.longitude_deg()));
            field(
                ui,
                "Depth",
                &format::distance_km(Some(hypocenter.depth_km())),
            );
        }
        match &reference.magnitude {
            eew_products::source::MagnitudeEstimate::Unavailable => {
                field(ui, "Magnitude", format::UNAVAILABLE);
            }
            eew_products::source::MagnitudeEstimate::LowerBound { value, scale, .. }
            | eew_products::source::MagnitudeEstimate::ProvisionalUncalibrated {
                value,
                scale,
                ..
            }
            | eew_products::source::MagnitudeEstimate::Calibrated { value, scale, .. } => {
                // The authority's value with the authority's scale. A magnitude
                // shown without its scale is a number nothing can be compared
                // against.
                field(ui, "Magnitude", &format!("{value:.1} {scale}"));
            }
        }
        note(
            ui,
            "Supplied with the historical session. Nothing on this reference card \
             was estimated by this system. Development hypotheses appear separately.",
        );
    });
}

/// Renders the shortcut overlay, section 9.
///
/// Built from `keymap::BINDINGS`, which is also what the dispatcher matches
/// on, so a key shown here is a key that works.
pub fn shortcuts(ui: &mut Ui) {
    for group in Group::all() {
        section(ui, group.label());
        for binding in bindings_in(group) {
            ui.horizontal(|ui| {
                ui.add_sized(
                    egui::vec2(72.0, ui.spacing().interact_size.y),
                    egui::Label::new(
                        RichText::new(binding.keys)
                            .font(FontId::new(theme::MONO_PT, FontFamily::Monospace))
                            .color(paint(neutral::ACCENT)),
                    ),
                );
                ui.label(
                    RichText::new(binding.description)
                        .size(theme::SMALL_PT)
                        .color(paint(neutral::TEXT_SECONDARY)),
                );
            });
        }
    }
}

/// Functional north/zoom/fit furniture for the map's top-left corner.
///
/// The controls dispatch the same declared actions as the keyboard bindings;
/// they own no camera or scientific state. A map that can be dragged and
/// zoomed but carries no visible affordance looks like a static illustration.
pub fn map_controls(ui: &mut Ui, zoom_from_fit: Option<f64>) -> Option<Action> {
    let mut action = None;
    egui::Frame::NONE
        .fill(theme::translucent(neutral::SURFACE_2, 0.94))
        .stroke(egui::Stroke::new(
            rhythm::HAIRLINE,
            paint(neutral::BORDER_STRONG),
        ))
        .corner_radius(egui::CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(5, 6))
        .show(ui, |ui| {
            ui.set_width(MAP_CONTROLS_W - 10.0);
            ui.vertical_centered(|ui| {
                north_up_mark(ui);
                ui.add_space(rhythm::LABEL_GAP);

                if named_map_button(ui, "+", "Zoom in").clicked() {
                    action = Some(Action::MapZoomIn);
                }
                if named_map_button(ui, "\u{2212}", "Zoom out").clicked() {
                    action = Some(Action::MapZoomOut);
                }
                if named_map_button(ui, "FIT", "Fit all products").clicked() {
                    action = Some(Action::MapFitAll);
                }
                ui.add_space(2.0);
                ui.label(
                    RichText::new(
                        zoom_from_fit.map_or_else(
                            || "\u{2014}".to_owned(),
                            |zoom| format!("{zoom:.2}\u{d7}"),
                        ),
                    )
                    .font(FontId::new(9.0, FontFamily::Monospace))
                    .color(paint(neutral::TEXT_SECONDARY)),
                );
            });
        });
    action
}

fn named_map_button(ui: &mut Ui, caption: &str, accessible_name: &'static str) -> egui::Response {
    let response = ui.add_sized(
        egui::vec2(MAP_CONTROLS_W - 12.0, 24.0),
        egui::Button::new(
            RichText::new(caption)
                .size(if caption == "FIT" {
                    9.0
                } else {
                    theme::BODY_PT
                })
                .color(paint(neutral::TEXT_PRIMARY)),
        ),
    );
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, accessible_name));
    response.on_hover_text(accessible_name)
}

fn north_up_mark(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(MAP_CONTROLS_W - 12.0, 24.0),
        egui::Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    let centre = rect.center();
    let tip = egui::pos2(centre.x, rect.top() + 4.0);
    let tail = egui::pos2(centre.x, rect.bottom() - 4.0);
    let stroke = egui::Stroke::new(1.5_f32, paint(neutral::TEXT_PRIMARY));
    painter.circle_stroke(
        centre,
        10.0,
        egui::Stroke::new(rhythm::HAIRLINE, paint(neutral::BORDER_STRONG)),
    );
    painter.line_segment([tail, tip], stroke);
    painter.line_segment([tip, tip + egui::vec2(-3.5, 5.0)], stroke);
    painter.line_segment([tip, tip + egui::vec2(3.5, 5.0)], stroke);
    ui.label(
        RichText::new("NORTH UP")
            .size(7.0)
            .color(paint(neutral::TEXT_SECONDARY)),
    )
    .on_hover_text("Map north is up");
}

/// Always-visible compact identity and key for the dominant scalar surface.
///
/// The full legend remains in the right column. This glance-level scale is
/// generated from that same legend, so it cannot drift from the field or imply
/// frame-relative scaling. Identity and scale share one frame to reduce map
/// occlusion and keep the qualification adjacent to what it qualifies.
pub fn map_field_key(ui: &mut Ui, kind: &str, qualification: &str, legend: &Legend) -> egui::Rect {
    let Some(section) = legend
        .sections
        .iter()
        .find(|section| section.layer == Layer::Field)
    else {
        return egui::Rect::NOTHING;
    };
    let Some(entry) = section
        .entries
        .iter()
        .find(|entry| matches!(entry.swatch, eew_viz::legend::Swatch::Ramp { .. }))
    else {
        return egui::Rect::NOTHING;
    };

    // Leave the map controls clear and wrap the complete key in the space left.
    let width =
        (ui.available_width() - MAP_CONTROLS_W - rhythm::CONTROL_GAP).clamp(0.0, MAP_SURFACE_KEY_W);
    ui.allocate_ui_with_layout(
        egui::vec2(width, MAP_SURFACE_KEY_H),
        Layout::top_down(Align::RIGHT),
        |ui| {
            egui::Frame::NONE
                .fill(theme::translucent(neutral::SURFACE_2, 0.94))
                .stroke(egui::Stroke::new(
                    rhythm::HAIRLINE,
                    paint(neutral::BORDER_STRONG),
                ))
                .corner_radius(egui::CornerRadius::same(3))
                .inner_margin(egui::Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), 76.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(
                                egui::Label::new(
                                    RichText::new(kind.replace('_', " ").to_uppercase())
                                        .size(theme::SMALL_PT)
                                        .color(paint(neutral::TEXT_PRIMARY)),
                                )
                                .wrap(),
                            );
                            let qualification = qualification.replace('_', " ");
                            egui::Frame::NONE
                                .fill(paint(status::WARN_DIM))
                                .corner_radius(egui::CornerRadius::same(2))
                                .inner_margin(egui::Margin::symmetric(6, 3))
                                .show(ui, |ui| {
                                    let response = ui.add(
                                        egui::Label::new(
                                            RichText::new(qualification.to_uppercase())
                                                .size(10.0)
                                                .color(paint(status::WARN)),
                                        )
                                        .wrap(),
                                    );
                                    response.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::WidgetType::Label,
                                            true,
                                            format!("warning: {qualification}"),
                                        )
                                    });
                                });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(entry.label.to_uppercase())
                                        .size(theme::CAPTION_PT)
                                        .color(paint(neutral::TEXT_PRIMARY)),
                                )
                                .wrap(),
                            );
                            note(
                                ui,
                                if section
                                    .domain
                                    .as_ref()
                                    .is_some_and(|domain| domain.logarithmic)
                                {
                                    "FIXED LOG SCALE"
                                } else {
                                    "FIXED SCALE"
                                },
                            );
                            theme::wide_ramp(ui, &entry.swatch, section.domain.as_ref());
                            let symbols = [
                                (Layer::Extrapolation, "• Extrapolated"),
                                (Layer::Age, "– Stale"),
                            ]
                            .into_iter()
                            .filter(|(layer, _)| legend.sections.iter().any(|s| s.layer == *layer))
                            .map(|(_, label)| label)
                            .collect::<Vec<_>>()
                            .join("    ");
                            if !symbols.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(symbols)
                                            .size(theme::CAPTION_PT)
                                            .color(paint(neutral::TEXT_SECONDARY)),
                                    )
                                    .wrap(),
                                );
                            }
                        },
                    );
                })
                .response
                .rect
        },
    )
    .inner
}

/// The persistent corner watermark, section 6.4.
///
/// Backed rather than bare: `text-tertiary` over a hot field falls under every
/// contrast floor in section 5.1, and a claim boundary that cannot be read is
/// not a claim boundary.
pub fn watermark(ui: &mut Ui) {
    egui::Frame::NONE
        .fill(theme::translucent(neutral::CANVAS, 0.72))
        .corner_radius(egui::CornerRadius::same(2))
        .inner_margin(egui::Margin::symmetric(5, 2))
        .show(ui, |ui| {
            ui.label(
                RichText::new("EXPERIMENTAL")
                    .size(10.0)
                    .color(paint(neutral::TEXT_SECONDARY)),
            );
        });
}

/// Labels the scale bar the scene drew, section 6.4.
///
/// The bar's geometry is in the scene so golden frames cover it; only the
/// number is added here, positioned from what the renderer reported rather
/// than from a second calculation of the same thing.
/// Returns the painted label/bar bounds so notices can leave them clear.
pub fn scale_label(painter: &egui::Painter, bar: &ScaleBar) -> egui::Rect {
    let text = if bar.length_km >= 1.0 {
        format!("{:.0} km", bar.length_km)
    } else {
        format!("{:.1} km", bar.length_km)
    };
    let anchor = egui::pos2(
        bar.left + bar.pixels / 2.0,
        bar.baseline - SCALE_TICK_PX - 2.0,
    );
    let galley = painter.layout_no_wrap(
        text,
        FontId::new(10.0, FontFamily::Monospace),
        paint(neutral::TEXT_PRIMARY),
    );
    let box_rect = egui::Rect::from_center_size(
        egui::pos2(anchor.x, anchor.y - galley.size().y / 2.0),
        galley.size() + egui::vec2(6.0, 2.0),
    );
    painter.rect_filled(
        box_rect,
        egui::CornerRadius::same(2),
        theme::translucent(neutral::CANVAS, 0.72),
    );
    painter.galley(
        egui::pos2(
            box_rect.center().x - galley.size().x / 2.0,
            box_rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        paint(neutral::TEXT_PRIMARY),
    );
    box_rect.union(egui::Rect::from_min_max(
        egui::pos2(bar.left, box_rect.top()),
        egui::pos2(bar.left + bar.pixels, bar.baseline + 1.0),
    ))
}

/// Labels the graticule at the map's edges, section 6.4.
///
/// The lines come from `chrome::graticule_lines`, the same list the scene draws
/// from, so a label can never name a parallel the map did not draw.
///
/// Labels leave the measured map chrome and previously placed labels clear.
pub fn graticule_labels(
    painter: &egui::Painter,
    projection: &DisplayTransform,
    viewport: egui::Rect,
    excluded: &[egui::Rect],
) {
    let bounds = projection.geographic_bounds();
    let (parallels, meridians) = bounds_graticule_lines(bounds);
    let font = FontId::new(10.0, FontFamily::Monospace);
    let mut occupied = excluded.to_vec();

    for latitude in parallels {
        let point = projection.project(latitude, bounds.west_deg());
        if point.y < viewport.top() + 8.0 || point.y > viewport.bottom() - 8.0 {
            continue;
        }
        if let Some(rect) = edge_label(
            painter,
            viewport,
            &occupied,
            egui::pos2(viewport.left() + 4.0, point.y),
            egui::Align2::LEFT_CENTER,
            &format::graticule_label(latitude, format::Axis::Latitude),
            font.clone(),
        ) {
            occupied.push(rect);
        }
    }
    for longitude in meridians {
        let point = projection.project(bounds.south_deg(), longitude);
        if let Some(rect) = edge_label(
            painter,
            viewport,
            &occupied,
            egui::pos2(point.x, viewport.top() + 4.0),
            egui::Align2::CENTER_TOP,
            &format::graticule_label(longitude, format::Axis::Longitude),
            font.clone(),
        ) {
            occupied.push(rect);
        }
    }
}

fn edge_label(
    painter: &egui::Painter,
    viewport: egui::Rect,
    excluded: &[egui::Rect],
    position: egui::Pos2,
    align: egui::Align2,
    text: &str,
    font: FontId,
) -> Option<egui::Rect> {
    let galley = painter.layout_no_wrap(text.to_owned(), font, paint(neutral::TEXT_SECONDARY));
    let rect = align.anchor_size(position, galley.size() + egui::vec2(5.0, 1.0));
    if !viewport.contains_rect(rect)
        || !painter.clip_rect().contains_rect(rect)
        || excluded.iter().any(|blocked| blocked.intersects(rect))
    {
        return None;
    }
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(2),
        theme::translucent(neutral::CANVAS, 0.72),
    );
    painter.galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        paint(neutral::TEXT_SECONDARY),
    );
    Some(rect)
}

/// A one-line summary of what the map is currently claiming.
pub fn map_footnote(ui: &mut Ui, layers: &LayerSet) {
    let hidden: Vec<&str> = Layer::all()
        .into_iter()
        // Context has its own persistent on/off/unavailable strip, so repeating
        // it here would consume map space without adding state.
        .filter(|layer| {
            !matches!(layer, Layer::Context | Layer::Graticule) && !layers.is_on(*layer)
        })
        .map(Layer::label)
        .collect();
    if hidden.is_empty() {
        return;
    }
    // Section 2.5 applies to the controls too: a reader who has switched a
    // layer off must be able to see that the map is now incomplete, or the
    // absence reads as the data's absence.
    ui.label(
        RichText::new(format!("Hidden: {}", hidden.join(", ")))
            .size(10.0)
            .color(paint(status::WARN)),
    );
}

/// A horizontal rule, re-exported so views need only import this module.
pub fn separator(ui: &mut Ui) {
    rule(ui);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_inspector_marks_extrapolation_only_for_a_reported_value()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_viz::inspect::{Availability, PresentRow};

        for (value, support_count, value_text, extrapolation) in [
            (
                CellValue::Withheld {
                    quality: CellQuality::Missing,
                },
                0,
                "withheld — no value at this cell",
                false,
            ),
            (
                CellValue::ReportedUnknownUncertainty { value: 0.0 },
                1,
                "0.00 m/s",
                true,
            ),
        ] {
            let row = ProductRow {
                kind: ProductKind::DirectObservedNowcast,
                availability: Availability::Present(Box::new(PresentRow {
                    product_id: "motion.authored".to_owned(),
                    measure: "PGV".to_owned(),
                    units: "m/s".to_owned(),
                    value,
                    support_count,
                    age_s: f64::NAN,
                    extrapolated: true,
                    dominant: true,
                    qualification: "authored".to_owned(),
                    review_only: false,
                })),
            };
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            ctx.enable_accesskit();
            let draw = || {
                ctx.run(egui::RawInput::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| product_row(ui, &row));
                })
            };
            drop(draw());
            let tree = draw()
                .platform_output
                .accesskit_update
                .ok_or("inspector accessibility tree")?;
            let labels = tree
                .nodes
                .iter()
                .flat_map(|(_, node)| [node.label(), node.value()])
                .flatten()
                .collect::<Vec<_>>();
            assert!(labels.contains(&value_text));
            assert_eq!(labels.contains(&"warning: extrapolated"), extrapolation);
            assert_eq!(labels.contains(&"warning: no support"), support_count == 0);
        }
        Ok(())
    }

    #[test]
    fn edge_labels_omit_partial_occlusions_and_outside_bounds() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 150.0));
        let painted = std::cell::Cell::new(None);
        let draw = |bounds, excluded: &[egui::Rect]| {
            ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    painted.set(edge_label(
                        ui.painter(),
                        bounds,
                        excluded,
                        egui::pos2(20.0, 30.0),
                        egui::Align2::LEFT_CENTER,
                        "35\u{b0}N",
                        FontId::new(10.0, FontFamily::Monospace),
                    ));
                });
            })
        };
        drop(draw(viewport, &[]));
        let clear = draw(viewport, &[]);
        let backing = painted
            .get()
            .expect("an unobstructed coordinate is painted");
        assert!(
            clear
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::epaint::Shape::Text(_)))
        );
        let partial =
            egui::Rect::from_min_size(backing.max - egui::vec2(1.0, 1.0), egui::vec2(10.0, 10.0));
        let occluded = draw(viewport, &[partial]);
        assert!(painted.get().is_none());
        assert!(
            !occluded
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::epaint::Shape::Text(_)))
        );
        drop(draw(
            egui::Rect::from_min_max(viewport.min, backing.max - egui::vec2(1.0, 0.0)),
            &[],
        ));
        assert!(
            painted.get().is_none(),
            "a partly clipped coordinate must be omitted"
        );
    }

    #[test]
    fn edge_labels_omit_partial_painter_clipping_after_camera_movement() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        // A panned/zoomed geographic content rectangle can extend beyond the
        // actual map clip. Containment in that content alone is insufficient.
        let content = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 150.0));
        let painted = std::cell::Cell::new(None);
        let draw = |clip| {
            ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    painted.set(edge_label(
                        &ui.painter().with_clip_rect(clip),
                        content,
                        &[],
                        egui::pos2(20.0, 30.0),
                        egui::Align2::LEFT_CENTER,
                        "35\u{b0}N",
                        FontId::new(10.0, FontFamily::Monospace),
                    ));
                });
            })
        };
        drop(draw(content));
        drop(draw(content));
        let backing = painted.get().expect("the unclipped coordinate is visible");
        let clipped = draw(egui::Rect::from_min_max(
            content.min,
            egui::pos2(backing.right() - 1.0, content.bottom()),
        ));
        assert!(
            painted.get().is_none(),
            "even a one-pixel clip must omit the whole coordinate"
        );
        assert!(
            !clipped
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::epaint::Shape::Text(_)))
        );
    }

    #[test]
    fn graticule_labels_preserve_coordinates_and_clear_measured_chrome()
    -> Result<(), Box<dyn std::error::Error>> {
        let bounds = eew_viz::camera::GeographicBounds::new(33.5, 36.5, -119.0, -114.5)?;
        let (parallels, meridians) = bounds_graticule_lines(bounds);
        let original: std::collections::BTreeSet<_> = parallels
            .into_iter()
            .map(|v| format::graticule_label(v, format::Axis::Latitude))
            .chain(
                meridians
                    .into_iter()
                    .map(|v| format::graticule_label(v, format::Axis::Longitude)),
            )
            .collect();
        let legend = eew_viz::legend::legend(
            eew_viz::legend::Surface::Field(Measure::Pga),
            ProductKind::DirectObservedNowcast,
            &LayerSet::default(),
        );
        for size in [egui::vec2(300.0, 244.0), egui::vec2(900.0, 600.0)] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            let projection = eew_viz::camera::MapCameraState::fit_bounds(
                bounds,
                eew_viz::layout::Rect::new(0.0, 0.0, size.x, size.y),
                1.0,
            )?
            .display_transform_for_bounds(bounds)?;
            let content = projection.content();
            let data_rect = egui::Rect::from_min_size(
                egui::pos2(content.x, content.y),
                egui::vec2(content.width, content.height),
            );
            let excluded = std::cell::Cell::new([egui::Rect::NOTHING; 3]);
            let mut output = egui::FullOutput::default();
            for _ in 0..2 {
                output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(ctx, |ui| {
                                let chrome = ui.available_rect_before_wrap();
                                let controls = ui.scope_builder(
                                    egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                                        chrome.min,
                                        egui::vec2(MAP_CONTROLS_W, MAP_CONTROLS_H),
                                    )),
                                    |ui| map_controls(ui, Some(1.0)),
                                );
                                let key = ui
                                    .scope_builder(egui::UiBuilder::new().max_rect(chrome), |ui| {
                                        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                                            map_field_key(
                                                ui,
                                                "Direct observed nowcast",
                                                "Experimental · uncertainty unknown",
                                                &legend,
                                            )
                                        })
                                    })
                                    .inner
                                    .inner;
                                assert!(key.width() <= MAP_SURFACE_KEY_W + 1.0);
                                assert!(key.left() >= controls.response.rect.right());
                                let notices = egui::Rect::from_min_max(
                                    egui::pos2(chrome.left(), chrome.bottom() - 70.0),
                                    egui::pos2(chrome.right() - 80.0, chrome.bottom()),
                                );
                                excluded.set([controls.response.rect, key, notices]);
                                graticule_labels(
                                    ui.painter(),
                                    &projection,
                                    data_rect,
                                    &excluded.get(),
                                );
                            });
                    },
                );
            }
            let mut labels = Vec::new();
            for clipped in &output.shapes {
                if let egui::epaint::Shape::Text(text) = &clipped.shape
                    && text.galley.job.text.contains('\u{b0}')
                {
                    assert!(original.contains(&text.galley.job.text));
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    assert!(data_rect.contains_rect(rect));
                    assert!(clipped.clip_rect.contains_rect(rect));
                    assert!(
                        excluded
                            .get()
                            .iter()
                            .all(|blocked| !blocked.intersects(rect)),
                        "coordinate meets chrome at {size:?}: {}",
                        text.galley.job.text
                    );
                    assert!(
                        labels
                            .iter()
                            .all(|earlier: &egui::Rect| !earlier.intersects(rect))
                    );
                    labels.push(rect);
                }
            }
            if size.x > 500.0 {
                assert!(
                    !labels.is_empty(),
                    "unobstructed coordinates must remain visible"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn map_notices_leave_controls_and_key_clear_and_scroll_from_keyboard()
    -> Result<(), Box<dyn std::error::Error>> {
        let camera = "VIEW · 1.00× FIT · FOLLOW ALL · F FIT";
        let context = "CONTEXT · Natural Earth Vector v5.1.2 · 1:110M · DISPLAY AID";
        let unplaced = "37 DETECTION(S) · 6 PICK(S) UNPLACED · NO AUTHORITATIVE STATION GEOMETRY";
        let legend = eew_viz::legend::legend(
            eew_viz::legend::Surface::Field(Measure::Pga),
            ProductKind::DirectObservedNowcast,
            &LayerSet::default(),
        );
        for size in [egui::vec2(300.0, 244.0), egui::vec2(900.0, 600.0)] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            ctx.enable_accesskit();
            ctx.style_mut(|style| style.animation_time = 0.0);
            let area_id = std::cell::Cell::new(egui::Id::NULL);
            let controls = std::cell::Cell::new(egui::Rect::NOTHING);
            let key = std::cell::Cell::new(egui::Rect::NOTHING);
            let notices = std::cell::Cell::new(egui::Rect::NOTHING);
            let scale = std::cell::Cell::new(egui::Rect::NOTHING);
            let draw = |pressed: Option<egui::Key>| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        events: pressed
                            .map(|key| egui::Event::Key {
                                key,
                                physical_key: None,
                                pressed: true,
                                repeat: false,
                                modifiers: egui::Modifiers::NONE,
                            })
                            .into_iter()
                            .collect(),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(ctx, |ui| {
                                let chrome = ui.available_rect_before_wrap();
                                let control = ui.scope_builder(
                                    egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                                        chrome.min,
                                        egui::vec2(MAP_CONTROLS_W, MAP_CONTROLS_H),
                                    )),
                                    |ui| map_controls(ui, Some(1.0)),
                                );
                                controls.set(control.response.rect);
                                let product = ui.scope_builder(
                                    egui::UiBuilder::new().max_rect(chrome),
                                    |ui| {
                                        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                                            map_field_key(
                                                ui,
                                                "Direct observed nowcast",
                                                "experimental · uncertainty unknown",
                                                &legend,
                                            );
                                        });
                                    },
                                );
                                key.set(product.response.rect);
                                scale.set(scale_label(
                                    ui.painter(),
                                    &ScaleBar {
                                        length_km: 50.0,
                                        pixels: 40.0,
                                        left: chrome.right() - 52.0,
                                        baseline: chrome.bottom() - 16.0,
                                    },
                                ));
                                let mut notice_chrome = chrome;
                                notice_chrome.max.x = scale.get().left() - rhythm::CONTROL_GAP;
                                let output = map_notices(
                                    ui,
                                    notice_chrome,
                                    controls.get().bottom().max(key.get().bottom()),
                                    |ui| {
                                        camera_map_status(ui, camera, false);
                                        context_map_status(ui, context, false);
                                        unplaced_products_status(ui, 37, 6);
                                    },
                                );
                                area_id.set(output.id);
                                notices.set(output.inner_rect);
                            });
                        assert!(crate::pressed_actions(ctx, None).is_empty());
                    },
                )
            };
            drop(draw(None));
            let initial = draw(None);
            assert!(
                notices.get().height() >= 16.0,
                "map notices have no readable viewport at {size:?}: {:?}, controls {:?}, key {:?}",
                notices.get(),
                controls.get(),
                key.get()
            );
            assert!(!notices.get().intersects(controls.get()));
            assert!(!notices.get().intersects(key.get()));
            assert!(!notices.get().intersects(scale.get()));
            let visible = |output: &egui::FullOutput, value: &str| {
                output.shapes.iter().any(|clipped| {
                    matches!(&clipped.shape, egui::epaint::Shape::Text(text)
                        if text.galley.job.text == value
                            && clipped.clip_rect.contains_rect(
                                text.galley.rect.translate(text.pos.to_vec2())))
                })
            };
            for fixed in [
                "FIT",
                "1.00×",
                "EXPERIMENTAL",
                "DIRECT OBSERVED NOWCAST",
                "50 km",
            ] {
                assert!(visible(&initial, fixed), "{fixed} clips at {size:?}");
            }
            let watermark = initial
                .shapes
                .iter()
                .find_map(|clipped| {
                    if let egui::epaint::Shape::Text(text) = &clipped.shape
                        && text.galley.job.text == "EXPERIMENTAL"
                    {
                        Some(text.galley.rect.translate(text.pos.to_vec2()))
                    } else {
                        None
                    }
                })
                .ok_or("missing experimental label")?;
            assert!(
                (notices.get().bottom() + rhythm::CONTROL_GAP - watermark.top()).abs() < 8.0,
                "map notices lost their bottom alignment at {size:?}"
            );
            if size.y > 300.0 {
                for notice in [camera, context, unplaced] {
                    assert!(visible(&initial, notice), "{notice} clips at {size:?}");
                }
                continue;
            }
            let focus_id = area_id.get().with("keyboard");
            for _ in 0..8 {
                drop(draw(Some(egui::Key::Tab)));
                drop(draw(None));
                if ctx.memory(egui::Memory::focused) == Some(focus_id) {
                    break;
                }
            }
            assert_eq!(ctx.memory(egui::Memory::focused), Some(focus_id));
            drop(draw(Some(egui::Key::ArrowDown)));
            assert!(
                egui::scroll_area::State::load(&ctx, area_id.get())
                    .unwrap()
                    .offset
                    .y
                    > 0.0
            );
            drop(draw(Some(egui::Key::ArrowUp)));
            let mut seen = std::collections::BTreeMap::<String, Vec<bool>>::new();
            for _ in 0..32 {
                let output = draw(None);
                for clipped in &output.shapes {
                    if let egui::epaint::Shape::Text(text) = &clipped.shape
                        && [camera, context, unplaced].contains(&text.galley.job.text.as_str())
                    {
                        let rows = seen
                            .entry(text.galley.job.text.clone())
                            .or_insert_with(|| vec![false; text.galley.rows.len()]);
                        assert_eq!(rows.len(), text.galley.rows.len());
                        for (index, row) in text.galley.rows.iter().enumerate() {
                            rows[index] |= clipped
                                .clip_rect
                                .contains_rect(row.rect().translate(text.pos.to_vec2()));
                        }
                    }
                }
                drop(draw(Some(egui::Key::ArrowDown)));
            }
            assert!(
                seen.len() == 3 && seen.values().flatten().all(|seen| *seen),
                "notices unreachable at {size:?}: {seen:?}"
            );
            drop(draw(Some(egui::Key::PageDown)));
            for _ in 0..8 {
                drop(draw(Some(egui::Key::PageUp)));
            }
            assert_eq!(
                egui::scroll_area::State::load(&ctx, area_id.get())
                    .unwrap()
                    .offset
                    .y,
                0.0
            );
            drop(draw(Some(egui::Key::Tab)));
            assert_ne!(ctx.memory(egui::Memory::focused), Some(focus_id));
        }
        Ok(())
    }

    #[test]
    fn accessible_replay_value_change_requests_a_seek() -> Result<(), Box<dyn std::error::Error>> {
        check_accessible_replay_value_change(true)
    }

    #[test]
    fn an_accessible_action_cannot_change_the_held_replay_position()
    -> Result<(), Box<dyn std::error::Error>> {
        check_accessible_replay_value_change(false)
    }

    fn check_accessible_replay_value_change(
        controls_enabled: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut clock_s = 12.0;
        let mut slider = None;
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    transport(
                        ui,
                        Transport {
                            clock_s: &mut clock_s,
                            playing: false,
                            last_observed: !controls_enabled,
                            controls_enabled,
                            duration_s: 900.0,
                            caption: "Historical development replay",
                        },
                    );
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                slider = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| node.role() == accesskit::Role::Slider)
                    .map(|(id, _)| *id)
                    .or(slider);
            }
        }
        let mut event = TransportEvent::default();
        let input = egui::RawInput {
            events: vec![egui::Event::AccessKitActionRequest(
                accesskit::ActionRequest {
                    action: accesskit::Action::SetValue,
                    target: slider.ok_or("replay slider missing")?,
                    data: Some(accesskit::ActionData::NumericValue(450.0)),
                },
            )],
            ..Default::default()
        };
        let _output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                event = transport(
                    ui,
                    Transport {
                        clock_s: &mut clock_s,
                        playing: false,
                        last_observed: !controls_enabled,
                        controls_enabled,
                        duration_s: 900.0,
                        caption: "Historical development replay",
                    },
                );
            });
        });
        let expected = if controls_enabled { 450.0 } else { 12.0 };
        assert!(
            (clock_s - expected).abs() < 1e-9,
            "slider reported {clock_s}"
        );
        assert_eq!(
            event.scrubbed, controls_enabled,
            "only a current slider can request a seek"
        );
        Ok(())
    }

    #[test]
    fn pipeline_labels_stay_readable_and_separate_at_available_widths()
    -> Result<(), Box<dyn std::error::Error>> {
        let rows = [
            ("Acquisition", "Archive objects"),
            ("Association", "Development; support required"),
            ("Observed motion", "Development; validity/health required"),
            ("Products", "Published"),
        ];
        for width in [148.0, 200.0, 420.0] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            ctx.enable_accesskit();
            let mut output = egui::FullOutput::default();
            for _ in 0..2 {
                output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 600.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(ctx, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                for (stage, state) in rows {
                                    pipeline_stage(ui, stage, state);
                                }
                            });
                    },
                );
            }
            let mut previous_bottom = 0.0_f32;
            for (stage, state) in rows {
                let text_rect = |value: &str| -> Result<egui::Rect, Box<dyn std::error::Error>> {
                    let clipped = output
                        .shapes
                        .iter()
                        .find(|clipped| {
                            matches!(
                                &clipped.shape,
                                egui::epaint::Shape::Text(text) if text.galley.job.text == value
                            )
                        })
                        .ok_or_else(|| format!("missing pipeline text {value}"))?;
                    let egui::epaint::Shape::Text(text) = &clipped.shape else {
                        return Err("unexpected non-text shape".into());
                    };
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    assert!(
                        clipped.clip_rect.contains_rect(rect),
                        "pipeline text {value} clips at width {width}: {rect:?}"
                    );
                    Ok(rect)
                };
                let stage_rect = text_rect(stage)?;
                let state_rect = text_rect(state)?;
                assert!(
                    !stage_rect.intersects(state_rect),
                    "pipeline stage/state overlap at width {width}: {stage}"
                );
                assert!(
                    stage_rect.top() >= previous_bottom && state_rect.top() >= previous_bottom,
                    "pipeline rows overlap at width {width}: {stage}"
                );
                previous_bottom = stage_rect.bottom().max(state_rect.bottom());
            }
        }
        Ok(())
    }

    #[test]
    fn map_key_keeps_complete_labels_inside_the_available_map()
    -> Result<(), Box<dyn std::error::Error>> {
        let legend = eew_viz::legend::legend(
            eew_viz::legend::Surface::Field(Measure::Pga),
            eew_products::ground_motion::ProductKind::DirectObservedNowcast,
            &LayerSet::default(),
        );
        for width in [220.0, 280.0, 480.0] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            ctx.enable_accesskit();
            let mut output = egui::FullOutput::default();
            for _ in 0..2 {
                output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 600.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(ctx, |ui| {
                                ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                                    map_field_key(
                                        ui,
                                        "Direct observed nowcast",
                                        "experimental · uncertainty unknown",
                                        &legend,
                                    );
                                });
                            });
                    },
                );
            }
            let mut labels = Vec::new();
            for clipped in &output.shapes {
                if let egui::epaint::Shape::Text(text) = &clipped.shape {
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    assert!(
                        clipped.clip_rect.contains_rect(rect),
                        "map key clips at width {width}: {} {rect:?}",
                        text.galley.job.text
                    );
                    assert!(
                        rect.left() >= MAP_CONTROLS_W + rhythm::CONTROL_GAP,
                        "map key reaches the map-control column at width {width}"
                    );
                    labels.push((text.galley.job.text.as_str(), rect));
                }
            }
            for expected in [
                "DIRECT OBSERVED NOWCAST",
                "EXPERIMENTAL · UNCERTAINTY UNKNOWN",
                "PEAK GROUND ACCELERATION (CM/S²)",
                "FIXED LOG SCALE",
                "0.1",
                "1000 cm/s²",
                "• Extrapolated    – Stale",
            ] {
                assert!(
                    labels.iter().any(|(label, _)| *label == expected),
                    "map key lost {expected} at width {width}"
                );
            }
            for (index, (label, rect)) in labels.iter().enumerate() {
                for (other, other_rect) in labels.iter().skip(index + 1) {
                    assert!(
                        !rect.intersects(*other_rect),
                        "map key overlaps at width {width}: {label} / {other}"
                    );
                }
            }
        }
        Ok(())
    }
}
