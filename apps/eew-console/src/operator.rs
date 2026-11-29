//! Map commands and a single read-only summary of the published decision state.

use std::borrow::Cow;

use eew_backend::{
    decision::{DECISION_VIEW_SCHEMA, DecisionViewScope},
    live_station::view::{
        Health, REGIONAL_JOURNAL_BYTE_LIMIT, REGIONAL_JOURNAL_FREE_SPACE_RESERVE,
    },
};
use eew_protocol::{BackendMode, Lifecycle, ProductEnvelope, ProductKind};
use eew_viz::{layout::rhythm, tokens::neutral};
use egui::{Color32, RichText, Ui};

use crate::{
    APP_NAME, Console, View, alerts::Presentation, client::BackendView, panels,
    projection::Projected, theme, views,
};

const ARCHIVE_PATH_WIDGET: &str = "archive_descriptor_path";
const ARCHIVE_PATH_BYTE_LIMIT: usize = 4_096;

pub(super) const fn mode_label(mode: Option<BackendMode>) -> &'static str {
    match mode {
        Some(BackendMode::LiveShadow) => "Development live shadow",
        Some(BackendMode::ArchiveReplay) => "Historical replay",
        Some(BackendMode::OfflineDemo) => "Authored demo",
        None => "Waiting for backend mode",
    }
}

pub(super) fn station_loss_status(ui: &mut Ui, health: Option<&Health>) {
    if let Some(health) = health
        && (health.known_loss_events > 0
            || health.discarded_batches > 0
            || health.failure_category.is_some())
    {
        let reason = match health.failure_category.as_deref() {
            Some(REGIONAL_JOURNAL_BYTE_LIMIT) => " · journal byte limit",
            Some(REGIONAL_JOURNAL_FREE_SPACE_RESERVE) => " · journal free-space reserve",
            Some(_) => " · failure",
            None => "",
        };
        theme::chip(
            ui,
            &format!(
                "Loss {} / discarded {}{reason}",
                health.known_loss_events, health.discarded_batches
            ),
            theme::Tone::Warn,
        );
    }
}

fn tool_destinations(ui: &mut Ui) -> Option<View> {
    View::all()
        .into_iter()
        .filter(|view| *view != View::Map)
        .find(|view| ui.button(view.label()).clicked())
}

