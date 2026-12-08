//! Local monitoring settings and the evidence behind the Watch status.

use std::borrow::Cow;

use eew_protocol::BackendMode;
use eew_viz::{
    color::Rgb,
    tokens::{neutral, status as tone},
};
use eframe::egui::{
    self, Align, Color32, Layout, Pos2, Rect, RichText, Sense, Shape, Stroke, Ui, pos2, vec2,
};

use crate::{alert_sound::Cue, brand, setup::FeedStartup, station_monitor::FeedActivity, theme};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Step {
    Notice,
    Region,
    Live,
    Location,
    Alerts,
    Status,
}

impl Step {
    const ALL: [Self; 6] = [
        Self::Notice,
        Self::Region,
        Self::Live,
        Self::Location,
        Self::Alerts,
        Self::Status,
    ];

    const fn title(self) -> &'static str {
        match self {
            Self::Notice => "Monitoring limits",
            Self::Region => "Station coverage",
            Self::Live => "Live data",
            Self::Location => "Your location",
            Self::Alerts => "Alert display",
            Self::Status => "Status",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|step| *step == self).unwrap_or(0)
    }

    fn next(self) -> Option<Self> {
        Self::ALL.get(self.index() + 1).copied()
    }

    fn previous(self) -> Option<Self> {
        self.index()
            .checked_sub(1)
            .and_then(|i| Self::ALL.get(i).copied())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum AlertReadiness {
    #[default]
    Unavailable,
    WaitingForMeasurements,
    Monitoring,
    Active,
    PreviousAlert,
}

/// What the status is computed from; the console supplies it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Inputs {
    pub(crate) connected: bool,
    pub(crate) mode: Option<BackendMode>,
    pub(crate) region: Option<String>,
    pub(crate) coverage_summary: Option<String>,
    /// Saved location label and whether it lies inside the region, when the
    /// region's extent is known. Unknown is never reported as outside.
    pub(crate) location: Option<(String, Option<bool>)>,
    pub(crate) alert_readiness: AlertReadiness,
    pub(crate) alert_detail: Cow<'static, str>,
    pub(crate) feed_activity: FeedActivity,
    /// The window is kept above others; the guide holds this setting.
    pub(crate) on_top: bool,
    pub(crate) cue: Cue,
    pub(crate) sound_problem: Option<&'static str>,
    /// A recorded replay is open and can be restarted from its beginning.
    pub(crate) demo_available: bool,
    /// The chosen region's public live feed.
    pub(crate) feed: Option<&'static crate::feeds::Feed>,
    /// The user's answer to "Connect to live data"; the guide holds it.
    pub(crate) live_wanted: bool,
    pub(crate) feed_startup: FeedStartup,
    /// Optional daemon NTP clock status text and whether NTP sync succeeded.
    pub(crate) ntp_status: Option<(String, bool)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    Done,
    Missing,
    Pending,
    /// Not set, and not needed in this build.
    Optional,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Overall {
    Active,
    Receiving,
    Pending,
    Inactive,
    Stopped,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Row {
    pub(crate) label: &'static str,
    pub(crate) value: String,
    pub(crate) state: State,
    pub(crate) action: Option<(&'static str, Action)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Status {
    pub(crate) overall: Overall,
    /// A few words for the status line on the map.
    pub(crate) pill: String,
    /// One sentence naming the first reason alerts are not active, if any.
    pub(crate) line: String,
    /// Live data: a done item may show green only then.
    pub(crate) live: bool,
    /// Offer "Play the recorded demo": a demo build with a replay open.
    pub(crate) demo: Option<bool>,
    pub(crate) rows: Vec<Row>,
}

struct FeedStatus {
    title: &'static str,
    detail: Cow<'static, str>,
    state: State,
    retry: bool,
}

fn feed_status(inputs: &Inputs) -> FeedStatus {
    let startup = inputs.feed_startup;
    if inputs.connected && inputs.mode == Some(BackendMode::LiveShadow) {
        let activity = inputs.feed_activity;
        let (title, detail) = activity.readout();
        let state = if matches!(activity, FeedActivity::Receiving { .. }) {
            State::Done
        } else if activity.in_progress() {
            State::Pending
        } else {
            State::Unavailable
        };
        return FeedStatus {
            title,
            detail,
            state,
            retry: false,
        };
    }
    let preparing = startup.awaiting_live_snapshot(inputs.mode);
    if (preparing || inputs.connected)
        && let Some((title, detail)) = startup.status()
    {
        return FeedStatus {
            title,
            detail: detail.into(),
            state: if preparing {
                State::Pending
            } else if matches!(startup, FeedStartup::Disabled | FeedStartup::Unsupported) {
                State::Optional
            } else {
                State::Unavailable
            },
            retry: inputs.connected && startup.can_retry(),
        };
    }
    if !inputs.connected {
        return FeedStatus {
            title: "Service unavailable",
            detail: "Waiting for a connection to the local service.".into(),
            state: State::Unavailable,
            retry: false,
        };
    }
    FeedStatus {
        title: if !inputs.live_wanted {
            "Recorded · live off"
        } else if inputs.feed.is_some() {
            "Recorded · live requested"
        } else {
            "Recorded or demonstration"
        },
        detail: "The current session uses recorded or demonstration data.".into(),
        state: if inputs.live_wanted {
            State::Unavailable
        } else {
            State::Optional
        },
        retry: false,
    }
}

/// The overall status and its rows. Demo and replay builds never claim alerts.
pub(crate) fn status(inputs: &Inputs) -> Status {
    let place = inputs.location.as_ref().map(|(label, _)| label.as_str());
    let outside = inputs
        .location
        .as_ref()
        .is_some_and(|(_, inside)| *inside == Some(false));
    let region = inputs.region.as_deref().unwrap_or("the chosen region");
    let live_mode = inputs.connected && inputs.mode == Some(BackendMode::LiveShadow);
    let feed = feed_status(inputs);
    let live = live_mode && feed.state == State::Done;
    let (overall, pill, line, alert_value, alert_state) = match inputs.alert_readiness {
        AlertReadiness::Active if live_mode && place.is_some() => (
            Overall::Active,
            "Shaking alert active",
            "The current alert is shown in this window.".into(),
            "Alert active in this window",
            State::Done,
        ),
        AlertReadiness::Monitoring if live && place.is_some() => (
            Overall::Active,
            "Monitoring for shaking",
            "ShakeMon will show alerts in this window if shaking near you reaches the alert level."
                .into(),
            if inputs.on_top {
                "On · window kept on top"
            } else {
                "On in this window"
            },
            State::Done,
        ),
        AlertReadiness::WaitingForMeasurements if live && place.is_some() => (
            Overall::Receiving,
            "Waiting for usable shaking data",
            inputs.alert_detail.clone(),
            "Waiting for usable measurements",
            State::Pending,
        ),
        AlertReadiness::PreviousAlert if live && place.is_some() => (
            Overall::Receiving,
            "Last shaking alert ended",
            "ShakeMon is waiting for new measurements it can use to check for shaking near you."
                .into(),
            "Last alert ended",
            State::Optional,
        ),
        _ if feed.state == State::Pending => (
            Overall::Pending,
            feed.title,
            feed.detail.clone(),
            "Waiting for seismic data",
            State::Pending,
        ),
        _ if !inputs.connected => (
            Overall::Stopped,
            feed.title,
            feed.detail.clone(),
            "Unavailable · service disconnected",
            State::Unavailable,
        ),
        _ if !live => (
            Overall::Inactive,
            if !live_mode && inputs.feed_startup == FeedStartup::Unmanaged {
                "No live alerts"
            } else {
                feed.title
            },
            feed.detail.clone(),
            if live_mode {
                "Paused · seismic data unavailable"
            } else {
                "Test display only"
            },
            State::Unavailable,
        ),
        _ if inputs.region.is_none() => (
            Overall::Inactive,
            "Choose a monitoring region",
            "Choose the region you want ShakeMon to monitor.".into(),
            "Choose a monitoring region",
            State::Missing,
        ),
        _ if place.is_none() => (
            Overall::Inactive,
            "Set your location",
            "Save a location so ShakeMon knows where to check for shaking.".into(),
            "Save a location",
            State::Missing,
        ),
        _ if outside => (
            Overall::Inactive,
            "Location outside monitoring region",
            format!("{} is outside {region}.", place.unwrap_or_default()).into(),
            "Outside monitoring region",
            State::Missing,
        ),
        _ => (
            Overall::Receiving,
            "Shaking alerts unavailable",
            inputs.alert_detail.clone(),
            "Unavailable for this location",
            State::Unavailable,
        ),
    };
    let rows = vec![
        Row {
            label: "Coverage",
            value: inputs
                .region
                .clone()
                .unwrap_or_else(|| "Not chosen".to_owned()),
            state: if inputs.region.is_some() {
                State::Done
            } else {
                State::Missing
            },
            action: Some((
                if inputs.region.is_some() {
                    "Change"
                } else {
                    "Choose"
                },
                Action::ChangeRegion,
            )),
        },
        Row {
            label: "Seismic data",
            value: if live
                && let FeedActivity::Receiving {
                    stations,
                    configured,
                    ..
                } = inputs.feed_activity
            {
                format!("Receiving · {stations}/{configured} stations")
            } else {
                feed.title.to_owned()
            },
            state: feed.state,
            action: Some(("Settings", Action::OpenLive)),
        },
        Row {
            label: "Location",
            value: match (place, outside) {
                (Some(place), false) => place.to_owned(),
                (Some(place), true) => format!("{place} · outside the region"),
                (None, _) if live_mode => "Not set · needed for alerts".to_owned(),
                (None, _) => "Not set · optional here".to_owned(),
            },
            state: match (place, outside) {
                (Some(_), false) => State::Done,
                (None, _) if !live_mode => State::Optional,
                _ => State::Missing,
            },
            action: Some((
                if place.is_some() { "Change" } else { "Set" },
                Action::SetLocation,
            )),
        },
        Row {
            label: "Alerts",
            value: alert_value.to_owned(),
            state: alert_state,
            action: Some(("Test display", Action::PreviewAlert)),
        },
    ];
    Status {
        overall,
        pill: pill.to_owned(),
        line: line.into_owned(),
        live,
        demo: (inputs.connected && !live_mode).then_some(inputs.demo_available),
        rows,
    }
}

/// What the console does in response to the panel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    ChangeRegion,
    SetLocation,
    PreviewAlert,
    KeepOnTop(bool),
    SetSound(Cue),
    TestSound,
    Finish,
    DefaultView,
    DeveloperReview,
    /// "Connect to live data" changed; the console saves the answer.
    LiveData(bool),
    /// Open the Live data step; the guide handles it.
    OpenLive,
    /// Restart the open recorded replay from its beginning and play it.
    PlayDemo,
}

impl Action {
    /// A button name that still makes sense out of its row, for screen readers.
    fn spoken(self, label: &str) -> String {
        match self {
            Self::ChangeRegion => format!("{label} station coverage"),
            Self::SetLocation => format!("{label} location"),
            Self::PreviewAlert => "Preview a sample alert".to_owned(),
            Self::OpenLive => "Live data settings".to_owned(),
            _ => label.to_owned(),
        }
    }
}

#[derive(Default)]
pub(crate) struct Guide {
    open: bool,
    step: Option<Step>,
    first_run: bool,
    /// The numbered steps are shown: first run, or setup run again.
    wizard: bool,
    /// The first-run notice has been read with Next, so steps can be skipped.
    read_notice: bool,
    keep_on_top: bool,
    live_wanted: bool,
    preference_error: Option<&'static str>,
}

impl Guide {
    /// A guide that starts from the saved "Connect to live data" answer.
    pub(crate) fn with_live_wanted(choice: std::io::Result<bool>) -> Self {
        let preference_error = choice
            .is_err()
            .then_some("Could not read the saved live-data preference.");
        Self {
            live_wanted: choice.unwrap_or(false),
            preference_error,
            ..Self::default()
        }
    }

    pub(crate) fn set_preference_saved(&mut self, saved: bool) {
        self.preference_error = (!saved).then_some("Could not save the live-data preference.");
    }

    pub(crate) fn open_first_run(&mut self) {
        self.open_first_run_at(Step::Notice);
    }

    /// Opens the first-run steps at `step`; screenshots use it for each page.
    pub(crate) fn open_first_run_at(&mut self, step: Step) {
        self.open = true;
        self.first_run = true;
        self.wizard = true;
        self.read_notice = step != Step::Notice;
        self.step = Some(step);
    }

    /// Opens the status page on its own, without the numbered steps.
    pub(crate) fn open_status(&mut self) {
        self.open = true;
        self.wizard = false;
        self.first_run = false;
        self.step = Some(Step::Status);
    }

    pub(crate) fn open_alerts(&mut self) {
        self.open_status();
        self.step = Some(Step::Alerts);
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
    }

    #[cfg(test)]
    pub(crate) fn step(&self) -> Option<Step> {
        self.step.filter(|_| self.open)
    }

    /// Draws the panel below `top` (the alert band's edge, when one shows);
    /// `hidden` keeps it parked while a chooser or sheet is open.
    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        inputs: &Inputs,
        bounds: Rect,
        top: f32,
    ) -> Option<Action> {
        if !self.open {
            return None;
        }
        let step = self.step.unwrap_or(Step::Status);
        let wizard = self.wizard;
        let width = (bounds.width() - 26.).max(130.);
        let inputs = Inputs {
            on_top: self.keep_on_top,
            live_wanted: self.live_wanted,
            ..inputs.clone()
        };
        let current = status(&inputs);
        let mut action = None;
        let mut move_to = None;
        let top = bounds.top().max(top);
        egui::Area::new("set up shakemon".into())
            .order(egui::Order::Foreground)
            .movable(false)
            .fixed_pos(pos2(bounds.left(), top))
            .show(ctx, |ui| {
                egui::Frame::window(ui.style())
                    .fill(theme::paint(neutral::CANVAS))
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.y = 5.;
                        ui.horizontal(|ui| {
                            let (mark, _) = ui.allocate_exact_size(vec2(22., 22.), Sense::hover());
                            brand::paint(ui.painter(), mark, theme::paint(neutral::ACCENT));
                            let title = if wizard {
                                "Monitoring setup"
                            } else if step == Step::Alerts {
                                "Alert display"
                            } else {
                                "ShakeMon status"
                            };
                            ui.label(RichText::new(title).size(17.).strong());
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Close").clicked() {
                                    self.open = false;
                                }
                            });
                        });
                        theme::rule(ui);
                        if wizard {
                            let locked = self.first_run && !self.read_notice;
                            if let Some(target) = stepper(ui, step, locked) {
                                move_to = Some(target);
                            }
                        }
                        let body_height = (bounds.bottom() - ui.cursor().min.y - 46.).max(30.);
                        ui.scope_builder(
                            egui::UiBuilder::new().max_rect(Rect::from_min_size(
                                ui.cursor().min,
                                vec2(ui.available_width(), body_height),
                            )),
                            |ui| match step {
                                Step::Notice => notice(ui, &inputs),
                                Step::Region => region(ui, &inputs, &mut action),
                                Step::Live => {
                                    live(ui, &inputs, &mut self.live_wanted, &mut action);
                                    if let Some(error) = self.preference_error {
                                        ui.colored_label(theme::paint(tone::WARN), error);
                                    }
                                }
                                Step::Location => location(ui, &inputs, &mut action),
                                Step::Alerts => {
                                    alerts(ui, &inputs, &mut self.keep_on_top, &mut action)
                                }
                                Step::Status => {
                                    if status_page(
                                        ui,
                                        &current,
                                        inputs.ntp_status.as_ref(),
                                        &mut action,
                                    ) {
                                        self.wizard = true;
                                        self.read_notice = true;
                                        move_to = Some(Step::Notice);
                                    }
                                }
                            },
                        );
                        // Playing the demo clears the map: the panel closes and
                        // first-run setup counts as finished.
                        // The status row's settings button opens the Live data step here.
                        if action == Some(Action::OpenLive) {
                            action = None;
                            self.wizard = true;
                            self.read_notice = true;
                            move_to = Some(Step::Live);
                        }
                        if action == Some(Action::PlayDemo) {
                            self.open = false;
                            self.first_run = false;
                            self.wizard = false;
                        }
                        ui.add_space(4.);
                        theme::rule(ui);
                        ui.horizontal(|ui| {
                            if wizard
                                && let Some(previous) = step.previous()
                                && ui.button("Back").clicked()
                            {
                                move_to = Some(previous);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let next = wizard.then(|| step.next()).flatten();
                                let label = match next {
                                    Some(_) => "Next",
                                    None if self.first_run => "Finish",
                                    None => "Done",
                                };
                                if theme::primary_button(ui, label).clicked() {
                                    if let Some(next) = next {
                                        self.read_notice = true;
                                        move_to = Some(next);
                                    } else {
                                        if wizard || step == Step::Status {
                                            action = Some(Action::Finish);
                                        }
                                        self.open = false;
                                        self.first_run = false;
                                        self.wizard = false;
                                    }
                                }
                            });
                        });
                    });
            });
        if let Some(step) = move_to {
            self.step = Some(step);
        }
        action
    }
}

