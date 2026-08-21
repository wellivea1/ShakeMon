//! The console's top-level destinations.
//!
//! The map is one view of the run, not the whole of it. Three others exist
//! because the map cannot answer their questions without lying about scale:
//! comparing whole surfaces across product kinds, reading every station at
//! once, and following a value back to what produced it.
//!
//! Every view is built from the same bundled products the map draws. None of
//! them computes a scientific value; where a view has nothing to show it says
//! so, rather than filling the space.

use crate::{
    paint::paint_scene,
    panels,
    projection::Projected,
    theme::{self, Tone, chip, field, note, paint, section},
};
use eew_products::ground_motion::ProductKind;
use eew_viz::{
    format,
    layers::{Basis, LayerSet},
    layout::{Rect as VizRect, rhythm},
    ramp::Measure,
    tokens::neutral,
};
use egui::{Align, FontFamily, FontId, Layout, RichText, Ui};

/// Which destination the navigation rail has selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// The replay map.
    Map,
    /// Whole surfaces compared across product kinds.
    Products,
    /// Every station observation as a table.
    Stations,
    /// Component traces from the open session.
    Waveforms,
    /// Product lineage and identities.
    Provenance,
}

impl View {
    /// Every destination, in rail order.
    pub const fn all() -> [Self; 5] {
        [
            Self::Map,
            Self::Products,
            Self::Stations,
            Self::Waveforms,
            Self::Provenance,
        ]
    }

    /// The label under the glyph.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Map => "Map",
            Self::Products => "Products",
            Self::Stations => "Stations",
            Self::Waveforms => "Waveforms",
            Self::Provenance => "Lineage",
        }
    }
}

/// Draws the navigation rail, one row per destination.
///
/// Glyphs are drawn rather than typed: a bundled text font has no icon set,
/// and a glyph that renders as a missing-character box on one machine is worse
/// than no glyph at all.
pub fn nav_rail(ui: &mut Ui, current: &mut View) {
    for view in View::all() {
        let active = *current == view;
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 52.0), egui::Sense::click());
        if response.clicked() {
            *current = view;
        }
        // The rail is drawn with the painter, which produces no accessible node
        // on its own: four navigation destinations were invisible to assistive
        // technology while looking perfectly good on screen.
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                true,
                active,
                view.label(),
            )
        });
        let hovered = response.hovered();
        let painter = ui.painter_at(rect);

        if active {
            painter.rect_filled(rect, 0.0, paint(neutral::SURFACE_2));
            // A left accent bar, so the active destination is legible without
            // relying on the fill difference alone.
            painter.rect_filled(
                egui::Rect::from_min_size(rect.min, egui::vec2(2.0, rect.height())),
                0.0,
                paint(neutral::ACCENT),
            );
        } else if hovered {
            painter.rect_filled(rect, 0.0, paint(neutral::SURFACE_1));
        }

        let tint = if active {
            neutral::TEXT_PRIMARY
        } else {
            neutral::TEXT_TERTIARY
        };
        let glyph_centre = egui::pos2(rect.center().x, rect.top() + 17.0);
        glyph(&painter, view, glyph_centre, tint);

        painter.text(
            egui::pos2(rect.center().x, rect.bottom() - 10.0),
            egui::Align2::CENTER_CENTER,
            view.label(),
            FontId::new(9.0, FontFamily::Proportional),
            paint(tint),
        );
        response.on_hover_text(view.label());
    }
}