impl Console {
    pub(super) fn operator_bar(&mut self, ctx: &egui::Context, replay_clock_stale: bool) {
        egui::TopBottomPanel::top("operator_commands")
            .frame(
                egui::Frame::NONE
                    .fill(theme::paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::symmetric(12, 5)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(APP_NAME);
                    ui.label(mode_label(self.backend.mode));
                    let (connection, tone) = self.link_summary();
                    theme::chip(ui, &connection, tone);
                    if let Some(feed) = self.projected.feed() {
                        use eew_backend::LinkState;
                        match feed.link_state {
                            LinkState::Lost => theme::chip(ui, "Input lost", theme::Tone::Fail),
                            LinkState::Reconnecting => {
                                theme::chip(ui, "Input reconnecting", theme::Tone::Warn);
                            }
                            LinkState::NotConfigured | LinkState::Connected => {}
                        }
                    }
                    station_loss_status(ui, self.projected.development_station_health());
                    if self.backend.mode == Some(BackendMode::LiveShadow) {
                        ui.label("Clock unqualified");
                    } else if let Some(position) = self.backend.position_s() {
                        let time = eew_viz::format::replay_clock(position);
                        ui.monospace(if replay_clock_stale {
                            format!("Last observed {time}")
                        } else {
                            time
                        });
                    }
                    ui.separator();
                    let focus_tools = ui.memory(|mem| mem.has_focus(View::Map.focus_id()));
                    let tools = ui.menu_button("Tools", |ui| {
                        if ui
                            .add_enabled(
                                self.backend.can_open_replay() && !self.requests.opening_session(),
                                egui::Button::new("Open archive…"),
                            )
                            .on_disabled_hover_text(
                                "Archive opening requires an available backend replay command.",
                            )
                            .clicked()
                        {
                            self.archive_open_visible = true;
                            ui.memory_mut(|memory| {
                                memory.request_focus(egui::Id::new(ARCHIVE_PATH_WIDGET))
                            });
                            ui.close();
                        }
                        if let Some(view) = tool_destinations(ui) {
                            self.view = view;
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .selectable_label(self.station_strip_visible, "Station dock")
                            .clicked()
                        {
                            self.station_strip_visible = !self.station_strip_visible;
                            ui.close();
                        }
                        if ui
                            .selectable_label(self.system_visible, "System status")
                            .clicked()
                        {
                            self.system_visible = !self.system_visible;
                            self.alert_details_visible = false;
                            ui.close();
                        }
                        if ui.button("Keyboard shortcuts").clicked() {
                            self.shortcuts_visible = !self.shortcuts_visible;
                            ui.close();
                        }
                    });
                    if focus_tools {
                        tools.response.request_focus();
                    }
                    if panels::side_column_toggle(ui, self.inspector_visible) {
                        self.inspector_visible = !self.inspector_visible;
                    }
                    if matches!(
                        self.backend.mode,
                        Some(BackendMode::ArchiveReplay | BackendMode::OfflineDemo)
                    ) {
                        ui.toggle_value(&mut self.replay_controls_visible, "Replay controls");
                    }
                });
            });
    }

    pub(super) fn archive_open_dialog(&mut self, ctx: &egui::Context) {
        let mut visible = self.archive_open_visible;
        let mut submit = false;
        egui::Window::new("Open archive")
            .open(&mut visible)
            .default_width(440.0)
            .show(ctx, |ui| {
                theme::note(
                    ui,
                    "The backend verifies the local descriptor and its files before switching sessions.",
                );
                let label = ui.label("Session descriptor path");
                ui.add(
                    egui::TextEdit::singleline(&mut self.archive_descriptor_path)
                        .id(egui::Id::new(ARCHIVE_PATH_WIDGET))
                        .char_limit(ARCHIVE_PATH_BYTE_LIMIT)
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(label.id);
                let can_submit = self.backend.can_open_replay()
                    && !self.requests.opening_session()
                    && !self.archive_descriptor_path.trim().is_empty()
                    && self.archive_descriptor_path.len() <= ARCHIVE_PATH_BYTE_LIMIT;
                submit = ui
                    .add_enabled(can_submit, egui::Button::new("Verify and open"))
                    .clicked();
            });
        if submit
            && self
                .requests
                .begin_archive_open(&self.backend, self.archive_descriptor_path.clone())
        {
            self.replay_controls_visible = true;
            visible = false;
        }
        self.archive_open_visible = visible;
    }

    pub(super) fn alert_details(&mut self, ctx: &egui::Context, replay_clock_stale: bool) {
        egui::Window::new("Alert details")
            .open(&mut self.alert_details_visible)
            .default_width(410.0)
            .max_height((ctx.content_rect().height() - 130.0).max(180.0))
            .vscroll(true)
            .show(ctx, |ui| {
                if !self.backend.connection.is_current() || replay_clock_stale {
                    theme::note(
                        ui,
                        "Showing last observed records. Current decision state is unavailable.",
                    );
                }
                let has_owner = !self.projected.decision_views().is_empty();
                if self.presentations.is_empty()
                    && let Some(terminal) = legacy_terminal(&self.backend)
                {
                    theme::section(ui, "Local decision preview");
                    ui.label(format!(
                        "{:?} · revision {}",
                        terminal.lifecycle, terminal.revision
                    ));
                    if let Some(reason) = &terminal.status_reason {
                        ui.label(reason);
                    }
                } else if (!has_owner || !self.presentations.is_empty())
                    && let Some(id) = panels::alerts(ui, &self.alerts, &self.presentations)
                {
                    self.alerts.acknowledge(&id);
                }
                if has_owner {
                    views::decision_details(ui, &self.projected, None);
                }
            });
    }
}

struct Summary {
    title: Cow<'static, str>,
    detail: Cow<'static, str>,
    attention: bool,
}

impl Summary {
    fn quiet() -> Self {
        Self {
            title: "No active alert".into(),
            detail: "Local delivery disabled".into(),
            attention: false,
        }
    }

    fn unavailable(reason: &'static str) -> Self {
        Self {
            title: "Decision state unavailable".into(),
            detail: reason.into(),
            attention: false,
        }
    }
}

