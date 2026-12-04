//! Accessibility coverage for the console chrome, `planning/14` section 10.
//!
//! Section 10 requires AccessKit coverage for chrome widgets and requires the
//! inspector to be the map's complete textual equivalent. Both were previously
//! *claimed*: `eframe` was built with the `accesskit` feature and the inspector
//! model was tested, but nothing checked that the widgets on screen actually
//! reach the accessibility tree.
//!
//! They do not by default. An egui widget's accessible name comes from its
//! label, and two parts of this console had none:
//!
//! - the nine layer rows drew their name beside an *unlabelled* checkbox, so
//!   each announced as "checkbox" with nothing to identify it;
//! - the navigation rail is drawn with the painter, which emits no node at all,
//!   so four destinations were invisible to assistive technology while looking
//!   entirely correct on screen.
//!
//! Both are fixed, and this module is why the fix stays: it runs the real panel
//! code in a headless [`egui::Context`] with AccessKit enabled and reads the
//! tree that comes out. A widget that loses its name fails the build.

/// Builds an accessibility tree by running `contents` in a headless context.
///
/// The context installs the same bundled fonts and theme the binary uses;
/// without the fonts egui has no font data at all and nothing lays out.
///
/// Two passes, and therefore `FnMut`: egui allocates widget ids and sizes on the
/// first frame and reports a settled tree on the second, so a single-pass
/// harness under-reports and would make a present widget look missing.
#[cfg(test)]
pub(crate) fn tree_of(mut contents: impl FnMut(&mut egui::Ui)) -> accesskit::TreeUpdate {
    let ctx = egui::Context::default();
    crate::install_fonts(&ctx);
    crate::apply_theme(&ctx);
    ctx.enable_accesskit();

    let mut update = None;
    for _ in 0..2 {
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.set_min_size(HARNESS_SIZE);
                contents(ui);
            });
        });
        if let Some(tree) = output.platform_output.accesskit_update {
            update = Some(tree);
        }
    }
    update.expect("a context with accesskit enabled must produce a tree")
}

/// Minimum size the harness gives its panel.
///
/// Large enough that no control is dropped for want of room, which would make a
/// cramped layout look like a naming defect.
#[cfg(test)]
const HARNESS_SIZE: egui::Vec2 = egui::vec2(1200.0, 800.0);

#[cfg(test)]
mod tests {
    #[test]
    fn compact_rail_retains_failures_and_track_absence_without_expanding_hashes() {
        let health = crate::projection::development_station_health_for_tests();
        let backend = crate::client::BackendView {
            connection: crate::client::Connection::Compatible,
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            products: vec![health].into(),
            authentication_sha256: Some(eew_protocol::Sha256Hex::parse(&"a".repeat(64)).unwrap()),
            ..Default::default()
        };
        let projected =
            crate::projection::Projected::from_backend(&backend, std::time::Instant::now());
        let text = readable(&super::tree_of(|ui| {
            crate::panels::status_rail(ui, &backend, &projected)
        }));
        for expected in [
            "independent tracks",
            "counts are displayed original products",
            "display leases",
            "station_output_capacity",
            "host utc and source timing unverified",
            "connection identities",
            "processing and product details",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        assert!(!text.contains(&"a".repeat(64)));
        assert!(!text.contains("science pipeline"));
    }

    #[test]
    fn the_status_rail_exposes_the_refusal_that_kept_the_backend_unavailable() {
        use crate::client::{BackendView, Connection};

        let pin = crate::backend_trust_arguments(
            ["--trusted-backend-key", "malformed-pin"]
                .into_iter()
                .map(str::to_owned),
        )
        .expect_err("malformed public key refused");
        let version = "The peer selected an unsupported protocol version.";
        for (connection, failure, earlier_error) in [
            (
                Connection::BackendFailed {
                    detail: pin.clone(),
                },
                pin.as_str(),
                None,
            ),
            (
                Connection::Incompatible {
                    detail: version.to_owned(),
                },
                version,
                Some("an earlier command error".to_owned()),
            ),
        ] {
            let label = connection.label().to_lowercase();
            let backend = BackendView {
                connection,
                last_command_error: earlier_error,
                ..BackendView::default()
            };
            let projected = crate::projection::Projected::default();
            let text = readable(&super::tree_of(|ui| {
                crate::panels::status_rail(ui, &backend, &projected);
            }));
            assert!(text.contains(&label), "{text}");
            assert!(text.contains(&failure.to_lowercase()), "{text}");
            assert!(!text.contains("an earlier command error"), "{text}");
            assert!(!text.contains("malformed-pin"), "{text}");
        }
    }

    #[test]
    fn replay_timeline_requires_a_backend_position_and_mode_correct_bounds() {
        use crate::client::{BackendView, Connection};
        use eew_protocol::{BackendMode, ClockRunState, ClockState, ProtocolTimestamp, Rate};

        let observe = |backend: &BackendView, session: Option<&serde_json::Value>| {
            let tree = super::tree_of(|ui| {
                crate::replay_timeline(
                    ui,
                    backend,
                    session,
                    false,
                    !backend.connection.is_current(),
                );
            });
            let slider = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == accesskit::Role::Slider)
                .and_then(|(_, node)| node.numeric_value());
            (readable(&tree), slider)
        };
        let mut backend = BackendView::default();
        let (text, slider) = observe(&backend, None);
        assert!(text.contains("replay state unavailable"));
        assert!(!text.contains("t+00.00") && !text.contains("bundled"));
        assert_eq!(slider, None);

        backend.mode = Some(BackendMode::OfflineDemo);
        backend.connection = Connection::Compatible;
        let (text, slider) = observe(&backend, None);
        assert!(text.contains("replay position unavailable"));
        assert!(!text.contains("t+00.00") && !text.contains("bundled"));
        assert_eq!(slider, None);

        backend.clock = Some(ClockState {
            state: ClockRunState::Paused,
            observed_at_utc: ProtocolTimestamp::parse("2026-08-19T06:00:00Z").expect("clock"),
            data_time_utc: None,
            replay_position_ns: Some(0),
            clock_uncertainty_ns: 0,
            rate: Rate::ORIGINAL,
        });
        let (text, slider) = observe(&backend, None);
        assert!(text.contains("t+00.00") && text.contains("bundled deterministic scenario"));
        assert_eq!(slider, Some(0.0));

        backend.mode = Some(BackendMode::ArchiveReplay);
        let (text, slider) = observe(&backend, None);
        assert!(text.contains("replay duration unavailable"));
        assert!(!text.contains("bundled"));
        assert_eq!(slider, None);
        let archive = serde_json::json!({
            "session_id": "fixture-archive",
            "evidence_class": "authored",
            "start_unix_nanos": 0,
            "end_exclusive_unix_nanos": 30_000_000_000_i64
        });
        backend.connection = Connection::Disconnected {
            since: std::time::Instant::now(),
        };
        let (text, slider) = observe(&backend, Some(&archive));
        assert!(text.contains("last observed") && text.contains("fixture-archive"));
        assert!(text.contains("of 30 s") && !text.contains("bundled"));
        assert_eq!(slider, Some(0.0));
    }

