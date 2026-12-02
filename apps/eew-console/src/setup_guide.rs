//! "Set up ShakeMon": the guided first-run setup and the status page
//! (setup and alerting UX review, 2026-12-02; Neon review adopted in part).
//!
//! On first run the steps advance like a wizard. Afterwards the same panel
//! opens at Status, where each item has its own action. It never implies
//! alerts are active when they are not: the headline names the first reason.

use eew_protocol::BackendMode;
use eew_viz::{
    color::Rgb,
    tokens::{neutral, status as tone},
};
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Shape, Stroke, Ui,
    pos2, vec2,
};

use crate::{brand, theme};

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
            Self::Alerts => "How alerts appear",
            Self::Status => "Status",
        }
    }

    const fn short(self) -> &'static str {
        match self {
            Self::Notice => "Start",
            Self::Region => "Region",
            Self::Location => "Location",
            Self::Alerts => "Alerts",
            Self::Status => "Status",
        }
    }

    const fn purpose(self) -> &'static str {
        match self {
            Self::Notice => "What ShakeMon is, and what it is not.",
            Self::Region => "Where ShakeMon watches, and where its data comes from.",
            Self::Location => "Alerts are estimated for one place you choose.",
            Self::Alerts => "What an alert looks like, and where it shows.",
            Self::Status => "What is set up, what is missing, and what this build cannot do.",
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

/// What the status is computed from; the console supplies it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Inputs {
    pub(crate) connected: bool,
    pub(crate) mode: Option<BackendMode>,
    pub(crate) region: Option<String>,
    /// Saved location label and whether it lies inside the region, when the
    /// region's extent is known. Unknown is never reported as outside.
    pub(crate) location: Option<(String, Option<bool>)>,
    /// An alert policy is evaluating the saved location.
    pub(crate) policy_active: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    Done,
    Missing,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Overall {
    Active,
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
    pub(crate) alerts_active: bool,
    pub(crate) rows: Vec<Row>,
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

/// The overall status and its rows. Demo and replay builds never claim alerts.
pub(crate) fn status(inputs: &Inputs) -> Status {
    let place = inputs.location.as_ref().map(|(label, _)| label.as_str());
    let outside = inputs
        .location
        .as_ref()
        .is_some_and(|(_, inside)| *inside == Some(false));
    let region = inputs.region.as_deref().unwrap_or("the chosen region");
    let live = inputs.mode == Some(BackendMode::LiveShadow);
    let (overall, pill, line) = if !inputs.connected {
        (
            Overall::Stopped,
            "Monitor stopped · No alerts".to_owned(),
            "ShakeMon's background monitor isn't running. Restart ShakeMon to resume.".to_owned(),
        )
    } else if !live {
        let line = match place {
            Some(place) => {
                format!("This test build has no live data, so there are no alerts for {place}.")
            }
            None => "This test build has no live data. It plays recorded demos only.".to_owned(),
        };
        (
            Overall::Inactive,
            "Demo only · No live alerts".to_owned(),
            line,
        )
    } else if place.is_none() {
        (
            Overall::Inactive,
            "No alerts · Set location".to_owned(),
            "Live data is on. Set your location to turn on alerts in this window.".to_owned(),
        )
    } else if outside {
        (
            Overall::Inactive,
            "No alerts · Outside coverage".to_owned(),
            format!("Your location is outside {region}. Change the region or the location."),
        )
    } else if !inputs.policy_active {
        (
            Overall::Inactive,
            "Live data · Alerts not active".to_owned(),
            format!(
                "Live data for {region}, but no alert policy is running for {} yet.",
                place.unwrap_or_default()
            ),
        )
    } else {
        (
            Overall::Active,
            format!("Monitoring · {}", place.unwrap_or_default()),
            format!(
                "Experimental alerts are on for {}, in this window only. Keep it open.",
                place.unwrap_or_default()
            ),
        )
    };
    let alerts_active = overall == Overall::Active;
    let rows = vec![
        Row {
            label: "Region",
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
            label: "Live data",
            value: if live {
                "Public seismic stations".to_owned()
            } else {
                "Not in this test build".to_owned()
            },
            state: if live {
                State::Done
            } else {
                State::Unavailable
            },
            action: None,
        },
        Row {
            label: "Location",
            value: match (place, outside) {
                (Some(place), false) => place.to_owned(),
                (Some(place), true) => format!("{place} · outside the region"),
                (None, _) => "Not set".to_owned(),
            },
            state: if place.is_some() && !outside {
                State::Done
            } else {
                State::Missing
            },
            action: Some((
                if place.is_some() { "Change" } else { "Set" },
                Action::SetLocation,
            )),
        },
        Row {
            label: "Alerts",
            value: if alerts_active {
                "On, in this window".to_owned()
            } else if live {
                "Not active yet".to_owned()
            } else {
                "Needs live data".to_owned()
            },
            state: if alerts_active {
                State::Done
            } else if live {
                State::Missing
            } else {
                State::Unavailable
            },
            action: Some(("Preview", Action::PreviewAlert)),
        },
    ];
    Status {
        overall,
        pill,
        line,
        alerts_active,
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
        self.open_first_run_at(Step::Notice);
    }

    /// Opens the first-run steps at `step`; screenshots use it for each page.
    pub(crate) fn open_first_run_at(&mut self, step: Step) {
        self.open = true;
        self.first_run = true;
        self.step = Some(step);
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
        let width = (viewport.width() - 40.).clamp(280., 420.);
        let current = status(inputs);
        let mut action = None;
        let mut move_to = None;
        egui::Area::new("set up shakemon".into())
            .order(egui::Order::Foreground)
            .movable(false)
            .anchor(Align2::RIGHT_TOP, vec2(-14., 14.))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(theme::paint(neutral::CANVAS))
                    .inner_margin(16)
                    .corner_radius(10)
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.y = 8.;
                        ui.horizontal(|ui| {
                            let (mark, _) = ui.allocate_exact_size(vec2(22., 22.), Sense::hover());
                            brand::paint(ui.painter(), mark, theme::paint(neutral::ACCENT));
                            ui.label(RichText::new("Set up ShakeMon").size(17.).strong());
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Close").clicked() {
                                    self.open = false;
                                }
                            });
                        });
                        let unfinished = [
                            false,
                            inputs.region.is_none(),
                            current.rows[2].state != State::Done,
                            false,
                            false,
                        ];
                        if let Some(target) = stepper(ui, step, unfinished) {
                            move_to = Some(target);
                        }
                        ui.label(RichText::new(step.title()).size(18.).strong());
                        let roomy = viewport.height() >= 560.;
                        if roomy {
                            muted(ui, step.purpose());
                        }
                        ui.add_space(2.);
                        egui::ScrollArea::vertical()
                            .max_height(
                                (viewport.height() - if roomy { 276. } else { 250. }).max(120.),
                            )
                            .show(ui, |ui| match step {
                                Step::Notice => notice(ui, inputs),
                                Step::Region => region(ui, inputs, &mut action),
                                Step::Location => location(ui, inputs, &mut action),
                                Step::Alerts => alerts(ui, &mut self.keep_on_top, &mut action),
                                Step::Status => status_page(ui, &current, &mut action),
                            });
                        ui.add_space(4.);
                        theme::rule(ui);
                        ui.horizontal(|ui| {
                            if let Some(previous) = step.previous()
                                && ui
                                    .add(egui::Button::new("Back").min_size(vec2(72., 30.)))
                                    .clicked()
                            {
                                move_to = Some(previous);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let label = match step.next() {
                                    Some(_) => "Next",
                                    None if self.first_run => "Finish",
                                    None => "Done",
                                };
                                if primary(ui, label).clicked() {
                                    if let Some(next) = step.next() {
                                        move_to = Some(next);
                                    } else {
                                        action = Some(Action::Finish);
                                        self.open = false;
                                        self.first_run = false;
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

/// The filled button for the step's main way forward.
fn primary(ui: &mut Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .strong()
                .color(theme::paint(neutral::CANVAS)),
        )
        .fill(theme::paint(neutral::ACCENT))
        .min_size(vec2(88., 30.)),
    )
}

/// Five numbered nodes on a line; a node can be clicked to go to its step.
/// A step already passed shows a tick, or an exclamation mark while its item
/// is still missing.
fn stepper(ui: &mut Ui, step: Step, unfinished: [bool; 5]) -> Option<Step> {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 44.), Sense::hover());
    #[expect(
        clippy::cast_precision_loss,
        reason = "five steps map to screen points"
    )]
    let gap = width / Step::ALL.len() as f32;
    let accent = theme::paint(neutral::ACCENT);
    let quiet = theme::paint(neutral::BORDER_STRONG);
    let label = theme::paint(neutral::TEXT_SECONDARY);
    let ink = theme::paint(neutral::CANVAS);
    let painter = ui.painter_at(rect);
    let centre = |i: usize| {
        #[expect(
            clippy::cast_precision_loss,
            reason = "five steps map to screen points"
        )]
        let x = rect.left() + gap * (i as f32 + 0.5);
        pos2(x, rect.top() + 12.)
    };
    for i in 1..Step::ALL.len() {
        let colour = if i <= step.index() { accent } else { quiet };
        painter.line_segment(
            [centre(i - 1) + vec2(14., 0.), centre(i) - vec2(14., 0.)],
            Stroke::new(2_f32, colour),
        );
    }
    let mut target = None;
    for (i, node) in Step::ALL.iter().enumerate() {
        let at = centre(i);
        let here = i == step.index();
        let passed = i < step.index();
        let missing = passed && unfinished[i];
        let hit = Rect::from_center_size(at + vec2(0., 9.), vec2(gap, 42.));
        let response = ui
            .interact(hit, ui.id().with(("setup step", i)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                true,
                format!(
                    "Step {} of 5: {}{}",
                    i + 1,
                    node.short(),
                    if missing { ", needs attention" } else { "" }
                ),
            )
        });
        if response.clicked() && !here {
            target = Some(*node);
        }
        if missing {
            painter.circle_filled(at, 11., theme::paint(tone::WARN));
        } else if passed || here {
            painter.circle_filled(at, 11., accent);
        } else {
            painter.circle_filled(at, 11., theme::paint(neutral::CANVAS));
            painter.circle_stroke(at, 11., Stroke::new(1.5_f32, quiet));
        }
        if missing {
            painter.line_segment(
                [at + vec2(0., -5.5), at + vec2(0., 1.5)],
                Stroke::new(2_f32, ink),
            );
            painter.circle_filled(at + vec2(0., 5.), 1.3, ink);
        } else if passed {
            tick(&painter, at, 4.5, ink);
        } else {
            painter.text(
                at,
                Align2::CENTER_CENTER,
                (i + 1).to_string(),
                FontId::proportional(12.),
                if here { ink } else { label },
            );
        }
        painter.text(
            at + vec2(0., 23.),
            Align2::CENTER_CENTER,
            node.short(),
            FontId::proportional(11.5),
            if here {
                theme::paint(neutral::TEXT_PRIMARY)
            } else {
                label
            },
        );
    }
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

