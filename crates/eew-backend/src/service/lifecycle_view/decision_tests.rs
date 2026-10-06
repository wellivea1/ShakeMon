//! Acknowledged decision projections and shared event/decision ticks.

use super::*;
use crate::{
    decision::{
        BackendDecision, DecisionView, DecisionViewScope,
        tests::{clock, completed, digest, issue, settings},
    },
    test_support::{limits, origin, producer},
};
use eew_core::{
    DecisionLifecycleCommand, DecisionLifecycleState, EventBirth, EventLifecycleCommand,
    ManualClock,
};
use eew_domain::DurationNanos;
use eew_protocol::{BackendPublication, ClientReducer, Sequence};
use sha2::{Digest, Sha256};
use std::{error::Error, path::Path, sync::Arc};

struct SwitchClock(std::sync::Mutex<Result<eew_core::ClockReading, eew_core::ClockError>>);
impl eew_core::Clock for SwitchClock {
    fn now(&self) -> Result<eew_core::ClockReading, eew_core::ClockError> {
        self.0
            .lock()
            .map_err(|_| eew_core::ClockError::Poisoned)?
            .clone()
    }
}

fn service() -> Result<BackendService, BackendError> {
    BackendService::new(
        "service.decision",
        "epoch.decision",
        producer(),
        origin(),
        limits(),
    )
}
fn view(service: &mut BackendService) -> Result<DecisionView, Box<dyn Error>> {
    let snapshot = service.snapshot();
    let envelope = snapshot
        .products
        .iter()
        .find(|product| product.payload_schema_version == DECISION_VIEW_SCHEMA)
        .ok_or("decision view")?;
    Ok(serde_json::from_value(envelope.payload.clone())?)
}
async fn complete(service: &mut BackendService) -> Result<Delta, Box<dyn Error>> {
    Ok(
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(delta) = service.drive_lifecycle()? {
                    return Ok::<_, BackendError>(delta);
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await??,
    )
}
fn owner(root: &Path, clock: Arc<ManualClock>) -> Result<BackendDecision, Box<dyn Error>> {
    Ok(BackendDecision::open_or_create(
        root,
        settings(),
        digest(1),
        digest(2),
        clock,
    )?)
}

#[tokio::test]
async fn decision_view_is_exact_preack_excluded_and_refuses_false_qualifications()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let mut owner = owner(&temp.path().join("decisions"), clock(10)?)?;
    let before = owner.view(eew_protocol::BackendMode::OfflineDemo)?;
    owner.submit(issue())?;
    assert_eq!(owner.view(eew_protocol::BackendMode::OfflineDemo)?, before);
    let receipt = completed(&mut owner).await?;
    let valid = owner.view(eew_protocol::BackendMode::OfflineDemo)?;
    assert_eq!(
        valid.recorded_owner()?.ok_or("owner")?,
        *receipt.checkpoint()
    );
    for defect in [
        "schema",
        "hash",
        "namespace",
        "canonical",
        "warning",
        "action",
        "science",
        "refs",
        "lease",
        "utc",
        "age",
        "head",
        "limits",
    ] {
        let mut bad = valid.clone();
        match defect {
            "schema" => bad.schema_version = LIFECYCLE_VIEW_SCHEMA.to_owned(),
            "hash" => bad.checkpoint_sha256 = digest(99),
            "namespace" => bad.authority_sha256 = digest(99),
            "canonical" => {
                let data = bad.data.as_mut().ok_or("data")?;
                data.checkpoint.push(' ');
                bad.checkpoint_sha256 = eew_domain::ContentHash::from_bytes(
                    Sha256::digest(data.checkpoint.as_bytes()).into(),
                );
            }
            "warning" => bad.warning_capability = true,
            "action" => bad.protective_action_capability = true,
            "science" => bad.scientific_policy_available = true,
            "refs" => bad.policy_references_verified = true,
            "lease" => bad.current_leases_evaluated = true,
            "utc" => bad.host_utc_qualified = true,
            "age" => bad.data_age_nanos = Some(0),
            "head" => bad.acknowledged_head.sequence = 0,
            _ => bad.current_writer.max_targets = 0,
        }
        assert!(bad.recorded_owner().is_err(), "{defect}");
    }
    let mismatch = owner.view(eew_protocol::BackendMode::ArchiveReplay)?;
    assert_eq!(mismatch.scope, DecisionViewScope::ModeMismatch);
    assert!(mismatch.recorded_owner()?.is_none());
    owner.close().await?;
    Ok(())
}

