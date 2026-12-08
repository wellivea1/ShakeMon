//! Local startup layout and the optional setup sheet.
use crate::{View, brand, theme};
use eew_protocol::MonitoredSite;
use eew_viz::tokens::neutral;
use egui::{Align, Align2, Color32, FontId, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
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
    error: Option<String>,
    monitoring: bool,
}

impl Draft {
    fn new(layout: StartupLayout, automatic: bool) -> Self {
        Self {
            layout,
            step: Step::Layout,
            automatic,
            focus_profile: true,
            error: None,
            monitoring: false,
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
        ui.small("Site alerts require live station data and a saved location.");
    }

    fn review(
        &mut self,
        ui: &mut Ui,
        source: &str,
        connection: &str,
        personal: Option<&PersonalWatchReview<'_>>,
        sample_alert: Option<&mut bool>,
    ) {
        let compact = ui.available_height() < 345.;
        let tab = if compact {
            crate::theme::tabs(ui, "startup review sections", &["Layout", "Service"])
        } else {
            0
        };
        if tab == 0 {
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
                                for dock in [TraceDock::Closed, TraceDock::Below, TraceDock::Beside]
                                {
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
        }
        if compact && tab == 0 {
            return;
        }
        service_facts(ui, source, connection);
        if self.layout.profile == Profile::Personal {
            if let Some(personal) = personal {
                personal.show(ui);
            }
            if let Some(open) = sample_alert {
                display_test(ui, open);
            }
        }
    }

    fn actions(
        &mut self,
        ui: &mut Ui,
        first_run: bool,
        personal: Option<&PersonalWatchReview<'_>>,
    ) -> Option<Decision> {
        let mut decision = None;
        if self.error.is_some() {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Use for this session").clicked() {
                    decision = Some(Decision::Session(self.layout));
                }
                if theme::primary_button(ui, "Retry save").clicked() {
                    decision = Some(Decision::Save(self.layout));
                }
            });
            return decision;
        }
        let step = self.step;
        if step == Step::Review
            && self.layout.profile == Profile::Personal
            && let Some(personal) = personal
            && ui
                .add_enabled(
                    personal.ready,
                    egui::Button::new("Use this location for alerts"),
                )
                .clicked()
        {
            return Some(Decision::OpenWatch);
        }
        let quick_personal =
            first_run && step == Step::Layout && self.layout.profile == Profile::Personal;
        ui.horizontal(|ui| {
            if first_run && step == Step::Layout && ui.button("Set up monitoring…").clicked() {
                self.monitoring = true;
                self.automatic = false;
                decision = Some(Decision::Monitoring);
            } else if step == Step::Review && ui.button("Back").clicked() {
                self.step = Step::Layout;
                self.focus_profile = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let command = match (step, quick_personal) {
                    (Step::Layout, true) => "Use map + alert now",
                    (Step::Layout, false) => "Continue",
                    (Step::Review, _) => "Save and open",
                };
                if theme::primary_button(ui, command).clicked() {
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

pub(super) struct PersonalWatchReview<'a> {
    pub feed: &'static str,
    pub clock: &'static str,
    pub policy: String,
    pub site: Option<&'a MonitoredSite>,
    pub ready: bool,
    pub repaint_after: Option<Duration>,
    pub preference_error: Option<&'static str>,
}

impl PersonalWatchReview<'_> {
    fn show(&self, ui: &mut Ui) {
        ui.separator();
        ui.strong("Personal test alerts");
        theme::stacked_field(ui, "Regional feed", self.feed);
        theme::stacked_field(ui, "Publication clock", self.clock);
        theme::stacked_field(ui, "Local site policy", &self.policy);
        if let Some(site) = self.site {
            theme::stacked_field(ui, "Private monitored site", &site.label);
            if let Some(profile) = &site.local_decision_profile_id {
                theme::stacked_field(ui, "Configured policy", profile.as_str());
            }
        }
        if let Some(error) = self.preference_error {
            ui.colored_label(theme::paint(eew_viz::tokens::status::WARN), error);
        }
    }
}

pub(super) enum Applied {
    Layout(StartupLayout),
    OpenWatch,
    /// The layout was saved; open "Your location" next.
    Monitoring,
}

/// Launch progress comes from the matching Windows owner. Station receipts
/// and decisions still come only from the backend's validated snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FeedStartup {
    #[default]
    Unmanaged,
    Preparing,
    Starting,
    ChooseRegion,
    Disabled,
    Unsupported,
    PreferencesFailed,
    MetadataFailed,
    MetadataNetwork,
    MetadataRejected,
    MetadataTimeout,
    SetupStorage,
    SetupBusy,
    CoverageEmpty,
    CoverageCatalog,
    CoverageMetadata,
    PrepareServiceFailed,
    ServiceFailed,
    OfflineRecovered,
    Live,
    Unavailable,
}

impl FeedStartup {
    fn read(path: &Path) -> Self {
        let mut bytes = Vec::new();
        if fs::File::open(path)
            .and_then(|file| file.take(32).read_to_end(&mut bytes))
            .is_err()
        {
            return Self::Unavailable;
        }
        match bytes.as_slice() {
            b"checking" => Self::Preparing,
            b"starting" => Self::Starting,
            b"choose-region" => Self::ChooseRegion,
            b"disabled" => Self::Disabled,
            b"unsupported" => Self::Unsupported,
            b"preferences-failed" => Self::PreferencesFailed,
            b"metadata-network" => Self::MetadataNetwork,
            b"metadata-rejected" => Self::MetadataRejected,
            b"metadata-timeout" => Self::MetadataTimeout,
            b"setup-storage" => Self::SetupStorage,
            b"coverage-empty" => Self::CoverageEmpty,
            b"coverage-catalog" => Self::CoverageCatalog,
            b"coverage-metadata" => Self::CoverageMetadata,
            b"setup-busy" => Self::SetupBusy,
            b"prepare-service-failed" => Self::PrepareServiceFailed,
            b"metadata-failed" => Self::MetadataFailed,
            b"service-failed" => Self::ServiceFailed,
            b"offline-recovered" => Self::OfflineRecovered,
            b"live" => Self::Live,
            _ => Self::Unavailable,
        }
    }

    pub(crate) const fn status(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Self::Preparing => (
                "Loading station metadata",
                "ShakeMon is checking the regional station list and instrument metadata.",
            ),
            Self::Starting => (
                "Starting station service",
                "The map stays available while the local station service starts.",
            ),
            Self::ChooseRegion => (
                "Choose station coverage",
                "Select station sources in Presets, Custom or Map.",
            ),
            Self::Disabled => (
                "Live data off",
                "The selected recording is available offline.",
            ),
            Self::Unsupported => (
                "Offline region",
                "Live monitoring is available in Southern California. The selected region has a bundled recording.",
            ),
            Self::PreferencesFailed => (
                "Live settings unreadable",
                "Review the live-data choice or choose a region again.",
            ),
            Self::MetadataNetwork => (
                "Station services unreachable",
                "ShakeMon will retry EarthScope and SCEDC automatically. Check your network or proxy settings.",
            ),
            Self::MetadataRejected => (
                "Station responses unavailable",
                "The station services did not provide usable instrument metadata. ShakeMon will retry automatically.",
            ),
            Self::MetadataTimeout => (
                "Station request timed out",
                "ShakeMon will retry automatically. You can also retry now in Live data.",
            ),
            Self::SetupStorage => (
                "Live setup could not be saved",
                "Check free space and write access to your ShakeMon settings folder, then retry.",
            ),
            Self::CoverageEmpty => (
                "Station coverage paused",
                "Select stations in Station coverage to resume a feed.",
            ),
            Self::CoverageCatalog => (
                "Coverage saved",
                "These station sources are in the catalog. The installed live profile processes Southern California CI strong-motion stations.",
            ),
            Self::CoverageMetadata => (
                "Selected responses unavailable",
                "The current instrument metadata has no complete three-component response for these stations. Review Station coverage.",
            ),
            Self::SetupBusy => (
                "Live setup is in use",
                "Another ShakeMon process owns the station setup. ShakeMon will retry automatically.",
            ),
            Self::PrepareServiceFailed => (
                "Station setup could not start",
                "Reopen ShakeMon or repair the installation, then retry Live data.",
            ),
            Self::MetadataFailed => (
                "Station metadata unavailable",
                "The map is using a recording. Open Live data to retry.",
            ),
            Self::ServiceFailed => (
                "Live service unavailable",
                "The map is using a recording. Open Live data to retry.",
            ),
            Self::OfflineRecovered => (
                "Offline service restored",
                "The recording is available. Review Live data to resume monitoring.",
            ),
            Self::Unavailable => (
                "Live setup status unavailable",
                "ShakeMon could not read the current live data settings.",
            ),
            Self::Live => (
                "Preparing station responses",
                "Preparing instrument responses can take a minute or more. ShakeMon will connect automatically.",
            ),
            Self::Unmanaged => return None,
        })
    }