#[derive(Clone, Copy)]
enum Glyph {
    Flask,
    Megaphone,
    Window,
    Map,
    Data,
    Pin,
    Band,
    Pinned,
}

/// A 24-unit line icon in the band's drawing style.
fn glyph(ui: &mut Ui, glyph: Glyph, colour: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(26., 26.), Sense::hover());
    let painter = ui.painter_at(rect);
    let r = rect.shrink(2.);
    let at = |x: f32, y: f32| {
        pos2(
            r.left() + x / 24. * r.width(),
            r.top() + y / 24. * r.height(),
        )
    };
    let stroke = Stroke::new(1.7_f32, colour);
    let line = |points: &[(f32, f32)]| {
        painter.add(Shape::line(
            points.iter().map(|&(x, y)| at(x, y)).collect(),
            stroke,
        ));
    };
    match glyph {
        Glyph::Flask => {
            line(&[(9., 3.), (15., 3.)]);
            line(&[
                (10., 3.),
                (10., 9.),
                (4.5, 19.),
                (6., 21.),
                (18., 21.),
                (19.5, 19.),
                (14., 9.),
                (14., 3.),
            ]);
            line(&[(7., 15.), (17., 15.)]);
        }
        Glyph::Megaphone => {
            line(&[
                (3., 10.),
                (3., 14.),
                (7., 14.),
                (15., 19.),
                (15., 5.),
                (7., 10.),
                (3., 10.),
            ]);
            line(&[(18., 9.), (20., 12.), (18., 15.)]);
            line(&[(6., 14.), (7.5, 19.)]);
        }
        Glyph::Window => {
            line(&[(3., 5.), (21., 5.), (21., 19.), (3., 19.), (3., 5.)]);
            line(&[(3., 9.), (21., 9.)]);
            line(&[(6., 13.), (18., 13.)]);
        }
        Glyph::Map => {
            line(&[
                (3., 6.),
                (9., 4.),
                (15., 6.),
                (21., 4.),
                (21., 18.),
                (15., 20.),
                (9., 18.),
                (3., 20.),
                (3., 6.),
            ]);
            line(&[(9., 4.), (9., 18.)]);
            line(&[(15., 6.), (15., 20.)]);
        }
        Glyph::Data => {
            painter.circle_filled(at(12., 19.), 1.8, colour);
            line(&[(8.5, 15.5), (12., 13.8), (15.5, 15.5)]);
            line(&[(5.5, 12.), (12., 9.), (18.5, 12.)]);
            line(&[(2.5, 8.5), (12., 4.), (21.5, 8.5)]);
        }
        Glyph::Pin => {
            painter.circle_stroke(at(12., 9.5), r.width() * 3.5 / 24., stroke);
            line(&[(6., 12.), (12., 21.), (18., 12.)]);
            line(&[(6., 12.), (6., 9.5)]);
            line(&[(18., 12.), (18., 9.5)]);
            painter.circle_stroke(at(12., 9.5), r.width() * 6. / 24., stroke);
        }
        Glyph::Band => {
            line(&[(3., 4.), (21., 4.), (21., 20.), (3., 20.), (3., 4.)]);
            painter.rect_filled(Rect::from_min_max(at(3., 4.), at(21., 9.)), 0., colour);
            line(&[(6., 13.), (18., 13.)]);
            line(&[(6., 16.5), (14., 16.5)]);
        }
        Glyph::Pinned => {
            line(&[(4., 7.), (20., 7.), (20., 20.), (4., 20.), (4., 7.)]);
            line(&[(8., 4.), (16., 4.)]);
            line(&[(12., 4.), (12., 12.)]);
            line(&[(9., 9.), (12., 12.), (15., 9.)]);
        }
    }
}