#[tokio::test]
async fn decision_revisions_catchup_reconnect_and_pruning_preserve_exact_owner()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let mut service = service()?;
    service.attach_decisions(owner(&temp.path().join("decisions"), clock(10)?)?)?;
    let initial = service.snapshot().sequence;
    let before = view(&mut service)?;
    service.submit_decision(issue())?;
    assert_eq!(view(&mut service)?, before);
    let delta = complete(&mut service).await?;
    assert_eq!(delta.changes.len(), 1);
    let issued = view(&mut service)?.recorded_owner()?.ok_or("owner")?;
    let record = issued.records().next().ok_or("decision")?.clone();
    service.submit_decision(DecisionLifecycleCommand::Cancel {
        expected: record.identity,
        basis: record.basis.clone(),
    })?;
    complete(&mut service).await?;
    let cancelled = service
        .decisions()
        .ok_or("manager")?
        .records()
        .next()
        .ok_or("cancelled")?
        .identity;
    service.submit_decision(DecisionLifecycleCommand::PruneTerminal {
        expected: cancelled,
    })?;
    complete(&mut service).await?;
    assert_eq!(
        view(&mut service)?
            .recorded_owner()?
            .ok_or("owner")?
            .records()
            .len(),
        0
    );
    service.submit_decision(issue())?;
    complete(&mut service).await?;
    assert_eq!(
        service
            .decisions()
            .ok_or("manager")?
            .records()
            .next()
            .ok_or("next")?
            .identity
            .decision_id
            .sequence,
        2
    );
    let current = view(&mut service)?;
    assert_eq!(
        current.recorded_owner()?.ok_or("owner")?,
        *service.decisions().ok_or("manager")?.owner()
    );
    let catchup = service
        .catch_up(initial)
        .map_err(std::io::Error::other)?
        .ok_or("catchup")?;
    assert_eq!(catchup.previous_sequence, initial);
    assert!(catchup.changes.iter().all(|change| {
        serde_json::from_value::<DecisionView>(change.product.payload.clone())
            .and_then(|view| view.recorded_owner().map_err(serde::de::Error::custom))
            .is_ok()
    }));
    let mut snapshot = service.snapshot();
    snapshot.backend_publication = Some(BackendPublication::host_unqualified(
        origin(),
        eew_domain::MonotonicTimestamp::from_nanos(0),
    ));
    let mut reducer = ClientReducer::new(limits());
    reducer.apply_snapshot(&snapshot)?;
    let held = reducer
        .products()
        .into_iter()
        .find(|product| product.payload_schema_version == DECISION_VIEW_SCHEMA)
        .ok_or("held")?;
    assert_eq!(
        serde_json::from_value::<DecisionView>(held.payload.clone())?,
        current
    );
    // Repeated complete checkpoints can exceed a frame while the current cut fits.
    for evaluation in 20_u8..40 {
        let current = service
            .decisions()
            .ok_or("manager")?
            .records()
            .next()
            .ok_or("record")?
            .clone();
        let mut basis = current.basis;
        basis.evaluation_sha256 = digest(evaluation);
        service.submit_decision(DecisionLifecycleCommand::Revise {
            expected: current.identity,
            action: eew_core::DecisionAction::Update,
            draft: eew_core::DecisionDraft {
                basis,
                level: current.level,
                lease: DurationNanos::from_nanos(100),
            },
        })?;
        complete(&mut service).await?;
    }
    let sequence = service.store.sequence();
    service.limits.maximum_message_bytes =
        (serde_json::to_vec(&service.snapshot())?.len() + PUBLICATION_RESERVE_BYTES) as u64;
    assert!(
        service
            .catch_up(initial)
            .err()
            .ok_or("bound")?
            .contains("resnapshot")
    );
    assert_eq!(service.store.sequence(), sequence);
    service.close_decisions().await?;
    Ok(())
}