    #[test]
    fn live_lineage_and_pipeline_cannot_claim_a_bundled_replay() {
        let backend = crate::client::BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            connection: crate::client::Connection::Compatible,
            products: vec![crate::projection::development_station_health_for_tests()].into(),
            ..Default::default()
        };
        let projected =
            crate::projection::Projected::from_backend(&backend, std::time::Instant::now());
        let tree = super::tree_of(|ui| {
            crate::views::provenance(ui, &projected);
            crate::panels::status_rail(ui, &backend, &projected);
        });
        let text = readable(&tree);
        for expected in [
            "experimental live monitoring",
            "no replay clock or countdown",
            "unqualified",
            "display leases",
            "observations",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        for forbidden in [
            "bundled fixture",
            "synthetic attenuation",
            "no historical session",
        ] {
            assert!(!text.contains(forbidden), "false mode claim {forbidden}");
        }
    }
    use super::{HARNESS_SIZE, tree_of};

    #[test]
    fn historical_response_profile_and_component_refusal_reach_operator_status() {
        for (profile, source, observed, frames, corrected, expected, native_reason) in [
            (
                "compensated_anchor_v5_development",
                "FDSN:CI_PDR__H_H_Z",
                240_u64,
                0_u64,
                0_u64,
                [
                    "compensated development (/5)",
                    "no registered correction candidate passed",
                ],
                serde_json::json!({
                    "reason": "bounded_full_response_rejected",
                    "detail": {"rejection":"no_registered_candidate"},
                }),
            ),
            (
                "nyquist_regularized_v6_development",
                "FDSN:CI_LAF__H_H_Z",
                241,
                240,
                241,
                [
                    "nyquist-regularized development (/6)",
                    "241 corrected / 0 withheld",
                ],
                serde_json::Value::Null,
            ),
            (
                "nyquist_regularized_v6_development",
                "FDSN:CI_RPV__H_H_E",
                240,
                0,
                0,
                [
                    "nyquist-regularized development (/6)",
                    "stage 1 · unsupported root cardinality (2 zeros, 5 poles)",
                ],
                serde_json::json!({
                    "reason":"unsupported_root_cardinality", "stage_number":1,
                    "zero_count":2, "pole_count":5,
                }),
            ),
            (
                "rpv_phase_slope_development",
                "FDSN:CI_RPV__H_H_E",
                240,
                0,
                0,
                [
                    "rpv phase-slope (experimental)",
                    "outside registered rpv phase slope response",
                ],
                serde_json::json!({"reason":"outside_registered_rpv_phase_slope_response"}),
            ),
            (
                "pdr_fixed_development",
                "FDSN:CI_PDR__H_H_Z",
                240,
                210,
                240,
                [
                    "pdr fixed response (experimental)",
                    "disabled for this response profile",
                ],
                serde_json::Value::Null,
            ),
        ] {
            let withheld = observed - corrected;
            let reasons = if native_reason.is_null() {
                Vec::new()
            } else {
                vec![serde_json::json!({"native_reason": native_reason, "windows": withheld})]
            };
            let mut session = crate::projection::development_station_health_for_tests();
            session.product_kind = eew_protocol::ProductKind::HistoricalSession;
            session.payload_schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA.to_owned();
            session.payload = serde_json::json!({"scientific_run":{
                "station_processing": profile,
                "scientific_path_available": true,
                "frames_consumed": observed,
                "frames_available": frames,
                "response_correction_status": {"components": {(source): {
                    "corrected_windows": corrected, "withheld_windows": withheld, "reasons": reasons,
                }}},
            }});
            let projected = crate::projection::Projected::from_envelopes(&[session]);
            let text = readable(&tree_of(|ui| {
                crate::panels::status_details(
                    ui,
                    &crate::client::BackendView::default(),
                    &projected,
                )
            }));
            for label in [
                "historical sample clock",
                "canonical frames available",
                "original raw counts",
                &source.to_ascii_lowercase(),
                expected[0],
                expected[1],
            ] {
                assert!(text.contains(label), "missing {label}: {text}");
            }
        }
    }

