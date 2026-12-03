//! Select a staged recording and remember only a confirmed backend transition.
use crate::{
    brand, client::BackendView, regions::RegionCatalog, requests::UiRequests, setup, theme,
};
use eew_protocol::Sha256Hex;
use eew_viz::tokens::{neutral, status};
use egui::{Align, Color32, Context, Key, Layout, Modifiers, Rect, Sense, vec2};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct RegionUi {
    catalog: Option<RegionCatalog>,
    preference_path: Option<PathBuf>,
    open: bool,
    focus: bool,
    selected: usize,
    /// The region saved as the user's choice, which outlives its replay.
    saved: Option<usize>,
    restore_replay: bool,
    restored_on: Option<String>,
    return_focus: Option<egui::Id>,
    error: Option<String>,
}

impl RegionUi {
    pub(super) fn load(
        args: &[String],
        preference_path: Option<PathBuf>,
        begin_on_startup: bool,
    ) -> Self {
        let mut matches = args
            .iter()
            .enumerate()
            .filter(|(_, value)| *value == "--bundled-regions");
        let Some((index, _)) = matches.next() else {
            return Self::default();
        };
        let supplied = args
            .get(index + 1..=index + 2)
            .filter(|_| matches.next().is_none());
        let catalog = supplied
            .ok_or_else(|| "Supply the installed region catalog and its SHA-256.".to_owned())
            .and_then(|pair| {
                let pin = Sha256Hex::parse(&pair[1])
                    .map_err(|_| "The region catalog SHA-256 is invalid.".to_owned())?;
                RegionCatalog::load(Path::new(&pair[0]), &pin)
            });
        match catalog {
            Ok(catalog) => {
                let saved = preference_path
                    .as_deref()
                    .and_then(|path| setup::load_preference::<String>(path).ok());
                let selected =
                    saved.and_then(|id| catalog.regions.iter().position(|region| region.id == id));
                Self {
                    catalog: Some(catalog),
                    preference_path,
                    selected: selected.unwrap_or(0),
                    saved: selected,
                    open: false,
                    focus: true,
                    restore_replay: begin_on_startup,
                    ..Self::default()
                }
            }
            Err(error) => Self {
                open: begin_on_startup,
                error: Some(error),
                ..Self::default()
            },
        }
    }

    pub(super) fn available(&self) -> bool {
        self.catalog.is_some() || self.error.is_some()
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    fn current(&self, backend: &BackendView) -> Option<usize> {
        self.catalog.as_ref()?.regions.iter().position(|region| {
            crate::requests::matches_region_session(
                backend,
                &region.session_id,
                &region.descriptor_sha256,
            )
        })
    }

    pub(super) fn current_label(&self, backend: &BackendView) -> Option<&str> {
        let index = self.current(backend)?;
        Some(&self.catalog.as_ref()?.regions[index].label)
    }

    /// A startup choice can differ from the recording currently open.
    fn chosen(&self, backend: &BackendView) -> Option<usize> {
        self.saved.or_else(|| self.current(backend))
    }

    pub(super) fn replay_matches_choice(&self, backend: &BackendView) -> bool {
        self.saved.is_none() || self.current(backend) == self.saved
    }

    /// The chosen region's label and west, south, east, north extent.
    pub(super) fn chosen_region(&self, backend: &BackendView) -> Option<(&str, [f64; 4])> {
        let region = &self.catalog.as_ref()?.regions[self.chosen(backend)?];
        Some((&region.label, region.extent))
    }

    /// Screenshots only: treat `id` as the saved choice, since a capture
    /// never reads preferences.
    pub(super) fn assume_saved(&mut self, id: &str) {
        if let Some(index) = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.regions.iter().position(|region| region.id == id))
        {
            self.saved = Some(index);
        }
    }

    /// The chosen region's catalog identity, which names its live feed.
    pub(super) fn chosen_id(&self, backend: &BackendView) -> Option<&str> {
        Some(&self.catalog.as_ref()?.regions[self.chosen(backend)?].id)
    }

    /// West, south, east, north of the admitted region, for ranking nearby places.
    pub(super) fn current_extent(&self, backend: &BackendView) -> Option<[f64; 4]> {
        let index = self.current(backend)?;
        Some(self.catalog.as_ref()?.regions[index].extent)
    }

    pub(super) fn open(&mut self, backend: &BackendView, opener: Option<&egui::Response>) {
        self.return_focus = opener.map(|response| response.id);
        if let Some(current) = self.chosen(backend) {
            self.selected = current;
        }
        self.open = true;
        self.focus = true;
    }

    pub(super) fn reopen_saved(&mut self, backend: &BackendView, requests: &mut UiRequests) {
        let (Some(saved), Some(catalog), Some(service)) = (
            self.saved,
            &self.catalog,
            backend.service_instance_id.as_ref(),
        ) else {
            return;
        };
        if !self.restore_replay
            || !backend.can_open_replay()
            || self.restored_on.as_ref() == Some(service)
            || requests.opening_session()
            || requests.withholding_region_watch()
        {
            return;
        }
        self.restored_on = Some(service.clone());
        if self.current(backend) != Some(saved) {
            requests.begin_region_open(backend, &catalog.regions[saved]);
        }
    }