fn summary(
    backend: &BackendView,
    projected: &Projected,
    presentations: &[Presentation],
    replay_clock_stale: bool,
    shareable_capture: bool,
) -> Summary {
    if shareable_capture {
        return Summary::unavailable("Decision data omitted from shareable capture");
    }
    if !backend.connection.is_current() || replay_clock_stale {
        return Summary::unavailable("Waiting for current backend state");
    }
    match projected.decision_views() {
        [owner] => {
            let view = &owner.view;
            if view.scope != DecisionViewScope::Admitted
                || view.storage_faulted
                || view.lease_clock_faulted
            {
                return Summary::unavailable("See recorded decision details");
            }
            // Within one admitted owner, show its newest active identity. If
            // none are active, the latest terminal record names its own state.
            if let Some(record) = owner.records.iter().max_by_key(|record| {
                (
                    !record.state.is_terminal(),
                    record.identity.decision_id.sequence,
                    record.identity.revision,
                )
            }) {
                return Summary {
                    title: format!("{:?} decision record", record.state).into(),
                    detail: format!(
                        "Revision {} · recorded expiry {} ns",
                        record.identity.revision,
                        record.expires_at_monotonic.nanos(),
                    )
                    .into(),
                    attention: !record.state.is_terminal(),
                };
            }
        }
        [] => {
            if backend
                .products
                .iter()
                .any(|product| product.payload_schema_version == DECISION_VIEW_SCHEMA)
            {
                return Summary::unavailable("See recorded decision details");
            }
        }
        _ => return Summary::unavailable("Multiple decision owners. See Details."),
    }
    if let Some(presentation) = presentations
        .iter()
        .max_by(|a, b| a.level.cmp(&b.level).then_with(|| a.id.cmp(&b.id)))
    {
        let expiry = backend
            .products
            .iter()
            .find(|p| p.product_id == presentation.id && p.revision == presentation.revision)
            .and_then(|p| p.expiry_utc);
        return Summary {
            title: "Local decision preview".into(),
            detail: match expiry {
                Some(time) => format!("Revision {} · expiry {time}", presentation.revision),
                None => format!(
                    "Revision {} · {}",
                    presentation.revision,
                    presentation.level.label()
                ),
            }
            .into(),
            attention: true,
        };
    }
    if let Some(terminal) = legacy_terminal(backend) {
        return Summary {
            title: format!("{:?} decision preview", terminal.lifecycle).into(),
            detail: format!("Revision {}", terminal.revision).into(),
            attention: false,
        };
    }
    if backend
        .products
        .iter()
        .any(|p| p.product_kind == ProductKind::ExperimentalDecision)
    {
        return Summary::unavailable("Decision preview unavailable");
    }
    Summary::quiet()
}

fn legacy_terminal(backend: &BackendView) -> Option<&ProductEnvelope> {
    backend
        .products
        .iter()
        .filter(|p| {
            p.product_kind == ProductKind::ExperimentalDecision
                && matches!(p.lifecycle, Lifecycle::Cancelled | Lifecycle::Expired)
        })
        .max_by(|a, b| {
            a.effective_utc
                .cmp(&b.effective_utc)
                .then_with(|| a.product_id.cmp(&b.product_id))
        })
}