/// An icon, a bold title and a muted explanation, top-aligned.
fn fact(ui: &mut Ui, icon: Glyph, title: &str, body: &str) {
    ui.horizontal_top(|ui| {
        glyph(ui, icon, theme::paint(neutral::TEXT_PRIMARY));
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.;
            ui.label(RichText::new(title).strong().size(14.));
            muted(ui, body);
        });
    });
}

/// A tinted box with a coloured edge for something the user must not miss.
fn callout(ui: &mut Ui, title: &str, body: &str) {
    egui::Frame::new()
        .fill(theme::paint(tone::WARN_DIM))
        .stroke(Stroke::new(1_f32, theme::paint(tone::WARN)))
        .corner_radius(6)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.;
            ui.horizontal(|ui| {
                mark(ui, 16., tone::WARN, State::Missing);
                ui.label(RichText::new(title).strong());
            });
            ui.label(RichText::new(body).size(12.5));
        });
}

/// A bordered card holding one item: icon, value, action, then a note.
fn item(
    ui: &mut Ui,
    icon: Glyph,
    caption: &str,
    value: &str,
    button: Option<&str>,
    note: Option<(&str, bool)>,
) -> bool {
    let mut pressed = false;
    egui::Frame::new()
        .fill(theme::paint(neutral::SURFACE_1))
        .stroke(Stroke::new(1_f32, theme::paint(neutral::HAIRLINE)))
        .corner_radius(8)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.;
            ui.horizontal(|ui| {
                glyph(ui, icon, theme::paint(neutral::TEXT_PRIMARY));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.;
                    ui.label(
                        RichText::new(caption)
                            .size(11.5)
                            .color(theme::paint(neutral::TEXT_TERTIARY)),
                    );
                    ui.label(RichText::new(value).size(15.).strong());
                });
                if let Some(label) = button {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        pressed = ui
                            .add(egui::Button::new(label).min_size(vec2(72., 28.)))
                            .clicked();
                    });
                }
            });
            if let Some((text, warn)) = note {
                egui::Frame::new()
                    .inner_margin(egui::Margin {
                        left: 32,
                        ..egui::Margin::ZERO
                    })
                    .show(ui, |ui| {
                        ui.label(RichText::new(text).size(12.5).color(theme::paint(if warn {
                            tone::WARN
                        } else {
                            neutral::TEXT_SECONDARY
                        })));
                    });
            }
        });
    pressed
}

