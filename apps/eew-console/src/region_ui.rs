//! Edit station subscriptions and optionally open a separately verified recording.
use crate::{
    atlas::Atlas,
    client::BackendView,
    coverage_ui::{Action, Editor},
    regions::RegionCatalog,
    requests::UiRequests,
    setup,
};
use eew_core::station_coverage::{CoveragePreset, StationCoverage};
use eew_protocol::Sha256Hex;
#[cfg(test)]
use egui::vec2;
use egui::{Context, Rect};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct RegionUi {
    catalog: Option<RegionCatalog>,
    editor: Editor,
    applied: Option<StationCoverage>,
    preference_path: Option<PathBuf>,
    open: bool,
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
        let coverage_file = preference_path
            .as_ref()
            .map(|p| p.with_file_name("station-coverage.json"));
        let (applied, error) = match coverage_file.as_deref().map(StationCoverage::load) {
            Some(Ok(plan)) => (plan, None),
            Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => (
                None,
                Some("Could not read saved station coverage.".to_owned()),
            ),
            _ => (None, None),
        };
        let Some((index, _)) = matches.next() else {
            return Self {
                applied,
                error,
                preference_path,
                ..Self::default()
            };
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
                    applied,
                    error,
                    preference_path,
                    selected: selected.unwrap_or(0),
                    saved: selected,
                    open: false,
                    restore_replay: begin_on_startup,
                    ..Self::default()
                }
            }
            Err(error) => Self {
                open: begin_on_startup,
                error: Some(error),
                applied,
                preference_path,
                ..Self::default()
            },
        }
    }

    pub(super) fn coverage_summary(&self) -> Option<String> {
        self.applied
            .as_ref()
            .map(crate::coverage_ui::selection_summary)
    }

    pub(super) fn coverage_label(&self) -> Option<&'static str> {
        self.applied
            .as_ref()
            .map(|plan| plan.preset.map_or("Custom coverage", CoveragePreset::label))
    }

    pub(super) fn coverage_feed(&self) -> Option<Option<&'static str>> {
        self.applied.as_ref().map(|plan| {
            if plan.installed_stations().next().is_some() {
                Some("southern-california")
            } else if plan.preset == Some(CoveragePreset::MetropolitanFrance) {
                Some("metropolitan-france")
            } else {
                None
            }
        })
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
        if let Some(plan) = &self.applied {
            return plan.preset.map(CoveragePreset::extent);
        }
        self.chosen_region(backend).map(|(_, bounds)| bounds)
    }

    pub(super) fn open(&mut self, backend: &BackendView, opener: Option<&egui::Response>) {
        self.return_focus = opener.map(|response| response.id);
        if let Some(current) = self.chosen(backend) {
            self.selected = current;
        }
        let mut plan = self.applied.clone().unwrap_or_else(|| {
            let id = self.chosen_id(backend);
            let preset = if id == Some("metropolitan-france") {
                CoveragePreset::MetropolitanFrance
            } else {
                CoveragePreset::SouthernCalifornia
            };
            let mut plan = StationCoverage::for_preset(preset);
            if id == Some("southern-california") {
                plan.stations.retain(|s| s.in_installed_profile());
            }
            if id.is_none() {
                plan.stations.clear();
            }
            plan
        });
        if !plan.valid() {
            plan = StationCoverage::empty();
        }
        self.editor.begin(plan);
        self.open = true;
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
        let opener = self
            .return_focus
            .take()
            .filter(|id| ctx.read_response(*id).is_some());
        ctx.memory_mut(|memory| {
            if let Some(id) = opener {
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
        atlas: Option<&mut Atlas>,
        dark: bool,
    ) {
        if !self.open {
            return;
        }
        let current = self.current(backend);
        let recording = self.editor.recording_preset().and_then(|preset| {
            let id = match preset {
                CoveragePreset::SouthernCalifornia => "southern-california",
                CoveragePreset::MetropolitanFrance => "metropolitan-france",
                _ => return None,
            };
            self.catalog.as_ref()?.regions.iter().find(|r| r.id == id)
        });
        let can_record = self.catalog.is_some()
            && backend.can_open_replay()
            && !requests.opening_session()
            && !requests.withholding_region_watch();
        let problem = self.error.as_deref().or_else(|| requests.session_failure());
        match self.editor.show(
            ctx,
            card,
            atlas,
            dark,
            recording.map(|r| (r, can_record)),
            problem,
        ) {
            Some(Action::Cancel) => self.close(ctx),
            Some(Action::Apply) => {
                let next = &self.editor.draft;
                if let Some(path) = self
                    .preference_path
                    .as_ref()
                    .map(|p| p.with_file_name("station-coverage.json"))
                    && let Err(e) = setup::save_preference(&path, next)
                {
                    self.error = Some(format!("Could not save station coverage. {e}"));
                    return;
                }
                self.applied = Some(next.clone());
                self.error = None;
                self.close(ctx);
            }
            Some(Action::Recording(preset)) => {
                let id = if preset == CoveragePreset::MetropolitanFrance {
                    "metropolitan-france"
                } else {
                    "southern-california"
                };
                if let Some(catalog) = &self.catalog
                    && let Some(index) = catalog.regions.iter().position(|r| r.id == id)
                {
                    self.selected = index;
                    if current == Some(index) {
                        self.confirmed(ctx, id);
                    } else {
                        requests.begin_region_open(backend, &catalog.regions[index]);
                    }
                }
            }
            None => {}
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
            ..RegionUi::default()
        };
        let mut requests = UiRequests::default();
        let mut backend = BackendView::default();
        picker.open(&backend, None);
        let mut render = |backend: &BackendView| {
            crate::a11y::tree_of(|ui| {
                picker.show(ui.ctx(), None, backend, &mut requests, None, false)
            })
        };
        let waiting = render(&backend);
        for label in ["Southern California", "Metropolitan France"] {
            assert!(waiting.nodes.iter().any(|(_, node)| {
                node.role() == accesskit::Role::CheckBox && node.label() == Some(label)
            }));
        }
        let open_disabled = |tree: &accesskit::TreeUpdate| {
            tree.nodes.iter().find_map(|(_, node)| {
                (node.label() == Some("Open offline replay")).then_some(node.is_disabled())
            })
        };
        assert_eq!(open_disabled(&waiting), Some(true));
        assert!(
            waiting
                .nodes
                .iter()
                .any(|(_, node)| { node.label() == Some("Apply coverage") && !node.is_disabled() })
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
        picker.open(&backend, None);
        let mut frame = |events| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1200., 800.))),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                picker.show(ctx, None, &backend, &mut requests, None, false)
            })
            .platform_output
            .accesskit_update
            .expect("accessibility tree")
        };
        frame(Vec::new());
        let before = frame(Vec::new());
        let apply = before
            .nodes
            .iter()
            .find_map(|(id, node)| (node.label() == Some("Apply coverage")).then_some(*id))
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
        assert_eq!(picker.coverage_label(), Some("Southern California"));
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
