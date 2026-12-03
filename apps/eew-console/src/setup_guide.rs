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

use crate::{
    brand,
    theme::{self, Emphasis},
};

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
            Self::Notice => "Before you start",
            Self::Region => "Region and data",
            Self::Live => "Live data",
            Self::Location => "Your location",
            Self::Alerts => "How alerts appear",
            Self::Status => "Status",
        }
    }

    const fn short(self) -> &'static str {
        match self {
            Self::Notice => "Notice",
            Self::Region => "Region",
            Self::Live => "Live data",
            Self::Location => "Location",
            Self::Alerts => "Alerts",
            Self::Status => "Status",
        }
    }

    const fn purpose(self) -> &'static str {
        match self {
            Self::Notice => "What ShakeMon is, and what it is not.",
            Self::Region => "Where ShakeMon watches, and where its data comes from.",
            Self::Live => "The public feed for your region, and whether ShakeMon may connect.",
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
    /// The window is kept above others; the guide holds this setting.
    pub(crate) on_top: bool,
    /// A recorded replay is open and can be restarted from its beginning.
    pub(crate) demo_available: bool,
    /// The chosen region's public live feed.
    pub(crate) feed: Option<&'static crate::feeds::Feed>,
    /// The user's answer to "Connect to live data"; the guide holds it.
    pub(crate) live_wanted: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    Done,
    Missing,
    /// Not set, and not needed in this build.
    Optional,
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
    /// Live data: a done item may show green only then.
    pub(crate) live: bool,
    /// Offer "Play the recorded demo": a demo build with a replay open.
    pub(crate) demo: Option<bool>,
    pub(crate) rows: Vec<Row>,
}