#[tokio::test]
async fn both_owners_change_in_one_delta_without_losing_a_client_sequence()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let mut service = service()?;
    let manual = clock(10)?;
    let events = crate::lifecycle::BackendLifecycle::open_or_create(
        temp.path().join("events"),
        crate::lifecycle::tests::settings(),
        digest(1),
        digest(2),
        manual.clone(),
    )?;
    service.attach_lifecycle(events)?;
    service.attach_decisions(owner(&temp.path().join("decisions"), manual)?)?;
    let mut snapshot = service.snapshot();
    snapshot.backend_publication = Some(BackendPublication::host_unqualified(
        origin(),
        eew_domain::MonotonicTimestamp::from_nanos(0),
    ));
    let mut reducer = ClientReducer::new(limits());
    reducer.apply_snapshot(&snapshot)?;
    service.submit_lifecycle(EventLifecycleCommand::Birth(EventBirth {
        evidence_refs: vec![digest(5)],
        lease: DurationNanos::from_nanos(1000),
    }))?;
    service.submit_decision(issue())?;
    crate::lifecycle::tests::completed(service.lifecycle.as_mut().ok_or("events")?).await?;
    completed(service.decisions.as_mut().ok_or("decisions")?).await?;
    let mut delta = service.drive_lifecycle()?.ok_or("combined delta")?;
    assert_eq!(delta.previous_sequence, snapshot.sequence);
    assert_eq!(delta.sequence, Sequence::new(snapshot.sequence.get() + 2));
    assert_eq!(delta.changes.len(), 2);
    delta.backend_publication = Some(BackendPublication::host_unqualified(
        origin(),
        eew_domain::MonotonicTimestamp::from_nanos(1),
    ));
    reducer.apply_delta(&delta)?;
    assert!(service.drive_lifecycle()?.is_none());
    let decision: DecisionView = serde_json::from_value(
        reducer
            .products()
            .into_iter()
            .find(|product| product.payload_schema_version == DECISION_VIEW_SCHEMA)
            .ok_or("decision")?
            .payload
            .clone(),
    )?;
    assert_eq!(
        decision.recorded_owner()?.ok_or("owner")?.records().len(),
        1
    );
    service.close_decisions().await?;
    service.close_lifecycle().await?;
    Ok(())
}

#[tokio::test]
async fn storage_failure_projects_only_prior_acknowledgement_and_mode_reset_hides_records()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let root = temp.path().join("decisions");
    let mut service = service()?;
    service.attach_decisions(owner(&root, clock(10)?)?)?;
    service.submit_decision(issue())?;
    complete(&mut service).await?;
    let before = view(&mut service)?;
    std::fs::write(root.join("ack-0001.json"), b"authored corruption")?;
    service.submit_decision(issue())?;
    complete(&mut service).await?;
    let fault = view(&mut service)?;
    assert!(fault.storage_faulted);
    assert_eq!(fault.acknowledged_head, before.acknowledged_head);
    assert_eq!(fault.data, before.data);
    service.mode = eew_protocol::BackendMode::ArchiveReplay;
    service.reset_stream(0)?;
    let mismatch = view(&mut service)?;
    assert_eq!(mismatch.scope, DecisionViewScope::ModeMismatch);
    assert!(mismatch.data.is_none());
    assert_eq!(service.decisions().ok_or("manager")?.records().len(), 1);
    service.close_decisions().await?;
    Ok(())
}

#[tokio::test]
async fn decision_publication_bounds_keep_complete_metadata_and_refuse_before_store_changes()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let manual = clock(10)?;
    let mut manager = owner(&temp.path().join("decisions"), manual)?;
    manager.submit(issue())?;
    completed(&mut manager).await?;
    let head = manager.head();
    let mut service = service()?;
    service.attach_decisions(manager)?;
    let full = serde_json::to_vec(&service.snapshot())?.len();
    service.limits.maximum_message_bytes = (full + PUBLICATION_RESERVE_BYTES - 128) as u64;
    service.decision_view_stamp = None;
    service.publish_lifecycle_view()?.ok_or("bound view")?;
    let bound = view(&mut service)?;
    assert_eq!(bound.scope, DecisionViewScope::PublicationBound);
    assert!(bound.data.is_none());
    assert_eq!(bound.acknowledged_head, head);
    let products = service.snapshot().products;
    let sequence = service.store.sequence();
    service.limits.maximum_message_bytes = 1;
    service.decision_view_stamp = None;
    assert!(service.publish_lifecycle_view().is_err());
    assert_eq!(service.store.sequence(), sequence);
    assert_eq!(service.snapshot().products, products);
    service.close_decisions().await?;
    Ok(())
}