fn notice(ui: &mut Ui, inputs: &Inputs) {
    fact(
        ui,
        Glyph::Flask,
        "Experimental, not official",
        "An open-source test app. Its estimates are rough and uncalibrated; alerts may be \
         missed or false.",
    );
    fact(
        ui,
        Glyph::Megaphone,
        "Official alerts come first",
        "Keep Wireless Emergency Alerts on, and MyShake (California) or FR-Alert (France).",
    );
    fact(
        ui,
        Glyph::Window,
        "Alerts show only in this window",
        "No phone, text or Windows notifications, and no sound. Keep ShakeMon open.",
    );
    if inputs.mode != Some(BackendMode::LiveShadow) {
        ui.add_space(2.);
        callout(
            ui,
            "This test build has no live data",
            "Explore the map and recorded demos. You will not get live alerts, even after \
             setting your location.",
        );
    }
}

fn region(ui: &mut Ui, inputs: &Inputs, action: &mut Option<Action>) {
    let chosen = inputs.region.is_some();
    if item(
        ui,
        Glyph::Map,
        "Region",
        inputs.region.as_deref().unwrap_or("Not chosen"),
        Some(if chosen { "Change…" } else { "Choose…" }),
        inputs
            .region
            .as_deref()
            .and_then(coverage)
            .map(|note| (note, false)),
    ) {
        *action = Some(Action::ChangeRegion);
    }
    let live = inputs.mode == Some(BackendMode::LiveShadow);
    item(
        ui,
        Glyph::Data,
        "Seismic data",
        if live {
            "Live public stations"
        } else {
            "Recorded demos only"
        },
        None,
        Some(if live {
            ("Shown with its age and health on the map.", false)
        } else {
            ("Live data is not in this test build.", true)
        }),
    );
}

