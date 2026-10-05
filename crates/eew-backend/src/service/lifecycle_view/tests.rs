use super::*;
use crate::{
    lifecycle::{BackendLifecycle, LifecycleView},
    test_support::{limits, origin, producer},
};
use eew_core::{EventBirth, EventLifecycleCommand, EventReplacementKind, ManualClock};
use eew_domain::{ContentHash, DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp};
use eew_protocol::ClientReducer;
use std::{error::Error, sync::Arc};

fn digest(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}

struct SwitchClock(std::sync::Mutex<Result<eew_core::ClockReading, eew_core::ClockError>>);
impl eew_core::Clock for SwitchClock {
    fn now(&self) -> Result<eew_core::ClockReading, eew_core::ClockError> {
        self.0
            .lock()
            .map_err(|_| eew_core::ClockError::Poisoned)?
            .clone()
    }
}
impl SwitchClock {
    fn set(
        &self,
        value: Result<eew_core::ClockReading, eew_core::ClockError>,
    ) -> Result<(), eew_core::ClockError> {
        *self.0.lock().map_err(|_| eew_core::ClockError::Poisoned)? = value;
        Ok(())
    }
}
fn reading(nanos: u64) -> eew_core::ClockReading {
    eew_core::ClockReading {
        utc: ServerReceiptTimestamp::new(origin().utc()),
        monotonic: MonotonicTimestamp::from_nanos(nanos),
    }
}

#[tokio::test]
async fn lease_clock_failure_and_recovery_preserve_state_and_storage_failure_is_distinct()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let root = temp.path().join("ledger");
    let clock = Arc::new(SwitchClock(std::sync::Mutex::new(Ok(reading(10)))));
    let manager = BackendLifecycle::open_or_create(
        &root,
        crate::lifecycle::tests::settings(),
        digest(1),
        digest(2),
        clock.clone(),
    )?;
    let mut service = BackendService::new(
        "service.lifecycle",
        "epoch.lifecycle",
        producer(),
        origin(),
        limits(),
    )?;
    service.attach_lifecycle(manager)?;
    service.submit_lifecycle(EventLifecycleCommand::Birth(birth()))?;
    complete(&mut service).await?;
    let acknowledged = view(&mut service)?;
    clock.set(Err(eew_core::ClockError::BeforeUnixEpoch))?;
    assert!(service.drive_lifecycle()?.is_some());
    let failed = view(&mut service)?;
    assert!(failed.lease_clock_faulted);
    assert!(!failed.storage_faulted);
    assert_eq!(failed.acknowledged_head, acknowledged.acknowledged_head);
    assert_eq!(failed.data, acknowledged.data);
    clock.set(Ok(reading(5)))?;
    assert!(service.drive_lifecycle()?.is_none());
    assert!(view(&mut service)?.lease_clock_faulted);
    clock.set(Ok(reading(20)))?;
    assert!(service.drive_lifecycle()?.is_some());
    assert!(!view(&mut service)?.lease_clock_faulted);
    assert_eq!(view(&mut service)?.data, acknowledged.data);
    clock.set(Err(eew_core::ClockError::Overflow))?;
    service.drive_lifecycle()?;
    // A failed persistence acknowledgement must remain visible even when the
    // clock flag already made this checkpoint degraded.
    clock.set(Ok(reading(20)))?;
    std::fs::write(root.join("ack-0002.json"), b"authored corrupt fixture")?;
    service.submit_lifecycle(EventLifecycleCommand::Birth(birth()))?;
    clock.set(Err(eew_core::ClockError::Overflow))?;
    complete(&mut service).await?;
    let storage = view(&mut service)?;
    assert!(storage.lease_clock_faulted && storage.storage_faulted);
    assert_eq!(storage.acknowledged_head, acknowledged.acknowledged_head);
    assert_eq!(storage.data, acknowledged.data);
    service.close_lifecycle().await?;
    Ok(())
}