    #[test]
    fn development_station_health_and_clock_limits_reach_accessibility_tree() {
        let health = crate::projection::development_station_health_for_tests();
        let mut feed = eew_backend::FeedHealth::bundled();
        feed.source_kind = eew_backend::SourceKind::LiveStream;
        feed.clock_quality = eew_backend::ClockQuality::HostUnqualified;
        feed.link_state = eew_backend::LinkState::Lost;
        feed.newest_data_utc = Some("2026-08-20T00:00:00Z".to_owned());
        let feed = eew_backend::scenario::feed_envelope(
            &health.producer,
            health.created_utc,
            eew_protocol::Revision::FIRST,
            &feed,
        )
        .expect("feed");
        let projected = crate::projection::Projected::from_envelopes(&[health, feed]);
        let update = tree_of(|ui| {
            crate::panels::status_details(ui, &crate::client::BackendView::default(), &projected)
        });
        let text = readable(&update);
        for expected in [
            "finite capture finished",
            "supported frames",
            "known loss events",
            "discarded batches",
            "station_output_capacity",
            "unqualified",
            "not measured",
            "warning delivery remains disabled",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(!text.contains("0.0 s old"));
    }

    #[test]
    fn live_motion_counters_and_limits_reach_accessibility_tree() {
        let mut health = crate::projection::development_station_health_for_tests();
        health.payload_schema_version = eew_backend::live_station::view::MOTION_SCHEMA.to_owned();
        health.payload["schema_version"] =
            serde_json::json!(eew_backend::live_station::view::MOTION_SCHEMA);
        health.payload["motion"] = serde_json::json!({"configuration_sha256":"3".repeat(64),"windows":12,"pga_available":12,"pgv_available":0,"expiry_products":2,"conversion_resets":3});
        let mut feed = eew_backend::FeedHealth::bundled();
        feed.clock_quality = eew_backend::ClockQuality::HostUnqualified;
        let feed = eew_backend::scenario::feed_envelope(
            &health.producer,
            health.created_utc,
            eew_protocol::Revision::FIRST,
            &feed,
        )
        .expect("feed");
        let projected = crate::projection::Projected::from_envelopes(&[health, feed]);
        let text = readable(&tree_of(|ui| {
            crate::panels::status_details(ui, &crate::client::BackendView::default(), &projected)
        }));
        for expected in [
            "independent motion windows",
            "pga / pgv supported windows",
            "motion withdrawals",
            "unknown calibrated uncertainty",
            "source-clock accuracy",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
    }
    use crate::{
        client::{BackendView, Connection},
        panels::{self, Transport},
        projection::{Projected, bundled_for_tests, bundled_with_site_for_tests},
        scene, site_ui,
        views::{self, View},
        waveform_view,
    };
    use eew_viz::{
        inspect::Hold,
        layers::{Layer, LayerSet},
        layout::chrome,
        legend::{self, Surface},
        ramp::Measure,
    };

    /// Every node's *name*, whatever its role.
    ///
    /// A control's accessible name is its `label`. Static text is not named:
    /// egui puts a label's content in the node's `value` instead, so the two
    /// are read separately — see [`readable`].
    fn labels(update: &accesskit::TreeUpdate) -> Vec<String> {
        update
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label().map(str::to_owned))
            .collect()
    }

    /// Everything a screen reader could read out of a tree: names and content.
    ///
    /// Lower-cased, because section headers are displayed in caps (§4) and the
    /// caps reach the tree verbatim. That is a real, if minor, limitation —
    /// some screen readers spell out runs of capitals — but the information is
    /// present, and the alternative would be a second copy of every heading
    /// maintained only for the tree. Recorded in `planning/14` §10.
    fn readable(update: &accesskit::TreeUpdate) -> String {
        update
            .nodes
            .iter()
            .flat_map(|(_, node)| {
                [
                    node.label().map(str::to_owned),
                    node.value().map(str::to_owned),
                ]
            })
            .flatten()
            .collect::<Vec<String>>()
            .join(
                "
",
            )
            .to_lowercase()
    }

    #[test]
    fn acknowledged_lifecycle_state_and_qualification_reach_accessibility_tree() {
        let projected = crate::projection::lifecycle_for_tests();
        let update = tree_of(|ui| views::lifecycle_details(ui, &projected));
        let text = readable(&update);
        for expected in [
            "event lifecycle",
            "no source solution is available",
            "host utc",
            "unverified",
            "event 1",
            "revision 1",
            "tentative",
            "expiry",
            "clock epoch",
            "acknowledged commit",
            "evidence",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(projected.hypocenter().is_none());
        assert_eq!(projected.lifecycle_views().len(), 1);
        assert_eq!(projected.lifecycle_views()[0].rows[0].event_sequence, 1);
    }

    #[test]
    fn acknowledged_decision_state_provenance_and_limits_reach_accessibility_tree() {
        let projected = crate::projection::Projected::from_envelopes(
            &crate::projection::decision_envelopes_for_tests(None),
        );
        let update = tree_of(|ui| views::decision_details(ui, &projected, None));
        let text = readable(&update);
        for expected in [
            "local decision lifecycle",
            "alert rules",
            "no live notifications or countdown",
            "unverified",
            "host utc",
            "decision 1",
            "revision 1",
            "active",
            "issue",
            "policy ordinal",
            "evaluation",
            "target",
            "snapshot",
            "expiry",
            "clock epoch",
            "acknowledged commit",
            "evidence",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(projected.hypocenter().is_none());
        assert_eq!(
            projected.decision_views()[0].records[0]
                .identity
                .decision_id
                .sequence,
            1
        );
    }

    #[test]
    fn decision_screenshot_collects_only_revision_summaries_inside_the_ui_clip() {
        let projected = crate::projection::Projected::from_envelopes(
            &crate::projection::decision_envelopes_for_tests(None),
        );
        let original = &projected.decision_views()[0];
        let mut rows = Vec::new();
        drop(tree_of(|ui| {
            rows.clear();
            views::decision_details(ui, &projected, Some(&mut rows));
        }));
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["identity"],
            serde_json::json!(original.records[0].identity)
        );
        assert_eq!(
            rows[0]["acknowledged_head"],
            serde_json::json!(original.view.acknowledged_head)
        );
        assert_eq!(
            rows[0]["evaluation_sha256"],
            serde_json::json!(original.records[0].basis.evaluation_sha256)
        );
        rows.clear();
        drop(tree_of(|ui| {
            ui.set_clip_rect(egui::Rect::NOTHING);
            views::decision_details(ui, &projected, Some(&mut rows));
        }));
        assert!(rows.is_empty());
    }

    #[test]
    fn the_final_regional_cut_reports_its_disposition_accessibly() {
        for (reason, expected) in [
            ("upstream_closed", "confirmed upstream closure"),
            ("upstream_lost", "recorded upstream loss"),
            (
                eew_backend::decision::REGIONAL_CLOCK_RECOVERY_REASON,
                "retired the earlier clock epoch",
            ),
        ] {
            let projected = crate::projection::Projected::from_envelopes(
                &crate::projection::decision_envelopes_for_tests(Some(reason)),
            );
            let update = tree_of(|ui| views::decision_details(ui, &projected, None));
            let text = readable(&update);
            assert!(text.contains("final regional decision cut"), "{text}");
            assert!(text.contains(expected), "{text}");
            assert!(
                text.contains("no live notifications or countdown"),
                "{text}"
            );
        }
    }

    #[test]
    fn events_history_exposes_original_event_linked_terminals_only() {
        let events = |projected: &Projected, allow_private_history| {
            readable(&super::tree_of(|ui| {
                let history = ui.make_persistent_id("event records");
                ui.data_mut(|data| data.insert_temp(history, 2_usize));
                assert!(
                    crate::event_view::show(ui, projected, false, allow_private_history).is_none()
                );
            }))
        };
        let project = |products: Vec<_>| {
            let backend = BackendView {
                connection: Connection::Compatible,
                mode: Some(eew_protocol::BackendMode::LiveShadow),
                products: products.into(),
                ..Default::default()
            };
            Projected::from_backend(&backend, std::time::Instant::now())
        };
        let linked = project(crate::projection::source_linked_terminal_envelopes_for_tests());
        assert_eq!(linked.decision_views()[0].records.len(), 3);
        assert!(linked.hypocenter().is_none() && linked.grid().is_none());
        let text = events(&linked, true);
        for expected in [
            "event-linked decision history".to_owned(),
            "these records show alert history".to_owned(),
            "no live notifications or countdown".to_owned(),
            "final regional decision cut".to_owned(),
            "decision 1 / revision 2 — cancelled (cancel)".to_owned(),
            "decision 2 / revision 2 — expired (expire)".to_owned(),
            format!(
                "event reference authority {}; event 17 / revision 3",
                "21".repeat(32)
            ),
            format!(
                "event reference authority {}; event 8 / revision 4",
                "22".repeat(32)
            ),
        ] {
            assert!(text.contains(&expected), "missing {expected}: {text}");
        }
        assert!(!text.contains("decision 3 / revision"), "{text}");
        assert!(
            !text.contains("no withdrawn, withheld or acknowledged"),
            "{text}"
        );

        let eventless = project(crate::projection::expired_decision_envelopes_for_tests(
            Some("upstream_closed"),
        ));
        assert_eq!(eventless.decision_views()[0].records.len(), 1);
        for hidden in [events(&eventless, true), events(&linked, false)] {
            assert!(
                hidden.contains("no withdrawn, withheld or acknowledged"),
                "{hidden}"
            );
            assert!(
                !hidden.contains("event-linked decision history"),
                "{hidden}"
            );
            assert!(!hidden.contains("decision 1 / revision"), "{hidden}");
        }
    }

    /// Nodes of an interactive role, as `(role, label)`.
    fn controls(update: &accesskit::TreeUpdate) -> Vec<(accesskit::Role, String)> {
        update
            .nodes
            .iter()
            .filter(|(_, node)| {
                matches!(
                    node.role(),
                    accesskit::Role::Button
                        | accesskit::Role::CheckBox
                        | accesskit::Role::Slider
                        | accesskit::Role::RadioButton
                )
            })
            .map(|(_, node)| {
                (
                    node.role(),
                    node.label().map(str::to_owned).unwrap_or_default(),
                )
            })
            .collect()
    }

    fn waveform_tree_at_scale(
        scale: f32,
        viewport: &eew_backend::WaveformViewport,
        markers: &waveform_view::MarkerProjection,
        cursor_unix_nanos: i64,
    ) -> accesskit::TreeUpdate {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        ctx.set_pixels_per_point(scale);
        let mut selected = None;
        let mut update = None;
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(HARNESS_SIZE);
                    let available = ui.available_rect_before_wrap();
                    let _focused = waveform_view::interact_lanes(
                        ui,
                        available,
                        &[waveform_view::Trace {
                            canonical_source: &viewport.canonical_source,
                            viewport,
                        }],
                        markers,
                        waveform_view::TimeScope::Replay(Some(cursor_unix_nanos)),
                        &mut selected,
                    );
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                update = Some(tree);
            }
        }
        update.expect("a waveform tree at every supported scale")
    }