/// Draws a destination's glyph as plain geometry.
fn glyph(painter: &egui::Painter, view: View, centre: egui::Pos2, tint: eew_viz::color::Rgb) {
    let stroke = egui::Stroke::new(1.2_f32, paint(tint));
    let size = 7.0_f32;
    match view {
        View::Map => {
            // A grid: what the map is.
            for offset in [-size, 0.0, size] {
                painter.line_segment(
                    [
                        egui::pos2(centre.x - size, centre.y + offset),
                        egui::pos2(centre.x + size, centre.y + offset),
                    ],
                    stroke,
                );
                painter.line_segment(
                    [
                        egui::pos2(centre.x + offset, centre.y - size),
                        egui::pos2(centre.x + offset, centre.y + size),
                    ],
                    stroke,
                );
            }
        }
        View::Products => {
            // Four panes: small multiples.
            for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                painter.rect_stroke(
                    egui::Rect::from_center_size(
                        egui::pos2(centre.x + dx * 4.0, centre.y + dy * 4.0),
                        egui::vec2(6.0, 6.0),
                    ),
                    0.0,
                    stroke,
                    egui::StrokeKind::Middle,
                );
            }
        }
        View::Stations => {
            // The station triangle used on every seismic map.
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(centre.x, centre.y - size),
                    egui::pos2(centre.x + size, centre.y + size * 0.7),
                    egui::pos2(centre.x - size, centre.y + size * 0.7),
                ],
                egui::Color32::TRANSPARENT,
                stroke,
            ));
        }
        View::Waveforms => {
            // A trace: what the view draws. Geometry rather than a glyph,
            // because a bundled text font has no icon set and a missing
            // character box is worse than no icon at all.
            let mut previous = egui::pos2(centre.x - size, centre.y);
            for (step, height) in [(0.4_f32, 0.3_f32), (0.8, -1.0), (1.2, 0.8), (2.0, 0.0)] {
                let next = egui::pos2(
                    centre.x - size + size * step,
                    centre.y + size * height * 0.6,
                );
                painter.line_segment([previous, next], stroke);
                previous = next;
            }
        }
        View::Provenance => {
            // A chain of links descending: what produced what.
            for y in [centre.y - size, centre.y, centre.y + size] {
                painter.line_segment(
                    [
                        egui::pos2(centre.x - size, y),
                        egui::pos2(centre.x + size * 0.2, y),
                    ],
                    stroke,
                );
            }
            painter.line_segment(
                [
                    egui::pos2(centre.x - size, centre.y - size),
                    egui::pos2(centre.x - size, centre.y + size),
                ],
                stroke,
            );
        }
    }
}

/// Compares whole surfaces across product kinds, planning/12 section 9.1.
///
/// The inspector compares one cell across kinds; this compares the entire
/// surface. Both exist because the two questions have different answers: a
/// prediction and an assimilated grid can agree at the cell a reader happens
/// to pin while disagreeing everywhere else.
pub fn products(
    ui: &mut Ui,
    projected: &Projected,
    clock_s: f64,
    measure: Measure,
    layers: &LayerSet,
) {
    section(ui, "Surfaces by product kind");
    note(
        ui,
        "Each panel renders the same region at the same clock. \
         A kind with no panel produced nothing in this run.",
    );
    ui.add_space(rhythm::CONTROL_GAP);

    let columns = f32::from(COLUMNS);
    // The scroll area's own width, less the gaps between cards. `available_width`
    // is read here, before any row is opened: inside a horizontal layout it
    // reports what is left in that row, which is how the first card came to be
    // sized for the whole panel.
    let width = ((ui.available_width() - rhythm::CONTROL_GAP * columns) / columns).max(160.0);
    let card_height = (width * 0.62).clamp(110.0, 240.0);

    let kinds = [
        ProductKind::SourcePrediction,
        ProductKind::ObservationUpdated,
        ProductKind::DirectObservedNowcast,
        ProductKind::Fused,
        ProductKind::FinalizedReference,
    ];

    let mut index = 0;
    while index < kinds.len() {
        ui.horizontal_top(|ui| {
            for kind in kinds.iter().skip(index).take(usize::from(COLUMNS)) {
                // The layout is stated rather than inherited. A child ui built
                // inside a horizontal row inherits that row's direction, so the
                // card's own label-and-value rows flowed sideways across the
                // panel instead of stacking.
                ui.allocate_ui_with_layout(
                    egui::vec2(width, card_height + CARD_TEXT_H),
                    Layout::top_down(Align::Min),
                    |ui| {
                        product_card(ui, projected, *kind, clock_s, measure, layers, card_height);
                    },
                );
            }
        });
        index += usize::from(COLUMNS);
    }

    ui.add_space(rhythm::SECTION_GAP);
    product_ledger(ui, projected);
}

