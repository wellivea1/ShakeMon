//! Typed policy products from the backend.

use eew_backend::site::policy::current::{
    CurrentSiteDecision, CurrentSiteDecisionStatus, DirectMotionParent, PRODUCT_ID, SCHEMA,
    UnavailableReason, WATCH_REGISTRY_LINEAGE, below_issue_threshold,
};
use eew_protocol::{LineageKind, ProductKind, Sha256Hex, SitePersistencePolicy};

use super::Projected;

use eew_backend::decision::{DecisionLifecycleRecord, DecisionView, is_regional_clock_recovery};
use eew_protocol::{BackendMode, Lifecycle, ProductEnvelope};

#[cfg(test)]
use eew_core::DecisionAction;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegionalDecisionEnd {
    UpstreamClosed,
    UpstreamLost,
    ClockRecovered,
}

#[derive(Clone, Debug)]
pub struct DecisionProjection {
    pub view: DecisionView,
    pub records: Vec<DecisionLifecycleRecord>,
    pub regional_end: Option<RegionalDecisionEnd>,
}
pub(super) fn project(envelope: &ProductEnvelope) -> Result<DecisionProjection, ()> {
    let view: DecisionView = serde_json::from_value(envelope.payload.clone()).map_err(|_| ())?;
    let owner = view.recorded_owner().map_err(|_| ())?;
    let records = owner
        .as_ref()
        .map_or_else(Vec::new, |owner| owner.records().cloned().collect());
    let regional_end = match (
        view.mode,
        envelope.lifecycle,
        envelope.status_reason.as_deref(),
    ) {
        (BackendMode::LiveShadow, Lifecycle::Final, Some("upstream_closed")) => {
            Some(RegionalDecisionEnd::UpstreamClosed)
        }
        (BackendMode::LiveShadow, Lifecycle::Final, Some("upstream_lost")) => {
            Some(RegionalDecisionEnd::UpstreamLost)
        }
        (BackendMode::LiveShadow, Lifecycle::Final, _) if is_regional_clock_recovery(envelope) => {
            Some(RegionalDecisionEnd::ClockRecovered)
        }
        (BackendMode::LiveShadow, Lifecycle::Final, _) => return Err(()),
        _ => None,
    };
    if regional_end.is_some()
        && (owner.is_none() || records.iter().any(|record| !record.state.is_terminal()))
    {
        return Err(());
    }
    Ok(DecisionProjection {
        view,
        records,
        regional_end,
    })
}

#[derive(Clone, Debug)]
pub(super) struct CurrentSiteProjection {
    pub(super) view: CurrentSiteDecision,
    pub(super) registry: Option<Sha256Hex>,
}