fn location(ui: &mut Ui, inputs: &Inputs, action: &mut Option<Action>) {
    let region = inputs.region.as_deref().unwrap_or("the chosen region");
    let outside = format!("Outside {region}: you would not get alerts there.");
    let note = match &inputs.location {
        Some((_, Some(false))) => (outside.as_str(), true),
        Some(_) => ("Saved on this computer only.", false),
        None => ("Optional. You can set it later from Status.", false),
    };
    if item(
        ui,
        Glyph::Pin,
        "Alerts are estimated for",
        inputs
            .location
            .as_ref()
            .map_or("No location set", |(place, _)| place.as_str()),
        Some(if inputs.location.is_some() {
            "Change…"
        } else {
            "Set…"
        }),
        Some(note),
    ) {
        *action = Some(Action::SetLocation);
    }
    theme::note(
        ui,
        "Search uses towns built into ShakeMon; nothing is looked up online. Not found? Try a \
         nearby larger town, pick a point on the map, or type coordinates.",
    );
}

fn alerts(ui: &mut Ui, keep_on_top: &mut bool, action: &mut Option<Action>) {
    if item(
        ui,
        Glyph::Band,
        "An alert is",
        "A band across the top",
        Some("Preview"),
        Some((
            "When shaking may arrive, how strong it may be, and what to do.",
            false,
        )),
    ) {
        *action = Some(Action::PreviewAlert);
    }
    egui::Frame::new()
        .fill(theme::paint(neutral::SURFACE_1))
        .stroke(Stroke::new(1_f32, theme::paint(neutral::HAIRLINE)))
        .corner_radius(8)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                glyph(ui, Glyph::Pinned, theme::paint(neutral::TEXT_PRIMARY));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.;
                    ui.label(RichText::new("Keep ShakeMon on top").size(15.).strong());
                    ui.label(
                        RichText::new("Until it closes, so an alert is not hidden.")
                            .size(12.5)
                            .color(theme::paint(neutral::TEXT_SECONDARY)),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if toggle(ui, keep_on_top).changed() {
                        *action = Some(Action::KeepOnTop(*keep_on_top));
                    }
                });
            });
        });
    theme::note(ui, "Alert sound and notifications are not in this build.");
}