fn muted(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(12.5)
            .color(theme::paint(neutral::TEXT_SECONDARY)),
    );
}

/// Show the current step and its position. The native menu also supports
/// keyboard navigation. Back and Next stay in the footer.
fn stepper(ui: &mut Ui, step: Step, locked: bool) -> Option<Step> {
    let mut target = None;
    ui.horizontal(|ui| {
        let progress = format!("{} / {}", step.index() + 1, Step::ALL.len());
        muted(ui, &progress);
        if locked {
            ui.strong(step.title());
        } else {
            ui.menu_button(step.title(), |ui| {
                for candidate in Step::ALL {
                    if ui
                        .selectable_label(candidate == step, candidate.title())
                        .clicked()
                    {
                        target = Some(candidate);
                        ui.close();
                    }
                }
            });
        }
    });
    theme::rule(ui);
    target
}

fn tick(painter: &egui::Painter, centre: Pos2, size: f32, colour: Color32) {
    painter.add(Shape::line(
        vec![
            centre + vec2(-size, 0.),
            centre + vec2(-size * 0.3, size * 0.7),
            centre + vec2(size, -size * 0.65),
        ],
        Stroke::new(2_f32, colour),
    ));
}

fn notice(ui: &mut Ui, inputs: &Inputs) {
    let source = if !inputs.connected {
        "Waiting for the local service."
    } else if inputs.mode == Some(BackendMode::LiveShadow) {
        "This session is set up for experimental live station monitoring."
    } else {
        "This session uses recorded or demonstration data. Live alerts are unavailable."
    };
    ui.label(source);
    muted(
        ui,
        "Keep official earthquake alerts enabled. ShakeMon can miss shaking or show a false alert.",
    );
    muted(
        ui,
        "Alerts appear in this window. You can choose a sound in Alert display.",
    );
}