/// Bind the current record to the selected service's original site and grid
/// bodies once per coherent product set, outside the Watch rendering loop.
pub(super) fn project_current(
    projected: &Projected,
    envelopes: &[ProductEnvelope],
) -> Option<CurrentSiteProjection> {
    let mut candidates = envelopes
        .iter()
        .filter(|product| product.payload_schema_version == SCHEMA);
    let product = candidates.next()?;
    if candidates.next().is_some()
        || product.product_id.as_str() != PRODUCT_ID
        || product.product_kind != ProductKind::DiagnosticEvent
        || !product.lifecycle.is_current()
    {
        return None;
    }
    let view: CurrentSiteDecision = serde_json::from_value(product.payload.clone()).ok()?;
    if view.schema_version != SCHEMA
        || !view.experimental
        || view.warning_capability
        || view.protective_action_capability
    {
        return None;
    }

    let current_parent = |parent: &DirectMotionParent, deadline| {
        projected.direct_nowcasts().iter().any(|grid| {
            grid.product_id == parent.product_id
                && grid.revision == parent.revision
                && grid
                    .payload
                    .live_timing
                    .as_ref()
                    .is_some_and(|timing| deadline <= timing.expiry_monotonic)
        }) && envelopes.iter().any(|grid| {
            grid.product_id == parent.product_id
                && grid.revision == parent.revision
                && grid.lifecycle.is_current()
                && DirectMotionParent::of(grid).is_ok_and(|body| body == *parent)
        })
    };
    let site = || projected.site(&view.site_id).map(|site| &site.payload);
    match &view.status {
        CurrentSiteDecisionStatus::Active {
            record,
            parent,
            valid_until_monotonic,
            valid_until_utc_nanos,
            ..
        } => {
            if record.state.is_terminal()
                || *valid_until_monotonic > record.expires_at_monotonic
                || *valid_until_monotonic <= record.generated_at_monotonic
                || *valid_until_utc_nanos <= record.generated_at_utc.utc().unix_nanos()
                || !record.basis.evidence_refs.contains(&parent.payload_sha256)
                || !current_parent(parent, *valid_until_monotonic)
                || !view.record_matches_site(site()?)
            {
                return None;
            }
        }
        CurrentSiteDecisionStatus::EvaluatedBelowThreshold {
            parent,
            score,
            issue_score,
            evaluated_at,
            valid_until_monotonic,
            valid_until_utc_nanos,
            ..
        } => {
            if !below_issue_threshold(*score, *issue_score)
                || *valid_until_monotonic <= evaluated_at.monotonic
                || *valid_until_utc_nanos <= evaluated_at.utc.utc().unix_nanos()
                || !current_parent(parent, *valid_until_monotonic)
                || !view.matches_site(site()?)
            {
                return None;
            }
        }
        CurrentSiteDecisionStatus::Terminal { record, .. } => {
            if !record.state.is_terminal() || !view.record_matches_site(site()?) {
                return None;
            }
        }
        CurrentSiteDecisionStatus::Unavailable { .. } => {}
    }
    let registry_matches = !matches!(
        &view.status,
        CurrentSiteDecisionStatus::Unavailable {
            reason: UnavailableReason::RegistryMismatch
        }
    );
    let registry = site()
        .filter(|_| registry_matches)
        .filter(|site| {
            site.persistence == SitePersistencePolicy::LocalFile && view.matches_site(site)
        })
        .and_then(|_| {
            let mut markers = product
                .lineage
                .iter()
                .filter(|item| item.id.as_str() == WATCH_REGISTRY_LINEAGE);
            let marker = markers.next()?;
            if marker.kind != LineageKind::Configuration || markers.next().is_some() {
                return None;
            }
            marker.sha256
        });
    Some(CurrentSiteProjection { view, registry })
}

#[cfg(test)]
pub(crate) fn envelopes_for_tests(final_reason: Option<&str>) -> Vec<ProductEnvelope> {
    decision_envelopes_for_tests(final_reason, false, None, &[])
}

#[cfg(test)]
pub(crate) fn expired_envelopes_for_tests(final_reason: Option<&str>) -> Vec<ProductEnvelope> {
    decision_envelopes_for_tests(final_reason, true, None, &[])
}

#[cfg(test)]
pub(crate) fn amended_regional_envelopes_for_tests(action: DecisionAction) -> Vec<ProductEnvelope> {
    decision_envelopes_for_tests(None, false, Some(action), &[])
}

#[cfg(test)]
pub(crate) fn source_linked_terminal_envelopes_for_tests() -> Vec<ProductEnvelope> {
    use eew_core::{EventLifecycleRef, LifecycleEventId};
    use eew_domain::ContentHash;

    let event = |authority, sequence, revision| EventLifecycleRef {
        event_id: LifecycleEventId {
            authority_sha256: ContentHash::from_bytes([authority; 32]),
            sequence,
        },
        revision,
    };
    decision_envelopes_for_tests(
        Some("upstream_closed"),
        true,
        Some(DecisionAction::Cancel),
        &[event(0x21, 17, 3), event(0x22, 8, 4)],
    )
}

#[cfg(test)]
async fn wait_for_commit(manager: &mut eew_backend::decision::BackendDecision) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if manager.poll().expect("poll").is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("bounded fixture");
}