    fn mentions(labels: &[String], needle: &str) -> bool {
        labels.iter().any(|label| label.contains(needle))
    }

    /// The defect this module was written for: an unlabelled control.
    ///
    /// Checked across the whole chrome at once, because "some widget somewhere
    /// lost its name" is the failure mode, not any particular widget.
    #[test]
    fn no_chrome_control_is_anonymous() {
        let bundled: Projected = bundled_for_tests();
        let mut layers = LayerSet::default();
        let mut view = View::Map;
        let mut clock = 7.5_f64;

        let update = tree_of(|ui| {
            views::destinations(ui, &mut view);
            panels::layers(ui, &mut layers, bundled.dominant());
            panels::transport(
                ui,
                Transport {
                    clock_s: &mut clock,
                    playing: false,
                    last_observed: false,
                    controls_enabled: true,
                    duration_s: 40.0,
                    caption: "bundled deterministic scenario",
                },
            );
            panels::shortcuts(ui);
        });

        let anonymous: Vec<accesskit::Role> = controls(&update)
            .into_iter()
            .filter(|(_, label)| label.trim().is_empty())
            .map(|(role, _)| role)
            .collect();
        assert!(
            anonymous.is_empty(),
            "these controls reach assistive technology with no name: {anonymous:?}"
        );
    }