/// One real button and one measured footprint for map label and pointer exclusion.
pub(super) fn map_card(
    ui: &mut Ui,
    map: egui::Rect,
    backend: &BackendView,
    projected: &Projected,
    presentations: &[Presentation],
    replay_clock_stale: bool,
    shareable_capture: bool,
) -> (egui::Rect, bool) {
    let summary = summary(
        backend,
        projected,
        presentations,
        replay_clock_stale,
        shareable_capture,
    );
    let width = map.width().clamp(1.0, 356.0);
    let card = egui::Area::new(ui.id().with("map-alert-card"))
        .fixed_pos(map.left_bottom())
        .pivot(egui::Align2::LEFT_BOTTOM)
        .constrain_to(map)
        .default_size(egui::vec2(width, 88.0))
        .fade_in(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(if summary.attention {
                    Color32::from_rgb(97, 56, 33)
                } else {
                    Color32::from_rgb(24, 54, 56)
                })
                .corner_radius(4)
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(rhythm::CONTROL_GAP, 4.0);
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.set_width((width - 24.0 - 78.0).max(100.0));
                            ui.label(
                                RichText::new(mode_label(backend.mode))
                                    .monospace()
                                    .size(11.0)
                                    .color(Color32::from_rgb(208, 226, 213)),
                            );
                            ui.label(
                                RichText::new(summary.title.as_ref())
                                    .strong()
                                    .size(18.0)
                                    .color(Color32::from_rgb(248, 246, 232)),
                            );
                            ui.label(
                                RichText::new(summary.detail.as_ref())
                                    .size(11.0)
                                    .color(Color32::from_rgb(208, 219, 209)),
                            );
                        });
                        ui.add_enabled(!shareable_capture, egui::Button::new("Details"))
                            .on_hover_text("Open local alert and decision details")
                            .clicked()
                    })
                    .inner
                })
                .inner
        });
    (card.response.rect, card.inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{a11y::tree_of, client::Connection, projection};

    #[test]
    fn operator_status_names_the_regional_journal_bound_and_clears_on_replacement() {
        for (category, expected) in [
            (
                Some(REGIONAL_JOURNAL_BYTE_LIMIT),
                Some("journal byte limit"),
            ),
            (
                Some(REGIONAL_JOURNAL_FREE_SPACE_RESERVE),
                Some("journal free-space reserve"),
            ),
            (Some("regional_station_processing"), Some(" · failure")),
            (None, None),
        ] {
            let mut health = projection::development_station_health_for_tests();
            health.payload["failure_category"] = serde_json::json!(category);
            health.payload["known_loss_events"] = serde_json::json!(0);
            health.payload["discarded_batches"] = serde_json::json!(0);
            let projected = Projected::from_envelopes(&[health]);
            assert!(projected.development_station_health().is_some());
            let tree =
                tree_of(|ui| station_loss_status(ui, projected.development_station_health()));
            let labels = tree
                .nodes
                .iter()
                .flat_map(|(_, node)| [node.label(), node.value()])
                .flatten()
                .collect::<Vec<_>>();
            let status = labels
                .iter()
                .find(|label| label.contains("Loss 0 / discarded 0"));
            assert_eq!(
                status.is_some(),
                expected.is_some(),
                "{category:?}: {labels:?}"
            );
            if let Some(expected) = expected {
                assert!(status.is_some_and(|status| status.ends_with(expected)));
            }
        }
    }

    #[test]
    fn card_uses_the_acknowledged_revision_and_withholds_it_on_an_incoherent_cut() {
        let mut backend = BackendView {
            connection: Connection::Compatible,
            mode: Some(BackendMode::OfflineDemo),
            ..Default::default()
        };
        assert_eq!(
            summary(&backend, &Projected::default(), &[], false, false).title,
            "No active alert"
        );

        backend.products = projection::decision_envelopes_for_tests(None).into();
        let active = Projected::from_envelopes(&backend.products);
        let record = &active.decision_views()[0].records[0];
        let card = summary(&backend, &active, &[], false, false);
        assert_eq!(card.title, "Active decision record");
        assert_eq!(
            card.detail,
            format!(
                "Revision {} · recorded expiry {} ns",
                record.identity.revision,
                record.expires_at_monotonic.nanos()
            )
        );
        assert!(card.attention);
        assert_eq!(
            summary(&backend, &active, &[], true, false).title,
            "Decision state unavailable"
        );
        assert_eq!(
            summary(&backend, &active, &[], false, true).detail,
            "Decision data omitted from shareable capture"
        );

        backend.connection = Connection::Resnapshotting;
        assert_eq!(
            summary(&backend, &active, &[], false, false).title,
            "Decision state unavailable"
        );

        backend.connection = Connection::Compatible;
        backend.mode = Some(BackendMode::LiveShadow);
        backend.products =
            projection::expired_decision_envelopes_for_tests(Some("upstream_closed")).into();
        let expired = Projected::from_envelopes(&backend.products);
        let card = summary(&backend, &expired, &[], false, false);
        assert_eq!(card.title, "Expired decision record");
        assert!(!card.attention);
    }

    #[test]
    fn card_stays_at_map_bottom_and_exposes_one_details_button() {
        let backend = BackendView {
            connection: Connection::Compatible,
            mode: Some(BackendMode::OfflineDemo),
            ..Default::default()
        };
        let mut placement = None;
        let tree = tree_of(|ui| {
            let map = egui::Rect::from_min_size(ui.min_rect().min, egui::vec2(520.0, 460.0));
            let (card, clicked) =
                map_card(ui, map, &backend, &Projected::default(), &[], false, false);
            assert!(!clicked);
            placement = Some((card, map));
        });
        let (card, map) = placement.expect("card layout");
        assert_eq!(card.left(), map.left());
        assert_eq!(card.bottom(), map.bottom());
        assert!(card.height() < 120.0 && card.width() <= 356.0, "{card:?}");
        let details: Vec<_> = tree
            .nodes
            .iter()
            .filter(|(_, node)| node.label() == Some("Details"))
            .collect();
        assert_eq!(details.len(), 1);
        assert_eq!(details[0].1.role(), accesskit::Role::Button);
        assert!(
            tree.nodes
                .iter()
                .any(|(_, node)| node.value() == Some("No active alert"))
        );
    }

    #[test]
    fn tools_exposes_existing_workspaces_as_accessible_buttons() {
        let tree = tree_of(|ui| {
            let _ = tool_destinations(ui);
        });
        for view in View::all().into_iter().filter(|view| *view != View::Map) {
            assert!(
                tree.nodes
                    .iter()
                    .any(|(_, node)| node.role() == accesskit::Role::Button
                        && node.label() == Some(view.label())),
                "{}",
                view.label()
            );
        }
    }
}