fn coverage(region: &str) -> Option<&'static str> {
    if region.starts_with("Southern California") {
        Some(
            "Public stations here are sparse. Keep Wireless Emergency Alerts on and MyShake \
             installed.",
        )
    } else if region.starts_with("Metropolitan France") {
        Some(
            "About 320 public stations (Résif/Epos-France, CC BY 4.0). Keep emergency alerts \
             (FR-Alert) on in your phone's settings.",
        )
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
            "Service stopped · No alerts".to_owned(),
            "ShakeMon's background service isn't running. Restart ShakeMon, and rely on \
             official alerts meanwhile."
                .to_owned(),
        )
    } else if !live {
        (
            Overall::Inactive,
            "Demo build · No live alerts".to_owned(),
            "Plays recorded demos only. Real earthquakes will not raise alerts here; rely on \
             official alerts."
                .to_owned(),
        )
    } else if inputs.region.is_none() {
        (
            Overall::Inactive,
            "No alerts · Choose a region".to_owned(),
            "Choose a region to turn on experimental alerts.".to_owned(),
        )
    } else if place.is_none() {
        (
            Overall::Inactive,
            "No alerts · Set your location".to_owned(),
            format!("Set a place inside {region} so ShakeMon can estimate shaking for you."),
        )
    } else if outside {
        (
            Overall::Inactive,
            format!("No alerts · Outside {region}"),
            format!(
                "{} is outside {region}. Change your location or the region.",
                place.unwrap_or_default()
            ),
        )
    } else if !inputs.policy_active {
        (
            Overall::Inactive,
            "Live data · Alerts not running".to_owned(),
            format!(
                "Live data for {region} is connected, but alerts for {} are not running in \
                 this build yet.",
                place.unwrap_or_default()
            ),
        )
    } else {
        (
            Overall::Active,
            format!("Alerts on · {}", place.unwrap_or_default()),
            "Experimental, in this window only, with no sound or notifications. Keep it open \
             and official alerts on."
                .to_owned(),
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
            label: "Seismic data",
            value: match (live, inputs.feed) {
                (true, Some(feed)) => format!("Live · {}", feed.provider),
                (true, None) => "Live public stations".to_owned(),
                (false, _) if !inputs.live_wanted => "Recorded demos · live off".to_owned(),
                (false, Some(_)) => "Recorded demos · live requested".to_owned(),
                (false, None) => "Recorded demos only".to_owned(),
            },
            state: if live {
                State::Done
            } else if inputs.live_wanted {
                State::Unavailable
            } else {
                State::Optional
            },
            action: (!live).then_some(("Set up", Action::OpenLive)),
        },
        Row {
            label: "Location",
            value: match (place, outside) {
                (Some(place), false) => place.to_owned(),
                (Some(place), true) => format!("{place} · outside the region"),
                (None, _) if live => "Not set · needed for alerts".to_owned(),
                (None, _) => "Not set · optional here".to_owned(),
            },
            state: match (place, outside) {
                (Some(_), false) => State::Done,
                (None, _) if !live => State::Optional,
                _ => State::Missing,
            },
            action: Some((
                if place.is_some() { "Change" } else { "Set" },
                Action::SetLocation,
            )),
        },
        Row {
            label: "Alerts",
            value: match (alerts_active, live) {
                (true, _) if inputs.on_top => "In this window · kept on top".to_owned(),
                (true, _) => "In this window".to_owned(),
                (false, true) => "Not running yet".to_owned(),
                (false, false) => "Preview only".to_owned(),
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
        live,
        demo: (inputs.connected && !live).then_some(inputs.demo_available),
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
            Self::ChangeRegion => format!("{label} region"),
            Self::SetLocation => format!("{label} location"),
            Self::PreviewAlert => "Preview a sample alert".to_owned(),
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
}

impl Guide {
    /// A guide that starts from the saved "Connect to live data" answer.
    pub(crate) fn with_live_wanted(live_wanted: bool) -> Self {
        Self {
            live_wanted,
            ..Self::default()
        }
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

    /// Draws the panel below `top` (the alert band's edge, when one shows);
    /// `hidden` keeps it parked while a chooser or sheet is open.
    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        inputs: &Inputs,
        hidden: bool,
        top: f32,
    ) -> Option<Action> {
        if !self.open || hidden {
            return None;
        }
        let step = self.step.unwrap_or(Step::Status);
        let wizard = self.wizard || step != Step::Status;
        let viewport = ctx.content_rect();
        let width = (viewport.width() - 40.).clamp(280., 420.);
        let inputs = Inputs {
            on_top: self.keep_on_top,
            live_wanted: self.live_wanted,
            ..inputs.clone()
        };
        let current = status(&inputs);
        let mut action = None;
        let mut move_to = None;
        let top = top.max(viewport.top());
        let room = viewport.bottom() - top - 14.;
        egui::Area::new("set up shakemon".into())
            .order(egui::Order::Foreground)
            .movable(false)
            .anchor(Align2::RIGHT_TOP, vec2(-14., top - viewport.top() + 14.))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(theme::paint(neutral::CANVAS))
                    .stroke(Stroke::new(1_f32, theme::paint(neutral::HAIRLINE)))
                    .inner_margin(16)
                    .corner_radius(8)
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.y = 8.;
                        ui.horizontal(|ui| {
                            let (mark, _) = ui.allocate_exact_size(vec2(22., 22.), Sense::hover());
                            brand::paint(ui.painter(), mark, theme::paint(neutral::ACCENT));
                            let title = if wizard {
                                "Set up ShakeMon"
                            } else {
                                "ShakeMon status"
                            };
                            ui.label(RichText::new(title).size(17.).strong());
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if theme::close_button(ui, "Close setup").clicked() {
                                    self.open = false;
                                }
                            });
                        });
                        let mut chrome = 150.;
                        if wizard {
                            let unfinished = [
                                false,
                                current.rows[0].state == State::Missing,
                                false,
                                current.rows[2].state == State::Missing,
                                false,
                                false,
                            ];
                            let locked = self.first_run && !self.read_notice;
                            if let Some(target) = stepper(ui, step, unfinished, locked) {
                                move_to = Some(target);
                            }
                            ui.label(RichText::new(step.title()).size(18.).strong());
                            chrome += 90.;
                        }
                        let roomy = room >= 540.;
                        if roomy {
                            muted(ui, step.purpose());
                            chrome += 26.;
                        }
                        ui.add_space(2.);
                        egui::ScrollArea::vertical()
                            .max_height((room - chrome).max(120.))
                            .show(ui, |ui| match step {
                                Step::Notice => notice(ui, &inputs),
                                Step::Region => region(ui, &inputs, &mut action),
                                Step::Live => live(ui, &inputs, &mut self.live_wanted, &mut action),
                                Step::Location => location(ui, &inputs, &mut action),
                                Step::Alerts => alerts(ui, &mut self.keep_on_top, &mut action),
                                Step::Status => {
                                    if status_page(ui, &current, &mut action) {
                                        self.wizard = true;
                                        self.read_notice = true;
                                        move_to = Some(Step::Notice);
                                    }
                                }
                            });
                        // Playing the demo clears the map: the panel closes and
                        // first-run setup counts as finished.
                        // The status row's "Set up" opens the Live data step here.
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
                                && theme::button(ui, "Back", Emphasis::Plain, vec2(72., 38.), true)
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
                                if theme::button(ui, label, Emphasis::Strong, vec2(88., 38.), true)
                                    .clicked()
                                {
                                    if let Some(next) = step.next() {
                                        self.read_notice = true;
                                        move_to = Some(next);
                                    } else {
                                        action = Some(Action::Finish);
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

/// Five numbered nodes on a line; a node can be clicked to go to its step.
/// A step already passed shows a tick, or an exclamation mark while its item
/// is still missing. While `locked`, on first run before the notice is read
/// with Next, the other steps cannot be jumped to.
fn stepper(ui: &mut Ui, step: Step, unfinished: [bool; 6], locked: bool) -> Option<Step> {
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
        let enabled = !locked || here;
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let mut response = ui.interact(hit, ui.id().with(("setup step", i)), sense);
        if enabled {
            response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                enabled,
                format!(
                    "Step {} of {}: {}{}",
                    i + 1,
                    Step::ALL.len(),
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
                        pressed = theme::button(ui, label, Emphasis::Plain, vec2(72., 30.), true)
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
    // The build's limit comes first, so a short window cannot scroll it away.
    if inputs.mode != Some(BackendMode::LiveShadow) {
        callout(
            ui,
            "This test build has no live data",
            "Explore the map and recorded demos. You will not get live alerts, even after \
             setting your location.",
        );
        ui.add_space(2.);
    }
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
        callout(
            ui,
            "Choose a region first",
            "Each region has its own public feed. Go back to Region to choose one.",
        );
        return;
    };
    egui::Frame::new()
        .fill(theme::paint(neutral::SURFACE_1))
        .stroke(Stroke::new(1_f32, theme::paint(neutral::HAIRLINE)))
        .corner_radius(8)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.;
            ui.horizontal(|ui| {
                glyph(ui, Glyph::Data, theme::paint(neutral::TEXT_PRIMARY));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.;
                    ui.label(
                        RichText::new(format!(
                            "Public feed for {}",
                            inputs.region.as_deref().unwrap_or("this region")
                        ))
                        .size(11.5)
                        .color(theme::paint(neutral::TEXT_TERTIARY)),
                    );
                    ui.label(RichText::new(feed.provider).size(15.).strong());
                });
            });
            egui::Grid::new("live feed facts")
                .num_columns(2)
                .spacing(vec2(12., 6.))
                .show(ui, |ui| {
                    let key = |ui: &mut Ui, text: &str| {
                        ui.label(
                            RichText::new(text)
                                .size(12.5)
                                .color(theme::paint(neutral::TEXT_SECONDARY)),
                        );
                    };
                    key(ui, "Address");
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(feed.address).monospace().size(12.5));
                        if theme::button(ui, "Copy", Emphasis::Plain, vec2(0., 26.), true).clicked()
                        {
                            ui.ctx().copy_text(feed.address.to_owned());
                        }
                    });
                    ui.end_row();
                    key(ui, "Protocol");
                    ui.label(RichText::new(feed.protocol).size(12.5));
                    ui.end_row();
                    key(ui, "Stations");
                    ui.label(
                        RichText::new(format!(
                            "{} stream in real time here (checked {})",
                            feed.stations, feed.inventoried
                        ))
                        .size(12.5),
                    );
                    ui.end_row();
                    key(ui, "Terms");
                    link(ui, feed.terms.0, feed.terms.1);
                    ui.end_row();
                    key(ui, "Station data");
                    link(ui, "Station metadata service", feed.metadata);
                    ui.end_row();
                    if let Some((credit, licence)) = feed.credit {
                        key(ui, "Credit");
                        link(ui, credit, licence);
                        ui.end_row();
                    }
                });
            muted(ui, feed.guidance);
        });
    egui::Frame::new()
        .fill(theme::paint(neutral::SURFACE_1))
        .stroke(Stroke::new(1_f32, theme::paint(neutral::HAIRLINE)))
        .corner_radius(8)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.;
                    ui.label(RichText::new("Connect to live data").size(15.).strong());
                    muted(
                        ui,
                        "One connection to this feed. Turn it off here at any time.",
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if toggle(ui, wanted, "Connect to live data").changed() {
                        *action = Some(Action::LiveData(*wanted));
                    }
                });
            });
        });
    if inputs.mode != Some(BackendMode::LiveShadow) {
        callout(
            ui,
            "This test build cannot connect yet",
            "Your choice is saved. A build with live data will connect to this feed, or stay \
             off if you turned it off.",
        );
    }
}