fn region(ui: &mut Ui, inputs: &Inputs, action: &mut Option<Action>) {
    ui.strong(
        inputs
            .region
            .as_deref()
            .unwrap_or("No station coverage selected"),
    );
    if let Some(text) = &inputs.coverage_summary {
        ui.label(text);
    }
    if ui
        .button(if inputs.region.is_some() {
            "Station coverage…"
        } else {
            "Choose station coverage…"
        })
        .clicked()
    {
        *action = Some(Action::ChangeRegion);
    }
}

/// A link that reads as one in both palettes; its address shows on hover.
fn link(ui: &mut Ui, text: &str, url: &str) {
    ui.hyperlink_to(
        RichText::new(text)
            .size(12.5)
            .underline()
            .color(theme::paint(neutral::ACCENT)),
        url,
    )
    .on_hover_text(url);
}

/// The region's public feed with its links, and the connect switch.
fn live(ui: &mut Ui, inputs: &Inputs, wanted: &mut bool, action: &mut Option<Action>) {
    let Some(feed) = inputs.feed else {
        ui.label(if inputs.region.is_some() {
            "Open Station coverage to inspect the selected providers and stations."
        } else {
            "Select station coverage to choose a provider and stations."
        });
        if ui.button("Choose station coverage…").clicked() {
            *action = Some(Action::ChangeRegion);
        }
        return;
    };
    let compact = ui.available_height() < 310.;
    let tab = if compact {
        theme::tabs(ui, "live details pages", &["Connection", "Provider"])
    } else {
        0
    };
    if !compact || tab == 1 {
        ui.strong(feed.provider);
        if let Some(region) = &inputs.region {
            muted(ui, region);
        }
        ui.horizontal_wrapped(|ui| {
            ui.monospace(feed.address);
            if ui.small_button("Copy address").clicked() {
                ui.ctx().copy_text(feed.address.to_owned());
            }
        });
        muted(ui, feed.protocol);
        ui.horizontal_wrapped(|ui| {
            link(ui, "Station metadata", feed.metadata);
            if feed.region_id == "southern-california" {
                link(
                    ui,
                    "SCEDC metadata",
                    "https://service.scedc.caltech.edu/fdsnws/station/1/",
                );
            }
            link(ui, feed.terms.0, feed.terms.1);
            if let Some((credit, licence)) = feed.credit {
                link(ui, credit, licence);
            }
        });
        theme::rule(ui);
    }
    if !compact || tab == 0 {
        if ui.checkbox(wanted, "Connect to live data").changed() {
            *action = Some(Action::LiveData(*wanted));
        }
        let current = feed_status(inputs);
        ui.horizontal(|ui| {
            if current.state == State::Pending {
                mark(ui, 14., tone::INFO, current.state);
            }
            ui.strong(current.title);
        });
        ui.label(current.detail);
        if let Some((text, synced)) = &inputs.ntp_status {
            if *synced {
                muted(ui, text);
            } else {
                ui.colored_label(theme::paint(tone::WARN), text);
            }
        }
        if current.retry
            && feed.region_id == "southern-california"
            && *wanted
            && ui.button("Retry live data").clicked()
        {
            *action = Some(Action::LiveData(true));
        }
        if feed.region_id == "metropolitan-france" {
            muted(
                ui,
                "Live monitoring is unavailable for this region. You can open the sample recording.",
            );
        }
    }
    if !compact || tab == 1 {
        ui.small(format!(
            "{} stations in the {} regional inventory.",
            feed.stations, feed.inventoried
        ));
        muted(ui, feed.guidance);
    }
}