/// A switch for an on/off setting.
fn toggle(ui: &mut Ui, on: &mut bool) -> egui::Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(40., 22.), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Checkbox,
            true,
            *on,
            "Keep ShakeMon on top",
        )
    });
    let how = ui.ctx().animate_bool_responsive(response.id, *on);
    let painter = ui.painter_at(rect.expand(2.));
    let track = if *on {
        theme::paint(neutral::ACCENT)
    } else {
        theme::paint(neutral::BORDER_STRONG)
    };
    painter.rect_filled(rect, 11., track);
    let x = egui::lerp((rect.left() + 11.)..=(rect.right() - 11.), how);
    painter.circle_filled(pos2(x, rect.center().y), 8., theme::paint(neutral::CANVAS));
    response
}

/// A filled circle carrying a tick, an exclamation mark or a dash.
fn mark(ui: &mut Ui, size: f32, colour: Rgb, state: State) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter_at(rect.expand(1.));
    let c = rect.center();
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
        State::Unavailable => {
            painter.line_segment([c - vec2(s, 0.), c + vec2(s, 0.)], pen);
        }
    }
}

fn status_page(ui: &mut Ui, current: &Status, action: &mut Option<Action>) {
    let (colour, fill, state) = match current.overall {
        Overall::Active => (tone::OK, tone::OK_DIM, State::Done),
        Overall::Inactive => (tone::WARN, tone::WARN_DIM, State::Missing),
        Overall::Stopped => (tone::FAIL, tone::FAIL_DIM, State::Unavailable),
    };
    egui::Frame::new()
        .fill(theme::paint(fill))
        .stroke(Stroke::new(1_f32, theme::paint(colour)))
        .corner_radius(8)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                mark(ui, 30., colour, state);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.;
                    ui.label(RichText::new(&current.pill).size(16.).strong());
                    ui.label(RichText::new(&current.line).size(12.5));
                });
            });
        });
    ui.add_space(2.);
    egui::Frame::new()
        .fill(theme::paint(neutral::SURFACE_1))
        .stroke(Stroke::new(1_f32, theme::paint(neutral::HAIRLINE)))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(12, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (i, row) in current.rows.iter().enumerate() {
                if i > 0 {
                    theme::rule(ui);
                }
                status_row(ui, row, action);
            }
        });
    egui::CollapsingHeader::new(
        RichText::new("Advanced").color(theme::paint(neutral::TEXT_SECONDARY)),
    )
    .id_salt("setup advanced")
    .show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Default view…").clicked() {
                *action = Some(Action::DefaultView);
            }
            if ui.button("Developer review…").clicked() {
                *action = Some(Action::DeveloperReview);
            }
        });
    });
}