fn location(ui: &mut Ui, inputs: &Inputs, action: &mut Option<Action>) {
    let region = inputs.region.as_deref().unwrap_or("the chosen region");
    let outside = format!("Outside {region}: you would not get alerts there.");
    let note = match &inputs.location {
        Some((_, Some(false))) => (outside.as_str(), true),
        Some(_) => ("Saved on this computer only.", false),
        None if inputs.mode == Some(BackendMode::LiveShadow) => (
            "Needed for alerts. You can also set it later from Status.",
            false,
        ),
        None => (
            "Optional in this build. You can set it later from Status.",
            false,
        ),
    };
    if item(
        ui,
        Glyph::Pin,
        "Alerts are estimated for one place",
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
            "A time range in seconds (never an exact countdown), how strong shaking may be, \
             and what to do.",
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
                    if toggle(ui, keep_on_top, "Keep ShakeMon on top").changed() {
                        *action = Some(Action::KeepOnTop(*keep_on_top));
                    }
                });
            });
        });
    theme::note(ui, "Alert sound and notifications are not in this build.");
}

/// A switch for an on/off setting.
fn toggle(ui: &mut Ui, on: &mut bool, name: &str) -> egui::Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(40., 22.), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, *on, name));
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

/// A circle carrying a tick, an exclamation mark or a dash; an optional item
/// is an empty ring.
fn mark(ui: &mut Ui, size: f32, colour: Rgb, state: State) {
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
        State::Unavailable | State::Optional => {
            painter.line_segment([c - vec2(s, 0.), c + vec2(s, 0.)], pen);
        }
    }
}