/// Every product the backend holds, drawn or not.
///
/// The panels above show what this console can render. This shows what it was
/// sent. Campaign section 9.1 requires the client to accept the whole product
/// set — detections, picks, hypotheses, magnitude state, intensity, and
/// experimental decisions — before any of it can be produced; a kind that
/// arrives with no view is listed here rather than dropped, so the first real
/// one is visible on the day it appears instead of silently absent.
fn product_ledger(ui: &mut Ui, projected: &Projected) {
    section(ui, "Products held");
    let current = projected.current();
    if current.is_empty() {
        note(ui, "The backend holds no current product.");
    } else {
        for held in &current {
            theme::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(kind_label(held.kind))
                            .size(theme::SMALL_PT)
                            .color(paint(neutral::TEXT_PRIMARY)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // Said on every row, because "not drawn" is the state a
                        // reader is most likely to mistake for "not sent".
                        if held.drawn {
                            chip(ui, "drawn", Tone::Info);
                        } else {
                            chip(ui, "held, no view", Tone::Warn);
                        }
                    });
                });
                ui.add_space(rhythm::LABEL_GAP);
                field(ui, "Product", held.product_id.as_str());
                field(ui, "Revision", &held.revision.get().to_string());
                field(ui, "Lifecycle", lifecycle_label(held.lifecycle));
                field(ui, "Producer", &held.producer);
                field(ui, "Payload schema", &held.payload_schema_version);
            });
            ui.add_space(rhythm::LABEL_GAP);
        }
    }

    // Disagreement is shown, never resolved. This console has no basis for
    // preferring one component's answer to another's, and choosing quietly
    // would hide that a choice was made.
    let contested = projected.contested_kinds();
    if !contested.is_empty() {
        ui.add_space(rhythm::LABEL_GAP);
        note(
            ui,
            &format!(
                "More than one producer published: {}. Both are held; this console does not \
                 choose between them.",
                contested
                    .iter()
                    .map(|kind| kind_label(*kind))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }

    let withdrawn = projected.withdrawn();
    if !withdrawn.is_empty() {
        section(ui, "Withdrawn");
        note(
            ui,
            "Retained with the producer's reason. A value that was on the screen \
             and then was not is a different event from one that never arrived.",
        );
        ui.add_space(rhythm::LABEL_GAP);
        for held in withdrawn {
            theme::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(kind_label(held.kind))
                            .size(theme::SMALL_PT)
                            .color(paint(neutral::TEXT_PRIMARY)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        chip(ui, lifecycle_label(held.lifecycle), Tone::Fail);
                    });
                });
                ui.add_space(rhythm::LABEL_GAP);
                field(ui, "Product", held.product_id.as_str());
                field(ui, "Revision", &held.revision.get().to_string());
                field(
                    ui,
                    "Reason",
                    held.status_reason.as_deref().unwrap_or(format::UNAVAILABLE),
                );
            });
            ui.add_space(rhythm::LABEL_GAP);
        }
    }
}

fn kind_label(kind: eew_protocol::ProductKind) -> String {
    format!("{kind:?}")
        .chars()
        .enumerate()
        .flat_map(|(index, character)| {
            if character.is_uppercase() && index > 0 {
                vec![' ', character]
            } else {
                vec![character]
            }
        })
        .collect::<String>()
        .to_uppercase()
}

const fn lifecycle_label(lifecycle: eew_protocol::Lifecycle) -> &'static str {
    match lifecycle {
        eew_protocol::Lifecycle::Active => "active",
        eew_protocol::Lifecycle::Final => "final",
        eew_protocol::Lifecycle::Cancelled => "cancelled",
        eew_protocol::Lifecycle::Expired => "expired",
    }
}

/// Height reserved under a thumbnail for its heading and statistics.
///
/// Fixed, so a card with a longer model identifier cannot make its row taller
/// than its neighbour and stagger the grid.
const CARD_TEXT_H: f32 = 132.0;

/// Panels per row in the product comparison.
///
/// Held as a `u8` so both uses — a slice length and a width divisor — are
/// reached by total conversions rather than by a second constant that has to
/// be kept in step.
const COLUMNS: u8 = 2;

fn product_card(
    ui: &mut Ui,
    projected: &Projected,
    kind: ProductKind,
    clock_s: f64,
    measure: Measure,
    layers: &LayerSet,
    height: f32,
) {
    theme::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(kind.label().replace('_', " ").to_uppercase())
                    .size(theme::SMALL_PT)
                    .color(paint(neutral::TEXT_PRIMARY)),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kind.is_review_only() {
                    chip(ui, "review only", Tone::Fail);
                }
            });
        });
        note(ui, Basis::for_product(kind).label());
        ui.add_space(rhythm::LABEL_GAP);

        let Some(grid) = projected
            .motions()
            .into_iter()
            .find(|candidate| candidate.product_kind == kind)
        else {
            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), height),
                egui::Sense::hover(),
            );
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, paint(neutral::CANVAS));
            painter.rect_stroke(
                rect,
                0.0,
                egui::Stroke::new(rhythm::HAIRLINE, paint(neutral::HAIRLINE)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "not produced",
                FontId::new(theme::SMALL_PT, FontFamily::Proportional),
                paint(neutral::TEXT_TERTIARY),
            );
            note(ui, "No product of this kind exists in this run.");
            return;
        };

        // The thumbnail is the same scene at a smaller viewport, so it cannot
        // depict something the map would not.
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::hover(),
        );
        let viewport = VizRect::new(rect.min.x, rect.min.y, rect.width(), rect.height());
        let scene = crate::scene::build(projected, viewport, clock_s, measure, layers, None);
        paint_scene(&ui.painter_at(rect), &scene);

        ui.add_space(rhythm::LABEL_GAP);
        let supported = grid.supported_cell_count();
        let total = grid.grid.cell_count();
        field(ui, "Measure", &format!("{} {}", grid.measure, grid.units));
        field(ui, "Cells reported", &format!("{supported} / {total}"));
        field(ui, "Model", &grid.model_id);
        ui.horizontal(|ui| {
            chip(ui, &grid.qualification.replace('_', " "), Tone::Warn);
        });
    });
}