    pub(crate) const fn is_preparing(self) -> bool {
        matches!(self, Self::Preparing | Self::Starting | Self::Live)
    }

    pub(crate) const fn awaiting_live_snapshot(
        self,
        mode: Option<eew_protocol::BackendMode>,
    ) -> bool {
        self.is_preparing() && !matches!(mode, Some(eew_protocol::BackendMode::LiveShadow))
    }

    pub(crate) const fn can_retry(self) -> bool {
        matches!(
            self,
            Self::PreferencesFailed
                | Self::MetadataNetwork
                | Self::MetadataRejected
                | Self::MetadataTimeout
                | Self::SetupStorage
                | Self::CoverageMetadata
                | Self::SetupBusy
                | Self::PrepareServiceFailed
                | Self::MetadataFailed
                | Self::ServiceFailed
                | Self::OfflineRecovered
        )
    }
}

pub(super) struct Setup {
    path: Option<PathBuf>,
    feed_startup_path: Option<PathBuf>,
    feed_startup: FeedStartup,
    poll_feed_after: Option<Instant>,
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
        let mut setup = Self::from_path(preference_path(), show_first_run);
        setup.feed_startup_path = std::env::var_os("SHAKEMON_INSTALL_RUNTIME_STATUS")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        setup
    }
    fn isolated() -> Self {
        Self {
            path: None,
            feed_startup_path: None,
            feed_startup: FeedStartup::Unmanaged,
            poll_feed_after: None,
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
    pub(super) fn poll_feed_startup(&mut self, ctx: &egui::Context, now: Instant) {
        let Some(path) = &self.feed_startup_path else {
            return;
        };
        if self.poll_feed_after.is_none_or(|after| now >= after) {
            self.feed_startup = FeedStartup::read(path);
            self.poll_feed_after = Some(now + Duration::from_millis(500));
        }
        if let Some(after) = self.poll_feed_after {
            ctx.request_repaint_after(after.saturating_duration_since(now));
        }
    }

    pub(super) const fn feed_startup(&self) -> FeedStartup {
        self.feed_startup
    }

    pub(super) fn current(&self) -> StartupLayout {
        self.current
    }

    /// A fresh install: no saved layout yet, and setup opened by itself.
    pub(super) fn first_run(&self) -> bool {
        !self.completed && self.draft.as_ref().is_some_and(|draft| draft.automatic)
    }

    pub(super) fn watch_site_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|path| path.with_file_name("watch-site.json"))
    }
    pub(super) fn sound_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|path| path.with_file_name("alert-sound.json"))
    }

    pub(super) fn live_data_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|path| path.with_file_name("live-data.json"))
    }
    pub(super) fn region_preference_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|path| path.with_file_name("startup-region.json"))
    }
    pub(super) fn is_open(&self) -> bool {
        self.draft.as_ref().is_some_and(|draft| !draft.monitoring)
    }

    pub(super) fn resume_layout(&mut self) {
        if let Some(draft) = &mut self.draft {
            draft.monitoring = false;
        }
    }

    pub(super) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }
    pub(super) fn open(&mut self) {
        self.draft = Some(Draft::new(self.current, false));
    }
    pub(super) fn open_personal_review(&mut self) {
        let mut draft = Draft::new(StartupLayout::default(), false);
        draft.step = Step::Review;
        self.draft = Some(draft);
    }

    pub(super) fn open_watch_for_session(&mut self) -> Option<StartupLayout> {
        self.apply(StartupLayout::default(), false)
    }

    pub(super) fn close(&mut self) {
        self.draft = None;
    }
    pub(super) fn defer_for_active_alert(&mut self) {
        if self.draft.as_ref().is_some_and(|d| d.automatic) {
            self.close();
        }
    }
    /// Finish monitoring setup with the layout chosen on first launch.
    pub(super) fn finish_guided(&mut self) -> Option<StartupLayout> {
        if self.completed {
            return None;
        }
        self.resume_layout();
        let layout = self.draft.as_ref()?.layout;
        self.apply(layout, true)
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
        personal: Option<&PersonalWatchReview<'_>>,
        // The app's own sample banner, so this sheet's preview shows the same
        // banner the status panel does; `None` while a real alert is active.
        mut sample_alert: Option<&mut bool>,
    ) -> Option<Applied> {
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
                let actions_height = if draft.step == Step::Review
                    && draft.layout.profile == Profile::Personal
                    && personal.is_some()
                {
                    80.
                } else {
                    54.
                };
                let body_height = (bounds.bottom() - ui.cursor().min.y - actions_height).max(32.);
                ui.scope_builder(
                    egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                        ui.cursor().min,
                        egui::vec2(ui.available_width(), body_height),
                    )),
                    |ui| {
                        match draft.step {
                            Step::Layout => draft.choose_profile(ui),
                            Step::Review => draft.review(
                                ui,
                                source,
                                connection,
                                personal,
                                sample_alert.as_deref_mut(),
                            ),
                        }
                        if let Some(msg) = draft.error.as_deref().or(read_notice) {
                            ui.colored_label(theme::paint(eew_viz::tokens::status::WARN), msg);
                        }
                    },
                );
                ui.separator();
                let reviewing = draft.step == Step::Review;
                if let Some(action) = draft.actions(ui, first_run, personal) {
                    decision = Some(action);
                }
                // Back from the review ends a sample it started.
                if reviewing
                    && draft.step == Step::Layout
                    && let Some(open) = sample_alert.as_mut()
                {
                    **open = false;
                }
            });
        match decision {
            Some(Decision::Save(layout)) => self.apply(layout, true).map(Applied::Layout),
            Some(Decision::Session(layout)) => self.apply(layout, false).map(Applied::Layout),
            Some(Decision::OpenWatch) => Some(Applied::OpenWatch),
            Some(Decision::Monitoring) => Some(Applied::Monitoring),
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
    OpenWatch,
    Monitoring,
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

pub(super) fn sheet_bounds(screen: Rect, card: Option<Rect>) -> Rect {
    let inset = if screen.width() < 800. { 8. } else { 16. };
    let available = screen.shrink(inset);
    let target = if screen.width() < 800. {
        available.width()
    } else if screen.height() < 620. {
        570.
    } else {
        492.
    };
    let mut left = (available.right() - target).max(available.left());
    if let Some(c) =
        card.filter(|c| c.top() > available.top() && available.right() - c.right() > 380.)
    {
        left = left.max(c.right() + 9.);
    }
    let mut top = available.top();
    let mut bottom = available.bottom();
    if let Some(r) = card.filter(|r| r.right() + 8. > left && r.left() < available.right()) {
        if r.top() <= available.top() {
            top = top.max(r.bottom() + 8.);
        } else {
            bottom = bottom.min(r.top() - 8.);
        }
    }
    Rect::from_min_max(
        pos2(left, top),
        pos2(available.right(), bottom.max(top + 1.)),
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
                ("Alert delivery", "ShakeMon window only"),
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
        ui.label("The banner is a sample that lets you check how alerts look.");
        if ui.button("End test").clicked() {
            *open = false;
        }
    } else if ui.button("Preview an alert").clicked() {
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
    fn only_a_fresh_install_opens_on_a_bare_map() -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("startup-layout.json");
        assert!(Setup::from_path(Some(path.clone()), true).first_run());
        // A capture or a requested session never counts as a first run.
        assert!(!Setup::from_path(Some(path.clone()), false).first_run());
        assert!(!Setup::isolated().first_run());
        save_preference(&path, &StartupLayout::default())?;
        assert!(!Setup::from_path(Some(path), true).first_run());

        let mut workspace = crate::operator::Workspace::default();
        workspace.apply_startup_layout(StartupLayout::default());
        assert!(workspace.watch_stations);
        workspace.map_only();
        assert!(!workspace.watch_stations && !workspace.linked_dock);
        // Closing setup without finishing brings the stations back.
        workspace.end_map_only();
        assert!(workspace.watch_stations);
        // Finishing setup applies its layout, and closing then changes nothing.
        workspace.map_only();
        workspace.apply_startup_layout(StartupLayout::default());
        workspace.watch_stations = false;
        workspace.end_map_only();
        assert!(!workspace.watch_stations);
        Ok(())
    }

    #[test]
    fn preparing_an_installed_feed_withholds_offline_map_products_until_a_live_snapshot() {
        use eew_protocol::BackendMode;
        for stage in [
            FeedStartup::Preparing,
            FeedStartup::Starting,
            FeedStartup::Live,
        ] {
            assert!(stage.awaiting_live_snapshot(Some(BackendMode::OfflineDemo)));
            assert!(stage.awaiting_live_snapshot(Some(BackendMode::ArchiveReplay)));
            assert!(!stage.awaiting_live_snapshot(Some(BackendMode::LiveShadow)));
        }
        assert!(!FeedStartup::Disabled.awaiting_live_snapshot(Some(BackendMode::ArchiveReplay)));
    }

    #[test]
    fn presets_open_distinct_workspaces_and_restore_station_visibility() {
        let mut workspace = crate::operator::Workspace::default();
        for (profile, view, dock, beside) in [
            (Profile::Professional, View::Map, true, true),
            (Profile::CitizenScientist, View::Array, false, false),
            (Profile::Personal, View::Watch, false, false),
        ] {
            workspace.watch_stations = false;
            workspace.details = true;
            workspace.station = Some("selected".into());
            let startup = StartupLayout::for_profile(profile);
            workspace.apply_startup_layout(startup);
            assert_eq!(startup.home, view);
            assert_eq!(
                (workspace.linked_dock, workspace.dock_beside),
                (dock, beside)
            );
            assert!(!workspace.details && workspace.watch_stations && workspace.station.is_none());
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

    /// 0.1.17 kept the review's preview in a flag nothing drew, so the button
    /// changed to End test and no banner appeared.
    #[test]
    fn review_preview_drives_the_app_sample_banner_and_back_ends_it() {
        let mut state = Setup::from_path(None, true);
        state.open_personal_review();
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        ctx.enable_accesskit();
        let mut sample = false;
        let mut frame = |events: Vec<egui::Event>, sample: &mut bool| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(1280., 800.))),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                state.show(ctx, None, "Live shadow", "Connected", None, Some(sample));
            })
            .platform_output
            .accesskit_update
            .expect("accessibility tree")
        };
        let click = |tree: &accesskit::TreeUpdate, label: &str| {
            let target = tree
                .nodes
                .iter()
                .find_map(|(id, node)| (node.label() == Some(label)).then_some(*id))
                .expect("labelled button");
            vec![egui::Event::AccessKitActionRequest(
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target,
                    data: None,
                },
            )]
        };
        let _ = frame(Vec::new(), &mut sample);
        let tree = frame(Vec::new(), &mut sample);
        let _ = frame(click(&tree, "Preview an alert"), &mut sample);
        assert!(
            sample,
            "the review preview must raise the app's sample banner"
        );
        let tree = frame(Vec::new(), &mut sample);
        let _ = frame(click(&tree, "Back"), &mut sample);
        assert!(!sample, "leaving the review ends its sample");
    }

    #[test]
    fn active_alert_defers_an_unsolicited_sheet_and_keeps_an_explicit_review_reachable() {
        let mut state = Setup::from_path(None, true);
        state.defer_for_active_alert();
        assert!(!state.is_open());
        state.open_personal_review();
        state.defer_for_active_alert();
        let ctx = egui::Context::default();
        let _frame = ctx.run(egui::RawInput::default(), |ctx| {
            state.show(ctx, None, "Live shadow", "Connected", None, None);
        });
        let draft = state.draft.as_ref().expect("manual review remains open");
        assert_eq!(draft.step, Step::Review);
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
    fn finishing_monitoring_preserves_each_selected_home() -> std::io::Result<()> {
        for profile in Profile::ALL {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("startup-layout.json");
            let mut setup = Setup::from_path(Some(path.clone()), true);
            let expected = StartupLayout::for_profile(profile);
            let draft = setup.draft.as_mut().expect("first-run layout");
            draft.layout = expected;
            draft.monitoring = true;
            assert!(!setup.is_open());
            assert_eq!(setup.finish_guided(), Some(expected));
            assert_eq!(Setup::from_path(Some(path), true).current(), expected);
        }
        Ok(())
    }

    #[test]
    fn layout_choices_and_primary_actions_have_accessible_names() {
        let mut draft = Draft::new(StartupLayout::default(), true);
        let tree = crate::a11y::tree_of(|ui| {
            draft.choose_profile(ui);
            draft.actions(ui, true, None);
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
        for command in ["Use map + alert now", "Set up monitoring…"] {
            assert!(names.contains(&command), "{names:?}");
        }
    }

    #[test]
    fn first_run_personal_review_only_opens_watch_for_a_current_bound_local_site()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::{
            Console,
            client::{BackendView, Connection, SitePublicationClock},
            projection::{self, Projected},
            site_ui,
        };
        use eew_backend::{
            LinkState,
            live_station::{
                monitor::{self, Monitor, Station},
                view::{Channel, Health},
            },
            site::policy::current::{
                self, CurrentSiteDecision, CurrentSiteDecisionStatus, UnavailableReason,
            },
        };
        use eew_domain::{ContentHash, EvidenceClass, UtcTimestamp};
        use eew_protocol::{
            BackendMode, BackendPublication, LineageKind, LineageReference, MessageTransitTiming,
            OpaqueId, ProductKind, ProtocolTimestamp, Sha256Hex,
        };
        use sha2::{Digest, Sha256};
        use std::{sync::Arc, time::Instant};

        let root = tempfile::tempdir()?;
        let layout_path = root.path().join("startup-layout.json");
        let watch_path = root.path().join("watch-site.json");
        let mut site = projection::bundled_with_site_for_tests()
            .sites()
            .first()
            .ok_or("explicit site fixture")?
            .payload
            .clone();
        site.persistence = eew_protocol::SitePersistencePolicy::LocalFile;
        site.label = "Private authored Watch location".into();
        site.local_decision_profile_id = Some(OpaqueId::new("profile", "test.setup.policy")?);
        let site_pin = ContentHash::from_bytes(Sha256::digest(serde_json::to_vec(&site)?).into());
        let mut roster = projection::development_station_health_for_tests();
        let mut health: Health = serde_json::from_value(roster.payload.clone())?;
        let now = Instant::now();
        let wall = ProtocolTimestamp::from_utc(health.observed.utc.utc());
        health.transport_link = LinkState::Connected;
        health.finished = false;
        health.failure_category = None;
        let life = Duration::from_millis(250);
        health.receipt_stale_after_nanos = u64::try_from(life.as_nanos())?;
        health.channels = vec![Channel {
            canonical_source: health.configured_sources[0].clone(),
            provider: "authored".into(),
            endpoint: "localhost".into(),
            transport_session: "verified.transport".into(),
            capture_record_id: "original.record".into(),
            payload_sha256: "a".repeat(64),
            snapshot_sha256: "b".repeat(64),
            epoch_sha256: "c".repeat(64),
            latitude_degrees: 0.,
            longitude_degrees: 0.,
            elevation_meters: 0.,
            sample_start_utc: UtcTimestamp::from_unix_nanos(1)?,
            sample_end_utc: UtcTimestamp::from_unix_nanos(2)?,
            receipt_utc: health.observed.utc,
            receipt_monotonic: health.observed.monotonic,
            evidence_class: EvidenceClass::SyntheticFaultInjection,
        }];
        let writer = BackendPublication::host_unqualified(wall, health.observed.monotonic);
        let transit = MessageTransitTiming::current_with_publication(
            OpaqueId::new("frame", "setup.publication")?,
            wall,
            &writer,
            wall,
        )?;
        roster.product_id = OpaqueId::new("monitor", monitor::PRODUCT_ID)?;
        roster.payload_schema_version = monitor::SCHEMA.into();
        roster.payload = serde_json::to_value(Monitor {
            schema_version: monitor::SCHEMA.into(),
            stations: vec![Station {
                network: "XF".into(),
                station: "DIF01".into(),
                active_transport_session: Some("verified.transport".into()),
                health,
                display_ratio: None,
            }],
            ntp_clock: None,
        })?;
        let mut policy = roster.clone();
        policy.product_id = OpaqueId::new("site policy", current::PRODUCT_ID)?;
        policy.product_kind = ProductKind::DiagnosticEvent;
        policy.payload_schema_version = current::SCHEMA.into();
        policy.expiry_utc = None;
        policy.lineage = vec![LineageReference {
            kind: LineageKind::Configuration,
            id: OpaqueId::new("registry marker", current::WATCH_REGISTRY_LINEAGE)?,
            sha256: Some(Sha256Hex::from_content_hash(ContentHash::from_bytes(
                [7; 32],
            ))),
        }];
        policy.payload = serde_json::to_value(CurrentSiteDecision {
            schema_version: current::SCHEMA.into(),
            site_id: site.site_id.clone(),
            site_revision: site.revision,
            site_snapshot_sha256: site_pin,
            profile_id: "test.setup.policy".into(),
            policy_sha256: ContentHash::from_bytes([9; 32]),
            status: CurrentSiteDecisionStatus::Unavailable {
                reason: UnavailableReason::AwaitingDecision,
            },
            experimental: true,
            warning_capability: false,
            protective_action_capability: false,
        })?;
        let mut products: Vec<_> =
            eew_backend::site::site_product_envelopes(&site, &roster.producer)?
                .into_iter()
                .map(|(_, envelope)| envelope)
                .collect();
        products.extend([roster, policy]);
        let live = BackendView {
            connection: Connection::Compatible,
            mode: Some(BackendMode::LiveShadow),
            service_instance_id: Some("service.setup".into()),
            stream_epoch: Some("epoch.setup".into()),
            publication_received_at: now,
            latest_publication_monotonic: Some(writer.at_monotonic),
            latest_message_transit: Some(transit),
            site_publication_clock: Some(SitePublicationClock {
                hello_started_at: now,
                first_writer_nanos: writer.at_monotonic.nanos(),
            }),
            products: products.into(),
            ..BackendView::default()
        };

        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let endpoint = root.path().join("setup-fixture.sock");
        let mut console = Console::new(&ctx, endpoint.to_string_lossy().into_owned(), false);
        console.view = View::Watch;
        console.setup = Setup::from_path(Some(layout_path.clone()), true);
        console.site_ui = site_ui::State::with_watch_preference(Some(watch_path.clone()));
        console.projected = Projected::from_envelopes(&live.products);
        console.backend = Arc::new(BackendView {
            connection: Connection::Connecting,
            ..live.clone()
        });
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(1100., 800.));
        let frame = |console: &mut Console, instant, wall, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| console.show_startup_setup(ctx, instant, wall),
            )
            .platform_output
            .accesskit_update
            .expect("rendered setup accessibility tree")
        };
        let click = |target| {
            vec![egui::Event::AccessKitActionRequest(
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target,
                    data: None,
                },
            )]
        };
        let widget = |tree: &accesskit::TreeUpdate, caption: &str| {
            tree.nodes.iter().find_map(|(id, node)| {
                (node.label() == Some(caption)).then_some((*id, node.is_disabled()))
            })
        };
        let text = |tree: &accesskit::TreeUpdate, label: &str| {
            tree.nodes
                .iter()
                .any(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
        };
        frame(&mut console, now, Some(wall), Vec::new());
        let first = frame(&mut console, now, Some(wall), Vec::new());
        assert!(console.setup.is_open() && !console.guide.is_open());
        let (monitoring, false) = widget(&first, "Set up monitoring…").ok_or("monitoring setup")?
        else {
            return Err("monitoring setup disabled".into());
        };
        frame(&mut console, now, Some(wall), click(monitoring));
        assert!(console.guide.is_open() && !console.setup.is_open());
        console.guide.close();
        frame(&mut console, now, Some(wall), Vec::new());
        assert!(console.setup.is_open());
        console.setup.open_personal_review();
        const OPEN: &str = "Use this location for alerts";

        let unavailable = frame(&mut console, now, Some(wall), Vec::new());
        assert!(widget(&unavailable, OPEN).is_some_and(|(_, disabled)| disabled));
        assert!(text(&unavailable, "Connecting to the ShakeMon service"));
        assert!(!text(&unavailable, &site.label));

        console.backend = Arc::new(BackendView {
            mode: Some(BackendMode::ArchiveReplay),
            ..live.clone()
        });
        let archive = frame(&mut console, now, Some(wall), Vec::new());
        assert!(widget(&archive, OPEN).is_some_and(|(_, disabled)| disabled));
        assert!(text(
            &archive,
            "Connect to live station data to check alerts"
        ));
        assert!(!text(&archive, &site.label));

        console.backend = Arc::new(live);
        let stale = frame(&mut console, now + life, Some(wall), Vec::new());
        assert!(widget(&stale, OPEN).is_some_and(|(_, disabled)| disabled));
        assert!(text(&stale, "Station data delayed"));
        let missing_clock = frame(&mut console, now, None, Vec::new());
        assert!(widget(&missing_clock, OPEN).is_some_and(|(_, disabled)| disabled));
        assert!(text(&missing_clock, "Alert timing is unavailable"));

        let ready = frame(&mut console, now, Some(wall), Vec::new());
        let (action, false) = widget(&ready, OPEN).ok_or("current selected site action")? else {
            return Err("applicable site action disabled".into());
        };
        assert!(text(&ready, &site.label));
        assert!(text(&ready, "test.setup.policy"));
        assert!(text(
            &ready,
            "Alert settings are in place for this location"
        ));
        assert!(text(
            &ready,
            "Local timing available · system UTC unverified"
        ));
        assert!(!watch_path.exists() && !layout_path.exists());
        frame(&mut console, now, Some(wall), click(action));
        assert_eq!(console.view, View::Watch);
        assert!(!console.setup.is_open());
        assert!(console.site_ui.selected_site_id().is_none());
        assert_eq!(
            console
                .site_ui
                .watch_site_id(&console.projected, &console.backend),
            Some(&site.site_id)
        );
        let saved: serde_json::Value = load_preference(&watch_path)?;
        assert_eq!(saved.as_object().map(serde_json::Map::len), Some(6));
        assert_eq!(saved["site"], site.site_id.as_str());
        assert!(!layout_path.exists());

        let original_preferences = fs::read(&watch_path)?;
        let mut replacement = console.backend.products.to_vec();
        let policy = replacement
            .iter_mut()
            .find(|product| product.product_id.as_str() == current::PRODUCT_ID)
            .ok_or("configured site policy")?;
        policy.lineage[0].sha256 = Some(Sha256Hex::from_content_hash(ContentHash::from_bytes(
            [8; 32],
        )));
        Arc::make_mut(&mut console.backend).products = replacement.into();
        console.projected = Projected::from_envelopes(&console.backend.products);
        console.setup.open_personal_review();
        frame(&mut console, now, Some(wall), Vec::new());
        let mismatch = frame(&mut console, now, Some(wall), Vec::new());
        assert!(widget(&mismatch, OPEN).is_some_and(|(_, disabled)| disabled));
        assert!(text(
            &mismatch,
            "The saved location or alert settings changed. Review them in Sites."
        ));
        assert!(
            console
                .site_ui
                .watch_site_id(&console.projected, &console.backend)
                .is_none()
        );
        assert_eq!(fs::read(&watch_path)?, original_preferences);
        Ok(())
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
                    setup.show(
                        ctx,
                        None,
                        "Live shadow",
                        "Connected",
                        None,
                        Some(&mut false),
                    );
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
