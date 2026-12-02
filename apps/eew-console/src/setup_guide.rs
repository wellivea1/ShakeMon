//! "Set up ShakeMon": the guided first-run setup and the status checklist
//! (setup and alerting UX review, 2026-12-02; Neon review adopted in part).
//!
//! On first run the steps advance like a wizard. Afterwards the same panel is
//! a checklist the status line opens. It never implies alerts are active when
//! they are not: the overall line names the first reason they are not.

use eew_protocol::BackendMode;
use eframe::egui::{self, Align, Align2, Layout, RichText, Ui, vec2};

use crate::theme::{self, Tone};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Step {
    Notice,
    Region,
    Location,
    Alerts,
    Status,
}

impl Step {
    const ALL: [Self; 5] = [
        Self::Notice,
        Self::Region,
        Self::Location,
        Self::Alerts,
        Self::Status,
    ];

    const fn title(self) -> &'static str {
        match self {
            Self::Notice => "Before you start",
            Self::Region => "Region and data",
            Self::Location => "Your location",
            Self::Alerts => "Alerts in this window",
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

/// What the overall status is computed from; the console supplies it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Inputs {
    pub(crate) connected: bool,
    pub(crate) mode: Option<BackendMode>,
    pub(crate) region: Option<String>,
    /// Saved location label and whether it lies inside the current region.
    pub(crate) location: Option<(String, bool)>,
    /// An alert policy is evaluating the saved location.
    pub(crate) policy_active: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    Done,
    Missing,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Status {
    /// A few words for the status line on the map.
    pub(crate) pill: String,
    /// One sentence naming the first reason alerts are not active, if any.
    pub(crate) line: String,
    pub(crate) alerts_active: bool,
    pub(crate) checklist: Vec<(&'static str, String, State)>,
}

fn coverage(region: &str) -> Option<&'static str> {
    if region.starts_with("Southern California") {
        Some("Public stations here are sparse. Keep ShakeAlert and MyShake turned on.")
    } else if region.starts_with("Metropolitan France") {
        Some("About 320 public stations (Résif/Epos-France, CC BY 4.0). Keep FR-Alert turned on.")
    } else {
        None
    }
}

/// The overall status and checklist. Demo and replay builds never claim alerts.
pub(crate) fn status(inputs: &Inputs) -> Status {
    let place = inputs.location.as_ref().map(|(label, _)| label.as_str());
    let inside = inputs.location.as_ref().is_some_and(|(_, inside)| *inside);
    let region = inputs.region.as_deref().unwrap_or("the chosen region");
    let live = inputs.mode == Some(BackendMode::LiveShadow);
    let (pill, line, alerts_active) = if !inputs.connected {
        (
            "Monitor stopped · No alerts".to_owned(),
            "No alerts: ShakeMon's background monitor isn't running. Restart ShakeMon to resume."
                .to_owned(),
            false,
        )
    } else if !live {
        let line = match place {
            Some(place) => format!(
                "Demo build: no live alerts for {place}. Live seismic data is not enabled in this test build."
            ),
            None => "Demo build: no live alerts. ShakeMon plays recorded demos only.".to_owned(),
        };
        ("Demo only · No live alerts".to_owned(), line, false)
    } else if place.is_none() {
        (
            "No alerts · Set location".to_owned(),
            "Live map only: no alerts for you. Set your location to turn on in-window alerts."
                .to_owned(),
            false,
        )
    } else if !inside {
        (
            "No alerts · Outside coverage".to_owned(),
            format!(
                "No alerts for {}: outside {region} coverage. Change region or location.",
                place.unwrap_or_default()
            ),
            false,
        )
    } else if !inputs.policy_active {
        (
            "Live data · Alerts not active".to_owned(),
            format!(
                "Live data for {region}, but no alert policy is running for {} yet.",
                place.unwrap_or_default()
            ),
            false,
        )
    } else {
        (
            format!("Monitoring · {}", place.unwrap_or_default()),
            format!(
                "Experimental alerts on for {}: in this window only, so keep it open.",
                place.unwrap_or_default()
            ),
            true,
        )
    };
    let checklist = vec![
        (
            "Region",
            inputs
                .region
                .clone()
                .unwrap_or_else(|| "Not chosen".to_owned()),
            if inputs.region.is_some() {
                State::Done
            } else {
                State::Missing
            },
        ),
        (
            "Live data",
            if live {
                "Public seismic stations".to_owned()
            } else {
                "Not in this test build (recorded demo)".to_owned()
            },
            if live {
                State::Done
            } else {
                State::Unavailable
            },
        ),
        (
            "Your location",
            match (place, inside) {
                (Some(place), true) => place.to_owned(),
                (Some(place), false) => format!("{place} (outside {region})"),
                (None, _) => "Not set".to_owned(),
            },
            if place.is_some() && inside {
                State::Done
            } else {
                State::Missing
            },
        ),
        (
            "Alerts",
            if alerts_active {
                "On, in this window".to_owned()
            } else {
                "Not active".to_owned()
            },
            if alerts_active {
                State::Done
            } else if live {
                State::Missing
            } else {
                State::Unavailable
            },
        ),
    ];
    Status {
        pill,
        line,
        alerts_active,
        checklist,
    }
}

/// What the console does in response to the panel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    ChangeRegion,
    SetLocation,
    PreviewAlert,
    KeepOnTop(bool),
    Finish,
    DefaultView,
    DeveloperReview,
}

#[derive(Default)]
pub(crate) struct Guide {
    open: bool,
    step: Option<Step>,
    first_run: bool,
    keep_on_top: bool,
}

impl Guide {
    pub(crate) fn open_first_run(&mut self) {
        self.open = true;
        self.first_run = true;
        self.step = Some(Step::Notice);
    }

