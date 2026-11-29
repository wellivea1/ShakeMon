//! Local startup layout and the optional setup sheet.
use crate::{View, brand, operator, theme};
use eew_viz::tokens::neutral;
use egui::{Align, Align2, Color32, FontId, Layout, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Profile {
    #[default]
    Personal,
    CitizenScientist,
    Professional,
}

impl Profile {
    const ALL: [Self; 3] = [Self::Personal, Self::CitizenScientist, Self::Professional];
    fn title(self) -> &'static str {
        match self {
            Self::Personal => "Map + alert",
            Self::CitizenScientist => "Station explorer",
            Self::Professional => "Network monitor",
        }
    }
    fn description(self) -> &'static str {
        match self {
            Self::Personal => "Personal · Watch the map and local alert card.",
            Self::CitizenScientist => "Citizen scientist · Compare stations and waveforms.",
            Self::Professional => "Professional · Inspect events alongside station traces.",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TraceDock {
    #[default]
    Closed,
    Below,
    Beside,
}

impl TraceDock {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Closed => "Closed",
            Self::Below => "Below map",
            Self::Beside => "Beside on wide maps",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StartupLayout {
    pub profile: Profile,
    pub home: View,
    #[serde(default)]
    pub dock: TraceDock,
}

impl StartupLayout {
    pub(super) const fn for_profile(profile: Profile) -> Self {
        let (home, dock) = match profile {
            Profile::Personal => (View::Watch, TraceDock::Closed),
            Profile::CitizenScientist => (View::Array, TraceDock::Below),
            Profile::Professional => (View::Map, TraceDock::Beside),
        };
        Self {
            profile,
            home,
            dock,
        }
    }

    fn validated(self) -> Self {
        if self.profile == Profile::Personal {
            Self::for_profile(Profile::Personal)
        } else {
            self
        }
    }
}

impl Default for StartupLayout {
    fn default() -> Self {
        Self::for_profile(Profile::Personal)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Step {
    Layout,
    Review,
}

struct Draft {
    layout: StartupLayout,
    step: Step,
    automatic: bool,
    focus_profile: bool,
    preview: bool,
    error: Option<String>,
}

impl Draft {
    fn new(layout: StartupLayout, automatic: bool) -> Self {
        Self {
            layout,
            step: Step::Layout,
            automatic,
            focus_profile: true,
            preview: false,
            error: None,
        }
    }

    fn choose_profile(&mut self, ui: &mut Ui) {
        ui.strong("Choose a starting layout");
        for profile in Profile::ALL {
            let selected = self.layout.profile == profile;
            let row = profile_row(ui, profile, selected);
            if selected && self.focus_profile && row.enabled() {
                row.request_focus();
                self.focus_profile = false;
            }
            if row.clicked() {
                if self.layout.profile != profile {
                    self.layout = StartupLayout::for_profile(profile);
                }
                self.automatic = false;
                self.error = None;
            }
        }
        ui.add_space(3.);
        ui.small("Experimental alerts appear in this window. External delivery is disabled.");
    }

    fn review(&mut self, ui: &mut Ui, source: &str, connection: &str) {
        ui.strong(self.layout.profile.title());
        if self.layout.profile != Profile::Personal {
            ui.horizontal_wrapped(|ui| {
                let label = ui.label("Start in");
                egui::ComboBox::from_id_salt("startup workspace")
                    .selected_text(self.layout.home.label())
                    .show_ui(ui, |ui| {
                        for view in View::all() {
                            ui.selectable_value(&mut self.layout.home, view, view.label());
                        }
                    })
                    .response
                    .labelled_by(label.id);
            });
            if self.layout.home == View::Map {
                ui.horizontal_wrapped(|ui| {
                    let label = ui.label("Station traces");
                    egui::ComboBox::from_id_salt("startup trace dock")
                        .selected_text(self.layout.dock.label())
                        .show_ui(ui, |ui| {
                            for dock in [TraceDock::Closed, TraceDock::Below, TraceDock::Beside] {
                                ui.selectable_value(&mut self.layout.dock, dock, dock.label());
                            }
                        })
                        .response
                        .labelled_by(label.id);
                });
            }
        }
        ui.small("Layout preview");
        layout_preview(ui, self.layout);
        ui.add_space(3.);
        service_facts(ui, source, connection);
        if self.layout.profile == Profile::Personal {
            display_test(ui, &mut self.preview);
        }
    }

    fn actions(&mut self, ui: &mut Ui, first_run: bool) -> Option<Decision> {
        let mut decision = None;
        if self.error.is_some() {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Use for this session").clicked() {
                    decision = Some(Decision::Session(self.layout));
                }
                if primary(ui, "Retry save").clicked() {
                    decision = Some(Decision::Save(self.layout));
                }
            });
            return decision;
        }
        let step = self.step;
        let quick_personal =
            first_run && step == Step::Layout && self.layout.profile == Profile::Personal;
        ui.horizontal(|ui| {
            if quick_personal && ui.button("Review layout").clicked() {
                self.step = Step::Review;
                self.automatic = false;
            } else if step == Step::Review && ui.button("Back").clicked() {
                self.step = Step::Layout;
                self.focus_profile = true;
                self.preview = false;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let command = match (step, quick_personal) {
                    (Step::Layout, true) => "Use map + alert now",
                    (Step::Layout, false) => "Continue",
                    (Step::Review, _) => "Save and open",
                };
                if primary(ui, command).clicked() {
                    if step == Step::Review || quick_personal {
                        decision = Some(Decision::Save(self.layout));
                    } else {
                        self.step = Step::Review;
                        self.automatic = false;
                    }
                }
            });
        });
        decision
    }
}

pub(super) struct Setup {
    path: Option<PathBuf>,
    current: StartupLayout,
    completed: bool,
    draft: Option<Draft>,
    notice: Option<String>,
}

impl Setup {
    pub(super) fn load(interactive: bool, show_first_run: bool) -> Self {
        if !interactive {
            return Self::isolated();
        }
        Self::from_path(preference_path(), show_first_run)
    }
    fn isolated() -> Self {
        Self {
            path: None,
            current: StartupLayout::default(),
            completed: false,
            draft: None,
            notice: None,
        }
    }
    fn from_path(path: Option<PathBuf>, show_first_run: bool) -> Self {
        let mut state = Self {
            path,
            ..Self::isolated()
        };
        if let Some(path) = &state.path {
            match load_layout(path) {
                Ok(layout) => {
                    state.current = layout.validated();
                    state.completed = true;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => {
                    state.notice = Some("The saved startup layout could not be read.".into());
                }
            }
        }
        if !state.completed && show_first_run {
            state.draft = Some(Draft::new(state.current, true));
        }
        state
    }
    pub(super) fn current(&self) -> StartupLayout {
        self.current
    }

    pub(super) fn watch_site_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|path| path.with_file_name("watch-site.json"))
    }
    pub(super) fn is_open(&self) -> bool {
        self.draft.is_some()
    }
    pub(super) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }
    pub(super) fn open(&mut self) {
        self.draft = Some(Draft::new(self.current, false));
    }
    pub(super) fn close(&mut self) {
        self.draft = None;
    }
    pub(super) fn defer_for_active_alert(&mut self) {
        if self.draft.as_ref().is_some_and(|d| d.automatic) {
            self.close();
        }
    }
    pub(super) fn configure_capture(&mut self, profile: Option<Profile>) {
        let mut draft = Draft::new(
            profile.map_or_else(StartupLayout::default, StartupLayout::for_profile),
            false,
        );
        if profile.is_some() {
            draft.step = Step::Review;
        }
        self.draft = Some(draft);
    }

    fn apply(&mut self, layout: StartupLayout, remember: bool) -> Option<StartupLayout> {
        let layout = layout.validated();
        if remember {
            let result = self
                .path
                .as_deref()
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "User settings directory unavailable",
                    )
                })
                .and_then(|p| save_preference(p, &layout));
            if let Err(error) = result {
                if let Some(d) = &mut self.draft {
                    d.error = Some(format!("Could not save the startup layout. {error}"));
                }
                return None;
            }
        }
        self.current = layout;
        self.completed = true;
        self.draft = None;
        self.notice = (!remember).then(|| "This layout applies to this window only.".into());
        Some(layout)
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        reserved: Option<Rect>,
        source: &str,
        connection: &str,
    ) -> Option<StartupLayout> {
        let draft = self.draft.as_mut()?;
        let bounds = sheet_bounds(ctx.content_rect(), reserved);
        let mut decision = None;
        let first_run = !self.completed;
        let read_notice = self.notice.as_deref();
        let id = "startup layout sheet".into();
        let area = egui::Area::new(id)
            .kind(egui::UiKind::Modal)
            .sense(Sense::hover())
            .order(egui::Order::Foreground)
            .movable(false)
            .fixed_pos(bounds.min);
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
                    ui.heading(if first_run {
                        "Set up ShakeMon"
                    } else {
                        "Startup layout"
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Close").clicked() {
                            decision = Some(Decision::Cancel);
                        }
                    });
                });
                ui.separator();
                // Keep the footer accessible and leave the Watch card visible at smaller sizes.
                let body_height = (bounds.bottom() - ui.cursor().min.y - 54.).max(32.);
                egui::ScrollArea::vertical()
                    .id_salt(("setup content", draft.step == Step::Review))
                    .max_height(body_height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        match draft.step {
                            Step::Layout => draft.choose_profile(ui),
                            Step::Review => draft.review(ui, source, connection),
                        }
                        if let Some(msg) = draft.error.as_deref().or(read_notice) {
                            ui.colored_label(theme::paint(eew_viz::tokens::status::WARN), msg);
                        }
                    });
                ui.separator();
                if let Some(action) = draft.actions(ui, first_run) {
                    decision = Some(action);
                }
            });
        match decision {
            Some(Decision::Save(layout)) => self.apply(layout, true),
            Some(Decision::Session(layout)) => self.apply(layout, false),
            Some(Decision::Cancel) => {
                self.close();
                ctx.request_repaint();
                None
            }
            None => None,
        }
    }
}