    #[test]
    fn private_site_controls_and_map_markers_have_bounded_textual_equivalents() {
        let projected = bundled_with_site_for_tests();
        let backend = BackendView {
            connection: Connection::Compatible,
            ..BackendView::default()
        };
        let mut state = site_ui::State::default();
        let now = eew_protocol::ProtocolTimestamp::parse("2026-08-24T12:00:00Z")
            .expect("valid timestamp");
        let update = tree_of(|ui| {
            let _outbound = site_ui::panel(ui, &mut state, &projected, &backend, Ok(now));
        });
        let text = readable(&update);
        for expected in [
            "private monitored sites",
            "local exact location",
            "drafts are not saved",
            "private home",
            "new site",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in {text:?}");
        }
        assert!(
            !text.contains("35.250000") && !text.contains("-117.750000"),
            "the unselected tab must not expose exact coordinates by default"
        );
        assert!(
            controls(&update)
                .into_iter()
                .all(|(_, label)| !label.trim().is_empty()),
            "every private-site control needs a name"
        );

        let aggregate = site_ui::map_accessibility_text(&projected, None);
        assert!(aggregate.contains("1 private monitored-site marker"));
        assert!(aggregate.contains("exact coordinates are omitted"));
        assert!(!aggregate.contains("35.250000"));

        let selected = &projected.sites()[0].payload.site_id;
        let exact = site_ui::map_accessibility_text(&projected, Some(selected));
        for expected in [
            "Private Home",
            "site.local.1",
            "latitude 35.250000",
            "longitude -117.750000",
            "25.0 metres",
            "site impact explicitly unavailable",
            "no numeric value",
        ] {
            assert!(
                exact.contains(expected),
                "missing {expected:?} in {exact:?}"
            );
        }
    }

    /// Section 3.1: the rail is painter-drawn, so its nodes exist only because
    /// each response declares one.
    #[test]
    fn every_navigation_destination_is_reachable() {
        let mut view = View::Map;
        let update = tree_of(|ui| views::destinations(ui, &mut view));
        let found = labels(&update);
        for destination in View::all() {
            assert!(
                mentions(&found, destination.label()),
                "{:?} is not in the accessibility tree: {found:?}",
                destination
            );
        }
    }

    /// Section 6.4: a layer control that announces only "checkbox" tells a
    /// screen-reader user nothing, so each row carries its name *and* the
    /// evidential basis that says what class of claim the layer makes.
    #[test]
    fn native_field_selector_announces_its_purpose() {
        let projected = bundled_for_tests();
        let mut selected = None;
        let tree = tree_of(|ui| {
            let _changed = crate::field_ui::picker(ui, &projected, &mut selected);
        });
        assert!(
            tree.nodes
                .iter()
                .any(|(_, node)| node.label() == Some("Native scientific field"))
        );
    }

    #[test]
    fn every_layer_row_announces_its_name_and_basis() {
        let bundled: Projected = bundled_for_tests();
        let mut layers = LayerSet::default();
        let update = tree_of(|ui| panels::layers(ui, &mut layers, bundled.dominant()));
        let found = labels(&update);

        for layer in Layer::all() {
            assert!(
                mentions(
                    &found,
                    match layer {
                        Layer::Stations => "Stations and observations",
                        Layer::Source => "Event origins",
                        _ => layer.label(),
                    }
                ),
                "the {} row has no accessible name: {found:?}",
                layer.label()
            );
        }
        // The basis is the part that keeps a modelled curve from reading as a
        // measurement, so it has to be announced too.
        for basis in [
            "Model estimated",
            "sample coverage and measured motion",
            "Display aid",
        ] {
            assert!(
                mentions(&found, basis),
                "no row announced the basis {basis:?}: {found:?}"
            );
        }
    }

    /// Section 7 and section 9: every transport control is operable without a
    /// pointer, and the scrubber is not an anonymous slider.
    #[test]
    fn the_transport_row_is_fully_named() {
        for (last_observed, controls_enabled) in [(false, true), (true, true), (true, false)] {
            let mut clock = 12.0_f64;
            let update = tree_of(|ui| {
                panels::transport(
                    ui,
                    Transport {
                        clock_s: &mut clock,
                        playing: last_observed,
                        last_observed,
                        controls_enabled,
                        duration_s: 40.0,
                        caption: "bundled deterministic scenario",
                    },
                );
            });
            let found = controls(&update);
            let buttons = found
                .iter()
                .filter(|(role, _)| *role == accesskit::Role::Button)
                .count();
            assert!(
                buttons >= 7,
                "expected the seven transport buttons, found {buttons}: {found:?}"
            );
            let label = if last_observed {
                "last observed replay position"
            } else {
                "replay position"
            };
            assert!(
                found.iter().any(|(role, name)| *role == accesskit::Role::Slider && name.starts_with(label)),
                "the scrubber must be a named slider: {found:?}"
            );
            assert!(update.nodes.iter().all(|(_, node)| {
                !matches!(
                    node.role(),
                    accesskit::Role::Button | accesskit::Role::Slider
                ) || node.is_disabled() != controls_enabled
            }));
            let (_, scrubber) = update
                .nodes
                .iter()
                .find(|(_, node)| node.role() == accesskit::Role::Slider)
                .expect("the replay slider is present");
            assert_eq!(scrubber.is_read_only(), !controls_enabled);
            for action in [
                accesskit::Action::SetValue,
                accesskit::Action::Increment,
                accesskit::Action::Decrement,
            ] {
                assert_eq!(scrubber.supports_action(action), controls_enabled);
            }
            let text = readable(&update);
            assert_eq!(text.contains("last observed"), last_observed, "{text}");
            assert!(
                text.contains("t+12.00"),
                "retained position unavailable: {text}"
            );
        }
    }