/// The overall line, one row per item and the advanced actions. Returns
/// whether the user asked to go through setup again.
fn status_page(ui: &mut Ui, current: &Status, action: &mut Option<Action>) -> bool {
    // Active alerts are experimental, so they take the information colour,
    // never an all-clear green.
    let (colour, fill, state) = match current.overall {
        Overall::Active => (tone::INFO, tone::INFO_DIM, State::Done),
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
    if let Some(available) = current.demo {
        let play = theme::button(
            ui,
            "Play the recorded demo",
            Emphasis::Plain,
            vec2(0., 30.),
            available,
        );
        if play.clicked() {
            *action = Some(Action::PlayDemo);
        }
        if !available {
            theme::note(
                ui,
                "Choose a region first; its recorded demo then plays here.",
            );
        }
    }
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
                status_row(ui, row, current.live, action);
            }
        });
    let mut again = false;
    egui::CollapsingHeader::new(
        RichText::new("Advanced").color(theme::paint(neutral::TEXT_SECONDARY)),
    )
    .id_salt("setup advanced")
    .show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let plain = |ui: &mut Ui, label| {
                theme::button(ui, label, Emphasis::Plain, vec2(0., 30.), true).clicked()
            };
            again = plain(ui, "Go through setup again");
            if plain(ui, "Default view…") {
                *action = Some(Action::DefaultView);
            }
            if plain(ui, "Developer review…") {
                *action = Some(Action::DeveloperReview);
            }
        });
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
        State::Optional | State::Unavailable => neutral::TEXT_TERTIARY,
    };
    ui.horizontal(|ui| {
        ui.set_min_height(34.);
        mark(ui, 18., colour, row.state);
        ui.add_space(2.);
        let (label, _) = ui.allocate_exact_size(vec2(88., 18.), Sense::hover());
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
                let response = theme::button(ui, label, Emphasis::Plain, vec2(72., 30.), true);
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
    use super::{Guide, Inputs, Overall, State, Step, status};
    use eew_protocol::BackendMode;

    fn inputs(mode: BackendMode, location: Option<(&str, Option<bool>)>, policy: bool) -> Inputs {
        Inputs {
            connected: true,
            mode: Some(mode),
            region: Some("Southern California".to_owned()),
            location: location.map(|(place, inside)| (place.to_owned(), inside)),
            policy_active: policy,
            on_top: false,
            demo_available: true,
            feed: crate::feeds::for_region("southern-california"),
            live_wanted: true,
        }
    }

    #[test]
    fn a_demo_build_never_claims_alerts_even_with_a_location() {
        for location in [None, Some(("Pasadena", Some(true)))] {
            let shown = status(&inputs(BackendMode::OfflineDemo, location, true));
            assert_eq!(shown.pill, "Demo build · No live alerts");
            assert_eq!(shown.overall, Overall::Inactive);
            assert!(!shown.alerts_active);
            assert!(!shown.live);
            assert!(shown.line.contains("rely on official alerts"));
            assert_eq!(shown.rows[1].state, State::Unavailable);
            assert_eq!(shown.rows[3].state, State::Unavailable);
            assert_eq!(shown.rows[3].value, "Preview only");
        }
        let replay = status(&inputs(BackendMode::ArchiveReplay, None, false));
        assert_eq!(replay.pill, "Demo build · No live alerts");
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
        assert_eq!(status(&no_region).pill, "No alerts · Choose a region");
        let mut on_top = inputs(
            BackendMode::LiveShadow,
            Some(("Pasadena", Some(true))),
            true,
        );
        on_top.on_top = true;
        assert_eq!(
            status(&on_top).rows[3].value,
            "In this window · kept on top"
        );
    }

    #[test]
    fn live_status_names_the_first_missing_piece() {
        let cases = [
            (None, false, "No alerts · Set your location"),
            (
                Some(("Paris", Some(false))),
                false,
                "No alerts · Outside Southern California",
            ),
            (
                Some(("Pasadena", Some(true))),
                false,
                "Live data · Alerts not running",
            ),
            (Some(("Pasadena", Some(true))), true, "Alerts on · Pasadena"),
        ];
        for (location, policy, pill) in cases {
            let shown = status(&inputs(BackendMode::LiveShadow, location, policy));
            assert_eq!(shown.pill, pill);
            assert_eq!(shown.alerts_active, pill.starts_with("Alerts on"));
        }
        let stopped = status(&Inputs::default());
        assert_eq!(stopped.overall, Overall::Stopped);
        assert_eq!(stopped.pill, "Service stopped · No alerts");
        let active = status(&inputs(
            BackendMode::LiveShadow,
            Some(("Pasadena", Some(true))),
            true,
        ));
        assert!(active.line.starts_with("Experimental"));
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
        assert!(Guide::with_live_wanted(true).live_wanted);
    }

    #[test]
    fn the_data_row_says_what_the_live_choice_means_in_this_build() {
        let requested = status(&inputs(BackendMode::OfflineDemo, None, false));
        assert_eq!(requested.rows[1].value, "Recorded demos · live requested");
        assert_eq!(requested.rows[1].state, State::Unavailable);
        assert_eq!(
            requested.rows[1].action,
            Some(("Set up", super::Action::OpenLive))
        );
        let mut off = inputs(BackendMode::OfflineDemo, None, false);
        off.live_wanted = false;
        let off = status(&off);
        assert_eq!(off.rows[1].value, "Recorded demos · live off");
        assert_eq!(off.rows[1].state, State::Optional);
        let mut no_feed = inputs(BackendMode::OfflineDemo, None, false);
        no_feed.feed = None;
        assert_eq!(status(&no_feed).rows[1].value, "Recorded demos only");
        let live = status(&inputs(BackendMode::LiveShadow, None, false));
        assert_eq!(live.rows[1].value, "Live · EarthScope");
        assert_eq!(live.rows[1].state, State::Done);
        assert_eq!(live.rows[1].action, None);
    }
}