enum Decision {
    Save(StartupLayout),
    Session(StartupLayout),
    Cancel,
}

fn preference_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SHAKEMON_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("startup-layout.json"));
    }
    #[cfg(windows)]
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("ShakeMon"));
    #[cfg(target_os = "macos")]
    let dir = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|p| p.join("Library/Application Support/ShakeMon"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| Path::new(v).is_absolute())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|p| p.join(".config"))
        })
        .map(|p| p.join("shakemon"));
    #[cfg(not(any(unix, windows)))]
    let dir: Option<PathBuf> = None;
    dir.map(|p| p.join("startup-layout.json"))
}

fn load_layout(path: &Path) -> io::Result<StartupLayout> {
    load_preference(path)
}

pub(crate) fn load_preference<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(8193).read_to_end(&mut bytes)?;
    if bytes.len() > 8192 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid preference length",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub(crate) fn save_preference(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid preference path"))?;
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(tmp.as_file_mut(), value)?;
    tmp.write_all(b"\n")?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn sheet_bounds(screen: Rect, card: Option<Rect>) -> Rect {
    let inset = if screen.width() < 800. { 8. } else { 16. };
    let available = screen.shrink(inset);
    let left = (available.right() - 448.).max(available.left());
    let bottom = card
        .filter(|r| r.right() + 8. > left && r.left() < available.right())
        .map_or(available.bottom(), |r| available.bottom().min(r.top() - 8.));
    Rect::from_min_max(
        pos2(left, available.top()),
        pos2(available.right(), bottom.max(available.top() + 1.)),
    )
}