/// Every station observation, section 8.1's observation surface.
pub fn stations(ui: &mut Ui, projected: &Projected, clock_s: f64) {
    section(ui, "Direct observations");
    let stations = projected.stations();
    if stations.is_empty() {
        note(ui, "No station reported in this run.");
        return;
    }
    note(
        ui,
        &format!(
            "{} stations \u{b7} bundled synthetic values",
            stations.len()
        ),
    );
    ui.add_space(rhythm::CONTROL_GAP);

    let arrival_fields = projected.arrival_fields();
    // A unit viewport: this table reads cell values, and needs a projection to
    // find them, not to draw. With nothing published there is no grid and no
    // table, which is the same answer the map gives.
    let Some(grid) = projected.grid() else {
        note(ui, "No product has been published.");
        return;
    };
    let projection = crate::scene::map_projection(projected, VizRect::new(0.0, 0.0, 1.0, 1.0));
    let Some(projection) = projection else {
        note(ui, "No product has been published.");
        return;
    };

    egui::Grid::new("station-table")
        .num_columns(7)
        .striped(true)
        .spacing(egui::vec2(rhythm::SECTION_GAP, 6.0))
        .show(ui, |ui| {
            for heading in ["Station", "Value", "sigma ln", "Age", "Quality", "P", "S"] {
                ui.label(
                    RichText::new(heading.to_uppercase())
                        .size(10.0)
                        .color(paint(neutral::TEXT_TERTIARY)),
                );
            }
            ui.end_row();

            for observation in stations {
                let mono = |text: String| {
                    RichText::new(text)
                        .font(FontId::new(theme::MONO_PT, FontFamily::Monospace))
                        .color(paint(neutral::TEXT_PRIMARY))
                };
                ui.label(mono(observation.station_id.clone()));
                ui.label(mono(format!(
                    "{:.2} {}",
                    observation.value, observation.units
                )));
                ui.label(mono(format!("{:.2}", observation.sigma_ln)));
                ui.label(mono(format::age(observation.data_age_s)));
                chip(
                    ui,
                    &observation.quality,
                    if observation.quality == "ok" {
                        Tone::Ok
                    } else {
                        Tone::Warn
                    },
                );

                // Arrival state at the station's own cell, read from the
                // arrival field rather than recomputed here.
                for field_index in 0..2 {
                    let text = arrival_fields
                        .get(field_index)
                        .and_then(|arrival| {
                            let point = projection.project_point(&observation.location);
                            let (row, column) = projection.cell_at(grid, point)?;
                            let index =
                                (row as usize) * (grid.columns() as usize) + (column as usize);
                            let nominal = *arrival.nominal_s.get(index)?;
                            if !nominal.is_finite() || nominal >= f64::MAX {
                                return None;
                            }
                            Some(
                                format::Arrival::classify(nominal, clock_s, None)
                                    .render(arrival.phase.label()),
                            )
                        })
                        .unwrap_or_else(|| format::UNAVAILABLE.to_owned());
                    ui.label(
                        RichText::new(text)
                            .font(FontId::new(theme::MONO_PT, FontFamily::Monospace))
                            .color(paint(neutral::TEXT_SECONDARY)),
                    );
                }
                ui.end_row();
            }
        });

    ui.add_space(rhythm::SECTION_GAP);
    // An archive session and the bundled demo produce empty tables for opposite
    // reasons, and saying the wrong one is a false statement about where the
    // absence came from.
    note(
        ui,
        if projected.session().is_some() {
            "This run publishes no station state. The detector that would \
             produce it is not built, so the table is empty because nothing \
             computed it rather than because the archive holds nothing."
        } else {
            "These are fixture values from the bundled scenario. \
             No instrument produced them."
        },
    );
}