    /// Section 10: the inspector is the map's complete textual equivalent, so
    /// every quantity the map encodes as a pixel must appear in it as text.
    ///
    /// The inspection model itself is tested in `eew-viz`; what is checked here
    /// is that the panel actually prints what the model carries.
    #[test]
    fn the_inspector_states_in_text_what_the_map_shows_in_pixels() {
        let bundled: Projected = bundled_for_tests();
        let viewport = eew_viz::layout::Rect::new(0.0, 0.0, 800.0, 800.0);
        let camera = scene::fitted_camera(&bundled, viewport, 1.0)
            .expect("the regional camera accepts the bundled extent");
        let content = scene::map_projection(&bundled, camera.as_ref())
            .expect("the bundled scenario publishes an extent")
            .content();
        let focus = scene::Focus {
            point: eew_viz::raster::Point::new(
                content.x + content.width * 0.42,
                content.y + content.height * 0.46,
            ),
            hold: Hold::Pinned,
        };
        let inspection = scene::inspect(
            &bundled,
            camera.as_ref(),
            Some(7.5),
            &focus,
            eew_viz::ramp::Measure::Pga,
        )
        .expect("a point inside the grid");

        let update = tree_of(|ui| panels::inspector(ui, Some(&inspection), Measure::Pga));
        let text = readable(&update);

        // Where, what state, what value, how uncertain, where from — the
        // reading order of section 2.8, each checked for presence.
        for expected in [
            "latitude",
            "longitude",
            "cell",
            "from source",
            "azimuth",
            "arrivals",
            "products at this cell",
            "provenance",
        ] {
            assert!(
                text.contains(expected),
                "the inspector never states {expected:?}"
            );
        }
        // The cell identity and the dominant product's identity, so the panel
        // is tied to a specific place and a specific product rather than
        // printing headings alone.
        assert!(text.contains(&inspection.target.cell_id().to_lowercase()));
        assert!(
            text.contains(
                &bundled
                    .dominant_motion()
                    .expect("the bundled scenario publishes a product")
                    .product_id
                    .to_lowercase()
            ),
            "the dominant product's id must be inspectable"
        );
        // Section 2.5: every kind is listed, including those that produced
        // nothing, and the empty rows say so.
        assert!(
            text.contains("not produced"),
            "kinds that produced nothing must announce that they did not"
        );
        assert!(
            text.contains("development unqualified"),
            "the qualification must be announced, not only coloured"
        );
    }

    /// Section 6.4: the legend is generated, and what it generates has to be
    /// readable as text — a swatch alone is not a key.
    #[test]
    fn the_legend_is_readable_as_text() {
        let legend = legend::legend(
            Surface::Field(Measure::Pga),
            eew_products::ground_motion::ProductKind::SourcePrediction,
            &LayerSet::default(),
        );
        let update = tree_of(|ui| panels::legend(ui, &legend));
        let text = readable(&update);

        for expected in [
            "ground motion field",
            "no value",
            "unpainted",
            "p front at the replay clock",
            "dashed",
        ] {
            assert!(
                text.contains(expected),
                "the legend never states {expected:?}"
            );
        }
    }

    /// Glance-level map furniture must expose the same actions and fixed scale
    /// a sighted reader sees in the map corners.
    #[test]
    fn map_furniture_names_its_controls_and_fixed_domain() {
        let legend = legend::legend(
            Surface::Field(Measure::Pga),
            eew_products::ground_motion::ProductKind::SourcePrediction,
            &LayerSet::default(),
        );
        let projected = bundled_for_tests();
        let motion = projected
            .dominant_motion()
            .expect("the bundled replay has a dominant product");
        let update = tree_of(|ui| {
            let _action = panels::map_controls(ui, Some(1.25));
            panels::map_field_key(
                ui,
                motion.product_kind.label(),
                &motion.qualification,
                &legend,
                (egui::Color32::WHITE, 0.48),
            );
        });
        let text = readable(&update);
        let names = labels(&update);

        for expected in ["zoom in", "zoom out", "fit all products"] {
            assert!(
                names
                    .iter()
                    .any(|name| name.to_lowercase().contains(expected)),
                "the map control has no descriptive name for {expected:?}: {names:?}"
            );
        }
        assert!(
            text.contains("north up"),
            "the north-up mark is silent: {text}"
        );
        for expected in [
            "peak ground acceleration",
            "fixed log scale",
            "0.1",
            "1000 cm/s",
            "1.25",
        ] {
            assert!(
                text.contains(expected),
                "the map furniture omits {expected:?}: {text}"
            );
        }
    }

    /// Section 9: the overlay is the keyboard map, so every binding in the
    /// table must be legible there.
    #[test]
    fn the_shortcut_overlay_lists_every_binding() {
        let update = tree_of(panels::shortcuts);
        let text = readable(&update);
        for binding in eew_viz::keymap::BINDINGS {
            assert!(
                text.contains(&binding.keys.to_lowercase()),
                "the overlay omits the key {:?}",
                binding.keys
            );
            assert!(
                text.contains(&binding.description.to_lowercase()),
                "the overlay omits what {:?} does",
                binding.keys
            );
        }
    }

    /// The external reference must not deny products the console is holding.
    ///
    /// This card is the one place a reader sees a real reviewed event, and it
    /// sits in a console whose other event panels are empty. It said "SYSTEM
    /// DETECTION UNAVAILABLE" as a constant, which was true while no detector
    /// existed and became a denial of published products the moment one did.
    ///
    /// The opposite mistake is worse: a count printed beside a catalogue entry
    /// is close enough to an association to be read as one, and nothing in this
    /// system associates anything. So the card must state both the counts and
    /// that they are unrelated to the event above them.
    #[test]
    fn the_external_reference_states_what_the_system_has_without_associating_it() {
        let bundled: Projected = crate::projection::bundled_with_external_reference_for_tests();
        assert!(
            bundled.external_reference().is_some(),
            "the fixture has no external reference to render"
        );
        assert!(
            !bundled.detections().is_empty(),
            "premise vacuous: the fixture publishes no detection to deny"
        );

        let update = tree_of(|ui| panels::external_reference(ui, &bundled));
        let text = readable(&update);
        assert!(
            !text.contains("system detection unavailable"),
            "the card denies detections the console is holding"
        );
        assert!(
            text.contains("not associated with this event"),
            "the card states a detection count without saying it is unassociated"
        );
        assert!(
            text.contains("external reference"),
            "the card no longer says whose answer the event is"
        );
    }