#[tokio::test]
async fn storage_failure_publishes_only_prior_acknowledged_state_and_mode_reset_hides_records()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let root = temp.path().join("ledger");
    let manual = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(origin().utc()),
        MonotonicTimestamp::from_nanos(10),
    ));
    let manager = BackendLifecycle::open_or_create(
        &root,
        crate::lifecycle::tests::settings(),
        digest(1),
        digest(2),
        manual,
    )?;
    let mut service = BackendService::new(
        "service.lifecycle",
        "epoch.lifecycle",
        producer(),
        origin(),
        limits(),
    )?;
    service.attach_lifecycle(manager)?;
    let before = view(&mut service)?;
    std::fs::write(root.join("ack-0001.json"), b"authored corrupt fixture")?;
    service.submit_lifecycle(EventLifecycleCommand::Birth(birth()))?;
    complete(&mut service).await?;
    let degraded = view(&mut service)?;
    assert!(degraded.storage_faulted);
    assert_eq!(degraded.acknowledged_head, before.acknowledged_head);
    assert_eq!(degraded.data, before.data);
    assert_eq!(
        degraded.recorded_owner()?.ok_or("owner")?.records().len(),
        0
    );
    service.mode = eew_protocol::BackendMode::ArchiveReplay;
    service.reset_stream(0)?;
    let mismatch = view(&mut service)?;
    assert_eq!(
        mismatch.scope,
        crate::lifecycle::LifecycleViewScope::ModeMismatch
    );
    assert!(mismatch.data.is_none());
    service.close_lifecycle().await?;
    Ok(())
}