/// One status line: mark, label, value and an optional action at the right.
fn status_row(ui: &mut Ui, row: &Row, action: &mut Option<Action>) {
    let colour = match row.state {
        State::Done => tone::OK,
        State::Missing => tone::WARN,
        State::Unavailable => neutral::TEXT_TERTIARY,
    };
    ui.horizontal(|ui| {
        ui.set_min_height(34.);
        mark(ui, 18., colour, row.state);
        ui.add_space(2.);
        let (label, _) = ui.allocate_exact_size(vec2(72., 18.), Sense::hover());
        ui.painter().text(
            label.left_center(),
            Align2::LEFT_CENTER,
            row.label,
            FontId::proportional(13.),
            theme::paint(neutral::TEXT_SECONDARY),
        );
        let reserve = if row.action.is_some() { 84. } else { 0. };
        let room = (ui.available_width() - reserve).max(60.);
        ui.allocate_ui_with_layout(
            vec2(room, 18.),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(room);
                ui.add(egui::Label::new(RichText::new(&row.value).strong()).truncate());
            },
        );
        if let Some((label, chosen)) = row.action {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(egui::Button::new(label).min_size(vec2(72., 26.)))
                    .clicked()
                {
                    *action = Some(chosen);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{Guide, Inputs, Overall, State, Step, status};
    use eew_protocol::BackendMode;

    fn inputs(mode: BackendMode, location: Option<(&str, Option<bool>)>, policy: bool) -> Inputs {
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
        for location in [None, Some(("Pasadena", Some(true)))] {
            let shown = status(&inputs(BackendMode::OfflineDemo, location, true));
            assert_eq!(shown.pill, "Demo only · No live alerts");
            assert_eq!(shown.overall, Overall::Inactive);
            assert!(!shown.alerts_active);
            assert!(shown.line.contains("no live data"));
            assert_eq!(shown.rows[1].state, State::Unavailable);
            assert_eq!(shown.rows[3].state, State::Unavailable);
            assert_eq!(shown.rows[3].value, "Needs live data");
        }
        let replay = status(&inputs(BackendMode::ArchiveReplay, None, false));
        assert_eq!(replay.pill, "Demo only · No live alerts");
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
    fn live_status_names_the_first_missing_piece() {
        let cases = [
            (None, false, "No alerts · Set location"),
            (
                Some(("Paris", Some(false))),
                false,
                "No alerts · Outside coverage",
            ),
            (
                Some(("Pasadena", Some(true))),
                false,
                "Live data · Alerts not active",
            ),
            (
                Some(("Pasadena", Some(true))),
                true,
                "Monitoring · Pasadena",
            ),
        ];
        for (location, policy, pill) in cases {
            let shown = status(&inputs(BackendMode::LiveShadow, location, policy));
            assert_eq!(shown.pill, pill);
            assert_eq!(shown.alerts_active, pill.starts_with("Monitoring"));
        }
        let stopped = status(&Inputs::default());
        assert_eq!(stopped.overall, Overall::Stopped);
        assert_eq!(stopped.pill, "Monitor stopped · No alerts");
        let active = status(&inputs(
            BackendMode::LiveShadow,
            Some(("Pasadena", Some(true))),
            true,
        ));
        assert!(active.line.contains("in this window only"));
        assert!(active.rows.iter().all(|row| row.state == State::Done));
        assert_eq!(
            active
                .rows
                .iter()
                .filter(|row| row.action.is_some())
                .count(),
            3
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