fn primary(ui: &mut Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(theme::paint(neutral::CANVAS)))
            .fill(theme::paint(neutral::ACCENT)),
    )
}

fn profile_row(ui: &mut Ui, profile: Profile, selected: bool) -> egui::Response {
    let mut name = egui::text::LayoutJob::default();
    name.append(
        profile.title(),
        0.,
        egui::TextFormat {
            font_id: FontId::proportional(15.),
            color: theme::paint(neutral::TEXT_PRIMARY),
            ..Default::default()
        },
    );
    name.append(
        &format!("\n{}", profile.description()),
        0.,
        egui::TextFormat {
            font_id: FontId::proportional(12.),
            color: theme::paint(neutral::TEXT_SECONDARY),
            ..Default::default()
        },
    );
    ui.add(egui::RadioButton::new(selected, name))
}

pub(super) fn service_facts(ui: &mut Ui, source: &str, connection: &str) {
    egui::Grid::new(ui.id().with("monitor status"))
        .min_row_height(16.)
        .spacing([12., 3.])
        .show(ui, |ui| {
            for (label, value) in [
                ("Local service", connection),
                ("Data source", source),
                ("Alert output", "In-app display only"),
            ] {
                ui.weak(label);
                ui.label(value);
                ui.end_row();
            }
        });
}

