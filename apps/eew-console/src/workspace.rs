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

pub(super) const SIDE_DOCK_MIN_WIDTH: f32 = 900.;

fn map_mark_row(ui: &mut Ui, label: &str, draw: impl FnOnce(&egui::Painter, egui::Pos2)) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(28., 23.), egui::Sense::hover());
        draw(ui.painter(), r.center());
        ui.label(label);
    });
}

impl Console {
    pub(super) fn system_window(&mut self, ctx: &egui::Context) {
        let mut open = self.system_visible;
        egui::Window::new("Connection and alerts")
            .open(&mut open)
            .default_width(364.0)
            .max_height((ctx.content_rect().height() - 130.0).max(180.0))
            .vscroll(true)
            .show(ctx, |ui| {
                match theme::tabs(
                    ui,
                    "system status tabs",
                    &["Connection", "Alerts", "Sources", "Display"],
                ) {
                    0 => {
                        ui.horizontal(|ui| {
                            let _metric = panels::app_bar_metric(
                                ui,
                                "Products",
                                &self.backend.products.len().to_string(),
                                None,
                            );
                            let _metric = panels::app_bar_metric(
                                ui,
                                "Observations",
                                &self.projected.observation_count().to_string(),
                                None,
                            );
                        });
                        panels::status_rail(ui, &self.backend, &self.projected);
                    }
                    1 => {
                        if let Some(id) = panels::alerts(ui, &self.alerts, &self.presentations) {
                            self.alerts.acknowledge(&id);
                        }
                        if ui.button("Open Alerts workspace").clicked() {
                            self.view = View::Alerts;
                        }
                    }
                    2 => {
                        panels::external_reference(ui, &self.projected);
                        if ui.button("Open lineage").clicked() {
                            self.view = View::Provenance;
                        }
                    }
                    _ => {
                        ui.checkbox(&mut self.operator.dark, "Night palette");
                        ui.label(
                            "Natural Earth terrain and places · Census and USGS South Bay detail",
                        );
                        if ui.button("Keyboard shortcuts").clicked() {
                            self.shortcuts_visible = true;
                        }
                        if ui.button("Alert presentations").clicked() {
                            self.view = View::Alerts;
                        }
                    }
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

    pub(super) fn open_field_inspector(&mut self, field: field_ui::Selection) {
        self.view = View::Map;
        self.tab = SideTab::Inspect;
        self.inspector_visible = true;
        self.selected_motion = None;
        self.selected_station_observation = None;
        self.selected_field = Some(field);
        self.field_pinned = None;
        self.pinned = None;
    }

    pub(super) fn open_motion_inspector(&mut self, id: eew_protocol::OpaqueId) {
        self.selected_station_observation = None;
        self.selected_jma_station.clear();
        self.selected_motion = Some(id);
        self.field_pinned = None;
        self.inspector_visible = true;
        self.pinned = None;
        self.tab = SideTab::Inspect;
    }

    pub(super) fn inspector_panel(&mut self, ui: &mut Ui) {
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
                self.open_waveform_channel(channel);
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

    pub(super) fn open_waveform_channel(&mut self, source: String) {
        self.live_waveform.select(&source);
        self.selected_channel = Some(source);
        self.reveal_waveform_channel = true;
        self.view = View::Waveforms;
    }

    fn inspector_tab(&mut self, ui: &mut Ui) {
        match self.tab {
            SideTab::Inspect => self.inspect_workspace(ui),
            SideTab::Layers => {
                section(ui, "Field appearance");
                ui.add(
                    egui::Slider::new(self.operator.opacity.get_or_insert(0.48), 0.12..=1.0)
                        .text("Field opacity")
                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.)),
                );
                ui.checkbox(&mut self.cell_edges, "Native cell outlines");
                if !self.capture_omits_private_sites() && !self.projected.sites().is_empty() {
                    ui.checkbox(&mut self.operator.private_sites, "Private monitored sites");
                }
                ui.checkbox(&mut self.operator.diagnostics, "Show technical details");
                panels::layers(ui, &mut self.layers, self.projected.dominant());
                let unavailable = matches!(
                    self.map_context.state(),
                    crate::context::ContextLoadState::Unavailable(_)
                ) || self.context_render_error.is_some();
                if self.operator.diagnostics {
                    panels::context_status(ui, &self.context_accessibility_text(None), unavailable);
                    ui.weak("Terrain and places: Natural Earth. South Bay detail: U.S. Census Bureau and USGS.");
                    if let Some(error) = &self.atlas.error {
                        ui.label(error);
                    }
                    let (note, limited) = self.camera_map_note();
                    panels::camera_map_status(ui, &note, limited);
                    let (note, unavailable) = self.context_map_note(None);
                    panels::context_map_status(ui, &note, unavailable);
                    let (d, p) = self.projected.unplaced_station_products();
                    panels::unplaced_products_status(ui, d, p);
                    panels::map_footnote(ui, &self.layers);
                }
            }
            SideTab::Legend => {
                let field = self
                    .projected
                    .map_field_info(self.measure)
                    .map(|(kind, _, _, _)| kind);
                use eew_viz::layers::Layer;
                if self.layers.is_on(Layer::Field) {
                    if field.is_some() || self.operator.intensity {
                        self.field_key(ui);
                    } else {
                        theme::note(ui, "No scalar field is available for this measure.");
                    }
                }
                let mut key = legend::map_legend(self.surface(), field, &self.layers);
                key.sections.retain(|s| {
                    !matches!(s.layer, Layer::Field | Layer::Context | Layer::Stations)
                });
                if self.layers.is_on(Layer::Source) {
                    map_mark_row(
                        ui,
                        "Reviewed catalog epicentre",
                        crate::paint::catalogue_mark,
                    );
                }
                if self.layers.is_on(Layer::Stations) {
                    section(ui, "Seismic stations");
                    use crate::station_array::Coverage;
                    for (coverage, selected, stale, text) in [
                        (Coverage::Unknown, false, false, "Inventory only"),
                        (
                            Coverage::Available,
                            false,
                            false,
                            "All components available",
                        ),
                        (Coverage::Partial, false, false, "Some components available"),
                        (Coverage::Gap, false, false, "Known sample gap"),
                        (Coverage::Unknown, false, true, "Stale receipt"),
                        (Coverage::Available, true, false, "Selected instrument"),
                    ] {
                        map_mark_row(ui, text, |p, at| {
                            crate::operator::symbol(
                                p,
                                at,
                                coverage,
                                selected,
                                stale,
                                self.operator.dark,
                            )
                        });
                    }
                    for (value, clipped, selected, label) in [
                        (true, false, false, "Measured motion"),
                        (false, false, false, "Measure unavailable"),
                        (true, true, false, "Clipped observation"),
                        (true, false, true, "Selected observation"),
                    ] {
                        map_mark_row(ui, label, |p, at| {
                            crate::paint::station_motion_mark(p, at, value, clipped, selected)
                        });
                    }
                    if let Some(bulletin) = self.projected.jma_bulletin() {
                        bulletin.legend(ui);
                    }
                }
                if !key.sections.is_empty() {
                    egui::CollapsingHeader::new("Source, arrival and cell marks")
                        .show(ui, |ui| panels::legend(ui, &key));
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

    pub(super) fn map_workspace(&mut self, ui: &mut Ui) {
        use eew_products::arrival::Phase;
        use eew_viz::layers::Layer;
        egui::TopBottomPanel::top("analysis tools")
            .frame(
                egui::Frame::new()
                    .fill(paint(neutral::SURFACE_2))
                    .inner_margin(egui::Margin::symmetric(8, 3)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if crate::glyphs::tool(
                        ui,
                        "layers",
                        "Map layers",
                        self.inspector_visible && self.tab == SideTab::Layers,
                        true,
                    )
                    .clicked()
                    {
                        self.inspector_visible = true;
                        self.tab = SideTab::Layers;
                    }
                    if crate::glyphs::tool(
                        ui,
                        "dock",
                        "Station trace dock",
                        self.operator.linked_dock,
                        true,
                    )
                    .clicked()
                    {
                        self.operator.linked_dock = !self.operator.linked_dock;
                    }
                    if self.operator.linked_dock && ui.available_width() > 540. {
                        let selector = egui::ComboBox::from_id_salt("station dock placement")
                            .selected_text(if self.operator.dock_beside {
                                "Beside map"
                            } else {
                                "Below map"
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.operator.dock_beside,
                                    false,
                                    "Below map",
                                );
                                ui.selectable_value(
                                    &mut self.operator.dock_beside,
                                    true,
                                    "Beside map",
                                );
                            });
                        ui.ctx()
                            .accesskit_node_builder(selector.response.id, |node| {
                                node.set_label("Station trace dock position")
                            });
                    }
                    ui.checkbox(&mut self.operator.dark, "Night palette");
                    ui.checkbox(&mut self.operator.detector_ratio, "Peak STA/LTA on labels");
                    ui.separator();
                    if self.has_scalar_data() {
                        self.choose_measure(ui);
                    } else if self.projected.jma_bulletin().is_some() {
                        ui.label("Reported JMA intensity");
                    }

                    if self.projected.jma_bulletin().is_none()
                        && self
                            .projected
                            .session()
                            .is_some_and(|s| s["jma_bulletin"].is_object())
                        && ui
                            .add_enabled(
                                self.backend.connection.is_current(),
                                egui::Button::new("Final JMA bulletin"),
                            )
                            .clicked()
                    {
                        self.client.request_from(
                            &self.backend,
                            client::Request::SeekTo(crate::nanos(self.replay_duration_s())),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(action) =
                            panels::map_controls(ui, self.map_camera.map(|c| c.zoom_from_fit()))
                        {
                            self.apply(ui.ctx(), action);
                        }
                    });
                });
            });
        let scalar_key = self.layers.is_on(Layer::Field)
            && self.has_scalar_data()
            && (self.operator.intensity || self.projected.map_field_info(self.measure).is_some());
        let replay_time = self.backend.position_s().is_some();
        let arrivals = [
            (Layer::PFront, Phase::P, "P arrival"),
            (Layer::SFront, Phase::S, "S arrival"),
        ]
        .map(|(layer, phase, label)| {
            (
                replay_time
                    && self.layers.is_on(layer)
                    && self
                        .projected
                        .map_arrival_fields()
                        .any(|field| field.phase == phase),
                phase,
                label,
            )
        });
        if scalar_key || arrivals.iter().any(|(visible, _, _)| *visible) {
            egui::TopBottomPanel::bottom("geographic field key")
                .frame(
                    egui::Frame::new()
                        .fill(paint(neutral::SURFACE_1))
                        .inner_margin(egui::Margin::symmetric(8, 2)),
                )
                .show_inside(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if scalar_key {
                            self.field_key(ui);
                        }
                        for (visible, phase, label) in arrivals {
                            if visible {
                                ui.horizontal(|ui| {
                                    theme::swatch(ui, &legend::phase_swatch(phase));
                                    ui.label(RichText::new(label).size(11.5)).on_hover_text(
                                        "Line of equal phase arrival time at the replay clock",
                                    );
                                });
                            }
                        }
                    });
                });
        }
        if self.layers.is_on(eew_viz::layers::Layer::Stations)
            && let Some(review) = self.projected.jma_bulletin()
        {
            egui::TopBottomPanel::bottom("JMA reported key")
                .show_inside(ui, |ui| review.legend(ui));
        }
        if self.operator.linked_dock && ui.available_height() >= 280.0 {
            let beside = self.operator.dock_beside && ui.available_width() >= SIDE_DOCK_MIN_WIDTH;
            let frame = egui::Frame::NONE
                .fill(paint(neutral::SURFACE_1))
                .inner_margin(egui::Margin::symmetric(10, 4));
            let contents = |ui: &mut Ui| {
                if self.projected.session_channels().is_empty()
                    && self.projected.live_station_healths().next().is_none()
                {
                    self.station_strip(ui, beside);
                } else {
                    crate::station_array::dock(self, ui, beside);
                }
            };
            if beside {
                egui::SidePanel::right("map stations beside")
                    .resizable(true)
                    .default_width(255.)
                    .width_range(180.0..=440.0)
                    .frame(frame)
                    .show_inside(ui, contents);
            } else {
                egui::TopBottomPanel::bottom("map_stations")
                    .resizable(true)
                    .default_height(125.)
                    .height_range(84.0..=240.0)
                    .frame(frame)
                    .show_inside(ui, contents);
            }
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show_inside(ui, |ui| self.map(ui));
    }

    fn station_strip(&mut self, ui: &mut Ui, beside: bool) {
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!(
                "Observations · {}",
                self.projected.observation_count()
            ));
            if ui.small_button("Open Stations").clicked() {
                self.view = View::Stations;
            }
        });
        if self.projected.observation_count() == 0 {
            theme::note(ui, "No station observations in this view.");
            return;
        }
        let (scroll, layout) = if beside {
            (
                egui::ScrollArea::vertical(),
                egui::Layout::top_down_justified(egui::Align::Min),
            )
        } else {
            (
                egui::ScrollArea::horizontal(),
                egui::Layout::left_to_right(egui::Align::Min),
            )
        };
        scroll
            .id_salt(("map station observations", beside))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.with_layout(layout, |ui| {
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
            let selector = egui::ComboBox::from_id_salt("map-earthquake")
                .width(ui.available_width())
                .selected_text(selected.as_deref().unwrap_or("Automatic"))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut selected, None, "Automatic");
                    for id in &sources {
                        ui.selectable_value(&mut selected, Some((*id).to_owned()), *id);
                    }
                });
            ui.ctx()
                .accesskit_node_builder(selector.response.id, |node| {
                    node.set_label("Displayed source")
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
        if self.operator.intensity {
            section(ui, "Displayed source intensity");
            if self.pinned.is_some() && ui.button("Release cell").clicked() {
                self.pinned = None;
            }
            if let Some(field) = self.map_intensity() {
                let point = self
                    .pinned
                    .as_ref()
                    .map(|cell| cell.point)
                    .or(self.hovered)
                    .zip(scene::map_projection(
                        &self.projected,
                        self.map_camera.as_ref(),
                    ))
                    .and_then(|(point, projection)| field_ui::geographic_focus(&projection, point));
                field_ui::inspect_native_field(
                    ui,
                    field_ui::NativeField::Intensity(field),
                    point.as_ref(),
                    self.backend.position_s(),
                    self.projected.is_live_shadow(),
                    self.pinned.is_some(),
                );
            } else {
                theme::note(ui, "No current source MMI field is displayed.");
            }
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
                if kind == eew_products::ground_motion::ProductKind::DirectObservedNowcast
                    && let Some(frame) = self.projected.direct_nowcast(self.measure)
                    && frame.product_id == id
                {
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
    let width = if ui.layout().is_vertical() {
        ui.available_width()
    } else {
        164.0
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 56.0), egui::Sense::click());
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

#[cfg(test)]
mod tests {
    use super::{Console, View};
    use crate::field_ui;
    use eew_products::arrival::Phase;
    use eew_protocol::{Lifecycle, OpaqueId};
    use std::time::Instant;

    #[test]
    fn authored_starting_workspaces_reveal_recordings_and_stack_observations_in_a_side_dock()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let mut console = Console::new(
            &egui::Context::default(),
            root.path()
                .join("onboarding.sock")
                .to_string_lossy()
                .into_owned(),
            false,
        );
        console.backend = std::sync::Arc::new(crate::client::BackendView {
            connection: crate::client::Connection::Compatible,
            replay_open_supported: true,
            mode: Some(eew_protocol::BackendMode::OfflineDemo),
            ..Default::default()
        });
        console.projected = crate::projection::Projected::from_envelopes(
            &crate::projection::bundled_envelopes_for_tests(6_000_000_000),
        );
        let tree = crate::a11y::tree_of(|ui| {
            crate::station_array::show(&mut console, ui, Instant::now());
        });
        assert!(
            tree.nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Open recording…"))
        );
        let tree = crate::a11y::tree_of(|ui| {
            ui.set_width(220.);
            console.station_strip(ui, true);
        });
        let mut rects: Vec<_> = tree
            .nodes
            .iter()
            .filter(|(_, n)| {
                n.role() == accesskit::Role::Button
                    && n.label().is_some_and(|label| label.starts_with("SYN"))
            })
            .filter_map(|(_, n)| n.bounds())
            .collect();
        assert!(rects.len() >= 2);
        rects.sort_by(|a, b| a.y0.total_cmp(&b.y0));
        for pair in rects.windows(2) {
            assert!(pair[0].y1 <= pair[1].y0);
            assert!((pair[0].x0 - pair[1].x0).abs() < 0.1);
        }
        Ok(())
    }

    #[test]
    fn events_field_inspection_replaces_held_station_and_withholds_withdrawn_values()
    -> Result<(), Box<dyn std::error::Error>> {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        // Supply authored backend cuts directly. No local service is listening
        // on this fixture endpoint.
        let root = tempfile::tempdir()?;
        let endpoint = root
            .path()
            .join("events-field.sock")
            .to_string_lossy()
            .into_owned();
        let mut console = Console::new(&ctx, endpoint, false);
        let envelopes = crate::projection::bundled_envelopes_for_tests(6_000_000_000);
        // The bundled legacy ray has different envelope and display identities.
        let original = envelopes
            .iter()
            .find(|product| {
                product.product_kind == eew_protocol::ProductKind::ArrivalField
                    && product.payload["source_revision_id"] == "event.demo.source:1"
                    && product.payload["phase"] == Phase::P.label()
            })
            .ok_or("authored P arrival envelope")?;
        let origin = original.product_id.clone();
        console.projected = crate::projection::Projected::from_envelopes(&envelopes);
        let arrival = console
            .projected
            .arrival_fields()
            .into_iter()
            .find(|field| {
                field.phase == Phase::P && field.source_revision_id == "event.demo.source:1"
            })
            .ok_or("authored P field")?;
        let field_id = arrival.product_id.clone();
        assert_ne!(origin.as_str(), field_id);
        let point = arrival
            .grid
            .cell_center(arrival.grid.rows() / 2, arrival.grid.columns() / 2)?;
        let caption = format!("Inspect Conditional P · {field_id}");
        let readable = |console: &mut Console| {
            crate::a11y::tree_of(|ui| console.inspector_panel(ui))
                .nodes
                .iter()
                .flat_map(|(_, node)| node.label().into_iter().chain(node.value()))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let now = Instant::now();
        {
            let backend = std::sync::Arc::make_mut(&mut console.backend);
            backend.connection = crate::client::Connection::Compatible;
            backend.service_instance_id = Some("service.authored-events".into());
            backend.stream_epoch = Some("epoch.authored-events".into());
        }
        console.reconcile_workspace();

        let open_current_ray = |console: &mut Console| -> Result<(), Box<dyn std::error::Error>> {
            console.view = View::Events;
            let mut target = None;
            for _ in 0..2 {
                let output = ctx.run(egui::RawInput::default(), |ctx| {
                    drop(console.body(ctx, false, now));
                });
                if let Some(tree) = output.platform_output.accesskit_update {
                    target = tree
                        .nodes
                        .iter()
                        .find_map(|(id, node)| {
                            (node.label() == Some(caption.as_str())).then_some(*id)
                        })
                        .or(target);
                }
            }
            let input = egui::RawInput {
                events: vec![egui::Event::AccessKitActionRequest(
                    accesskit::ActionRequest {
                        action: accesskit::Action::Click,
                        target: target.ok_or("Events P arrival inspection action")?,
                        data: None,
                    },
                )],
                ..Default::default()
            };
            let _output = ctx.run(input, |ctx| drop(console.body(ctx, false, now)));
            Ok(())
        };

        for (motion, observation, old_inspector) in [
            (
                Some(OpaqueId::new("test", "previous.motion")?),
                None,
                "Selected motion observation",
            ),
            (
                None,
                Some("previous.station".to_owned()),
                "Observation unavailable",
            ),
        ] {
            console.view = View::Map;
            console.selected_motion = motion;
            console.selected_station_observation = observation;
            console.selected_field = None;
            assert!(readable(&mut console).contains(old_inspector));

            open_current_ray(&mut console)?;
            assert!(console.view == View::Map && console.inspector_visible);
            assert_eq!(
                console.selected_field.as_ref().map(field_ui::Selection::id),
                Some(field_id.as_str())
            );
            console.field_pinned = Some(point);
            let text = readable(&mut console);
            assert!(text.contains("Original native field"), "{text}");
            assert!(
                text.contains("Original earliest / nominal / latest"),
                "{text}"
            );
            assert!(!text.contains(old_inspector), "{text}");
        }

        let reconnect = |console: &mut Console, products: &[eew_protocol::ProductEnvelope]| {
            std::sync::Arc::make_mut(&mut console.backend).connection =
                crate::client::Connection::Disconnected { since: now };
            console.reconcile_workspace();
            std::sync::Arc::make_mut(&mut console.backend).connection =
                crate::client::Connection::Compatible;
            console.projected = crate::projection::Projected::from_envelopes(products);
            console.reconcile_workspace();
        };
        reconnect(&mut console, &envelopes);
        assert!(readable(&mut console).contains("Original earliest / nominal / latest"));

        let mut field_only = envelopes.clone();
        let updated_ray = field_only
            .iter_mut()
            .find(|product| product.product_id == origin)
            .ok_or("legacy ray envelope")?;
        updated_ray.revision = updated_ray.revision.next().ok_or("field-only revision")?;
        reconnect(&mut console, &field_only);
        let text = readable(&mut console);
        assert!(
            text.contains("Open the current revision in Events"),
            "{text}"
        );
        assert!(
            !text.contains("Original earliest / nominal / latest"),
            "{text}"
        );
        open_current_ray(&mut console)?;
        console.field_pinned = Some(point);
        assert!(readable(&mut console).contains("Original earliest / nominal / latest"));

        // The live publisher reuses a ray field ID on magnitude-only revisions
        // while advancing both the child envelope and its source parent.
        let mut revised = field_only;
        let source = revised
            .iter_mut()
            .find(|product| product.product_id.as_str() == "event.demo.source")
            .ok_or("authored source parent")?;
        source.revision = source.revision.next().ok_or("next source revision")?;
        source.payload["revision"] = serde_json::json!(2);
        source.payload["supersedes_revision"] = serde_json::json!(1);
        let ray = revised
            .iter_mut()
            .find(|product| product.product_id == origin)
            .ok_or("authored original field envelope")?;
        ray.revision = ray.revision.next().ok_or("next field revision")?;
        ray.payload["source_revision_id"] = serde_json::json!("event.demo.source:2");

        reconnect(&mut console, &revised);
        let text = readable(&mut console);
        assert!(
            text.contains("Selected source revision") && text.contains("event.demo.source:1"),
            "{text}"
        );
        assert!(
            text.contains("Open the current revision in Events"),
            "{text}"
        );
        assert!(
            !text.contains("Original earliest / nominal / latest"),
            "{text}"
        );
        let accessibility = field_ui::accessibility_text(
            &console.projected,
            console.selected_field.as_ref(),
            console.field_pinned.as_ref(),
        );
        assert!(
            accessibility.contains("no retained values"),
            "{accessibility}"
        );

        // Reopening the same field ID from the new Events revision is explicit.
        open_current_ray(&mut console)?;
        console.field_pinned = Some(point);
        let text = readable(&mut console);
        assert!(
            text.contains("Source revision") && text.contains("event.demo.source:2"),
            "{text}"
        );
        assert!(
            text.contains("Original earliest / nominal / latest"),
            "{text}"
        );

        // The same producer can start an unrelated stream which reuses both
        // IDs and revision numbers. The old event selection cannot reopen it.
        std::sync::Arc::make_mut(&mut console.backend).stream_epoch =
            Some("epoch.authored-replacement".into());
        reconnect(&mut console, &revised);
        assert!(console.selected_field.is_none());
        assert!(console.field_pinned.is_none());
        open_current_ray(&mut console)?;
        console.field_pinned = Some(point);
        assert!(readable(&mut console).contains("Original earliest / nominal / latest"));

        let withdrawn = revised
            .iter_mut()
            .find(|product| product.product_id == origin)
            .ok_or("authored revised field envelope")?;
        withdrawn.lifecycle = Lifecycle::Cancelled;
        withdrawn.revision = withdrawn.revision.next().ok_or("withdrawal revision")?;
        withdrawn.status_reason = Some("selected station generation changed".to_owned());
        console.projected = crate::projection::Projected::from_envelopes(&revised);
        let text = readable(&mut console);
        assert!(
            text.contains("selected station generation changed"),
            "{text}"
        );
        assert!(
            !text.contains("Original earliest / nominal / latest"),
            "{text}"
        );
        Ok(())
    }
}