    pub(crate) fn open_status(&mut self) {
        self.open = true;
        self.step = Some(Step::Status);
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

    /// Draws the panel; `hidden` keeps it parked while a chooser or sheet is open.
    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        inputs: &Inputs,
        hidden: bool,
    ) -> Option<Action> {
        if !self.open || hidden {
            return None;
        }
        let step = self.step.unwrap_or(Step::Status);
        let viewport = ctx.content_rect();
        let width = (viewport.width() - 40.).clamp(250., 390.);
        let current = status(inputs);
        let mut action = None;
        let mut move_to = None;
        egui::Area::new("set up shakemon".into())
            .order(egui::Order::Foreground)
            .movable(false)
            .anchor(Align2::RIGHT_TOP, vec2(-14., 14.))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .inner_margin(14)
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.horizontal(|ui| {
                            ui.heading("Set up ShakeMon");
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Close").clicked() {
                                    self.open = false;
                                }
                            });
                        });
                        ui.label(
                            RichText::new(format!(
                                "Step {} of {} · {}",
                                step.index() + 1,
                                Step::ALL.len(),
                                step.title()
                            ))
                            .size(12.),
                        );
                        ui.separator();
                        egui::ScrollArea::vertical()
                            .max_height((viewport.height() - 190.).max(120.))
                            .show(ui, |ui| match step {
                                Step::Notice => notice(ui, inputs),
                                Step::Region => region(ui, inputs, &mut action),
                                Step::Location => location(ui, inputs, &mut action),
                                Step::Alerts => alerts(ui, &mut self.keep_on_top, &mut action),
                                Step::Status => checklist(ui, &current, &mut action),
                            });
                        ui.separator();
                        ui.horizontal(|ui| {
                            if let Some(previous) = step.previous()
                                && ui.button("Back").clicked()
                            {
                                move_to = Some(previous);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                match step.next() {
                                    Some(next) => {
                                        if ui.button(RichText::new("Next").strong()).clicked() {
                                            move_to = Some(next);
                                        }
                                    }
                                    None => {
                                        let label = if self.first_run { "Finish" } else { "Done" };
                                        if ui.button(RichText::new(label).strong()).clicked() {
                                            action = Some(Action::Finish);
                                            self.open = false;
                                            self.first_run = false;
                                        }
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

fn notice(ui: &mut Ui, inputs: &Inputs) {
    ui.label(
        RichText::new("Experimental: not an official alert system")
            .strong()
            .size(15.),
    );
    ui.label(
        "ShakeMon is an open-source test app that estimates shaking from public seismic \
         stations. Estimates are rough and uncalibrated, and alerts may be missed or false. \
         Alerts appear only while this window is open: no phone, text or Windows notifications.",
    );
    ui.add_space(6.);
    ui.label(
        RichText::new(
            "Always rely on official alerts first. Keep Wireless Emergency Alerts and MyShake \
             (California) or FR-Alert (France) turned on.",
        )
        .strong(),
    );
    if inputs.mode != Some(BackendMode::LiveShadow) {
        ui.add_space(8.);
        theme::chip(
            ui,
            "Test build: live seismic data is not enabled in this version. You can explore the \
             map and recorded demos, but you will not receive live alerts, even after saving \
             your location.",
            Tone::Warn,
        );
    }
}

fn region(ui: &mut Ui, inputs: &Inputs, action: &mut Option<Action>) {
    let name = inputs.region.as_deref().unwrap_or("Not chosen");
    ui.label(RichText::new(name).strong().size(15.));
    if let Some(note) = inputs.region.as_deref().and_then(coverage) {
        ui.label(note);
    }
    if ui.button("Change region…").clicked() {
        *action = Some(Action::ChangeRegion);
    }
    ui.add_space(6.);
    ui.label(RichText::new("Data").strong());
    if inputs.mode == Some(BackendMode::LiveShadow) {
        ui.label("Live data from public seismic stations, shown with its age and health.");
    } else {
        theme::chip(
            ui,
            "Recorded demo replays. Live data is not in this test build.",
            Tone::Warn,
        );
    }
}

fn location(ui: &mut Ui, inputs: &Inputs, action: &mut Option<Action>) {
    match &inputs.location {
        Some((place, true)) => {
            ui.label(RichText::new(place).strong().size(15.));
            ui.label("Saved on this computer only.");
        }
        Some((place, false)) => {
            ui.label(RichText::new(place).strong().size(15.));
            theme::chip(
                ui,
                &format!(
                    "Outside {}: you would not get alerts there.",
                    inputs.region.as_deref().unwrap_or("the chosen region")
                ),
                Tone::Warn,
            );
        }
        None => {
            ui.label(RichText::new("Not set").strong().size(15.));
        }
    }
    let label = if inputs.location.is_some() {
        "Change your location…"
    } else {
        "Set your location…"
    };
    if ui.button(label).clicked() {
        *action = Some(Action::SetLocation);
    }
    ui.add_space(6.);
    ui.label(
        RichText::new(
            "Search uses towns built into ShakeMon; nothing is looked up online. Not found? \
             Try a nearby larger town, choose on the map, or type coordinates. You can skip \
             this step.",
        )
        .size(12.),
    );
}

fn alerts(ui: &mut Ui, keep_on_top: &mut bool, action: &mut Option<Action>) {
    ui.label("An alert appears as a band across the top of this window, only while it is open.");
    ui.label("Alert sound and Windows notifications are not available in this build.");
    ui.add_space(6.);
    if ui
        .checkbox(keep_on_top, "Keep ShakeMon on top of other windows")
        .changed()
    {
        *action = Some(Action::KeepOnTop(*keep_on_top));
    }
    if ui.button("Preview an alert").clicked() {
        *action = Some(Action::PreviewAlert);
    }
}

fn checklist(ui: &mut Ui, current: &Status, action: &mut Option<Action>) {
    let tone = if current.alerts_active {
        Tone::Ok
    } else {
        Tone::Warn
    };
    theme::chip(ui, &current.line, tone);
    ui.add_space(6.);
    egui::Grid::new("setup checklist")
        .num_columns(3)
        .spacing(vec2(10., 6.))
        .show(ui, |ui| {
            for (label, value, state) in &current.checklist {
                let (mark, tone) = match state {
                    State::Done => ("Done", Tone::Ok),
                    State::Missing => ("To do", Tone::Warn),
                    State::Unavailable => ("Unavailable", Tone::Info),
                };
                ui.label(RichText::new(*label).strong());
                ui.label(value);
                theme::chip(ui, mark, tone);
                ui.end_row();
            }
        });
    ui.add_space(6.);
    egui::CollapsingHeader::new("Advanced")
        .id_salt("setup advanced")
        .show(ui, |ui| {
            if ui.button("Default view…").clicked() {
                *action = Some(Action::DefaultView);
            }
            if ui.button("Developer review…").clicked() {
                *action = Some(Action::DeveloperReview);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{Guide, Inputs, State, Step, status};
    use eew_protocol::BackendMode;

    fn inputs(mode: BackendMode, location: Option<(&str, bool)>, policy: bool) -> Inputs {
        Inputs {
            connected: true,
            mode: Some(mode),
            region: Some("Southern California".to_owned()),
            location: location.map(|(place, inside)| (place.to_owned(), inside)),
            policy_active: policy,
        }
    }

    #[test]
    fn a_demo_build_never_claims_alerts_even_with_a_location() {
        for location in [None, Some(("Pasadena", true))] {
            let shown = status(&inputs(BackendMode::OfflineDemo, location, true));
            assert_eq!(shown.pill, "Demo only · No live alerts");
            assert!(!shown.alerts_active);
            assert!(shown.line.starts_with("Demo build: no live alerts"));
            assert_eq!(shown.checklist[1].2, State::Unavailable);
            assert_eq!(shown.checklist[3].2, State::Unavailable);
        }
        let replay = status(&inputs(BackendMode::ArchiveReplay, None, false));
        assert_eq!(replay.pill, "Demo only · No live alerts");
    }

    #[test]
    fn live_status_names_the_first_missing_piece() {
        let cases = [
            (None, false, "No alerts · Set location"),
            (
                Some(("Paris", false)),
                false,
                "No alerts · Outside coverage",
            ),
            (
                Some(("Pasadena", true)),
                false,
                "Live data · Alerts not active",
            ),
            (Some(("Pasadena", true)), true, "Monitoring · Pasadena"),
        ];
        for (location, policy, pill) in cases {
            let shown = status(&inputs(BackendMode::LiveShadow, location, policy));
            assert_eq!(shown.pill, pill);
            assert_eq!(shown.alerts_active, pill.starts_with("Monitoring"));
        }
        let stopped = status(&Inputs::default());
        assert_eq!(stopped.pill, "Monitor stopped · No alerts");
        let active = status(&inputs(
            BackendMode::LiveShadow,
            Some(("Pasadena", true)),
            true,
        ));
        assert!(active.line.contains("in this window only"));
        assert!(
            active
                .checklist
                .iter()
                .all(|(_, _, state)| *state == State::Done)
        );
    }

    #[test]
    fn first_run_starts_at_the_notice_and_returning_users_at_status() {
        let mut guide = Guide::default();
        assert_eq!(guide.step(), None);
        guide.open_first_run();
        assert_eq!(guide.step(), Some(Step::Notice));
        assert_eq!(Step::Notice.next(), Some(Step::Region));
        assert_eq!(Step::Status.next(), None);
        assert_eq!(Step::Notice.previous(), None);
        guide.close();
        guide.open_status();
        assert_eq!(guide.step(), Some(Step::Status));
    }
}
