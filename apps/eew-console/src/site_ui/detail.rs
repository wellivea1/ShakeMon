//! Focused presentation of one original saved-site revision.

use super::{exact_field, heading, persistence_label, small};
use crate::{
    client::{BackendView, SitePublicationGuard},
    projection::Projected,
    theme,
};
use eew_backend::site::policy::{ConditionUnavailable, source_inspection::BoundAssessment};
use eew_domain::ContentHash;
use eew_protocol::{MonitoredSite, ProtocolTimestamp};
use egui::Ui;
use std::time::{Duration, Instant};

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
    source_policy_time: &mut SitePublicationGuard,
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
        Tab::Policy if backend.mode == Some(eew_protocol::BackendMode::LiveShadow) => {
            source_policy_inspection(ui, projected, site, backend, source_policy_time);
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

fn source_policy_inspection(
    ui: &mut Ui,
    projected: &Projected,
    site: &MonitoredSite,
    backend: &BackendView,
    time: &mut SitePublicationGuard,
) {
    let current = projected.source_inspection().filter(|view| {
        backend.connection.is_current()
            && site.active
            && site.site_id == view.original.site_id
            && site.revision == view.original.site_revision
            && backend.service_instance_id.as_deref()
                == Some(view.original.service_instance_id.as_str())
            && backend.stream_epoch.as_deref() == Some(view.original.stream_epoch.as_str())
    });
    let Some((view, original, remaining)) = current.and_then(|view| {
        let original = view.original.readback.as_ref()?;
        let remaining = source_inspection_remaining(
            backend,
            &view.bound,
            (
                view.original.service_instance_id.as_str(),
                original.cut.sha256,
            ),
            time,
            Instant::now(),
            crate::client::now_timestamp().ok(),
        )?;
        Some((view, original, remaining))
    }) else {
        small(
            ui,
            "There is no current source-based assessment for this location.",
        );
        return;
    };
    ui.ctx().request_repaint_after(remaining);
    heading(ui, "Conditional source assessment");
    source_assessment_outcome(ui, &view.bound);
    exact_field(ui, "Policy", &view.original.profile_id);
    exact_field(ui, "Policy SHA-256", &view.original.policy_sha256.to_hex());
    exact_field(
        ui,
        "Original assessment UTC",
        &ProtocolTimestamp::from_utc(view.bound.assessment.evaluated_at.utc.utc()).to_string(),
    );
    exact_field(
        ui,
        "Original assessment monotonic ns",
        &view
            .bound
            .assessment
            .evaluated_at
            .monotonic
            .nanos()
            .to_string(),
    );
    if let Some(lead) = view.bound.assessment.score.nominal_s_lead_s {
        exact_field(
            ui,
            "Modeled nominal S lead at evaluation",
            &format!("{lead:+.3} s"),
        );
    }
    exact_field(
        ui,
        "Parent cutoff UTC",
        &view.bound.parent_cutoff_utc.to_string(),
    );
    exact_field(
        ui,
        "Parent cutoff monotonic ns",
        &view.bound.parent_cutoff_monotonic.nanos().to_string(),
    );
    exact_field(
        ui,
        "Retained cut",
        &format!(
            "{} · {}",
            original.cut.ordinal,
            original.cut.sha256.to_hex()
        ),
    );
    exact_field(
        ui,
        "Retained acknowledged checkpoint head",
        &format!(
            "{} · {}",
            original.cut.acknowledged_head.sequence,
            original.cut.acknowledged_head.commit_sha256.to_hex(),
        ),
    );
    for ((name, parent), revision) in ["Forecast", "Site arrival", "Source", "Hypothesis"]
        .into_iter()
        .zip(&original.original.lineage)
        .zip(view.bound.parent_revisions)
    {
        if let Some(pin) = parent.sha256 {
            exact_field(
                ui,
                name,
                &format!("{} · revision {} · {}", parent.id, revision, pin),
            );
        }
    }
    small(
        ui,
        "Experimental inspection. The service attests to the retained cut and checkpoint. Host clocks are unqualified. Warning and protective action are disabled.",
    );
}

fn source_assessment_outcome(ui: &mut Ui, bound: &BoundAssessment) {
    let score = &bound.assessment.score;
    if let (Some(value), Some((monotonic, utc))) = (score.value, bound.assessment_cutoff) {
        exact_field(ui, "Result", "Conditional model score available");
        exact_field(
            ui,
            "Exceedance score",
            &format!("{value:.6e} · {}", score.units),
        );
        exact_field(ui, "Original assessment lease UTC", &utc.to_string());
        exact_field(
            ui,
            "Original assessment lease monotonic ns",
            &monotonic.nanos().to_string(),
        );
        small(
            ui,
            "The score includes the model's aleatory uncertainty. Total uncertainty is unknown.",
        );
    } else {
        let result = match score.unavailable {
            Some(ConditionUnavailable::NominalLeadRequirementNotMet) => {
                "Modeled S lead requirement not met"
            }
            _ => "Source prediction unavailable",
        };
        exact_field(ui, "Result", result);
        exact_field(ui, "Score / assessment lease", "Unavailable / none");
    }
}

fn source_inspection_remaining(
    backend: &BackendView,
    bound: &BoundAssessment,
    scope: (&str, ContentHash),
    guard: &mut SitePublicationGuard,
    now: Instant,
    wall: Option<ProtocolTimestamp>,
) -> Option<Duration> {
    let observed = guard.preserve(
        Some(scope),
        wall,
        backend.site_publication_time_at(now, wall),
    )?;
    let evaluated = bound.assessment.evaluated_at;
    if observed.utc_nanos < evaluated.utc.utc().unix_nanos() {
        return None;
    }
    let (monotonic_cutoff, utc_cutoff) = bound.display_cutoffs();
    backend
        .site_publication_remaining(
            Some(observed),
            evaluated.monotonic,
            monotonic_cutoff,
            utc_cutoff.unix_nanos(),
        )
        .ok()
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
        small(
            ui,
            "Values are hidden because the service data is out of date.",
        );
    } else if !site.active {
        small(
            ui,
            "Values are hidden while monitoring for this location is off.",
        );
    } else {
        let references = projected.site_arrivals_for(&site.site_id, site.revision, backend);
        if references.is_empty() {
            small(
                ui,
                "There are no current values for this location. A blank value means data is unavailable.",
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
        "Policy shows available development assessments or recorded previews. Review shows separate later outcomes.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Connection;

    #[test]
    fn live_policy_tab_withholds_an_absent_conditional_assessment()
    -> Result<(), Box<dyn std::error::Error>> {
        let projected = crate::projection::bundled_with_site_for_tests();
        let sites = projected.sites();
        let site = &sites.first().ok_or("authored site")?.payload;
        let backend = BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            connection: Connection::Compatible,
            ..BackendView::default()
        };
        let text = crate::a11y::tree_of(|ui| {
            let _rendered = panel(
                ui,
                &mut Tab::Policy,
                &projected,
                site,
                &backend,
                false,
                &mut SitePublicationGuard::default(),
            );
        })
        .nodes
        .into_iter()
        .flat_map(|(_, node)| {
            [
                node.label().map(str::to_owned),
                node.value().map(str::to_owned),
            ]
        })
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
        assert!(
            text.contains("There is no current source-based assessment"),
            "{text}"
        );
        assert!(!text.contains("Score / assessment lease"), "{text}");
        assert!(
            !text.contains("recorded development policy preview"),
            "{text}"
        );
        Ok(())
    }

    #[test]
    fn conditional_source_inspection_spends_transit_and_original_cutoffs()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_backend::site::policy::{
            HOST_SOURCE_ASSESSMENT_SCHEMA, HostSourceAssessment, PolicyScore,
        };
        use eew_core::{Clock, DecisionTargetRef, ManualClock};
        use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
        use eew_protocol::{BackendPublication, MessageTransitTiming, OpaqueId, Sha256Hex};

        let reference = ProtocolTimestamp::parse("2026-08-24T12:00:00Z")?;
        let utc = |offset: i64| {
            UtcTimestamp::from_unix_nanos(reference.unix_nanos() + offset)
                .map(ProtocolTimestamp::from_utc)
        };
        let stamp = MonotonicTimestamp::from_nanos;
        let clock = ManualClock::new(
            ServerReceiptTimestamp::new(reference.utc()),
            stamp(1_050_000_000),
        );
        let digest = ContentHash::from_bytes([7; 32]);
        let pin = Sha256Hex::from_content_hash(digest);
        let mut bound = BoundAssessment {
            assessment: HostSourceAssessment {
                schema_version: HOST_SOURCE_ASSESSMENT_SCHEMA.into(),
                evaluated_at: clock.now()?,
                policy_sha256: digest,
                target: DecisionTargetRef {
                    identity_sha256: digest,
                    snapshot_sha256: digest,
                },
                forecast_envelope_sha256: pin,
                arrival_envelope_sha256: pin,
                source_envelope_sha256: Some(pin),
                score: PolicyScore {
                    value: None,
                    units: "conditional model aleatory probability".into(),
                    source_model_median_si: None,
                    source_model_aleatory_sigma_ln: None,
                    nominal_s_lead_s: None,
                    total_uncertainty_known: false,
                    physically_unwarnable: None,
                    unavailable: Some(ConditionUnavailable::SourcePredictionUnavailable),
                },
                valid_until_monotonic: None,
                valid_until_utc_nanos: None,
                warning_capability: false,
            },
            parent_revisions: [eew_protocol::Revision::FIRST; 4],
            parent_cutoff_monotonic: stamp(1_500_000_000),
            parent_cutoff_utc: utc(600_000_000)?,
            assessment_cutoff: None,
        };
        let outcome_labels = |bound: &BoundAssessment| {
            crate::a11y::tree_of(|ui| source_assessment_outcome(ui, bound))
                .nodes
                .into_iter()
                .flat_map(|(_, node)| {
                    [
                        node.label().map(str::to_owned),
                        node.value().map(str::to_owned),
                    ]
                })
                .flatten()
                .collect::<Vec<_>>()
        };
        let refusal = outcome_labels(&bound);
        assert!(
            refusal
                .iter()
                .any(|label| label == "Source prediction unavailable"),
            "{refusal:?}"
        );
        bound.assessment.score.unavailable =
            Some(ConditionUnavailable::NominalLeadRequirementNotMet);
        bound.assessment.score.source_model_median_si = Some(0.653_217_071);
        bound.assessment.score.source_model_aleatory_sigma_ln = Some(0.564);
        bound.assessment.score.nominal_s_lead_s = Some(-3.170_786_286);
        let late = outcome_labels(&bound);
        for expected in ["Modeled S lead requirement not met", "Unavailable / none"] {
            assert!(late.iter().any(|label| label == expected), "{late:?}");
        }
        assert!(
            late.iter().all(|label| !matches!(
                label.as_str(),
                "Source prediction unavailable"
                    | "Exceedance score"
                    | "Original assessment lease UTC"
            )),
            "{late:?}"
        );
        let start = Instant::now();
        let writer = BackendPublication::host_unqualified(reference, stamp(1_100_000_000));
        let transit = MessageTransitTiming::current_with_publication(
            OpaqueId::new("fixture", "conditional.site.publication")?,
            reference,
            &writer,
            utc(100_000_000)?,
        )?;
        let mut backend = BackendView {
            latest_message_transit: Some(transit),
            latest_publication_monotonic: Some(writer.at_monotonic),
            site_publication_clock: Some(crate::client::SitePublicationClock {
                hello_started_at: start,
                first_writer_nanos: 1_000_000_000,
            }),
            publication_received_at: start + Duration::from_millis(150),
            ..BackendView::default()
        };
        let scope = ("conditional.service", digest);
        let fresh_wall = Some(utc(100_000_000)?);
        let mut guard = SitePublicationGuard::default();
        let at = |backend: &BackendView,
                  bound: &BoundAssessment,
                  guard: &mut SitePublicationGuard,
                  wall| {
            source_inspection_remaining(
                backend,
                bound,
                scope,
                guard,
                backend.publication_received_at,
                wall,
            )
        };
        assert_eq!(
            at(&backend, &bound, &mut guard, fresh_wall),
            Some(Duration::from_millis(350))
        );

        // A forward wall step spends the original UTC cap at receipt.
        assert_eq!(
            at(&backend, &bound, &mut guard, Some(bound.parent_cutoff_utc)),
            None
        );
        assert_eq!(at(&backend, &bound, &mut guard, fresh_wall), None);

        // A delayed first receipt also spends the monotonic cap. Arrival-time
        // stamping alone still sees the old writer stamp at delivery.
        backend.publication_received_at = start + Duration::from_millis(500);
        guard = SitePublicationGuard::default();
        assert_eq!(
            backend.publication_monotonic_at(backend.publication_received_at),
            Some(1_100_000_000)
        );
        assert_eq!(at(&backend, &bound, &mut guard, fresh_wall), None);

        bound.parent_cutoff_monotonic = stamp(3_500_000_000);
        bound.parent_cutoff_utc = utc(4_000_000_000)?;
        assert_eq!(
            at(&backend, &bound, &mut guard, fresh_wall),
            Some(Duration::from_millis(600))
        );
        backend.publication_received_at = start + Duration::from_millis(1_100);
        assert_eq!(at(&backend, &bound, &mut guard, fresh_wall), None);

        backend.publication_received_at = start + Duration::from_millis(150);
        let lease_utc = utc(350_000_000)?;
        let lease_monotonic = stamp(1_300_000_000);
        bound.assessment.score.value = Some(0.75);
        bound.assessment.score.unavailable = None;
        bound.assessment.valid_until_monotonic = Some(lease_monotonic);
        bound.assessment.valid_until_utc_nanos = Some(lease_utc.unix_nanos());
        bound.assessment_cutoff = Some((lease_monotonic, lease_utc));
        let scored = outcome_labels(&bound);
        for expected in [
            "7.500000e-1 · conditional model aleatory probability",
            "1300000000",
            &lease_utc.to_string(),
        ] {
            assert!(scored.iter().any(|label| label == expected), "{scored:?}");
        }
        guard = SitePublicationGuard::default();
        assert_eq!(
            at(&backend, &bound, &mut guard, fresh_wall),
            Some(Duration::from_millis(150))
        );
        assert_eq!(
            at(&backend, &bound, &mut guard, Some(utc(350_000_000)?)),
            None
        );
        assert_eq!(at(&backend, &bound, &mut guard, fresh_wall), None);
        Ok(())
    }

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
            "values are hidden",
            "service data is out of date",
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
