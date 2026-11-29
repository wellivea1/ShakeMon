//! Navigation-adjacent workspaces for map inspection and run diagnostics.
use crate::{
    Console, SideTab, View, client, field_ui, legend, motion_ui, panels, scene, site_ui, theme,
};
use eew_viz::{
    layout::{chrome, rhythm},
    tokens::neutral,
};
use egui::{RichText, Ui};
use theme::{paint, section};

impl Console {
    pub(super) fn system_window(&mut self, ctx: &egui::Context) {
        let mut open = self.system_visible;
        egui::Window::new("System status")
            .open(&mut open)
            .default_width(364.0)
            .max_height((ctx.content_rect().height() - 130.0).max(180.0))
            .vscroll(true)
            .show(ctx, |ui| {
                panels::external_reference(ui, &self.projected);
                panels::status_rail(ui, &self.backend, &self.projected);
                if let Some(id) = panels::alerts(ui, &self.alerts, &self.presentations) {
                    self.alerts.acknowledge(&id);
                }
            });
        self.system_visible = open;
    }

    pub(super) fn side_column(&mut self, ctx: &egui::Context) {
        if !self.inspector_visible {
            return;
        }
        let width = ctx.available_rect().width();
        egui::SidePanel::right("inspector")
            .default_width(chrome::INSPECTOR_W)
            .width_range(260.0..=(width * 0.46).clamp(260.0, 520.0))
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET)),
            )
            .show(ctx, |ui| self.inspector_panel(ui));
    }

    fn inspector_panel(&mut self, ui: &mut Ui) {
        let stations = self.view == View::Stations;
        ui.add_space(3.0);
        ui.heading(if stations {
            "Station inspector"
        } else {
            "Map inspector"
        });
        ui.add_space(8.0);
        if !stations {
            ui.horizontal_wrapped(|ui| {
                for (tab, title) in [
                    (SideTab::Inspect, "Inspect"),
                    (SideTab::Layers, "Layers"),
                    (SideTab::Legend, "Legend"),
                    (SideTab::Sites, "Sites"),
                ] {
                    ui.selectable_value(&mut self.tab, tab, title);
                }
            });
        }
        theme::rule(ui);
        if (stations || self.tab == SideTab::Inspect) && self.selected_motion.is_some() {
            if ui.button("Clear observation").clicked() {
                self.selected_motion = None;
            }
            if let Some(channel) =
                motion_ui::inspector(ui, &self.projected, self.selected_motion.as_ref())
            {
                self.selected_channel = Some(channel);
                self.reveal_waveform_channel = true;
                self.view = View::Waveforms;
            }
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt(("map-workspace", self.tab as u8, stations))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if stations && self.selected_station_observation.is_none() {
                    theme::note(
                        ui,
                        "Select a motion observation to inspect its original window and inputs.",
                    );
                } else {
                    self.inspector_tab(ui);
                }
            });
    }

    fn inspector_tab(&mut self, ui: &mut Ui) {
        match self.tab {
            SideTab::Inspect => self.inspect_workspace(ui),
            SideTab::Layers => {
                section(ui, "Field appearance");
                ui.checkbox(&mut self.cell_edges, "Show native cell edges");
                panels::layers(ui, &mut self.layers, self.projected.dominant());
                let unavailable = matches!(
                    self.map_context.state(),
                    crate::context::ContextLoadState::Unavailable(_)
                ) || self.context_render_error.is_some();
                panels::context_status(ui, &self.context_accessibility_text(None), unavailable);
            }
            SideTab::Legend => {
                let field = self
                    .projected
                    .map_field_info(self.measure)
                    .map(|(kind, _, _, _)| kind);
                if field.is_none() {
                    theme::note(ui, "No scalar field is available for this measure.");
                }
                panels::legend(ui, &legend::map_legend(self.surface(), field, &self.layers));
                if !self.projected.station_motion().is_empty() {
                    theme::note(
                        ui,
                        "Hollow station markers have no available PGA or PGV. A notch records clipping. An outer ring marks the selected observation.",
                    );
                }
            }
            SideTab::Sites => {
                if self.capture_omits_private_sites() {
                    theme::note(ui, "Monitored sites are hidden in this capture.");
                    return;
                }
                if ui.button("Open Sites workspace").clicked() {
                    self.view = View::Sites;
                }
                if let Some(outbound) = site_ui::panel(
                    ui,
                    &mut self.site_ui,
                    &self.projected,
                    &self.backend,
                    client::now_timestamp(),
                ) {
                    self.site_ui.dispatch(outbound, &self.client);
                }
            }
        }
    }

    pub(super) fn map_workspace(&mut self, ui: &mut Ui, replay_clock_stale: bool) {
        egui::TopBottomPanel::top("map_toolbar")
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::symmetric(12, 6)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Regional map");
                    if let Some(review) = self.projected.jma_bulletin() {
                        ui.label(format!("{} JMA stations", review.data.stations.len()));
                    }
                    if self.layers.is_on(eew_viz::layers::Layer::Field)
                        && let Some((_, grid, _, _)) = self.projected.map_field_info(self.measure)
                    {
                        ui.label(
                            RichText::new(format!("{} × {} cells", grid.rows(), grid.columns()))
                                .color(paint(neutral::TEXT_SECONDARY)),
                        )
                        .on_hover_text("Published grid rows × columns");
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.projected.jma_bulletin().is_none()
                            && self
                                .projected
                                .session()
                                .is_some_and(|s| s["jma_bulletin"].is_object())
                        {
                            if ui
                                .add_enabled(
                                    self.backend.connection.is_current(),
                                    egui::Button::new("View final JMA bulletin"),
                                )
                                .clicked()
                            {
                                self.client.request_from(
                                    &self.backend,
                                    client::Request::SeekTo(crate::nanos(self.replay_duration_s())),
                                );
                            }
                            if self.projected.dominant().is_none() {
                                return;
                            }
                        }

                        if self.projected.jma_bulletin().is_some()
                            && self.projected.dominant().is_none()
                        {
                            return;
                        }
                        ui.selectable_value(&mut self.measure, eew_viz::ramp::Measure::Pgv, "PGV")
                            .on_hover_text("Display peak ground velocity");
                        ui.selectable_value(&mut self.measure, eew_viz::ramp::Measure::Pga, "PGA")
                            .on_hover_text("Display peak ground acceleration");
                    });
                });
                if self.layers.is_on(eew_viz::layers::Layer::Stations)
                    && let Some(review) = self.projected.jma_bulletin()
                {
                    review.legend(ui);
                }
            });
        if self.station_strip_visible && ui.available_height() >= 420.0 {
            egui::TopBottomPanel::bottom("map_stations")
                .exact_height(96.0)
                .frame(
                    egui::Frame::NONE
                        .fill(paint(neutral::SURFACE_1))
                        .inner_margin(egui::Margin::symmetric(10, 4)),
                )
                .show_inside(ui, |ui| self.station_strip(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show_inside(ui, |ui| self.map(ui, replay_clock_stale));
    }

    fn station_strip(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.strong("Station observations");
            ui.label(self.projected.observation_count().to_string());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Open Stations").clicked() {
                    self.view = View::Stations;
                }
            });
        });
        if self.projected.observation_count() == 0 {
            theme::note(ui, "No station observations in this view.");
            return;
        }
        egui::ScrollArea::horizontal()
            .id_salt("map_station_strip")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for station in self.projected.stations() {
                        let selected = self.selected_station_observation.as_deref()
                            == Some(station.observation_id.as_str());
                        let reading = format!(
                            "{}  {:.2} {}",
                            station.measure, station.value, station.units
                        );
                        let state = if station.clipped {
                            "Clipped"
                        } else {
                            &station.quality
                        };
                        if observation_button(
                            ui,
                            &station.station_id,
                            &reading,
                            state,
                            selected,
                            &station.observation_id,
                        ) {
                            self.selected_station_observation =
                                Some(station.observation_id.clone());
                            self.selected_motion = None;
                            self.inspector_visible = true;
                            self.tab = SideTab::Inspect;
                            self.pinned = None;
                            self.field_pinned = None;
                        }
                    }
                    for item in self.projected.station_motion() {
                        let motion = &item.payload;
                        let (measure, value) = match self.measure {
                            eew_viz::ramp::Measure::Pga => ("PGA", &motion.pga),
                            eew_viz::ramp::Measure::Pgv => ("PGV", &motion.pgv),
                        };
                        let reading = value.peaks.as_ref().map_or_else(
                            || format!("{measure} vector unavailable"),
                            |v| {
                                format!(
                                    "{measure} vector  {:.2e} {}",
                                    v.three_component_vector, value.units
                                )
                            },
                        );
                        let state =
                            format!("{} · rev {}", motion.component_group, item.revision.get());
                        if observation_button(
                            ui,
                            &motion.station_id,
                            &reading,
                            &state,
                            self.selected_motion.as_ref() == Some(&item.product_id),
                            item.product_id.as_str(),
                        ) {
                            self.selected_motion = Some(item.product_id.clone());
                            self.selected_station_observation = None;
                            self.inspector_visible = true;
                            self.tab = SideTab::Inspect;
                            self.pinned = None;
                            self.field_pinned = None;
                        }
                    }
                });
            });
    }

    fn inspect_workspace(&mut self, ui: &mut Ui) {
        if let Some(review) = self.projected.jma_bulletin() {
            review.inspector(ui, &mut self.selected_jma_station);
            if self.projected.dominant().is_none() {
                crate::panels::external_reference(ui, &self.projected);
                return;
            }
        }
        if let Some(id) = self.selected_station_observation.as_deref() {
            if ui.button("Clear observation").clicked() {
                self.selected_station_observation = None;
                return;
            }
            if let Some(station) = self
                .projected
                .stations()
                .iter()
                .find(|s| s.observation_id == id)
            {
                section(ui, "Selected station");
                ui.heading(&station.station_id);
                theme::card(ui, |ui| {
                    ui.label(&station.measure);
                    ui.label(
                        RichText::new(format!("{:.3} {}", station.value, station.units))
                            .size(21.0)
                            .monospace(),
                    );
                    theme::field(ui, "Quality", &station.quality);
                    theme::field(ui, "Clipped", if station.clipped { "yes" } else { "no" });
                    theme::field(
                        ui,
                        "Recorded data age",
                        &format!("{:.2} s", station.data_age_s),
                    );
                    theme::field(
                        ui,
                        "Uncertainty (σ ln)",
                        &format!("{:.3}", station.sigma_ln),
                    );
                });
                section(ui, "Original observation");
                theme::stacked_field(ui, "Identity", &station.observation_id);
                theme::stacked_field(ui, "Component", &station.component);
            } else {
                section(ui, "Observation unavailable");
                theme::stacked_field(ui, "Original identity", id);
            }
            return;
        }
        let sources: std::collections::BTreeSet<_> = self
            .projected
            .source_predictions()
            .iter()
            .map(|p| p.payload.source.product_id.as_str())
            .collect();
        if sources.len() > 1
            || (!sources.is_empty() && !self.projected.direct_nowcasts().is_empty())
        {
            section(ui, "Displayed map");
            let mut selected = self.projected.map_source.clone();
            egui::ComboBox::from_id_salt("map-earthquake")
                .width(ui.available_width())
                .selected_text(selected.as_deref().unwrap_or("Automatic"))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut selected, None, "Automatic");
                    for id in &sources {
                        ui.selectable_value(&mut selected, Some((*id).to_owned()), *id);
                    }
                });
            if selected != self.projected.map_source {
                self.projected.map_source = selected;
                self.pinned = None;
                self.field_pinned = None;
                self.map_camera = None;
            }
        }
        section(ui, "Field selection");
        if field_ui::picker(ui, &self.projected, &mut self.selected_field) {
            self.field_pinned = None;
            self.pinned = None;
        }
        if let Some(id) = &self.selected_field {
            field_ui::cell_picker(ui, &self.projected, id, &mut self.field_pinned);
            if self.field_pinned.is_some() && ui.button("Release cell").clicked() {
                self.field_pinned = None;
            }
            let point = self.field_pinned.or_else(|| {
                self.hovered
                    .zip(scene::map_projection(
                        &self.projected,
                        self.map_camera.as_ref(),
                    ))
                    .and_then(|(point, proj)| field_ui::geographic_focus(&proj, point))
            });
            field_ui::inspector(
                ui,
                &self.projected,
                id,
                point.as_ref(),
                self.backend.position_s(),
                self.field_pinned.is_some(),
            );
            return;
        }
        if let Some(inspection) = self.inspection() {
            if self.pinned.is_some() && ui.button("Release cell").clicked() {
                self.pinned = None;
            }
            panels::inspector(ui, Some(&inspection), self.measure);
            return;
        }
        theme::note(
            ui,
            "Point at a cell to inspect it. Click to hold its values.",
        );
        section(ui, "Displayed surface");
        if !self.layers.is_on(eew_viz::layers::Layer::Field) {
            theme::note(ui, "The scalar field layer is hidden.");
        } else if let Some((kind, grid, id, _)) = self.projected.map_field_info(self.measure) {
            theme::card(ui, |ui| {
                ui.strong(kind.label().replace('_', " "));
                theme::field(
                    ui,
                    "Native grid",
                    &format!("{} × {} cells", grid.rows(), grid.columns()),
                );
                theme::field(
                    ui,
                    "Cells with values",
                    &format!(
                        "{} / {}",
                        self.projected.numeric_cells(self.measure),
                        u64::from(grid.rows()) * u64::from(grid.columns())
                    ),
                );
                theme::stacked_field(
                    ui,
                    "Cell span (latitude × longitude)",
                    &format!(
                        "{:.3}° × {:.3}°",
                        (grid.max_latitude_deg() - grid.min_latitude_deg())
                            / f64::from(grid.rows()),
                        (grid.max_longitude_deg() - grid.min_longitude_deg())
                            / f64::from(grid.columns())
                    ),
                );
                if let Some(frame) = self.projected.direct_nowcast(self.measure) {
                    theme::field(
                        ui,
                        "Support radius",
                        &format!("{} km", frame.config.radius_km),
                    );
                    theme::stacked_field(
                        ui,
                        "Input amplitude",
                        "Larger of the two horizontal component peaks",
                    );
                }
                theme::field(ui, "Display units", self.measure.units());
                theme::stacked_field(ui, "Original product", id);
            });
        } else {
            theme::note(
                ui,
                "No field with this measure and supported units is available.",
            );
        }
        if self.projected.catalogue_map_origin().is_some() {
            panels::external_reference(ui, &self.projected);
        }
        if let Some(point) = self.projected.hypocenter() {
            section(ui, "Source geometry");
            theme::card(ui, |ui| {
                theme::field(
                    ui,
                    "Hypocentre depth",
                    &format!("{:.1} km", point.depth_km()),
                );
                theme::field(
                    ui,
                    "Rupture patches",
                    &self.projected.patches().len().to_string(),
                );
            });
        }
        panels::track_summary(ui, &self.projected);
    }
}

