//! Focused presentation of one original saved-site revision.

use super::{exact_field, heading, persistence_label, small};
use crate::{client::BackendView, projection::Projected, theme};
use eew_protocol::MonitoredSite;
use egui::Ui;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Overview,
    Arrivals,
    Motion,
    Policy,
    Review,
    Details,
}

impl Tab {
    pub(super) const fn all() -> [Self; 6] {
        [
            Self::Overview,
            Self::Arrivals,
            Self::Motion,
            Self::Policy,
            Self::Review,
            Self::Details,
        ]
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Arrivals => "Arrivals",
            Self::Motion => "Motion",
            Self::Policy => "Policy",
            Self::Review => "Review",
            Self::Details => "Details",
        }
    }
}

pub(super) fn panel(
    ui: &mut Ui,
    tab: &mut Tab,
    projected: &Projected,
    site: &MonitoredSite,
    backend: &BackendView,
    observe_arrivals: bool,
) -> Option<super::VisibleArrival> {
    ui.horizontal_wrapped(|ui| {
        for candidate in Tab::all() {
            ui.selectable_value(tab, candidate, candidate.label());
        }
    });
    theme::rule(ui);
    match tab {
        Tab::Overview => overview(ui, projected, site, backend),
        Tab::Arrivals => {
            return super::nominal_site_arrivals(ui, projected, site, backend, observe_arrivals);
        }
        Tab::Motion => {
            super::nominal_site_motion(ui, projected, site, backend);
            super::motion_envelopes(ui, projected, site, backend);
        }
        Tab::Policy => super::site_policy_preview(ui, projected, site, backend),
        Tab::Review => super::post_event_site_review(ui, projected, site),
        Tab::Details => {
            super::site_identity_fields(ui, site);
            super::field_references(ui, projected, site, backend);
        }
    }
    None
}