fn location(ui: &mut Ui, inputs: &Inputs, action: &mut Option<Action>) {
    let place = inputs.location.as_ref();
    ui.strong(place.map_or("No saved location", |(label, _)| label.as_str()));
    if matches!(place, Some((_, Some(false)))) {
        ui.colored_label(theme::paint(tone::WARN), "Outside the selected region.");
    }
    if ui
        .button(if place.is_some() {
            "Change location…"
        } else {
            "Set your location…"
        })
        .clicked()
    {
        *action = Some(Action::SetLocation);
    }
    muted(
        ui,
        "Search for a town, pick a point on the map, or enter coordinates.",
    );
}

fn alerts(ui: &mut Ui, inputs: &Inputs, keep_on_top: &mut bool, action: &mut Option<Action>) {
    ui.strong("Window alert");
    ui.label("Active shaking at your saved location appears across the top of the map.");
    if ui.button("Preview alert").clicked() {
        *action = Some(Action::PreviewAlert);
    }
    theme::rule(ui);
    if ui
        .checkbox(keep_on_top, "Keep this window on top")
        .changed()
    {
        *action = Some(Action::KeepOnTop(*keep_on_top));
    }
    theme::rule(ui);
    ui.strong("Alert sound");
    let mut choice = inputs.cue;
    ui.horizontal_wrapped(|ui| {
        for cue in Cue::ALL {
            if ui.radio_value(&mut choice, cue, cue.label()).changed() {
                *action = Some(Action::SetSound(cue));
            }
        }
        if ui
            .add_enabled(choice != Cue::Off, egui::Button::new("Test sound"))
            .clicked()
        {
            *action = Some(Action::TestSound);
        }
    });
    muted(
        ui,
        "Plays once for a new live alert while ShakeMon is open.",
    );
    if let Some(problem) = inputs.sound_problem {
        ui.label(problem);
    }
}