fn observation_button(
    ui: &mut Ui,
    station: &str,
    reading: &str,
    state: &str,
    selected: bool,
    identity: &str,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(164.0, 56.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            true,
            selected,
            format!("{station} {reading} {state} {identity}"),
        )
    });
    if ui.is_rect_visible(rect) {
        let painter = ui.painter_at(rect);
        painter.rect_filled(
            rect,
            4.0,
            paint(if selected {
                neutral::SELECTION_BG
            } else {
                neutral::SURFACE_2
            }),
        );
        let border = if selected || response.has_focus() || response.hovered() {
            neutral::ACCENT
        } else {
            neutral::HAIRLINE
        };
        painter.rect_stroke(
            rect,
            4.0,
            egui::Stroke::new(1.0_f32, paint(border)),
            egui::StrokeKind::Inside,
        );
        for (y, text, size, colour) in [
            (4.0, station, 14.0, neutral::TEXT_PRIMARY),
            (23.0, reading, 12.0, neutral::TEXT_PRIMARY),
            (39.0, state, 10.5, neutral::TEXT_SECONDARY),
        ] {
            painter.text(
                rect.min + egui::vec2(9.0, y),
                egui::Align2::LEFT_TOP,
                text,
                egui::FontId::proportional(size),
                paint(colour),
            );
        }
    }
    response
        .on_hover_text(format!("{identity} · {reading} · {state}"))
        .clicked()
}