fn overview(ui: &mut Ui, projected: &Projected, site: &MonitoredSite, backend: &BackendView) {
    heading(ui, "Monitoring state");
    exact_field(
        ui,
        "Monitoring",
        if site.active { "active" } else { "inactive" },
    );
    exact_field(ui, "Connection", backend.connection.label());
    exact_field(ui, "Persistence", persistence_label(site.persistence));
    small(
        ui,
        "Source-clock accuracy and total uncertainty remain unknown. A current connection does not qualify either.",
    );

    heading(ui, "Conditional arrival references");
    if !backend.connection.is_current() {
        small(ui, "Values withheld: backend snapshot is not current.");
    } else if !site.active {
        small(ui, "Values withheld: site monitoring is inactive.");
    } else {
        let references = projected.site_arrivals_for(&site.site_id, site.revision, backend);
        if references.is_empty() {
            small(
                ui,
                "No matching current reference. Missing, expired or withheld data is unavailable, not zero.",
            );
        }
        for reference in references {
            exact_field(
                ui,
                "Original reference state",
                &format!("{:?}", reference.payload.state),
            );
            exact_field(
                ui,
                "Original source references",
                &reference.payload.parent_count.to_string(),
            );
        }
    }
    small(
        ui,
        "Open Arrivals for separate P/S model sensitivities and original clocks. These are conditional references, not calibrated coverage or a countdown.",
    );

    heading(ui, "Motion references");
    small(
        ui,
        "Open Motion for separate source scenarios and direct observed-motion envelopes, with original support, units and withholding reasons. A missing reference is unavailable, not zero.",
    );

    super::site_impact_statement(ui, projected, site);
    small(
        ui,
        "Policy contains recorded local previews; Review contains separate later outcomes. Neither sends a warning or enables protective action.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Connection;

    #[test]
    fn two_site_catalogue_labels_are_visible_in_the_workspace() {
        let fixture = crate::projection::bundled_with_site_for_tests();
        let template = crate::projection::bundled_envelopes_for_tests(40_000_000_000).remove(0);
        let envelopes: Vec<_> = ["First saved site", "Second saved site"]
            .into_iter()
            .enumerate()
            .map(|(i, label)| {
                let mut site = fixture.sites()[0].payload.clone();
                site.site_id = eew_protocol::OpaqueId::new("site", format!("site.local.{}", i + 1))
                    .expect("id");
                site.label = label.to_owned();
                let mut e = template.clone();
                e.product_id = eew_protocol::OpaqueId::new(
                    "product",
                    format!("authored.site.state.{}", i + 1),
                )
                .expect("id");
                e.product_kind = eew_protocol::ProductKind::MonitoredSiteState;
                e.payload_schema_version = eew_protocol::MONITORED_SITE_STATE_SCHEMA.to_owned();
                e.revision = site.revision;
                e.created_utc = site.updated_utc;
                e.effective_utc = site.updated_utc;
                e.expiry_utc = None;
                e.payload = serde_json::to_value(site).expect("site");
                e
            })
            .collect();
        let projected = Projected::from_envelopes(&envelopes);
        assert_eq!(projected.sites().len(), 2);
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        let mut state = super::super::State::default();
        let backend = BackendView {
            connection: Connection::Compatible,
            ..BackendView::default()
        };
        let now = eew_protocol::ProtocolTimestamp::parse("2026-08-24T12:00:00Z").expect("time");
        let mut shapes = Vec::new();
        for _ in 0..3 {
            shapes = ctx
                .run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1000.0, 700.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            assert!(
                                super::super::workspace(
                                    ui,
                                    &mut state,
                                    &projected,
                                    &backend,
                                    Ok(now)
                                )
                                .is_none()
                            );
                        });
                    },
                )
                .shapes;
        }
        for label in ["First saved site", "Second saved site"] {
            let painted = shapes
                .iter()
                .find_map(|shape| {
                    if let egui::epaint::Shape::Text(text) = &shape.shape {
                        text.galley
                            .job
                            .text
                            .contains(label)
                            .then_some((shape.clip_rect, text.visual_bounding_rect()))
                    } else {
                        None
                    }
                })
                .expect("catalogue label must be painted");
            assert!(
                painted.0.contains_rect(painted.1),
                "{label} clipped: {painted:?}"
            );
        }
    }

    #[test]
    fn selected_site_tabs_keep_actions_reachable_and_exact_location_in_details() {
        let projected = crate::projection::bundled_with_site_for_tests();
        let site_id = projected.sites()[0].payload.site_id.clone();
        let backend = BackendView {
            connection: Connection::Compatible,
            ..BackendView::default()
        };
        let now = eew_protocol::ProtocolTimestamp::parse("2026-08-24T12:00:00Z").expect("time");
        for (tab, dedicated) in Tab::all()
            .into_iter()
            .flat_map(|tab| [(tab, false), (tab, true)])
        {
            let mut state = super::super::State {
                selected_site_id: Some(site_id.clone()),
                detail_tab: tab,
                ..super::super::State::default()
            };
            let tree = crate::a11y::tree_of(|ui| {
                let outbound = if dedicated {
                    super::super::workspace(ui, &mut state, &projected, &backend, Ok(now))
                } else {
                    super::super::panel(ui, &mut state, &projected, &backend, Ok(now))
                };
                assert!(outbound.is_none());
            });
            let text = tree
                .nodes
                .iter()
                .flat_map(|(_, node)| [node.label(), node.value()])
                .flatten()
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase();
            for expected in [
                "private home",
                "edit site",
                "delete site",
                "overview",
                "arrivals",
                "motion",
                "policy",
                "review",
                "details",
            ] {
                assert!(text.contains(expected), "missing {expected} in {tab:?}");
            }
            if tab == Tab::Policy {
                assert!(text.contains("no recorded development policy preview is available"));
            }
            if tab == Tab::Details {
                assert!(text.contains("35.250000") && text.contains("-117.750000"));
            } else {
                assert!(
                    !text.contains("35.250000") && !text.contains("-117.750000"),
                    "exact location leaked into {tab:?}"
                );
            }
        }
    }

    #[test]
    fn disconnected_overview_reports_withholding_without_inventing_motion_or_arrivals() {
        let projected = crate::projection::bundled_with_site_for_tests();
        let site = &projected.sites()[0].payload;
        let backend = BackendView {
            connection: Connection::Disconnected {
                since: std::time::Instant::now(),
            },
            ..BackendView::default()
        };
        let tree = crate::a11y::tree_of(|ui| overview(ui, &projected, site, &backend));
        let text = tree
            .nodes
            .iter()
            .flat_map(|(_, node)| [node.label(), node.value()])
            .flatten()
            .collect::<Vec<_>>()
            .join("\n")
            .to_lowercase();
        for expected in [
            "values withheld",
            "not current",
            "unavailable",
            "not zero",
            "unknown",
            "not calibrated",
            "countdown",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(!text.contains("0.000") && !text.contains("35.250000"));
    }
}
