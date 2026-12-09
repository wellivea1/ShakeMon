//! Native station coverage editor. The three tabs edit one staged subscription set.
mod map;
use crate::{atlas::Atlas, brand, theme};
use eew_core::station_coverage::{
    CoveragePreset, CoverageProvider, CoverageStation, StationCoverage, StationSubscription,
    coverage_inventory,
};
use eew_viz::tokens::neutral;
use egui::{
    Align, Align2, Context, Id, Key, Layout, Modifiers, Rect, RichText, Sense, Stroke, Ui, vec2,
};

pub(super) fn selection_summary(plan: &StationCoverage) -> String {
    if plan.stations.is_empty() {
        return "No stations selected".to_owned();
    }
    let count = plan.stations.len();
    let providers = plan.providers();
    let supported = plan.installed_stations().count();
    let source = if count == 1 {
        "station source"
    } else {
        "station sources"
    };
    let provider = if providers == 1 {
        "provider"
    } else {
        "providers"
    };
    let capability = if supported == 0 {
        "catalog only".to_owned()
    } else {
        format!("{supported} in live profile")
    };
    format!("{count} {source} · {providers} {provider} · {capability}")
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Tab {
    #[default]
    Presets,
    Custom,
    Map,
}
pub(super) enum Action {
    Apply,
    Cancel,
    Recording(CoveragePreset),
}

#[derive(Default)]
pub(super) struct Editor {
    pub(super) draft: StationCoverage,
    tab: Tab,
    focus_tab: bool,
    expanded: Option<CoveragePreset>,
    page: usize,
    query: String,
    provider: Option<CoverageProvider>,
    selected_only: bool,
    undo: Option<StationCoverage>,
    map: map::Map,
}
impl Editor {
    pub(super) fn begin(&mut self, plan: StationCoverage) {
        self.query.clear();
        self.provider = None;
        self.selected_only = false;
        self.focus_tab = true;
        self.expanded = plan.preset;
        self.tab = if plan.preset.is_some() {
            Tab::Presets
        } else {
            Tab::Custom
        };
        if let Some(p) = plan.preset {
            self.map.fit(p.extent());
        } else if let Some(bounds) = plan.bounds() {
            self.map.fit(bounds);
        }
        self.draft = plan;
        self.page = 0;
        self.undo = None;
    }
    fn edit_stations(&mut self, ids: Vec<StationSubscription>, add: bool) {
        if !ids.iter().any(|id| self.draft.stations.contains(id) != add) {
            return;
        }
        self.undo = Some(self.draft.clone());
        for id in ids {
            if add {
                self.draft.stations.insert(id);
            } else {
                self.draft.stations.remove(&id);
            }
        }
        self.draft.preset = None;
    }
    fn undo_edit(&mut self) {
        if let Some(last) = self.undo.take() {
            self.draft = last;
            self.page = 0;
        }
    }
    fn set_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.page = 0;
        }
    }
    fn tabs(&mut self, ui: &mut Ui) {
        let tabs = [
            (Tab::Presets, "Presets"),
            (Tab::Custom, "Custom"),
            (Tab::Map, "Map"),
        ];
        ui.horizontal(|ui| {
            for (i, (tab, name)) in tabs.iter().copied().enumerate() {
                let response = theme::tab_button(ui, self.tab == tab, name);
                if self.focus_tab && self.tab == tab {
                    response.request_focus();
                    self.focus_tab = false;
                }
                if response.clicked() {
                    self.set_tab(tab);
                }
                if response.has_focus() {
                    let step = if ui.input_mut(|k| k.consume_key(Modifiers::NONE, Key::ArrowRight))
                    {
                        1
                    } else if ui.input_mut(|k| k.consume_key(Modifiers::NONE, Key::ArrowLeft)) {
                        2
                    } else {
                        0
                    };
                    if step != 0 {
                        let next = tabs[(i + step) % 3].0;
                        self.set_tab(next);
                        ui.ctx().data_mut(|d| {
                            d.insert_temp(Id::new("coverage tab focus"), (i + step) % 3)
                        });
                    }
                }
                if ui
                    .ctx()
                    .data(|d| d.get_temp::<usize>(Id::new("coverage tab focus")))
                    == Some(i)
                {
                    response.request_focus();
                    ui.ctx()
                        .data_mut(|d| d.remove::<usize>(Id::new("coverage tab focus")));
                }
            }
        });
    }
    fn page_range(&mut self, total: usize, rows: usize) -> std::ops::Range<usize> {
        self.page = self.page.min(total.saturating_sub(1) / rows);
        let first = self.page * rows;
        first..(first + rows).min(total)
    }
    fn pager(&mut self, ui: &mut Ui, total: usize, rows: usize) {
        if total <= rows {
            return;
        }
        let pages = total.div_ceil(rows);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.page > 0, egui::Button::new("Previous"))
                .clicked()
            {
                self.page = self.page.saturating_sub(1);
            }
            ui.label(format!("Page {} of {pages}", self.page + 1));
            if ui
                .add_enabled(self.page + 1 < pages, egui::Button::new("Next"))
                .clicked()
            {
                self.page += 1;
            }
        });
    }
    fn presets(&mut self, ui: &mut Ui, rows: usize) {
        let mut entries = Vec::new();
        for preset in CoveragePreset::ALL {
            entries.push((preset, None));
            if self.expanded == Some(preset) {
                for provider in CoverageProvider::ALL {
                    if coverage_inventory()
                        .iter()
                        .any(|s| s.id.provider == provider && preset.contains(s))
                    {
                        entries.push((preset, Some(provider)));
                    }
                }
            }
        }
        ui.horizontal(|ui| {
            ui.small("Region / provider");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.small("Selected / available")
            });
        });
        for (preset, provider) in &entries[self.page_range(entries.len(), rows)] {
            let matches = || {
                coverage_inventory()
                    .iter()
                    .filter(|s| preset.contains(s) && provider.is_none_or(|p| s.id.provider == p))
            };
            let total = matches().count();
            let picked = matches()
                .filter(|s| self.draft.stations.contains(&s.id))
                .count();
            let mut checked = picked > 0 && picked == total;
            ui.push_id(
                (preset.label(), provider.map(CoverageProvider::label)),
                |ui| {
                    ui.horizontal(|ui| {
                        ui.set_min_height(23.);
                        if provider.is_none() {
                            let open = self.expanded == Some(*preset);
                            let (hit, toggle) =
                                ui.allocate_exact_size(vec2(24., 22.), Sense::click());
                            let at = hit.center();
                            let points = if open {
                                vec![at + vec2(-4., -2.), at + vec2(4., -2.), at + vec2(0., 3.)]
                            } else {
                                vec![at + vec2(-2., -4.), at + vec2(-2., 4.), at + vec2(3., 0.)]
                            };
                            if toggle.hovered() || toggle.has_focus() {
                                ui.painter()
                                    .rect_filled(hit, 3., theme::paint(neutral::SURFACE_2));
                            }
                            ui.painter().add(egui::Shape::convex_polygon(
                                points,
                                theme::paint(neutral::TEXT_SECONDARY),
                                Stroke::NONE,
                            ));
                            toggle.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button,
                                    true,
                                    format!(
                                        "{} {} providers",
                                        if open { "Collapse" } else { "Expand" },
                                        preset.label()
                                    ),
                                )
                            });
                            if toggle.clicked() {
                                self.expanded = (!open).then_some(*preset);
                            }
                        } else {
                            ui.add_space(53.);
                        }
                        let label = provider.map_or(preset.label(), CoverageProvider::label);
                        if ui
                            .add_enabled(
                                total > 0,
                                egui::Checkbox::new(&mut checked, label)
                                    .indeterminate(picked > 0 && picked < total),
                            )
                            .clicked()
                        {
                            let ids = matches().map(|s| s.id.clone()).collect();
                            self.edit_stations(ids, checked);
                            self.expanded = Some(*preset);
                            if coverage_inventory()
                                .iter()
                                .all(|s| !self.draft.stations.contains(&s.id) || preset.contains(s))
                            {
                                self.draft.preset = Some(*preset);
                            }
                            self.map.fit(preset.extent());
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{picked} / {total}"))
                                    .color(theme::paint(neutral::TEXT_SECONDARY)),
                            );
                        });
                    })
                },
            );
        }
        self.pager(ui, entries.len(), rows);
    }
    fn custom(&mut self, ui: &mut Ui, rows: usize) {
        ui.horizontal(|ui| {
            let label = ui.label("Find");
            let width = (ui.available_width() - 224.).clamp(110., 320.);
            let field = ui
                .add_sized(
                    [width, 24.],
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Station, network or name"),
                )
                .labelled_by(label.id);
            if field.changed() {
                self.page = 0;
            }
            let old = self.provider;
            egui::ComboBox::from_id_salt("station provider filter")
                .selected_text(
                    self.provider
                        .map_or("All providers", CoverageProvider::label),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.provider, None, "All providers");
                    for p in CoverageProvider::ALL {
                        ui.selectable_value(&mut self.provider, Some(p), p.label());
                    }
                });
            if self.provider != old
                || ui
                    .checkbox(&mut self.selected_only, "Selected only")
                    .changed()
            {
                self.page = 0;
            }
        });
        let query = self.query.trim().to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        let matches: Vec<&CoverageStation> = coverage_inventory()
            .iter()
            .filter(|s| {
                self.provider.is_none_or(|p| p == s.id.provider)
                    && (!self.selected_only || self.draft.stations.contains(&s.id))
                    && terms.iter().all(|term| s.search_text.contains(*term))
            })
            .collect();
        let range = self.page_range(matches.len(), rows);
        let mut changes = Vec::new();
        ui.horizontal(|ui| {
            let selected = matches
                .iter()
                .filter(|s| self.draft.stations.contains(&s.id))
                .count();
            let mut all = !matches.is_empty() && selected == matches.len();
            let mixed = selected > 0 && !all;
            let header = ui
                .add_sized(
                    [118., 21.],
                    egui::Checkbox::new(&mut all, "Station").indeterminate(mixed),
                )
                .on_hover_text("Select or clear all matching station sources");
            if header.changed() {
                self.edit_stations(matches.iter().map(|s| s.id.clone()).collect(), all);
            }
            ui.add_sized(
                [112., 17.],
                egui::Label::new(RichText::new("Provider").small()).halign(Align::Min),
            );
            if ui.available_width() > 245. {
                ui.add_sized(
                    [(ui.available_width() - 112.).max(30.), 17.],
                    egui::Label::new(RichText::new("Station name").small()).halign(Align::Min),
                );
            }
            ui.small("Monitoring");
        });
        for s in &matches[range] {
            ui.push_id(
                (&s.id.network, &s.id.station, s.id.provider.label()),
                |ui| {
                    ui.horizontal(|ui| {
                        ui.set_min_height(23.);
                        let mut selected = self.draft.stations.contains(&s.id);
                        let code = format!("{}.{}", s.id.network, s.id.station);
                        let choice = ui.add_sized(
                            [118., 23.],
                            egui::Checkbox::new(&mut selected, RichText::new(code).monospace()),
                        );
                        if choice.changed() {
                            changes.push((s.id.clone(), selected));
                        }
                        ui.add_sized(
                            [112., 22.],
                            egui::Label::new(s.id.provider.label())
                                .halign(Align::Min)
                                .truncate(),
                        );
                        let rest = ui.available_width();
                        if rest > 245. {
                            ui.add_sized(
                                [(rest - 112.).max(30.), 22.],
                                egui::Label::new(if s.name.is_empty() { "—" } else { s.name })
                                    .halign(Align::Min)
                                    .truncate(),
                            )
                            .on_hover_text(s.name);
                        }
                        ui.weak(if s.id.in_installed_profile() {
                            "Live profile"
                        } else {
                            "Catalog"
                        });
                    })
                },
            );
        }
        for (id, add) in changes {
            self.edit_stations(vec![id], add);
        }
        if matches.is_empty() {
            ui.weak("No matching stations");
        }
        self.pager(ui, matches.len(), rows);
    }

    pub(super) fn recording_preset(&self) -> Option<CoveragePreset> {
        self.expanded
    }
    pub(super) fn show(
        &mut self,
        ctx: &Context,
        card: Option<Rect>,
        atlas: Option<&mut Atlas>,
        dark: bool,
        recording: Option<(&crate::regions::Region, bool)>,
        error: Option<&str>,
    ) -> Option<Action> {
        let can_record = recording.is_some_and(|(_, ready)| ready);
        let screen = ctx.content_rect();
        let band = card
            .filter(|r| r.top() <= screen.top() + 3.)
            .map_or(screen.top(), |r| r.bottom());
        let top = band + 8.;
        let maximum = (screen.width() - 20.).clamp(120., 860.);
        let width = maximum.min(match self.tab {
            Tab::Presets => 560.,
            Tab::Custom => 760.,
            Tab::Map => 860.,
        });
        let height = (screen.bottom() - top - 9.).clamp(90., 540.);
        let panel = Rect::from_min_size(
            egui::pos2(
                (screen.right() - maximum - 10.).max(screen.left() + 5.),
                top,
            ),
            vec2(width, height),
        );
        let mut action = None;
        let id = Id::new("region selection sheet");
        egui::Modal::new(id)
            .area(
                egui::Area::new(id)
                    .kind(egui::UiKind::Modal)
                    .order(egui::Order::Foreground)
                    .movable(false)
                    .pivot(Align2::LEFT_TOP)
                    .fixed_pos(panel.min),
            )
            .backdrop_color(egui::Color32::TRANSPARENT)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(theme::paint(neutral::CANVAS))
                    .inner_margin(10),
            )
            .show(ctx, |ui| {
                ui.set_width((width - 22.).max(90.));
                ui.horizontal(|ui| {
                    let (mark, _) = ui.allocate_exact_size(vec2(21., 21.), Sense::hover());
                    brand::paint(ui.painter(), mark, theme::paint(neutral::ACCENT));
                    ui.heading("Station coverage");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Close").clicked() {
                            action = Some(Action::Cancel);
                        }
                    });
                });
                theme::rule(ui);
                self.tabs(ui);
                let footer = if error.is_some() { 109. } else { 80. };
                let body = (panel.bottom() - ui.cursor().min.y - footer).max(48.);
                let rows = row_capacity(body - if self.tab == Tab::Custom { 89. } else { 54. });
                match self.tab {
                    Tab::Presets => self.presets(ui, rows),
                    Tab::Custom => self.custom(ui, rows),
                    Tab::Map => self.selector_map(ui, atlas, dark, body),
                }
                if let Some(msg) = error {
                    ui.colored_label(theme::paint(eew_viz::tokens::status::WARN), msg);
                }
                theme::rule(ui);
                let count = self.draft.stations.len();
                ui.horizontal(|ui| {
                    let summary = if count == 0 {
                        "No stations selected · applying pauses live data".to_owned()
                    } else {
                        selection_summary(&self.draft)
                    };
                    ui.label(
                        RichText::new(summary)
                            .small()
                            .color(theme::paint(neutral::TEXT_SECONDARY)),
                    );
                    if count > 0 && ui.small_button("Clear selection").clicked() {
                        self.undo = Some(self.draft.clone());
                        self.draft = StationCoverage::empty();
                    }
                    if self.tab != Tab::Map
                        && self.undo.is_some()
                        && ui.small_button("Undo").clicked()
                    {
                        self.undo_edit();
                    }
                });
                ui.horizontal(|ui| {
                    if let Some((region, _)) = recording {
                        ui.menu_button("Recording info", |ui| {
                            ui.strong(&region.label);
                            ui.small(format!(
                                "{} s · {} Hz",
                                region.duration_s, region.sample_rate_hz
                            ));
                            for station in &region.stations {
                                ui.label(format!(
                                    "{} · {}",
                                    station.id,
                                    station.channels.join(", ")
                                ))
                                .on_hover_text(format!("{:.3}°, {:.3}°", station.lat, station.lon));
                            }
                        });
                    }
                    if let Some(p) = self.expanded.filter(|p| {
                        matches!(
                            p,
                            CoveragePreset::SouthernCalifornia | CoveragePreset::MetropolitanFrance
                        )
                    }) && ui
                        .add_enabled(can_record, egui::Button::new("Open offline replay"))
                        .clicked()
                    {
                        action = Some(Action::Recording(p));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::primary_button(ui, "Apply coverage").clicked() {
                            action = Some(Action::Apply);
                        }
                        if ui.button("Cancel").clicked() {
                            action = Some(Action::Cancel);
                        }
                    });
                });
            });
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            action = Some(Action::Cancel);
        }
        action
    }
}
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "row count is bounded by the native sheet"
)]
fn row_capacity(points: f32) -> usize {
    (points / 28.).floor().clamp(1., 16.) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_tabs_reserve_footer_and_keep_the_active_band_clear() {
        for (width, height, band_height) in [(640., 420., 0.), (640., 420., 90.), (1100., 720., 0.)]
        {
            let ctx = Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            let viewport = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height));
            let band = (band_height > 0.)
                .then(|| Rect::from_min_size(egui::Pos2::ZERO, vec2(width, band_height)));
            let mut e = Editor::default();
            e.begin(StationCoverage::for_preset(
                CoveragePreset::MetropolitanFrance,
            ));
            for tab in [Tab::Presets, Tab::Custom, Tab::Map] {
                e.set_tab(tab);
                for _ in 0..3 {
                    let _frame = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        },
                        |ctx| {
                            let _action = e.show(ctx, band, None, false, None, None);
                        },
                    );
                }
                let rect = ctx
                    .memory(|m| m.area_rect(Id::new("region selection sheet")))
                    .expect("rendered coverage window");
                assert!(
                    rect.top() >= band_height - 1.
                        && rect.bottom() <= height + 1.
                        && rect.left() >= -1.
                        && rect.right() <= width + 1.,
                    "{tab:?} window {rect:?} in {viewport:?} below {band_height}"
                );
            }
        }
    }
    #[test]
    fn a_station_edit_survives_tab_switches_and_undo_restores_provider_identity() {
        let mut e = Editor::default();
        e.begin(StationCoverage::empty());
        let usc = coverage_inventory()
            .iter()
            .find(|s| s.id.station == "USC" && s.id.in_installed_profile())
            .expect("CI.USC")
            .id
            .clone();
        e.edit_stations(vec![usc.clone()], true);
        e.set_tab(Tab::Map);
        assert!(e.draft.stations.contains(&usc));
        e.undo_edit();
        assert!(e.draft.stations.is_empty());
    }
}