#[cfg(test)]
fn decision_envelopes_for_tests(
    final_reason: Option<&str>,
    expire: bool,
    amendment: Option<DecisionAction>,
    source_events: &[eew_core::EventLifecycleRef],
) -> Vec<ProductEnvelope> {
    use eew_backend::decision::{
        BackendDecision, BackendDecisionSettings, REGIONAL_CLOCK_RECOVERY_LINEAGE,
        REGIONAL_CLOCK_RECOVERY_REASON,
    };
    use eew_core::{
        DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleProducer,
        DecisionPolicyClass, DecisionTargetRef, ManualClock,
    };
    use eew_domain::{
        ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp,
    };
    use eew_protocol::{
        BuildIdentity, Limits, OpaqueId, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity, ProductKind,
        ProtocolTimestamp, Revision, Sha256Hex,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let temp = tempfile::TempDir::new().expect("fixture");
        let digest = |value| ContentHash::from_bytes([value; 32]);
        let now = ProtocolTimestamp::parse("2026-08-20T00:00:00Z").expect("UTC");
        let clock = std::sync::Arc::new(ManualClock::new(
            ServerReceiptTimestamp::new(now.utc()),
            MonotonicTimestamp::from_nanos(10),
        ));
        let regional = final_reason.is_some() || amendment.is_some();
        let settings = BackendDecisionSettings {
            evidence_class: if regional {
                EvidenceClass::ComponentOnly
            } else {
                EvidenceClass::SyntheticFaultInjection
            },
            producer: DecisionLifecycleProducer {
                software_sha256: digest(3),
                configuration_sha256: digest(4),
            },
            max_decisions: 8,
            max_targets: 4,
            max_evidence_refs: 4,
            max_event_refs: 4,
            max_commits: 32,
            max_storage_bytes: 1_048_576,
        };
        let mut manager = BackendDecision::open_or_create(
            temp.path().join("decisions"),
            settings,
            digest(1),
            digest(2),
            clock.clone(),
        )
        .expect("owner");
        if final_reason.is_none() || expire {
            let mut draft = DecisionDraft {
                basis: DecisionBasis {
                    policy_sha256: digest(5),
                    evaluation_sha256: digest(6),
                    policy_class: DecisionPolicyClass::Human,
                    targets: vec![DecisionTargetRef {
                        identity_sha256: digest(7),
                        snapshot_sha256: digest(8),
                    }],
                    evidence_refs: vec![digest(9)],
                    event_refs: source_events.first().copied().into_iter().collect(),
                },
                level: 2,
                lease: DurationNanos::from_nanos(1000),
            };
            manager
                .submit(DecisionLifecycleCommand::Issue(draft.clone()))
                .expect("issue");
            wait_for_commit(&mut manager).await;
            if let Some(action) = amendment {
                let expected = manager.records().next().expect("issued decision").identity;
                draft.basis.evaluation_sha256 = digest(11);
                let command = if action == DecisionAction::Cancel {
                    DecisionLifecycleCommand::Cancel {
                        expected,
                        basis: draft.basis.clone(),
                    }
                } else {
                    DecisionLifecycleCommand::Revise {
                        expected,
                        action,
                        draft: draft.clone(),
                    }
                };
                manager.submit(command).expect("amend");
                wait_for_commit(&mut manager).await;
            }
            if let [_, second] = source_events {
                draft.basis.event_refs = vec![*second];
                draft.basis.evaluation_sha256 = digest(12);
                manager
                    .submit(DecisionLifecycleCommand::Issue(draft.clone()))
                    .expect("issue for the second event");
                wait_for_commit(&mut manager).await;
                draft.basis.event_refs.clear();
                draft.basis.evaluation_sha256 = digest(13);
                manager
                    .submit(DecisionLifecycleCommand::Issue(draft))
                    .expect("issue without an event reference");
                wait_for_commit(&mut manager).await;
            }
        }
        let producer = ProducerIdentity {
            component: "eew-backend".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build", "test").expect("id"),
                commit_sha: "0".repeat(40),
                version: "test".to_owned(),
                target: "test".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::from_content_hash(digest(4)),
        };
        if regional {
            if expire {
                clock
                    .advance(DurationNanos::from_nanos(1000))
                    .expect("lease boundary");
                manager.submit_expiry_if_due().expect("submit expiry");
                wait_for_commit(&mut manager).await;
            }
            let view = manager
                .view(BackendMode::LiveShadow)
                .expect("regional owner");
            manager.close().await.expect("close regional owner");
            return vec![ProductEnvelope {
                schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
                product_id: OpaqueId::new("product", "decision.owner").expect("id"),
                product_kind: ProductKind::DiagnosticEvent,
                payload_schema_version: eew_backend::decision::DECISION_VIEW_SCHEMA.to_owned(),
                revision: Revision::new(2).expect("revision"),
                lifecycle: if final_reason.is_some() {
                    Lifecycle::Final
                } else {
                    Lifecycle::Active
                },
                created_utc: now,
                effective_utc: now,
                expiry_utc: None,
                producer,
                lineage: (final_reason == Some(REGIONAL_CLOCK_RECOVERY_REASON))
                    .then(|| eew_protocol::LineageReference {
                        kind: eew_protocol::LineageKind::Diagnostic,
                        id: OpaqueId::new("recovery", REGIONAL_CLOCK_RECOVERY_LINEAGE)
                            .expect("lineage ID"),
                        sha256: Some(Sha256Hex::from_content_hash(digest(41))),
                    })
                    .into_iter()
                    .collect(),
                status_reason: final_reason.map(str::to_owned),
                canonical_content: None,
                payload: serde_json::to_value(view).expect("decision view"),
            }];
        }
        let limits = Limits {
            maximum_message_bytes: 16_777_216,
            maximum_snapshot_products: 10_000,
            maximum_delta_changes: 1024,
            maximum_waveform_viewport_samples: 262_144,
            journal_capacity: 100_000,
            maximum_monitored_sites: 32,
        };
        let mut service = eew_backend::BackendService::new(
            "service.decision",
            "epoch.decision",
            producer,
            now,
            limits,
        )
        .expect("service");
        service.attach_decisions(manager).expect("attach");
        if expire {
            clock
                .advance(DurationNanos::from_nanos(1000))
                .expect("lease boundary");
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if service
                        .drive_lifecycle()
                        .expect("poll lease expiry")
                        .is_some()
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("bounded expiry");
        }
        let mut envelopes = service.snapshot().products;
        envelopes.retain(|envelope| {
            envelope.payload_schema_version == eew_backend::decision::DECISION_VIEW_SCHEMA
        });
        service.close_decisions().await.expect("close");
        envelopes
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::Projected;

    #[test]
    fn decision_projection_preserves_records_and_refuses_corruption_or_qualification_inflation() {
        let envelopes = envelopes_for_tests(None);
        let valid = Projected::from_envelopes(&envelopes);
        assert_eq!(valid.decision_views().len(), 1);
        assert_eq!(valid.decision_views()[0].records.len(), 1);
        let owner = valid.decision_views()[0]
            .view
            .recorded_owner()
            .expect("valid")
            .expect("owner");
        assert_eq!(
            valid.decision_views()[0].records,
            owner.records().cloned().collect::<Vec<_>>()
        );
        assert!(valid.hypocenter().is_none());
        assert!(valid.grid().is_none());
        for (field, value) in [
            ("host_utc_qualified", serde_json::json!(true)),
            ("data_age_nanos", serde_json::json!(0)),
            ("current_leases_evaluated", serde_json::json!(true)),
            ("policy_references_verified", serde_json::json!(true)),
            ("scientific_policy_available", serde_json::json!(true)),
            ("warning_capability", serde_json::json!(true)),
            ("protective_action_capability", serde_json::json!(true)),
            ("scope", serde_json::json!("mode_mismatch")),
            (
                "checkpoint_sha256",
                serde_json::to_value(eew_domain::ContentHash::from_bytes([0; 32])).expect("hash"),
            ),
        ] {
            let mut bad = envelopes.clone();
            bad[0].payload[field] = value;
            let rejected = Projected::from_envelopes(&bad);
            assert!(rejected.decision_views().is_empty(), "{field}");
            assert_eq!(rejected.undecodable.len(), 1, "{field}");
            assert!(rejected.ledger[0].decode_failed);
            assert!(rejected.hypocenter().is_none());
        }
    }
}