#[tokio::test]
async fn publication_bound_has_explicit_metadata_without_partial_records()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let manual = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(origin().utc()),
        MonotonicTimestamp::from_nanos(10),
    ));
    let mut manager = BackendLifecycle::open_or_create(
        temp.path().join("ledger"),
        crate::lifecycle::tests::settings(),
        digest(1),
        digest(2),
        manual,
    )?;
    manager.submit(EventLifecycleCommand::Birth(birth()))?;
    crate::lifecycle::tests::completed(&mut manager).await?;
    let expected = manager.head();
    let mut service = BackendService::new(
        "service.lifecycle",
        "epoch.lifecycle",
        producer(),
        origin(),
        limits(),
    )?;
    service.attach_lifecycle(manager)?;
    let full = service.snapshot();
    let full_bytes = serde_json::to_vec(&full)?.len();
    service.limits.maximum_message_bytes = (full_bytes + PUBLICATION_RESERVE_BYTES - 50) as u64;
    service.lifecycle_view_stamp = None;
    service.publish_lifecycle_view()?;
    let unavailable = view(&mut service)?;
    assert_eq!(
        unavailable.scope,
        crate::lifecycle::LifecycleViewScope::PublicationBound
    );
    assert!(unavailable.data.is_none());
    assert_eq!(unavailable.acknowledged_head, expected);
    assert!(unavailable.recorded_owner()?.is_none());
    let sequence = service.store.sequence();
    service.limits.maximum_message_bytes = 1024;
    service.lifecycle_view_stamp = None;
    assert!(matches!(
        service.publish_lifecycle_view(),
        Err(BackendError::LifecyclePublicationBound)
    ));
    assert_eq!(service.store.sequence(), sequence);
    service.close_lifecycle().await?;
    Ok(())
}
fn birth() -> EventBirth {
    EventBirth {
        evidence_refs: vec![digest(5)],
        lease: DurationNanos::from_nanos(1000),
    }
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
fn view(service: &mut BackendService) -> Result<LifecycleView, Box<dyn Error>> {
    let snapshot = service.snapshot();
    let envelope = snapshot
        .products
        .iter()
        .find(|item| item.payload_schema_version == LIFECYCLE_VIEW_SCHEMA)
        .ok_or("view")?;
    Ok(serde_json::from_value(envelope.payload.clone())?)
}

#[tokio::test]
async fn replacements_are_complete_in_delta_catchup_and_reconnect_and_pruning_keeps_allocation()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let manual = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(origin().utc()),
        MonotonicTimestamp::from_nanos(10),
    ));
    let manager = BackendLifecycle::open_or_create(
        temp.path().join("ledger"),
        crate::lifecycle::tests::settings(),
        digest(1),
        digest(2),
        manual,
    )?;
    let mut service = BackendService::new(
        "service.lifecycle",
        "epoch.lifecycle",
        producer(),
        origin(),
        limits(),
    )?;
    service.attach_lifecycle(manager)?;
    let beginning = service.snapshot().sequence;
    service.submit_lifecycle(EventLifecycleCommand::Birth(birth()))?;
    assert_eq!(
        view(&mut service)?
            .recorded_owner()?
            .ok_or("owner")?
            .records()
            .len(),
        0
    );
    complete(&mut service).await?;
    let parent = service
        .lifecycle()
        .ok_or("manager")?
        .records()
        .next()
        .ok_or("parent")?
        .identity;
    let after_birth = service.snapshot().sequence;
    service.submit_lifecycle(EventLifecycleCommand::Replace {
        kind: EventReplacementKind::Split,
        parents: vec![parent],
        children: vec![birth(), birth()],
    })?;
    let delta = complete(&mut service).await?;
    assert_eq!(delta.changes.len(), 1);
    let split: LifecycleView = serde_json::from_value(delta.changes[0].product.payload.clone())?;
    let owner = split.recorded_owner()?.ok_or("owner")?;
    assert_eq!(owner.records().len(), 3);
    let retired_parent = owner.records().next().ok_or("parent")?.identity;
    let children = owner
        .records()
        .skip(1)
        .map(|record| record.identity)
        .collect::<Vec<_>>();
    assert_eq!(
        owner.records().next().ok_or("parent")?.replacements,
        children
    );
    assert!(
        owner
            .records()
            .skip(1)
            .all(|record| record.parents == vec![parent])
    );
    let catchup = service
        .catch_up(after_birth)
        .map_err(std::io::Error::other)?
        .ok_or("catchup")?;
    assert_eq!(catchup.changes.len(), 1);
    assert_eq!(catchup.changes[0].product, delta.changes[0].product);
    service.submit_lifecycle(EventLifecycleCommand::Replace {
        kind: EventReplacementKind::Merge,
        parents: children,
        children: vec![birth()],
    })?;
    complete(&mut service).await?;
    service.submit_lifecycle(EventLifecycleCommand::PruneTerminal {
        expected: retired_parent,
    })?;
    complete(&mut service).await?;
    service.submit_lifecycle(EventLifecycleCommand::Birth(birth()))?;
    complete(&mut service).await?;
    let last = view(&mut service)?
        .recorded_owner()?
        .ok_or("owner")?
        .records()
        .last()
        .ok_or("last")?
        .identity;
    assert_eq!(last.event_id.sequence, 5);
    let mut snapshot = service.snapshot();
    snapshot.backend_publication = Some(eew_protocol::BackendPublication::host_unqualified(
        origin(),
        MonotonicTimestamp::from_nanos(0),
    ));
    let mut reconnect = ClientReducer::new(limits());
    reconnect.apply_snapshot(&snapshot)?;
    let held = reconnect
        .products()
        .into_iter()
        .find(|item| item.payload_schema_version == LIFECYCLE_VIEW_SCHEMA)
        .ok_or("held")?;
    assert_eq!(
        serde_json::from_value::<LifecycleView>(held.payload.clone())?,
        view(&mut service)?
    );
    assert!(
        service
            .catch_up(beginning)
            .map_err(std::io::Error::other)?
            .is_some()
    );
    // Several whole checkpoints can exceed one frame even when the current
    // snapshot fits. Refuse catch-up explicitly without changing the journal.
    let sequence = service.store.sequence();
    service.limits.maximum_message_bytes =
        (serde_json::to_vec(&service.snapshot())?.len() + PUBLICATION_RESERVE_BYTES) as u64;
    let reason = service
        .catch_up(beginning)
        .err()
        .ok_or("oversized catch-up must refuse")?;
    assert!(reason.contains("resnapshot"));
    assert_eq!(service.store.sequence(), sequence);
    service.close_lifecycle().await?;
    Ok(())
}