pub(super) fn display_test(ui: &mut Ui, open: &mut bool) {
    if *open {
        ui.add_space(4.);
        let width = ui.available_width().min(347.);
        if operator::alert_face(
            ui,
            width,
            "Display test · local example",
            "Example alert",
            "Preview of an in-app decision",
            Some(crate::alerts::Level::Watch),
            Some("End test"),
        ) {
            *open = false;
        }
    } else if ui.button("Preview alert card").clicked() {
        *open = true;
    }
}

fn layout_preview(ui: &mut Ui, layout: StartupLayout) {
    let compact = ui.ctx().content_rect().height() < 560.;
    let (r, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), if compact { 61. } else { 91. }),
        Sense::hover(),
    );
    let p = ui.painter_at(r);
    let frame = r.shrink2(vec2(1., 3.));
    let night = ui.visuals().dark_mode;
    let ocean = if night {
        Color32::from_rgb(48, 75, 80)
    } else {
        Color32::from_rgb(187, 213, 211)
    };
    let text = theme::paint(neutral::TEXT_PRIMARY);
    let edge = theme::paint(neutral::HAIRLINE);
    let pane = |area: Rect, fill: Color32, ink: Color32, label: &str| {
        p.rect_filled(area, 2., fill);
        p.rect_stroke(area, 2., Stroke::new(1_f32, edge), egui::StrokeKind::Inside);
        p.text(
            area.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(11.5),
            ink,
        );
    };
    let background = theme::paint(neutral::SURFACE_1);
    let caption = match layout.home {
        View::Watch => {
            pane(frame, ocean, text, "Map");
            let alert = Rect::from_min_size(frame.left_bottom() + vec2(6., -25.), vec2(75., 19.));
            pane(
                alert,
                Color32::from_rgb(24, 49, 48),
                Color32::from_rgb(237, 243, 231),
                "Alert card",
            );
            "Full-window map with one alert card at the lower left."
        }
        View::Map if layout.dock != TraceDock::Closed => {
            if layout.dock == TraceDock::Beside
                && ui.ctx().content_rect().width() >= crate::workspace::SIDE_DOCK_MIN_WIDTH
            {
                let divide = frame.left() + frame.width() * 0.69;
                pane(
                    Rect::from_min_max(frame.min, pos2(divide - 2., frame.bottom())),
                    ocean,
                    text,
                    "Map",
                );
                pane(
                    Rect::from_min_max(pos2(divide, frame.top()), frame.max),
                    background,
                    text,
                    "Station traces",
                );
            } else {
                let divide = frame.bottom() - 22.;
                pane(
                    Rect::from_min_max(frame.min, pos2(frame.right(), divide - 2.)),
                    ocean,
                    text,
                    "Map",
                );
                pane(
                    Rect::from_min_max(pos2(frame.left(), divide), frame.max),
                    background,
                    text,
                    "Station traces",
                );
            }
            "Analysis map with linked station traces."
        }
        View::Array => {
            let divide = frame.left() + frame.width() * 0.25;
            let show_list = ui.ctx().content_rect().width() > 660.;
            if show_list {
                pane(
                    Rect::from_min_max(frame.min, pos2(divide - 2., frame.bottom())),
                    background,
                    text,
                    "Stations",
                );
            }
            let area = Rect::from_min_max(
                pos2(if show_list { divide } else { frame.left() }, frame.top()),
                frame.max,
            );
            pane(area, background, text, "Station traces");
            p.hline(area.x_range(), area.bottom() - 8., Stroke::new(1_f32, edge));
            "Station comparison with a shared time axis."
        }
        other => {
            pane(
                frame,
                if other == View::Map {
                    ocean
                } else {
                    background
                },
                text,
                other.label(),
            );
            other.label()
        }
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, caption));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_open_distinct_workspaces_and_personal_clears_previous_map_tools() {
        let mut workspace = operator::Workspace::default();
        for (profile, view, dock, beside) in [
            (Profile::Professional, View::Map, true, true),
            (Profile::CitizenScientist, View::Array, false, false),
            (Profile::Personal, View::Watch, false, false),
        ] {
            workspace.watch_stations = true;
            workspace.details = true;
            workspace.station = Some("selected".into());
            let startup = StartupLayout::for_profile(profile);
            workspace.apply_startup_layout(startup);
            assert_eq!(startup.home, view);
            assert_eq!(
                (workspace.linked_dock, workspace.dock_beside),
                (dock, beside)
            );
            assert!(!workspace.details && !workspace.watch_stations && workspace.station.is_none());
        }
    }

    #[test]
    fn only_explicit_save_changes_the_next_launch() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("prefs/startup-layout.json");
        let open = || Setup::from_path(Some(file.clone()), true);
        let mut first = open();
        assert_eq!(first.current().home, View::Watch);
        assert!(first.is_open());
        first.close();
        assert!(!file.exists());
        let mut untouched_window = open();
        let mut chooser = open();
        for profile in Profile::ALL {
            let layout = StartupLayout::for_profile(profile);
            chooser.open();
            assert_eq!(chooser.apply(layout, true), Some(layout));
            let relaunched = open();
            assert_eq!(relaunched.current(), layout);
            assert!(!relaunched.is_open());
        }
        // An explicit workspace can be used with either analytical preset.
        let custom = StartupLayout {
            profile: Profile::CitizenScientist,
            home: View::Waveforms,
            dock: TraceDock::Closed,
        };
        chooser.open();
        assert_eq!(chooser.apply(custom, true), Some(custom));
        untouched_window.close();
        drop(untouched_window);
        chooser.open();
        chooser.draft.as_mut().unwrap().layout = StartupLayout::default();
        chooser.close();
        assert_eq!(open().current(), custom);
        Ok(())
    }

    #[test]
    fn invalid_settings_and_unwritable_storage_have_a_usable_local_fallback() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("broken");
        fs::write(&file, b"{")?;
        let mut state = Setup::from_path(Some(file.clone()), true);
        assert!(state.is_open() && state.notice().is_some());
        assert_eq!(state.current(), StartupLayout::default());
        // A file in the place of a directory fails on Unix and Windows.
        let path = file.join("settings.json");
        state.path = Some(path.clone());
        let professional = StartupLayout::for_profile(Profile::Professional);
        assert_eq!(state.apply(professional, true), None);
        assert!(state.draft.as_ref().unwrap().error.is_some());
        assert_eq!(state.current(), StartupLayout::default());
        assert_eq!(state.apply(professional, false), Some(professional));
        assert!(!state.is_open());
        assert!(state.notice().is_some());
        assert!(!path.exists());
        state.open();
        state.path = Some(file.clone());
        assert_eq!(state.apply(professional, true), Some(professional));
        assert_eq!(load_layout(&file)?, professional);
        Ok(())
    }

    #[test]
    fn active_alert_defers_an_unsolicited_sheet_and_keeps_an_explicit_review_reachable() {
        let mut state = Setup::from_path(None, true);
        state.defer_for_active_alert();
        assert!(!state.is_open());
        state.open();
        state.defer_for_active_alert();
        assert!(state.is_open());
        assert!(!Setup::from_path(None, false).is_open());
        let capture = Setup::load(false, true);
        assert!(!capture.is_open() && capture.path.is_none());
    }

    #[test]
    fn personal_always_reopens_the_quiet_map_even_with_an_inconsistent_saved_file() -> io::Result<()>
    {
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("settings.json");
        fs::write(
            &file,
            br#"{"profile":"personal","home":"sites","dock":"beside"}"#,
        )?;
        let state = Setup::from_path(Some(file), true);
        assert_eq!(state.current(), StartupLayout::default());
        assert!(!state.is_open());
        Ok(())
    }

    #[test]
    fn first_run_sheet_reserves_the_live_card_on_wide_and_compact_windows() {
        for size in [
            vec2(1440., 900.),
            vec2(865., 600.),
            vec2(640., 420.),
            vec2(440., 360.),
        ] {
            let screen = Rect::from_min_size(pos2(0., 0.), size);
            let card = Rect::from_min_size(pos2(14., size.y - 114.), vec2(330., 100.));
            let sheet = sheet_bounds(screen, Some(card));
            assert!(screen.contains_rect(sheet));
            assert!(!sheet.intersects(card));
            assert!(sheet.height() > 170.);
        }
    }

    #[test]
    fn layout_choices_and_primary_actions_have_accessible_names() {
        let mut draft = Draft::new(StartupLayout::default(), true);
        let tree = crate::a11y::tree_of(|ui| {
            draft.choose_profile(ui);
            draft.actions(ui, true);
        });
        let names: Vec<_> = tree
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label())
            .collect();
        for profile in Profile::ALL {
            assert!(
                names.iter().any(|label| label.contains(profile.title())),
                "{names:?}"
            );
        }
        for command in ["Use map + alert now", "Review layout"] {
            assert!(names.contains(&command), "{names:?}");
        }
    }

    #[test]
    fn setup_keeps_keyboard_focus_away_from_background_details() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(760., 550.));
        let mut setup = Setup::from_path(None, true);
        let draw = |setup: &mut Setup, events| {
            let mut details = None;
            drop(ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    details = Some(
                        egui::Area::new("watch status card".into())
                            .order(egui::Order::Foreground)
                            .anchor(Align2::LEFT_BOTTOM, vec2(14., -14.))
                            .show(ctx, |ui| ui.button("Details"))
                            .inner,
                    );
                    setup.show(ctx, None, "Live shadow", "Connected");
                },
            ));
            details.expect("background details was laid out")
        };
        let tap = |key, modifiers| {
            [true, false]
                .map(|pressed| egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers,
                })
                .to_vec()
        };
        draw(&mut setup, Vec::new());
        draw(&mut setup, Vec::new());
        for modifiers in [egui::Modifiers::NONE, egui::Modifiers::SHIFT] {
            for _ in 0..8 {
                let details = draw(&mut setup, tap(egui::Key::Tab, modifiers));
                assert!(
                    !details.has_focus(),
                    "Tab reached background Details while setup was open"
                );
            }
        }

        setup.close();
        draw(&mut setup, Vec::new());
        let details = draw(&mut setup, Vec::new());
        ctx.memory_mut(|mem| mem.request_focus(details.id));
        assert!(draw(&mut setup, tap(egui::Key::Enter, egui::Modifiers::NONE)).clicked());
    }
}
