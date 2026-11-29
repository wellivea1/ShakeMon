//! Recorded preview projection. Binding validates received values and retains
//! history; it never chooses thresholds, advances leases or authors decisions.
use super::{Projected, StationProduct};
use eew_backend::site::policy::source_inspection::{
    BoundAssessment, Inspection, PRODUCT_ID, SCHEMA,
};
use eew_backend::site::policy::{EvaluationContext, PolicyPreview, evaluate_track};

#[derive(Clone, Debug)]
pub(crate) struct SourceInspection {
    pub(crate) original: Inspection,
    pub(crate) bound: BoundAssessment,
}

pub(super) fn bind_source_inspection(
    projected: &Projected,
    envelopes: &[eew_protocol::ProductEnvelope],
) -> Option<SourceInspection> {
    let mut candidates = envelopes
        .iter()
        .filter(|p| p.payload_schema_version == SCHEMA);
    let envelope = candidates.next()?;
    if candidates.next().is_some()
        || envelope.product_kind != eew_protocol::ProductKind::SiteImpact
        || envelope.product_id.as_str() != PRODUCT_ID
        || !envelope.lifecycle.is_current()
    {
        return None;
    }
    let original: Inspection = serde_json::from_value(envelope.payload.clone()).ok()?;
    let site = projected.site(&original.site_id)?;
    let bound = original.bind(&site.payload, |id| {
        envelopes
            .iter()
            .find(|candidate| candidate.product_id == *id)
    })?;
    Some(SourceInspection { original, bound })
}
use eew_protocol::ProductEnvelope;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug)]
pub(crate) struct PolicyProjection {
    pub product: StationProduct<PolicyPreview>,
    pub records: Vec<eew_backend::decision::DecisionLifecycleRecord>,
    pub bound_rows: Vec<bool>,
    pub original_evaluations: Option<eew_backend::site::policy::EvaluationHistory>,
    pub original_evaluation_indices: std::collections::BTreeMap<eew_domain::ContentHash, usize>,
}
impl PolicyProjection {
    pub fn original_evaluation(
        &self,
        digest: eew_domain::ContentHash,
    ) -> Option<&eew_backend::site::policy::PolicyEvaluation> {
        self.original_evaluations
            .as_ref()?
            .evaluations
            .get(*self.original_evaluation_indices.get(&digest)?)
    }
}
pub(super) fn bind(projected: &mut Projected, envelopes: &[ProductEnvelope]) {
    let hashes: std::collections::BTreeMap<_, _> = envelopes
        .iter()
        .map(|e| {
            (
                e.product_id.as_str(),
                serde_json::to_vec(&e.payload)
                    .map(|b| format!("{:x}", Sha256::digest(b)))
                    .unwrap_or_default(),
            )
        })
        .collect();
    for preview in &mut projected.site_policy {
        let p = &preview.product.payload;
        let candidates: Vec<_> = envelopes
            .iter()
            .filter(|e| e.payload_schema_version == eew_backend::site::policy::EVALUATIONS_SCHEMA)
            .collect();
        if candidates.len() == 1 {
            if let Ok(history) =
                eew_backend::site::policy::EvaluationHistory::from_envelope(candidates[0], p)
            {
                preview.original_evaluation_indices = history
                    .evaluations
                    .iter()
                    .enumerate()
                    .filter_map(|(index, e)| e.content_hash().ok().map(|hash| (hash, index)))
                    .collect();
                preview.original_evaluations = Some(history);
                if let Some(held) = projected
                    .ledger
                    .iter_mut()
                    .find(|h| h.product_id == candidates[0].product_id)
                {
                    held.drawn = true;
                }
            } else {
                projected.undecodable.push(candidates[0].product_kind);
                if let Some(held) = projected
                    .ledger
                    .iter_mut()
                    .find(|h| h.product_id == candidates[0].product_id)
                {
                    held.decode_failed = true;
                }
            }
        } else if candidates.len() > 1 {
            projected
                .undecodable
                .extend(candidates.iter().map(|e| e.product_kind));
        }
        preview.bound_rows = p
            .rows
            .iter()
            .map(|row| {
                let e = &row.evaluation;
                let Some(site) = projected.sites.iter().find(|s| {
                    s.payload.site_id.as_str() == e.site_id
                        && s.payload.revision.get() == e.site_revision
                }) else {
                    return false;
                };
                let Some(reference) = projected.site_motion.iter().find(|r| {
                    r.product_id.as_str() == e.reference_product_id
                        && r.revision.get() == e.reference_revision
                        && r.payload.site_id == e.site_id
                        && r.payload.site_revision == e.site_revision
                }) else {
                    return false;
                };
                if hashes
                    .get(e.reference_product_id.as_str())
                    .map(String::as_str)
                    != Some(e.reference_payload_sha256.as_str())
                {
                    return false;
                }
                let Some(track) = reference.payload.tracks.iter().find(|t| {
                    t.parent_product_id == e.parent_product_id
                        && t.parent_revision == e.parent_revision
                        && t.parent_schema == e.parent_schema
                        && t.parent_payload_sha256 == e.parent_payload_sha256
                }) else {
                    return false;
                };
                let Some(profile) = p
                    .config
                    .profiles
                    .iter()
                    .find(|profile| profile.policy_id == e.policy_id)
                else {
                    return false;
                };
                let source = projected
                    .source_predictions
                    .iter()
                    .find(|f| {
                        f.product_id.as_str() == e.parent_product_id
                            && f.revision.get() == e.parent_revision
                    })
                    .map(|f| &f.payload);
                let direct = projected
                    .direct_nowcasts
                    .iter()
                    .find(|f| {
                        f.product_id.as_str() == e.parent_product_id
                            && f.revision.get() == e.parent_revision
                    })
                    .map(|f| &f.payload);
                let Ok(target) = eew_products::geometry::GeoPoint::new(
                    site.payload.latitude_degrees,
                    site.payload.longitude_degrees,
                    0.0,
                ) else {
                    return false;
                };
                // Compare the declared evaluation with its exact original inputs.
                // The display continues to use the received backend value.
                #[allow(clippy::cast_precision_loss)]
                let replay_time_s = e.evaluated_replay_nanos as f64 / 1e9;
                let expected = evaluate_track(
                    profile,
                    &reference.payload,
                    track,
                    &EvaluationContext {
                        source,
                        direct,
                        target: &target,
                        now_unix_nanos: e.evaluated_unix_nanos,
                        replay_time_s,
                        evidence_class: p.evidence_class,
                    },
                );
                expected == e.score
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires the current authored post-session backend wire output"]
    fn post_event_site_wire_review_and_original_policy_comparisons_remain_separate()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::*;
        let envelopes: Vec<ProductEnvelope> = serde_json::from_slice(&std::fs::read(
            std::env::var("EEW_POST_EVENT_SITE_CLIENT_INPUT")?,
        )?)?;
        let projected = Projected::from_envelopes(&envelopes);
        assert_eq!(projected.site_reviews().len(), 1);
        let site = projected.site_reviews()[0].payload.sites[0].site.clone();
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        ctx.enable_accesskit();
        let render = |projection: &Projected, site: &eew_protocol::MonitoredSite| {
            let mut text = String::new();
            for _ in 0..2 {
                let output = ctx.run(egui::RawInput::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.set_min_size(egui::vec2(1800.0, 14000.0));
                        crate::site_ui::post_event_site_review(ui, projection, site);
                    });
                });
                if let Some(tree) = output.platform_output.accesskit_update {
                    text = tree
                        .nodes
                        .iter()
                        .flat_map(|(_, n)| [n.label(), n.value()])
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase();
                }
            }
            text
        };
        let text = render(&projected, &site);
        for phrase in [
            "final / review only",
            "later maximum submitted reference",
            "original decision-cut score",
            "original / later amplitude reference",
            "no warning or protective-action authority",
        ] {
            assert!(text.contains(phrase), "{phrase}: {text}");
        }
        let mut changed = site.clone();
        changed.revision = changed.revision.next().ok_or("revision")?;
        let changed_text = render(&projected, &changed);
        assert!(changed_text.contains("site revision changed"));
        assert!(!changed_text.contains("original / later amplitude reference"));
        let mut legacy = envelopes.clone();
        legacy
            .iter_mut()
            .find(|e| e.payload_schema_version == eew_backend::site::review::SCHEMA)
            .ok_or("review")?
            .payload["original_policy"]["original_evaluations"] = serde_json::Value::Null;
        // The immutable review ID binds its original policy cut. A tampered cut
        // cannot masquerade as a valid historical review under that identity.
        assert!(Projected::from_envelopes(&legacy).site_reviews().is_empty());
        let mut corrupt = envelopes;
        corrupt
            .iter_mut()
            .find(|e| e.payload_schema_version == eew_backend::site::review::SCHEMA)
            .ok_or("review")?
            .payload["protective_action_capability"] = serde_json::json!(true);
        assert!(
            Projected::from_envelopes(&corrupt)
                .site_reviews()
                .is_empty()
        );
        Ok(())
    }
    use super::*;

    #[test]
    #[ignore = "requires EEW_SITE_POLICY_CLIENT_INPUT from the configured backend service regression"]
    fn configured_policy_wire_reader_and_accessible_site_preview_keep_recorded_scope()
    -> Result<(), Box<dyn std::error::Error>> {
        let bytes = std::fs::read(std::env::var("EEW_SITE_POLICY_CLIENT_INPUT")?)?;
        let envelopes: Vec<ProductEnvelope> = serde_json::from_slice(&bytes)?;
        let projected = Projected::from_envelopes(&envelopes);
        assert_eq!(
            projected.site_policy.len(),
            1,
            "undecodable {:?}",
            projected.undecodable
        );
        let view = &projected.site_policy[0];
        assert_eq!(view.bound_rows, vec![true, true]);
        assert_eq!(view.records.len(), 2);
        let originals = view
            .original_evaluations
            .as_ref()
            .ok_or("original evaluations")?;
        assert!(
            projected
                .ledger
                .iter()
                .any(|h| h.product_id.as_str() == originals.product_id
                    && h.drawn
                    && !h.decode_failed)
        );
        assert!(originals.missing_evaluation_sha256.is_empty());
        for record in &view.product.payload.history {
            assert!(
                view.original_evaluation(record.basis.evaluation_sha256)
                    .is_some()
            );
        }
        let site = projected.sites.first().ok_or("site")?.payload.clone();
        let p = &view.product.payload;
        // Historical unavailable scores stay visible even when both current
        // rows are bound. Count them from the original backend evaluations,
        // independently of what the accessible view happens to render.
        let historical_missing = p
            .history
            .iter()
            .filter(|record| {
                view.original_evaluation(record.basis.evaluation_sha256)
                    .is_some_and(|evaluation| evaluation.score.value.is_none())
            })
            .count();
        assert!(
            p.rows
                .iter()
                .all(|row| row.evaluation.score.value.is_some())
        );
        let now = eew_protocol::ProtocolTimestamp::from_utc(
            eew_domain::UtcTimestamp::from_unix_nanos(p.evaluated_unix_nanos)?,
        );
        let backend = crate::client::BackendView {
            connection: crate::client::Connection::Compatible,
            clock: Some(eew_protocol::ClockState {
                state: eew_protocol::ClockRunState::Paused,
                observed_at_utc: now,
                data_time_utc: Some(now),
                replay_position_ns: Some(p.evaluated_replay_nanos),
                clock_uncertainty_ns: 0,
                rate: eew_protocol::Rate::ORIGINAL,
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        ctx.enable_accesskit();
        let render = |projection: &Projected, view: &crate::client::BackendView| {
            let mut text = String::new();
            let mut missing = 0;
            for _ in 0..2 {
                let output = ctx.run(egui::RawInput::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.set_min_size(egui::vec2(1800.0, 12000.0));
                        crate::site_ui::site_policy_preview(ui, projection, &site, view);
                    });
                });
                if let Some(tree) = output.platform_output.accesskit_update {
                    text = tree
                        .nodes
                        .iter()
                        .flat_map(|(_, n)| [n.label(), n.value()])
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase();
                    missing = tree
                        .nodes
                        .iter()
                        .filter(|(_, n)| {
                            n.value() == Some("unavailable") && n.children().is_empty()
                        })
                        .count();
                }
            }
            (text, missing)
        };
        let (text, missing) = render(&projected, &backend);
        assert_eq!(missing, historical_missing, "{text}");
        for phrase in [
            "recorded development policy preview",
            "forward seeks can retain crossed field revisions",
            "older previews may omit crossed changes",
            "bounded history and updates can differ with navigation",
            "backend rule score",
            "recorded timeline",
            "original decision-cut score",
            "original geometry not retained",
            "syntheticfaultinjection",
            "disabled / disabled",
            "unknown / not classified",
        ] {
            assert!(text.contains(phrase), "{phrase}: {text}");
        }
        for state in [
            crate::client::BackendView {
                clock: None,
                ..backend.clone()
            },
            crate::client::BackendView {
                connection: crate::client::Connection::Connecting,
                ..backend.clone()
            },
        ] {
            let (_, missing) = render(&projected, &state);
            assert_eq!(missing, historical_missing + 2);
        }
        for (pointer, value) in [
            ("/warning_capability", serde_json::json!(true)),
            ("/protective_action_capability", serde_json::json!(true)),
            (
                "/evidence_class",
                serde_json::json!("historical_scientific_replay"),
            ),
            (
                "/rows/0/evaluation/score/total_uncertainty_known",
                serde_json::json!(true),
            ),
        ] {
            let mut bad = envelopes.clone();
            let payload = &mut bad
                .iter_mut()
                .find(|e| e.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
                .ok_or("preview")?
                .payload;
            *payload.pointer_mut(pointer).ok_or("pointer")? = value;
            assert!(
                Projected::from_envelopes(&bad).site_policy.is_empty(),
                "{pointer}"
            );
        }
        let mut missing_reference = envelopes.clone();
        missing_reference.retain(|e| e.payload_schema_version != eew_products::site_motion::SCHEMA);
        let unbound = Projected::from_envelopes(&missing_reference);
        assert_eq!(unbound.site_policy[0].bound_rows, vec![false, false]);
        assert_eq!(render(&unbound, &backend).1, historical_missing + 2);
        let mut legacy = envelopes.clone();
        legacy
            .retain(|e| e.payload_schema_version != eew_backend::site::policy::EVALUATIONS_SCHEMA);
        let legacy_view = Projected::from_envelopes(&legacy);
        assert_eq!(legacy_view.site_policy.len(), 1);
        assert!(legacy_view.site_policy[0].original_evaluations.is_none());
        assert!(
            render(&legacy_view, &backend)
                .0
                .contains("body unavailable")
        );
        let mut tampered = envelopes.clone();
        tampered
            .iter_mut()
            .find(|e| e.payload_schema_version == eew_backend::site::policy::EVALUATIONS_SCHEMA)
            .ok_or("evaluation companion")?
            .payload["warning_capability"] = serde_json::json!(true);
        let rejected = Projected::from_envelopes(&tampered);
        assert!(rejected.site_policy[0].original_evaluations.is_none());
        assert!(
            rejected
                .undecodable
                .contains(&eew_protocol::ProductKind::ExperimentalDecision)
        );
        assert!(render(&rejected, &backend).0.contains("body unavailable"));
        Ok(())
    }
}