/// A circle carrying a tick, an exclamation mark or a dash; an optional item
/// is an empty ring.
fn mark(ui: &mut Ui, size: f32, colour: Rgb, state: State) {
    if state == State::Pending {
        ui.add(egui::Spinner::new().size(size).color(theme::paint(colour)));
        return;
    }
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter_at(rect.expand(1.));
    let c = rect.center();
    if state == State::Optional {
        painter.circle_stroke(
            c,
            size / 2. - 1.,
            Stroke::new(1.5_f32, theme::paint(colour)),
        );
        return;
    }
    painter.circle_filled(c, size / 2., theme::paint(colour));
    let ink = theme::paint(neutral::CANVAS);
    let s = size * 0.24;
    let pen = Stroke::new((size / 9.).max(1.8), ink);
    match state {
        State::Done => tick(&painter, c, s, ink),
        State::Missing => {
            painter.line_segment([c + vec2(0., -s * 1.25), c + vec2(0., s * 0.35)], pen);
            painter.circle_filled(c + vec2(0., s * 1.2), pen.width * 0.6, ink);
        }
        State::Unavailable | State::Optional | State::Pending => {
            painter.line_segment([c - vec2(s, 0.), c + vec2(s, 0.)], pen);
        }
    }
}

/// The overall line, one row per item and the advanced actions. Returns
/// whether the user asked to go through setup again.
fn status_page(
    ui: &mut Ui,
    current: &Status,
    ntp_status: Option<&(String, bool)>,
    action: &mut Option<Action>,
) -> bool {
    // Active alerts are experimental, so they take the information colour,
    // never an all-clear green.
    let (colour, state) = match current.overall {
        Overall::Active | Overall::Receiving => (tone::INFO, State::Done),
        Overall::Pending => (tone::INFO, State::Pending),
        Overall::Inactive => (tone::WARN, State::Missing),
        Overall::Stopped => (tone::FAIL, State::Unavailable),
    };
    ui.horizontal(|ui| {
        mark(ui, 16., colour, state);
        ui.strong(&current.pill);
    });
    muted(ui, &current.line);
    theme::rule(ui);
    let compact = ui.available_height() < 205.;
    let tab = theme::tabs(
        ui,
        "status detail pages",
        if compact {
            &["Coverage", "Location and alerts", "Options"][..]
        } else {
            &["Status", "Options"][..]
        },
    );
    if (!compact && tab == 0) || (compact && tab < 2) {
        let rows = &current.rows;
        let selected: &[_] = if compact {
            if tab == 0 {
                &rows[..rows.len().min(2)]
            } else {
                &rows[rows.len().min(2)..]
            }
        } else {
            rows
        };
        for row in selected {
            status_row(ui, row, current.live, action);
        }
        if let Some((text, synced)) = ntp_status {
            ui.add_space(2.);
            if *synced {
                muted(ui, text);
            } else {
                ui.colored_label(theme::paint(tone::WARN), text);
            }
        }
        return false;
    }
    if let Some(available) = current.demo {
        let play = ui
            .add_enabled(available, egui::Button::new("Play recorded demo"))
            .on_disabled_hover_text("Open a region recording first");
        if play.clicked() {
            *action = Some(Action::PlayDemo);
        }
    }
    let mut again = false;
    ui.horizontal_wrapped(|ui| {
        let plain = |ui: &mut Ui, label: &str| ui.button(label).clicked();
        again = plain(ui, "Review setup");
        if plain(ui, "Default view…") {
            *action = Some(Action::DefaultView);
        }
        if plain(ui, "Developer review…") {
            *action = Some(Action::DeveloperReview);
        }
    });
    again
}