    /// The application bar must expose its identity and standing numbers.
    ///
    /// The reference designs put a product identity, a system-status pill, and
    /// a row of standing quantities in the bar. Stacking a caption over a value
    /// is a visual arrangement, and a visual arrangement is exactly the kind of
    /// thing that reads perfectly on screen while exposing nothing: the caption
    /// and its value have to arrive as separate readable text, or a reader
    /// using assistive technology gets a bare number with no idea what it
    /// counts.
    #[test]
    fn the_application_bar_reads_its_identity_and_standing_values() {
        let update = tree_of(|ui| {
            panels::app_bar_identity(ui, "EEW Console", "Backend replay");
            let _stations = panels::app_bar_metric(ui, "stations", "12", None);
            let _products = panels::app_bar_metric(ui, "products", "34", None);
        });
        let text = readable(&update);

        assert!(text.contains("eew console"), "the bar states no identity");
        assert!(
            text.contains("backend replay"),
            "the bar does not say what mode it is in"
        );
        for expected in ["stations", "12", "products", "34"] {
            assert!(
                text.contains(expected),
                "the bar never exposes {expected:?}; a caption or its value is decoration only"
            );
        }
    }

    /// Metric stacks in a right-to-left bar must remain separate columns.
    ///
    /// `Ui::vertical` is greedy inside a right-to-left row: the first metric
    /// used to claim the entire remaining width, paint at the far left, and
    /// squeeze the other captions into overlapping single letters. Text still
    /// reached AccessKit, so the accessibility-only test above could not see
    /// the physical defect.
    #[test]
    fn application_bar_metrics_allocate_three_distinct_columns() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);

        for scale in [1.0_f32, 1.25, 1.5] {
            ctx.set_pixels_per_point(scale);
            let mut columns = Vec::new();
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1_200.0, chrome::APP_BAR_H),
                    )),
                    ..egui::RawInput::default()
                };
                let _output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.horizontal_centered(|ui| {
                            ui.allocate_space(egui::vec2(180.0, 1.0));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    columns = vec![
                                        panels::app_bar_metric(ui, "replay", "T+00.00 s", None),
                                        panels::app_bar_metric(ui, "products", "10", None),
                                        panels::app_bar_metric(ui, "stations", "8", None),
                                    ];
                                },
                            );
                        });
                    });
                });
            }

            assert_eq!(columns.len(), 3);
            for column in &columns {
                assert!(
                    column.width() <= 72.01,
                    "a metric greedily claimed {:.1} points (more than its 72-point bound) at UI scale {scale}",
                    column.width()
                );
                assert!(
                    column.height() <= 30.01 && column.height() < chrome::APP_BAR_H,
                    "a metric exceeds the compact bar at UI scale {scale}: {column:?}"
                );
            }
            for pair in columns.windows(2) {
                assert!(
                    pair[1].right() <= pair[0].left(),
                    "metric columns overlap at UI scale {scale}: {columns:?}"
                );
            }
        }
    }

    #[test]
    fn side_column_collapse_and_restore_are_named() {
        let update = tree_of(|ui| {
            let _collapse = panels::side_column_toggle(ui, true);
            let _restore = panels::side_column_toggle(ui, false);
        });
        let names = labels(&update);
        for expected in ["collapse layers and inspector", "show layers and inspector"] {
            assert!(
                names
                    .iter()
                    .any(|name| name.to_lowercase().contains(expected)),
                "the sidebar toggle omits {expected:?}: {names:?}"
            );
        }
    }

    /// The map must say what it is holding and cannot place.
    ///
    /// A station mark may appear only where the geometry is authoritative, so
    /// drawing nothing for a detection whose station has no location is
    /// correct. Drawing nothing and *saying* nothing are different: a reader
    /// with candidates in the Products view and an empty map cannot tell "the
    /// map is missing these" from "these cannot be placed", and the first
    /// reading makes the console look broken while the second is the truth.
    #[test]
    fn the_map_states_the_station_products_it_cannot_place() {
        let bundled: Projected = bundled_for_tests();
        let (detections, picks) = bundled.unplaced_station_products();
        assert!(
            detections > 0 || picks > 0,
            "premise vacuous: every station product in the fixture is placeable"
        );

        let update = tree_of(|ui| panels::unplaced_products_status(ui, detections, picks));
        let text = readable(&update);
        assert!(
            text.contains("unplaced"),
            "the map holds unplaceable products and says nothing"
        );
        assert!(
            text.contains("no authoritative station geometry"),
            "the map says products are missing without saying why"
        );

        // And nothing is drawn when there is nothing to say, so the line is a
        // statement about this session rather than permanent chrome.
        let quiet = tree_of(|ui| panels::unplaced_products_status(ui, 0, 0));
        assert!(
            !readable(&quiet).contains("unplaced"),
            "the map claims unplaced products when it holds none"
        );
    }

    /// The first product-reachable station slice is not useful if its safety
    /// boundaries are merely visible pixels. Products and Stations must expose
    /// the same candidate/pick identity, provenance, and non-warning scope to
    /// assistive technology.
    #[test]
    fn station_detection_and_pick_details_are_readable_in_both_views() {
        let bundled: Projected = bundled_for_tests();
        assert_eq!(
            bundled.detections().len(),
            1,
            "the fixture has one candidate"
        );
        assert_eq!(bundled.picks().len(), 1, "the fixture has one pick");

        let layers = LayerSet::default();
        let products_update = tree_of(|ui| {
            views::products(ui, &bundled, 7.5, Measure::Pga, &layers);
        });
        let products_text = readable(&products_update);
        for expected in [
            "station detections and phase picks",
            "station observation",
            "no event association",
            "no warning capability",
            "bundled.synthetic.candidate.1",
            "bundled.synthetic.pick.1",
            "fdsn:xf_demo_00_h_h_z",
            "metadata epoch",
            "thresholds unselected",
            "component evidence",
            "refiner configuration",
        ] {
            assert!(
                products_text.contains(expected),
                "the Products view never states {expected:?}"
            );
        }
        // This assertion used to expect "development thresholds" from the
        // section chip *and* "thresholds unselected" from the cards below it --
        // two different claims about the same products, on one screen, pinned
        // by the test that was supposed to catch exactly that. The chip now
        // reads the products' own basis, so the stronger claim must be absent.
        assert!(
            !products_text.contains("development thresholds"),
            "the Products view claims a development threshold basis the products do not carry"
        );

        let stations_update = tree_of(|ui| {
            let _selection = views::stations(ui, &bundled, 7.5, None, None);
        });
        let stations_text = readable(&stations_update);
        for expected in [
            "detection and pick history by station",
            "no event association",
            "no warning capability",
            "xf.demo",
            "bundled.synthetic.candidate.1",
            "bundled.synthetic.pick.1",
            "first crossing",
            "refined",
        ] {
            assert!(
                stations_text.contains(expected),
                "the Stations view never states {expected:?}"
            );
        }
    }

    /// The waveform scene is painter output, so marker pixels alone would be
    /// silent. Each exact lane must expose the same candidate/pick join and
    /// claim limits through a selectable AccessKit node.
    #[test]
    fn exact_waveform_markers_are_readable_on_the_lane_that_carries_them() {
        let bundled: Projected = bundled_for_tests();
        let markers = waveform_view::project_markers(bundled.detections(), bundled.picks());
        let origin = bundled.detections()[0].payload.first_sample_utc;
        let viewport = eew_backend::build_viewport(
            &eew_backend::ViewportRequest {
                canonical_source: "FDSN:XF_DEMO_00_H_H_Z".to_owned(),
                representation: eew_backend::Representation::RawCounts,
                start_utc: origin,
                end_exclusive_utc: eew_domain::UtcTimestamp::from_unix_nanos(
                    origin.unix_nanos() + 3_000_000_000,
                )
                .expect("the end is valid"),
                maximum_points: 300,
                display_filter: None,
            },
            &[eew_backend::SampleRun {
                start_utc: origin,
                sample_rate_hz: 100.0,
                values: (0..300).map(f64::from).collect(),
            }],
            None,
        )
        .expect("the backend builds the exact fixture viewport");
        let update = waveform_tree_at_scale(
            1.0,
            &viewport,
            &markers,
            origin.unix_nanos() + 3_000_000_000,
        );
        let text = readable(&update);
        for expected in [
            "fdsn:xf_demo_00_h_h_z",
            "bundled.synthetic.candidate.1",
            "bundled.synthetic.pick.1",
            "first crossing",
            "refined p-family pick",
            "threshold basis unselected",
            "no event association",
            "no warning capability",
        ] {
            assert!(
                text.contains(expected),
                "the waveform lane never states {expected:?}: {text}"
            );
        }

        for scale in [1.25_f32, 1.5] {
            let scaled = waveform_tree_at_scale(
                scale,
                &viewport,
                &markers,
                origin.unix_nanos() + 3_000_000_000,
            );
            let scaled_text = readable(&scaled);
            assert!(
                scaled_text.contains("bundled.synthetic.candidate.1")
                    && scaled_text.contains("bundled.synthetic.pick.1")
                    && scaled_text.contains("no warning capability"),
                "the exact lane or its scope was dropped at UI scale {scale}: {scaled_text}"
            );
        }
    }

    /// Section 10: UI scale ×1.0 / ×1.25 / ×1.5 without layout breakage.
    ///
    /// "Without breakage" is made checkable by the reserved-space rule: the
    /// same controls must still be present and named at every scale. A panel
    /// that overflowed and dropped a widget would lose its node.
    #[test]
    fn the_chrome_survives_every_supported_ui_scale() {
        let bundled: Projected = bundled_for_tests();
        let baseline = {
            let mut layers = LayerSet::default();
            let mut view = View::Map;
            let mut clock = 7.5_f64;
            named_control_count(&mut layers, &mut view, &mut clock, bundled.dominant(), 1.0)
        };
        assert!(baseline > 0, "the baseline must find controls at all");

        for scale in [1.25_f32, 1.5] {
            let mut layers = LayerSet::default();
            let mut view = View::Map;
            let mut clock = 7.5_f64;
            let scaled = named_control_count(
                &mut layers,
                &mut view,
                &mut clock,
                bundled.dominant(),
                scale,
            );
            assert_eq!(
                scaled, baseline,
                "at scale {scale} the chrome exposes {scaled} named controls \
                 against {baseline} at 1.0, so something was dropped"
            );
        }
    }

    /// Counts named interactive nodes in the chrome at a given UI scale.
    fn named_control_count(
        layers: &mut LayerSet,
        view: &mut View,
        clock: &mut f64,
        dominant: Option<eew_products::ground_motion::ProductKind>,
        scale: f32,
    ) -> usize {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        ctx.set_pixels_per_point(scale);

        let mut update = None;
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(1200.0, 800.0));
                    views::destinations(ui, view);
                    panels::layers(ui, layers, dominant);
                    panels::transport(
                        ui,
                        Transport {
                            clock_s: clock,
                            playing: false,
                            last_observed: false,
                            controls_enabled: true,
                            duration_s: 40.0,
                            caption: "bundled deterministic scenario",
                        },
                    );
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                update = Some(tree);
            }
        }
        let update = update.expect("a tree at every scale");
        controls(&update)
            .into_iter()
            .filter(|(_, label)| !label.trim().is_empty())
            .count()
    }
}