    fn close(&mut self, ctx: &Context) {
        if !self.open {
            return;
        }
        self.open = false;
        ctx.memory_mut(|memory| {
            if let Some(id) = self.return_focus.take() {
                memory.request_focus(id);
            } else if let Some(id) = memory.focused() {
                // The guide is hidden while the picker is open. Leave its focus
                // unset when reopening it, rather than publish an absent node.
                memory.surrender_focus(id);
            }
        });
        ctx.request_repaint();
    }

    pub(super) fn confirmed(&mut self, ctx: &Context, id: &str) {
        let Some(index) = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.regions.iter().position(|region| region.id == id))
        else {
            return;
        };
        if self.saved != Some(index) {
            if self
                .preference_path
                .as_deref()
                .is_some_and(|path| setup::save_preference(path, &id).is_err())
            {
                self.error = Some("The startup region could not be saved.".to_owned());
                self.open = true;
                return;
            }
            self.saved = Some(index);
            self.restored_on = None;
        }
        self.error = None;
        self.close(ctx);
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        card: Option<Rect>,
        backend: &BackendView,
        requests: &mut UiRequests,
    ) {
        if !self.open {
            return;
        }
        let current = self.current(backend);
        let bounds = setup::sheet_bounds(ctx.content_rect(), card);
        let id = egui::Id::new("region selection sheet");
        let area = egui::Area::new(id)
            .kind(egui::UiKind::Modal)
            .order(egui::Order::Foreground)
            .movable(false)
            .fixed_pos(bounds.min);
        let mut close = false;
        let mut submit = false;
        let mut save = false;
        let mut next_focus = None;
        egui::Modal::new(id)
            .area(area)
            .backdrop_color(Color32::TRANSPARENT)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(theme::paint(neutral::CANVAS))
                    .inner_margin(12),
            )
            .show(ctx, |ui| {
                ui.set_width((bounds.width() - 26.).max(130.));
                ui.horizontal(|ui| {
                    let (mark, _) = ui.allocate_exact_size(vec2(22., 22.), Sense::hover());
                    brand::paint(ui.painter(), mark, theme::paint(neutral::ACCENT));
                    ui.heading("Choose a region");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close = ui.small_button("Close").clicked();
                    });
                });
                ui.separator();
                let body = (bounds.bottom() - ui.cursor().min.y - 54.).max(32.);
                egui::ScrollArea::vertical()
                    .max_height(body)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if let Some(catalog) = &self.catalog {
                            for (index, region) in catalog.regions.iter().enumerate() {
                                let response =
                                    ui.radio_value(&mut self.selected, index, &region.label);
                                if self.focus && self.selected == index {
                                    response.request_focus();
                                    self.focus = false;
                                }
                                if response.has_focus()
                                    && ui.input_mut(|input| {
                                        [
                                            Key::ArrowUp,
                                            Key::ArrowDown,
                                            Key::ArrowLeft,
                                            Key::ArrowRight,
                                        ]
                                        .into_iter()
                                        .any(|key| input.consume_key(Modifiers::NONE, key))
                                    })
                                {
                                    next_focus = Some(1 - index);
                                }
                                let info = format!(
                                    "Sample recording · {} stations · {} s at {} Hz",
                                    region.stations.len(),
                                    region.duration_s,
                                    region.sample_rate_hz
                                );
                                ui.small(if current == Some(index) {
                                    format!("Open offline · {info}")
                                } else {
                                    info
                                });
                            }
                            let region = &catalog.regions[self.selected];
                            egui::CollapsingHeader::new("Bundled station channels").show(
                                ui,
                                |ui| {
                                    for station in &region.stations {
                                        ui.label(format!(
                                            "{} · {}",
                                            station.id,
                                            station.channels.join(", ")
                                        ))
                                        .on_hover_text(
                                            format!("{:.3}°, {:.3}°", station.lat, station.lon),
                                        );
                                    }
                                    let [west, south, east, north] = region.extent;
                                    ui.small(format!(
                                        "Coverage · Latitude {:.1}° to {:.1}° · Longitude {:.1}° to {:.1}°",
                                        south, north, west, east
                                    ));
                                },
                            );
                            if requests.withholding_region_watch() {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(if requests.region_open_taking_longer() {
                                        "Still verifying the recording"
                                    } else {
                                        "Checking the local replay session"
                                    });
                                });
                            }
                        } else if self.error.is_none() {
                            ui.label("No bundled region catalog is available in this installation.");
                        }
                        if let Some(error) =
                            self.error.as_deref().or_else(|| requests.session_failure())
                        {
                            ui.colored_label(theme::paint(status::WARN), error);
                        }
                    });
                ui.separator();
                let can_open = self.catalog.is_some()
                    && backend.can_open_replay()
                    && !requests.opening_session()
                    && !requests.withholding_region_watch()
                    && current != Some(self.selected);
                ui.horizontal(|ui| {
                    submit = ui.add_enabled(can_open, egui::Button::new("Open offline replay")).clicked();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled_ui(self.catalog.is_some() && !requests.opening_session(), |ui| {
                            save = theme::primary_button(ui, "Use this region").clicked();
                        });
                    });
                });
            });
        if let Some(index) = next_focus {
            self.selected = index;
            self.focus = true;
            ctx.request_repaint();
        }
        if save && let Some(catalog) = &self.catalog {
            let id = catalog.regions[self.selected].id.clone();
            self.confirmed(ctx, &id);
        }
        if submit && let Some(catalog) = &self.catalog {
            self.error = None;
            requests.begin_region_open(backend, &catalog.regions[self.selected]);
            ctx.request_repaint();
        }
        if close || ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            self.close(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{client::Connection, regions::Region};
    use eew_protocol::BackendMode;

    fn catalog() -> RegionCatalog {
        let digest = Sha256Hex::parse(&"a".repeat(64)).expect("digest");
        RegionCatalog {
            regions: [
                ("Southern California", "southern-california"),
                ("Metropolitan France", "metropolitan-france"),
            ]
            .map(|(label, id)| Region {
                id: id.to_owned(),
                label: label.to_owned(),
                session_id: format!("shakemon.authored.{id}"),
                descriptor_path: PathBuf::from(format!("{id}/session.json")),
                descriptor_sha256: digest,
                extent: [-121., 31., -115., 36.],
                stations: Vec::new(),
                duration_s: 12,
                sample_rate_hz: 100,
            }),
        }
    }

    #[test]
    fn region_sheet_exposes_named_choices_and_disables_open_until_the_service_can_open_replay()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let preference = directory.path().join("startup-region.json");
        let mut picker = RegionUi {
            catalog: Some(catalog()),
            preference_path: Some(preference.clone()),
            open: true,
            focus: true,
            ..RegionUi::default()
        };
        let mut requests = UiRequests::default();
        let mut backend = BackendView::default();
        let mut render = |backend: &BackendView| {
            crate::a11y::tree_of(|ui| picker.show(ui.ctx(), None, backend, &mut requests))
        };
        let waiting = render(&backend);
        for label in ["Southern California", "Metropolitan France"] {
            assert!(waiting.nodes.iter().any(|(_, node)| {
                node.role() == accesskit::Role::RadioButton && node.label() == Some(label)
            }));
        }
        let open_disabled = |tree: &accesskit::TreeUpdate| {
            tree.nodes.iter().find_map(|(_, node)| {
                (node.label() == Some("Open offline replay")).then_some(node.is_disabled())
            })
        };
        assert_eq!(open_disabled(&waiting), Some(true));
        assert!(
            waiting.nodes.iter().any(|(_, node)| {
                node.label() == Some("Use this region") && !node.is_disabled()
            })
        );

        backend.connection = Connection::Compatible;
        backend.mode = Some(BackendMode::OfflineDemo);
        backend.replay_open_supported = true;
        assert_eq!(open_disabled(&render(&backend)), Some(false));
        assert!(!preference.exists());
        Ok(())
    }

    #[test]
    fn applying_a_region_from_the_guide_keeps_accessibility_focus_in_the_tree() {
        let ctx = Context::default();
        ctx.enable_accesskit();
        let backend = BackendView::default();
        let mut picker = RegionUi {
            catalog: Some(catalog()),
            ..RegionUi::default()
        };
        picker.open(&backend, None);
        let mut requests = UiRequests::default();
        let mut frame = |events| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200., 800.))),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| picker.show(ctx, None, &backend, &mut requests))
                .platform_output
                .accesskit_update
                .expect("accessibility tree")
        };
        frame(Vec::new());
        let before = frame(Vec::new());
        let apply = before
            .nodes
            .iter()
            .find_map(|(id, node)| (node.label() == Some("Use this region")).then_some(*id))
            .expect("region apply button");
        let after = frame(vec![egui::Event::AccessKitActionRequest(
            accesskit::ActionRequest {
                action: accesskit::Action::Click,
                target: apply,
                data: None,
            },
        )]);
        assert!(after.nodes.iter().any(|(id, _)| *id == after.focus));
        assert!(!picker.is_open());
        assert_eq!(picker.chosen_id(&backend), Some("southern-california"));
    }

    #[test]
    fn the_saved_region_stays_chosen_after_its_replay_ends() {
        let mut picker = RegionUi {
            catalog: Some(catalog()),
            ..RegionUi::default()
        };
        let backend = BackendView::default();
        assert_eq!(picker.current_label(&backend), None);
        assert_eq!(picker.chosen_region(&backend), None);
        picker.confirmed(&Context::default(), "metropolitan-france");
        assert_eq!(picker.current_label(&backend), None);
        assert_eq!(
            picker.chosen_region(&backend).map(|(label, _)| label),
            Some("Metropolitan France")
        );
    }
}
