use super::{BAND_BOTTOM, Console, View, brand, neutral, theme, views};
use egui::{Align, Align2, Context, Id, Key, Modifiers, Popup, Rect, Sense, Stroke, pos2, vec2};
use std::time::{Duration, Instant};

const GRACE: Duration = Duration::from_millis(220);
const SLIDE: f32 = 0.15;

#[derive(Default)]
pub(super) struct Reveal {
    pub(super) bar: Option<Rect>,
    popups: Vec<Id>,
    last_inside: Option<Instant>,
    keyboard: bool,
    dismissed: bool,
}

impl Reveal {
    fn target(&mut self, at_edge: bool, in_bar: bool, popup: bool, now: Instant) -> bool {
        if !at_edge && !in_bar {
            self.dismissed = false;
        }
        if self.dismissed {
            return false;
        }
        if at_edge || in_bar || popup {
            self.last_inside = Some(now);
        }
        self.keyboard
            || self
                .last_inside
                .is_some_and(|last| now.saturating_duration_since(last) < GRACE)
    }

    fn close(&mut self) {
        self.last_inside = None;
        self.keyboard = false;
        self.dismissed = true;
    }
}

impl Console {
    pub(crate) fn map_program_menu(&mut self, ctx: &Context, now: Instant) {
        let animation = Id::new("map program menu reveal");
        let blocked = !matches!(self.view, View::Watch | View::Map)
            || self.guide.is_open()
            || self.regions.is_open()
            || self.setup.is_open()
            || self.location.is_open()
            || self.system_visible
            || self.shortcuts_visible
            || self.operator.open_recording;
        if blocked {
            self.operator.map_menu = Reveal::default();
            ctx.animate_bool_with_time(animation, false, 0.);
            return;
        }
        let screen = ctx.content_rect();
        let top = ctx
            .data(|d| d.get_temp::<(u64, f32)>(Id::new(BAND_BOTTOM)))
            .filter(|(pass, _)| *pass == ctx.cumulative_pass_nr())
            .map_or(screen.top(), |(_, bottom)| bottom);
        let x = screen.center().x;
        let trigger = Rect::from_center_size(
            pos2(x, screen.top() + 9.),
            vec2(screen.width().min(200.), 18.),
        );
        let point = ctx.pointer_interact_pos();
        let at_edge = point.is_some_and(|p| trigger.contains(p));
        let state = &mut self.operator.map_menu;
        // Include the short crossing between the window edge and the shelf
        // beneath an active alert. The band's own controls keep their hit areas.
        let in_bar = state.bar.is_some_and(|bar| {
            point.is_some_and(|p| {
                Rect::from_min_max(pos2(bar.left() - 3., screen.top()), bar.max + vec2(3., 4.))
                    .contains(p)
            })
        });
        let popup = state.popups.iter().any(|id| Popup::is_id_open(ctx, *id));
        let f10 = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F10));
        if f10 {
            if state.keyboard {
                state.close();
                if popup {
                    Popup::close_all(ctx);
                }
            } else {
                state.keyboard = true;
                state.dismissed = false;
            }
        }
        if (state.bar.is_some() || state.keyboard)
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            if popup {
                Popup::close_all(ctx);
            }
            state.close();
        }
        let target = state.target(at_edge, in_bar, popup, now);
        if target
            && !state.keyboard
            && !at_edge
            && !in_bar
            && !popup
            && let Some(last) = state.last_inside
        {
            ctx.request_repaint_after(GRACE.saturating_sub(now.saturating_duration_since(last)));
        }
        let t = ctx.animate_bool_with_time(animation, target, SLIDE);
        if top == screen.top() && t < 1. {
            let grip = Rect::from_center_size(pos2(x, top + 4.5), vec2(30., 3.));
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                Id::new("map menu handle"),
            ));
            painter.rect_filled(
                grip.expand(1.),
                2.,
                theme::paint(neutral::CANVAS).gamma_multiply(0.85 * (1. - t)),
            );
            painter.rect_filled(
                grip,
                2.,
                theme::paint(neutral::BORDER_STRONG).gamma_multiply(1. - t),
            );
        }
        if t <= 0. {
            state.bar = None;
            state.popups.clear();
            return;
        }
        let keyboard = state.keyboard && (f10 || state.bar.is_none());
        let before = self.view;
        let offset = if top > screen.top() { 10. } else { -42. };
        let shown = egui::Area::new(Id::new("map program menu"))
            .order(egui::Order::Foreground)
            .movable(false)
            .constrain(false)
            .pivot(Align2::CENTER_TOP)
            .fixed_pos(pos2(x, top + 5. + (1. - t) * offset))
            .show(ctx, |ui| {
                ui.set_clip_rect(
                    ui.clip_rect()
                        .intersect(Rect::from_min_max(pos2(screen.left(), top), screen.max)),
                );
                ui.set_opacity(t);
                let mut buttons = Vec::with_capacity(3);
                egui::Frame::new()
                    .fill(theme::paint(neutral::SURFACE_1))
                    .stroke(Stroke::new(1.0_f32, theme::paint(neutral::BORDER_STRONG)))
                    .corner_radius(4)
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                            ui.set_min_height(25.);
                            ui.spacing_mut().item_spacing.x = 5.;
                            let (mark, _) = ui.allocate_exact_size(vec2(21., 21.), Sense::hover());
                            brand::paint(ui.painter(), mark, theme::paint(neutral::ACCENT));
                            ui.separator();
                            let workspaces = ui
                                .menu_button("Workspaces", |ui| {
                                    ui.set_min_width(155.);
                                    views::destinations(ui, &mut self.view);
                                })
                                .response;
                            if keyboard {
                                workspaces.request_focus();
                            }
                            buttons.push(Popup::default_response_id(&workspaces));
                            let map = ui
                                .menu_button("Map", |ui| {
                                    if self.view == View::Watch {
                                        self.watch_layers(ui);
                                    } else {
                                        ui.checkbox(&mut self.inspector_visible, "Inspector");
                                    }
                                    if ui.button("Your location…").clicked() {
                                        self.location.open();
                                        ui.close();
                                    }
                                    ui.menu_button("Map sources", crate::atlas::credits);
                                })
                                .response;
                            buttons.push(Popup::default_response_id(&map));
                            buttons.push(Popup::default_response_id(&self.program_tools(ui)));
                        });
                    });
                buttons
            });
        self.operator.map_menu.bar = Some(shown.response.rect);
        self.operator.map_menu.popups = shown.inner;
        if self.view != before {
            self.operator.dismiss();
            self.operator.map_menu.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edge_crossing_dropdown_and_escape_keep_predictable_menu_ownership() {
        let start = Instant::now();
        let mut reveal = Reveal::default();
        assert!(!reveal.target(false, false, false, start));
        assert!(reveal.target(true, false, false, start));
        assert!(reveal.target(false, false, false, start + Duration::from_millis(100)));
        assert!(reveal.target(false, false, true, start + Duration::from_secs(1)));
        assert!(!reveal.target(false, false, false, start + Duration::from_secs(2)));
        reveal.keyboard = true;
        assert!(reveal.target(false, false, false, start + Duration::from_secs(3)));
        reveal.close();
        assert!(!reveal.target(true, true, false, start));
        assert!(!reveal.target(false, false, false, start));
        assert!(reveal.target(true, false, false, start));
    }
}