/// Product lineage: what exists, what produced it, and under what claim.
pub fn provenance(ui: &mut Ui, projected: &Projected) {
    section(ui, "Replay");
    // What is actually loaded. This is the surface a reader consults to find
    // out where a number came from, so naming the bundled demo while an archive
    // is open would be a false provenance statement on the provenance screen.
    match projected.session() {
        Some(session) => {
            let text = |key: &str| {
                session
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(format::UNAVAILABLE)
                    .to_owned()
            };
            let count = |key: &str| {
                session
                    .get(key)
                    .and_then(serde_json::Value::as_u64)
                    .map_or_else(|| format::UNAVAILABLE.to_owned(), |value| value.to_string())
            };
            field(ui, "Name", &text("session_id"));
            field(ui, "Evidence", &text("evidence_class").replace('_', " "));
            field(ui, "Provider", &text("provider"));
            field(ui, "Records admitted", &count("records_read"));
            field(ui, "Records refused", &count("records_refused"));
        }
        None => field(ui, "Name", crate::scene::REPLAY_LABEL),
    }
    match projected.grid() {
        Some(grid) => {
            field(ui, "Grid", grid.grid_id.as_str());
            field(ui, "CRS", grid.crs.as_str());
            field(
                ui,
                "Extent",
                &format!(
                    "{} \u{2013} {}",
                    format::coordinate(grid.min_latitude_deg()),
                    format::coordinate(grid.max_latitude_deg())
                ),
            );
        }
        // Lineage for products that have not arrived would be lineage for
        // nothing.
        None => note(ui, "No product has been published."),
    }

    section(ui, "Arrival fields");
    for arrival in projected.arrival_fields() {
        theme::card(ui, |ui| {
            ui.label(
                RichText::new(format!("{}-PHASE", arrival.phase.label()))
                    .size(theme::SMALL_PT)
                    .color(paint(neutral::TEXT_PRIMARY)),
            );
            ui.add_space(rhythm::LABEL_GAP);
            field(ui, "Product", &arrival.product_id);
            field(ui, "Source revision", &arrival.source_revision_id);
            field(ui, "Representation", &arrival.source_representation);
            field(ui, "Velocity model", &arrival.velocity_model_id);
            field(ui, "Evidence", &arrival.evidence_class);
        });
        ui.add_space(rhythm::LABEL_GAP);
    }

    section(ui, "Ground-motion products");
    for grid in projected.motions() {
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(grid.product_kind.label().replace('_', " ").to_uppercase())
                        .size(theme::SMALL_PT)
                        .color(paint(neutral::TEXT_PRIMARY)),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    chip(ui, &grid.qualification.replace('_', " "), Tone::Warn);
                });
            });
            ui.add_space(rhythm::LABEL_GAP);
            field(ui, "Product", &grid.product_id);
            field(ui, "Schema", &grid.schema_version);
            field(ui, "Model", &grid.model_id);
            field(
                ui,
                "Source revision",
                grid.source_revision_id
                    .as_deref()
                    .unwrap_or(format::UNAVAILABLE),
            );
            field(
                ui,
                "Cells reported",
                &format!(
                    "{} / {}",
                    grid.supported_cell_count(),
                    grid.grid.cell_count()
                ),
            );
        });
        ui.add_space(rhythm::LABEL_GAP);
    }

    section(ui, "What this is not");
    // Two different situations, and one sentence cannot describe both. Telling
    // a reader that records from a named archive came from a bundled fixture is
    // the same class of error as the reverse, and this is the panel where it
    // would be believed.
    note(
        ui,
        if projected.session().is_some() {
            "The waveforms in this run are raw counts admitted from the archive \
             named above, drawn as recorded. No detector, magnitude, or \
             ground-motion product exists here; nothing has been validated \
             against reviewed results, no product is operationally qualified, \
             and the system has no warning capability."
        } else {
            "Every value above comes from a bundled fixture and a \
             project-authored synthetic attenuation relation. Nothing here has \
             been validated against recorded ground motion, no product is \
             operationally qualified, and the system has no warning capability."
        },
    );
    ui.add_space(rhythm::CONTROL_GAP);
    panels::separator(ui);
    ui.add_space(rhythm::CONTROL_GAP);
    note(ui, eew_viz::DISCLAIMER);
}