#[tokio::test]
async fn expiry_projects_terminal_records_without_client_clock_recovery()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let manual = clock(10)?;
    let mut service = service()?;
    service.attach_decisions(owner(&temp.path().join("decisions"), manual.clone())?)?;
    service.submit_decision(issue())?;
    complete(&mut service).await?;
    manual.advance(DurationNanos::from_nanos(200))?;
    complete(&mut service).await?;
    let projected = view(&mut service)?;
    assert_eq!(
        projected
            .recorded_owner()?
            .ok_or("owner")?
            .records()
            .next()
            .ok_or("expired")?
            .state,
        DecisionLifecycleState::Expired
    );
    assert!(!projected.current_leases_evaluated);
    assert!(!projected.warning_capability);
    assert!(service.drive_lifecycle()?.is_none());
    service.close_decisions().await?;
    Ok(())
}

#[tokio::test]
async fn publication_bound_recovers_when_other_product_bytes_shrink_without_new_decision()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let mut manager = owner(&temp.path().join("decisions"), clock(10)?)?;
    manager.submit(issue())?;
    completed(&mut manager).await?;
    let head = manager.head();
    let mut service = service()?;
    service.attach_decisions(manager)?;
    let mut padding = ProductEnvelope {
        schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
        product_id: crate::identity("resource.test")?,
        product_kind: ProductKind::DiagnosticEvent,
        payload_schema_version: "eew.test.resource/1".to_owned(),
        revision: Revision::FIRST,
        lifecycle: Lifecycle::Active,
        created_utc: origin(),
        effective_utc: origin(),
        expiry_utc: None,
        producer: producer(),
        lineage: vec![],
        status_reason: None,
        canonical_content: None,
        payload: serde_json::json!({"padding": "x".repeat(5000)}),
    };
    service.store.apply(Operation::Upsert, padding.clone())?;
    let full = serde_json::to_vec(&service.snapshot())?.len();
    service.limits.maximum_message_bytes = (full + PUBLICATION_RESERVE_BYTES - 128) as u64;
    service.decision_view_stamp = None;
    service.publish_lifecycle_view()?.ok_or("bound")?;
    assert_eq!(
        view(&mut service)?.scope,
        DecisionViewScope::PublicationBound
    );
    assert!(service.drive_lifecycle()?.is_none());
    padding.revision = padding.revision.next().ok_or("revision")?;
    padding.payload = serde_json::json!({"padding": "x".repeat(500)});
    service.store.apply(Operation::Upsert, padding)?;
    service.drive_lifecycle()?.ok_or("restored view")?;
    let restored = view(&mut service)?;
    assert_eq!(restored.scope, DecisionViewScope::Admitted);
    assert_eq!(restored.acknowledged_head, head);
    assert_eq!(
        restored.recorded_owner()?.ok_or("owner")?.records().len(),
        1
    );
    assert!(service.drive_lifecycle()?.is_none());
    service.close_decisions().await?;
    Ok(())
}

#[tokio::test]
async fn decision_lease_clock_degradation_and_recovery_publish_without_checkpoint_changes()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let reading = eew_core::Clock::now(clock(10)?.as_ref())?;
    let clock = Arc::new(SwitchClock(std::sync::Mutex::new(Ok(reading))));
    let manager = BackendDecision::open_or_create(
        temp.path().join("decisions"),
        settings(),
        digest(1),
        digest(2),
        clock.clone(),
    )?;
    let mut service = service()?;
    service.attach_decisions(manager)?;
    service.submit_decision(issue())?;
    complete(&mut service).await?;
    let before = view(&mut service)?;
    *clock.0.lock().map_err(|_| "clock")? = Err(eew_core::ClockError::Overflow);
    service.drive_lifecycle()?.ok_or("degraded view")?;
    let failed = view(&mut service)?;
    assert!(failed.lease_clock_faulted);
    assert!(!failed.storage_faulted);
    assert_eq!(failed.acknowledged_head, before.acknowledged_head);
    assert_eq!(failed.data, before.data);
    *clock.0.lock().map_err(|_| "clock")? = Ok(eew_core::ClockReading {
        monotonic: eew_domain::MonotonicTimestamp::from_nanos(9),
        ..reading
    });
    assert!(service.drive_lifecycle()?.is_none());
    assert!(view(&mut service)?.lease_clock_faulted);
    *clock.0.lock().map_err(|_| "clock")? = Ok(reading);
    service.drive_lifecycle()?.ok_or("recovered view")?;
    let recovered = view(&mut service)?;
    assert!(!recovered.lease_clock_faulted);
    assert_eq!(recovered.acknowledged_head, before.acknowledged_head);
    assert_eq!(recovered.data, before.data);
    service.close_decisions().await?;
    Ok(())
}