/// One status line: mark, label, value and an optional action at the right.
/// A done item is green only with live data, so a demo build never looks
/// mostly green.
fn status_row(ui: &mut Ui, row: &Row, live: bool, action: &mut Option<Action>) {
    let colour = match row.state {
        State::Done if live => tone::OK,
        State::Done => neutral::TEXT_SECONDARY,
        State::Missing => tone::WARN,
        State::Pending => tone::INFO,
        State::Optional | State::Unavailable => neutral::TEXT_TERTIARY,
    };
    ui.horizontal(|ui| {
        ui.set_min_height(26.);
        mark(ui, 12., colour, row.state);
        ui.add_space(2.);
        ui.add_sized(
            vec2(88., 18.),
            egui::Label::new(
                RichText::new(row.label)
                    .size(13.)
                    .color(theme::paint(neutral::TEXT_SECONDARY)),
            )
            .truncate(),
        );
        let reserve = if row.action.is_some() { 84. } else { 0. };
        let room = (ui.available_width() - reserve).max(60.);
        ui.allocate_ui_with_layout(
            vec2(room, 18.),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(room);
                ui.add(egui::Label::new(&row.value).truncate())
                    .on_hover_text(&row.value);
            },
        );
        if let Some((label, chosen)) = row.action {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let response = ui.button(label);
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, chosen.spoken(label))
                });
                if response.clicked() {
                    *action = Some(chosen);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{AlertReadiness, Cue, FeedActivity, Guide, Inputs, Overall, State, Step, status};
    use eew_protocol::BackendMode;
    use std::time::Duration;

    fn receiving() -> FeedActivity {
        FeedActivity::Receiving {
            stations: 3,
            configured: 4,
            refresh_after: Duration::from_secs(1),
        }
    }

    fn inputs(mode: BackendMode, location: Option<(&str, Option<bool>)>, policy: bool) -> Inputs {
        Inputs {
            connected: true,
            mode: Some(mode),
            region: Some("Southern California".to_owned()),
            coverage_summary: None,
            location: location.map(|(place, inside)| (place.to_owned(), inside)),
            alert_readiness: if policy {
                AlertReadiness::Monitoring
            } else {
                AlertReadiness::Unavailable
            },
            alert_detail: "The alert service hasn’t confirmed coverage for this location.".into(),
            feed_activity: if mode == BackendMode::LiveShadow {
                receiving()
            } else {
                FeedActivity::default()
            },
            on_top: false,
            cue: Cue::Off,
            ntp_status: None,
            sound_problem: None,
            demo_available: true,
            feed: crate::feeds::for_region("southern-california"),
            live_wanted: true,
            feed_startup: crate::setup::FeedStartup::Unmanaged,
        }
    }

    #[test]
    fn installed_fallback_explains_why_live_data_is_unavailable() {
        use crate::setup::FeedStartup;
        let mut inputs = inputs(
            BackendMode::OfflineDemo,
            Some(("Pasadena", Some(true))),
            true,
        );
        for (state, title) in [
            (FeedStartup::Preparing, "Loading station metadata"),
            (FeedStartup::Starting, "Starting station service"),
            (FeedStartup::MetadataFailed, "Station metadata unavailable"),
            (FeedStartup::ServiceFailed, "Live service unavailable"),
            (FeedStartup::PreferencesFailed, "Live settings unreadable"),
            (FeedStartup::Unsupported, "Offline region"),
            (FeedStartup::Disabled, "Live data off"),
        ] {
            inputs.feed_startup = state;
            let result = status(&inputs);
            assert_eq!(result.pill, title);
            assert_eq!(result.rows[1].value, title);
            assert!(result.rows[3].state != State::Done && !result.live);
        }
        inputs.connected = false;
        inputs.feed_startup = FeedStartup::Live;
        let preparing = status(&inputs);
        assert_eq!(preparing.pill, "Preparing station responses");
        assert_eq!(preparing.overall, Overall::Pending);
        assert_eq!(preparing.rows[1].value, preparing.pill);
        assert_ne!(preparing.rows[3].state, State::Done);
        inputs.connected = true;
        inputs.mode = Some(BackendMode::LiveShadow);
        inputs.feed_activity = receiving();
        assert_eq!(status(&inputs).rows[3].value, "On in this window");
    }

    #[test]
    fn a_demo_build_never_claims_alerts_even_with_a_location() {
        for location in [None, Some(("Pasadena", Some(true)))] {
            let shown = status(&inputs(BackendMode::OfflineDemo, location, true));
            assert_eq!(shown.pill, "No live alerts");
            assert_eq!(shown.overall, Overall::Inactive);
            assert_ne!(shown.rows[3].state, State::Done);
            assert!(!shown.live);
            assert!(shown.line.contains("recorded or demonstration"));
            assert_eq!(shown.rows[1].state, State::Unavailable);
            assert_eq!(shown.rows[3].state, State::Unavailable);
            assert_eq!(shown.rows[3].value, "Test display only");
        }
        let replay = status(&inputs(BackendMode::ArchiveReplay, None, false));
        assert_eq!(replay.pill, "No live alerts");
        assert_eq!(replay.demo, Some(true));
        let mut closed = inputs(BackendMode::OfflineDemo, None, false);
        closed.demo_available = false;
        assert_eq!(status(&closed).demo, Some(false));
        assert_eq!(
            status(&inputs(BackendMode::LiveShadow, None, false)).demo,
            None
        );
        assert_eq!(status(&Inputs::default()).demo, None);
    }

    #[test]
    fn an_unknown_region_extent_never_calls_a_location_outside() {
        let mut unknown = inputs(BackendMode::OfflineDemo, Some(("Pasadena", None)), false);
        unknown.region = None;
        let shown = status(&unknown);
        assert_eq!(shown.rows[0].value, "Not chosen");
        assert_eq!(shown.rows[0].state, State::Missing);
        assert_eq!(shown.rows[2].value, "Pasadena");
        assert_eq!(shown.rows[2].state, State::Done);
        let outside = status(&inputs(
            BackendMode::OfflineDemo,
            Some(("Paris", Some(false))),
            false,
        ));
        assert_eq!(outside.rows[2].value, "Paris · outside the region");
        assert_eq!(outside.rows[2].state, State::Missing);
    }

    #[test]
    fn an_optional_location_is_not_flagged_and_a_live_build_names_a_missing_region() {
        let demo = status(&inputs(BackendMode::OfflineDemo, None, false));
        assert_eq!(demo.rows[2].state, State::Optional);
        assert_eq!(demo.rows[2].value, "Not set · optional here");
        let live = status(&inputs(BackendMode::LiveShadow, None, false));
        assert!(live.live);
        assert_eq!(live.rows[2].state, State::Missing);
        assert_eq!(live.rows[2].value, "Not set · needed for alerts");
        let mut no_region = inputs(BackendMode::LiveShadow, None, false);
        no_region.region = None;
        assert_eq!(status(&no_region).pill, "Choose a monitoring region");
        let mut on_top = inputs(
            BackendMode::LiveShadow,
            Some(("Pasadena", Some(true))),
            true,
        );
        on_top.on_top = true;
        assert_eq!(status(&on_top).rows[3].value, "On · window kept on top");
    }

    #[test]
    fn live_status_names_the_first_missing_piece() {
        let cases = [
            (None, false, "Set your location"),
            (
                Some(("Paris", Some(false))),
                false,
                "Location outside monitoring region",
            ),
            (
                Some(("Pasadena", Some(true))),
                false,
                "Shaking alerts unavailable",
            ),
            (
                Some(("Pasadena", Some(true))),
                true,
                "Monitoring for shaking",
            ),
        ];
        for (location, policy, pill) in cases {
            let shown = status(&inputs(BackendMode::LiveShadow, location, policy));
            assert_eq!(shown.pill, pill);
            assert_eq!(
                shown.rows[3].state == State::Done,
                pill == "Monitoring for shaking"
            );
        }
        let stopped = status(&Inputs::default());
        assert_eq!(stopped.overall, Overall::Stopped);
        assert_eq!(stopped.pill, "Service unavailable");
        let active = status(&inputs(
            BackendMode::LiveShadow,
            Some(("Pasadena", Some(true))),
            true,
        ));
        assert!(
            active
                .line
                .contains("if shaking near you reaches the alert level")
        );
        assert!(active.line.contains("in this window"));
        assert!(active.rows.iter().all(|row| row.state == State::Done));
        assert_eq!(
            active
                .rows
                .iter()
                .filter(|row| row.action.is_some())
                .count(),
            4
        );
    }

    #[test]
    fn stale_receipts_never_show_monitoring_as_active_or_name_an_unverified_provider() {
        let mut input = inputs(
            BackendMode::LiveShadow,
            Some(("Local test site", Some(true))),
            true,
        );
        input.feed_activity = FeedActivity::Delayed;
        let stale = status(&input);
        assert!(stale.rows[3].state != State::Done && !stale.live);
        assert_eq!(stale.rows[1].value, "Station data delayed");
        input.connected = false;
        let offline = status(&input);
        assert_eq!(offline.overall, Overall::Stopped);
        assert_eq!(offline.rows[1].value, "Service unavailable");
        assert_eq!(offline.rows[3].value, "Unavailable · service disconnected");
    }

    #[test]
    fn alerts_row_distinguishes_coverage_from_an_alert_that_is_already_showing() {
        let mut input = inputs(
            BackendMode::LiveShadow,
            Some(("Pasadena", Some(true))),
            false,
        );
        input.alert_readiness = AlertReadiness::WaitingForMeasurements;
        input.alert_detail = "ShakeMon needs usable measurements near your location.".into();
        let limited = status(&input);
        assert_eq!(limited.rows[1].value, "Receiving · 3/4 stations");
        assert_eq!(limited.rows[3].value, "Waiting for usable measurements");
        assert_eq!(limited.pill, "Waiting for usable shaking data");
        assert_eq!(limited.line, input.alert_detail);

        input.alert_readiness = AlertReadiness::Active;
        input.feed_activity = FeedActivity::Delayed;
        let active = status(&input);
        assert_eq!(active.rows[1].value, "Station data delayed");
        assert_eq!(active.rows[3].value, "Alert active in this window");
        assert_eq!(active.pill, "Shaking alert active");

        input.alert_readiness = AlertReadiness::PreviousAlert;
        input.feed_activity = receiving();
        assert_eq!(status(&input).rows[3].value, "Last alert ended");
    }

    #[test]
    fn first_run_starts_at_the_notice_and_returning_users_at_status() {
        let mut guide = Guide::default();
        assert_eq!(guide.step(), None);
        guide.open_first_run();
        assert_eq!(guide.step(), Some(Step::Notice));
        assert!(guide.wizard && !guide.read_notice);
        assert_eq!(Step::Notice.next(), Some(Step::Region));
        assert_eq!(Step::Region.next(), Some(Step::Live));
        assert_eq!(Step::Live.next(), Some(Step::Location));
        assert_eq!(Step::Status.next(), None);
        assert_eq!(Step::Notice.previous(), None);
        guide.close();
        guide.open_status();
        assert_eq!(guide.step(), Some(Step::Status));
        assert!(!guide.wizard);
        assert!(Guide::with_live_wanted(Ok(true)).live_wanted);
    }

    #[test]
    fn the_data_row_says_what_the_live_choice_means_in_this_build() {
        let requested = status(&inputs(BackendMode::OfflineDemo, None, false));
        assert_eq!(requested.rows[1].value, "Recorded · live requested");
        assert_eq!(requested.rows[1].state, State::Unavailable);
        assert_eq!(
            requested.rows[1].action,
            Some(("Settings", super::Action::OpenLive))
        );
        let mut off = inputs(BackendMode::OfflineDemo, None, false);
        off.live_wanted = false;
        let off = status(&off);
        assert_eq!(off.rows[1].value, "Recorded · live off");
        assert_eq!(off.rows[1].state, State::Optional);
        let mut no_feed = inputs(BackendMode::OfflineDemo, None, false);
        no_feed.feed = None;
        assert_eq!(status(&no_feed).rows[1].value, "Recorded or demonstration");
        let live = status(&inputs(BackendMode::LiveShadow, None, false));
        assert_eq!(live.rows[1].value, "Receiving · 3/4 stations");
        assert_eq!(live.rows[1].state, State::Done);
        assert_eq!(
            live.rows[1].action,
            Some(("Settings", super::Action::OpenLive))
        );
    }

    #[test]
    fn live_startup_stays_in_progress_and_retry_appears_after_failure() {
        use super::{FeedStartup, live};

        let show = |input: &Inputs| {
            let mut wanted = true;
            let mut action = None;
            crate::a11y::tree_of(|ui| live(ui, input, &mut wanted, &mut action))
        };
        let has_retry = |tree: accesskit::TreeUpdate| {
            tree.nodes
                .iter()
                .any(|(_, node)| node.label() == Some("Retry live data"))
        };

        let mut input = inputs(
            BackendMode::OfflineDemo,
            Some(("Pasadena", Some(true))),
            false,
        );
        input.connected = false;
        input.feed_startup = FeedStartup::Live;
        assert_eq!(status(&input).overall, Overall::Pending);
        assert!(!has_retry(show(&input)));

        input.connected = true;
        input.mode = Some(BackendMode::LiveShadow);
        for (activity, title) in [
            (FeedActivity::Connecting, "Connecting to station feed"),
            (FeedActivity::AwaitingData, "Waiting for station data"),
        ] {
            input.feed_activity = activity;
            let pending = status(&input);
            assert_eq!(pending.pill, title);
            assert_eq!(pending.rows[1].state, State::Pending);
            assert_eq!(pending.rows[3].value, "Waiting for seismic data");
            assert!(pending.rows[3].state != State::Done && !has_retry(show(&input)));
        }
        input.feed_activity = receiving();
        let received = status(&input);
        assert_eq!(received.overall, Overall::Receiving);
        assert_eq!(received.rows[1].value, "Receiving · 3/4 stations");
        assert!(received.rows[3].state != State::Done && !has_retry(show(&input)));

        input.mode = Some(BackendMode::OfflineDemo);
        input.feed_startup = FeedStartup::ServiceFailed;
        assert_eq!(status(&input).rows[1].state, State::Unavailable);
        assert!(has_retry(show(&input)));
    }
}
