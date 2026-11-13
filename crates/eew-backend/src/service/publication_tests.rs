// Unexpected publication or wire variants are assertion failures.
#![allow(clippy::panic)]

use super::{BackendService, Operation, ProductStore, RevisionJournal};
use crate::{identity, service::tests::service};
use eew_protocol::{BackendMode, ClockRunState, ProductEnvelope, Revision, Sequence};

fn feed(backend: &BackendService, revision: u64) -> ProductEnvelope {
    let mut product = backend.feed.clone();
    product.revision = Revision::new(revision).unwrap();
    product
}

fn products(backend: &BackendService) -> Vec<ProductEnvelope> {
    backend.store.products().into_iter().cloned().collect()
}

#[test]
fn failed_second_mutation_preserves_products_sequence_and_eviction_boundary() {
    let mut backend = service();
    let journal = RevisionJournal::new(
        backend.service_instance_id.clone(),
        backend.stream_epoch.clone(),
        1,
    )
    .unwrap();
    backend.store = ProductStore::with_initial_products(journal, products(&backend)).unwrap();
    backend
        .store
        .apply(Operation::Upsert, feed(&backend, 2))
        .unwrap();
    let before = products(&backend);
    let history = backend
        .store
        .journal()
        .entries_after(Sequence::ORIGIN)
        .unwrap()
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    let sequence = backend.store.sequence();
    assert!(
        backend
            .publish(vec![
                (Operation::Upsert, feed(&backend, 3)),
                (Operation::Upsert, feed(&backend, 2)),
            ])
            .is_err()
    );
    assert_eq!(products(&backend), before);
    assert_eq!(backend.store.sequence(), sequence);
    assert_eq!(
        backend
            .store
            .journal()
            .entries_after(Sequence::ORIGIN)
            .unwrap()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>(),
        history
    );
}

#[test]
fn failed_forward_batch_preserves_cursor_and_running_state() {
    let mut backend = service();
    backend.mode = BackendMode::ArchiveReplay;
    backend.run_state = ClockRunState::Running;
    backend.archive_detections = crate::replay_schedule::retain(
        vec![
            crate::scenario::ScheduledProduct {
                at_ns: 1,
                operation: Operation::Upsert,
                envelope: feed(&backend, 2),
            },
            crate::scenario::ScheduledProduct {
                at_ns: 2,
                operation: Operation::Upsert,
                envelope: feed(&backend, 1),
            },
        ],
        &|| false,
    )
    .unwrap();
    let before = products(&backend);
    let sequence = backend.store.sequence();
    assert!(backend.advance_to(crate::scenario::DURATION_NS).is_err());
    assert_eq!(backend.position_ns, 0);
    assert_eq!(backend.run_state, ClockRunState::Running);
    assert_eq!(backend.store.sequence(), sequence);
    assert_eq!(products(&backend), before);
}

#[test]
fn retained_decode_failure_after_valid_mutation_aborts_forward_and_reset() {
    let mut backend = service();
    backend.mode = BackendMode::ArchiveReplay;
    backend.run_state = ClockRunState::Running;
    backend.archive_detections = crate::replay_schedule::retain(
        vec![
            crate::ScheduledProduct {
                at_ns: 1,
                operation: Operation::Upsert,
                envelope: feed(&backend, 2),
            },
            crate::ScheduledProduct {
                at_ns: 2,
                operation: Operation::Upsert,
                envelope: feed(&backend, 3),
            },
        ],
        &|| false,
    )
    .unwrap();
    std::sync::Arc::get_mut(&mut backend.archive_detections).unwrap()[1].corrupt_for_test();
    let before = products(&backend);
    let sequence = backend.store.sequence();
    let epoch = backend.stream_epoch.clone();
    let counter = backend.message_counter;
    assert!(backend.advance_to(crate::scenario::DURATION_NS).is_err());
    assert_eq!(backend.position_ns, 0);
    assert_eq!(backend.run_state, ClockRunState::Running);
    assert_eq!(backend.message_counter, counter);
    assert_eq!(backend.store.sequence(), sequence);
    assert_eq!(products(&backend), before);
    assert!(backend.reset_stream(2).is_err());
    assert_eq!(backend.position_ns, 0);
    assert_eq!(backend.stream_epoch, epoch);
    assert_eq!(backend.store.sequence(), sequence);
    assert_eq!(products(&backend), before);
}

#[test]
fn over_capacity_delta_is_refused_before_any_product_is_committed() {
    let mut backend = service();
    backend.limits.maximum_delta_changes = 1;
    let before = products(&backend);
    let sequence = backend.store.sequence();
    let mut first = feed(&backend, 1);
    first.product_id = identity("capacity.first").unwrap();
    let mut second = first.clone();
    second.product_id = identity("capacity.second").unwrap();
    assert!(
        backend
            .publish(vec![
                (Operation::Upsert, first),
                (Operation::Upsert, second)
            ])
            .is_err()
    );
    assert_eq!(products(&backend), before);
    assert_eq!(backend.store.sequence(), sequence);
}

#[test]
fn derived_site_revision_failure_does_not_commit_the_original_product() {
    let mut backend = service();
    backend.mode = BackendMode::ArchiveReplay;
    backend.position_ns = 2_000_000_000;
    let site = backend
        .sites
        .create(super::tests::site_draft(), backend.origin)
        .unwrap();
    backend.publish(Vec::new()).unwrap();
    let id = identity(&format!("site-motion/{}", site.site_id)).unwrap();
    let mut reference = backend.store.get(&id).unwrap().clone();
    reference.revision = Revision::new(u64::MAX).unwrap();
    backend.store.apply(Operation::Upsert, reference).unwrap();
    let before = products(&backend);
    let sequence = backend.store.sequence();
    let counter = backend.message_counter;
    let parent = crate::site::motion::tests::direct_parent(1.0);
    assert!(matches!(
        backend.publish(vec![(Operation::Upsert, parent)]),
        Err(crate::BackendError::StreamEpochExhausted)
    ));
    assert_eq!(products(&backend), before);
    assert_eq!(backend.store.sequence(), sequence);
    assert_eq!(backend.message_counter, counter);
}

#[test]
fn final_message_byte_failure_restores_products_and_message_identity() {
    let mut backend = service();
    let mut product = feed(&backend, 1);
    product.product_id = identity("byte-capacity.new").unwrap();
    backend.limits.maximum_message_bytes = u64::try_from(
        serde_json::to_vec(&product).unwrap().len()
            + super::lifecycle_view::PUBLICATION_RESERVE_BYTES,
    )
    .unwrap();
    let before = products(&backend);
    let sequence = backend.store.sequence();
    let counter = backend.message_counter;
    assert!(matches!(
        backend.publish(vec![(Operation::Upsert, product)]),
        Err(crate::BackendError::Publication { .. })
    ));
    assert_eq!(products(&backend), before);
    assert_eq!(backend.store.sequence(), sequence);
    assert_eq!(backend.message_counter, counter);
}

#[test]
fn prospective_snapshot_product_capacity_is_checked_before_commit() {
    let mut backend = service();
    backend.limits.maximum_snapshot_products = u32::try_from(backend.store.len()).unwrap();
    let before = products(&backend);
    let sequence = backend.store.sequence();
    let mut product = feed(&backend, 1);
    product.product_id = identity("snapshot-capacity.new").unwrap();
    assert!(matches!(
        backend.publish(vec![(Operation::Upsert, product)]),
        Err(crate::BackendError::Publication { .. })
    ));
    assert_eq!(products(&backend), before);
    assert_eq!(backend.store.sequence(), sequence);
}

#[test]
fn replay_cut_over_delta_capacity_uses_a_validated_same_epoch_snapshot() {
    let mut backend = service();
    backend.mode = BackendMode::ArchiveReplay;
    backend.limits.maximum_delta_changes = 1;
    let epoch = backend.stream_epoch.clone();
    let sequence = backend.store.sequence();
    let mut first = feed(&backend, 1);
    first.product_id = identity("replay.first").unwrap();
    let mut second = first.clone();
    second.product_id = identity("replay.second").unwrap();
    backend.archive_detections = crate::replay_schedule::retain(
        vec![
            crate::scenario::ScheduledProduct {
                at_ns: 1,
                operation: Operation::Upsert,
                envelope: first.clone(),
            },
            crate::scenario::ScheduledProduct {
                at_ns: 2,
                operation: Operation::Upsert,
                envelope: second.clone(),
            },
        ],
        &|| false,
    )
    .unwrap();
    let mut reducer = eew_protocol::ClientReducer::new(backend.limits);
    let published = |mut snapshot: eew_protocol::Snapshot| {
        snapshot.backend_publication = Some(eew_protocol::BackendPublication::host_unqualified(
            snapshot.generated_utc,
            eew_domain::MonotonicTimestamp::from_nanos(0),
        ));
        snapshot
    };
    reducer
        .apply_snapshot(&published(backend.snapshot()))
        .unwrap();
    assert!(backend.advance_to(2).unwrap().is_none());
    let snapshot = backend.take_execution_snapshot().unwrap();
    snapshot.validate_publication_draft(backend.limits).unwrap();
    assert_eq!(snapshot.stream_epoch, epoch);
    assert_eq!(snapshot.sequence.get(), sequence.get() + 2);
    reducer.apply_snapshot(&published(snapshot)).unwrap();
    assert_eq!(backend.store.get(&first.product_id), Some(&first));
    assert_eq!(backend.store.get(&second.product_id), Some(&second));
    assert!(backend.take_execution_snapshot().is_none());
}

async fn reconnect(backend: BackendService) -> BackendService {
    use eew_protocol::LogicalMessage;
    let expected = products(&backend);
    let sequence = backend.sequence();
    let limits = backend.limits;
    let hello = crate::client_hello(
        "capacity.console",
        backend.producer.build.clone(),
        backend.origin,
        limits.maximum_message_bytes,
    )
    .unwrap();
    let maximum = u32::try_from(limits.maximum_message_bytes).unwrap();
    let (owner, task) = crate::execution::ExecutionHandle::spawn(backend);
    let (server, mut client) = tokio::io::duplex(4096);
    let connection = owner.clone();
    let serving =
        tokio::spawn(async move { crate::session::serve_owned(server, &connection, None).await });
    let exchange = async {
        crate::write_frame(
            &mut client,
            &LogicalMessage::ClientHello(Box::new(hello)),
            maximum,
        )
        .await
        .unwrap();
        let greeting: LogicalMessage = crate::read_frame(&mut client, maximum).await.unwrap();
        assert!(matches!(greeting, LogicalMessage::ServerHello(_)));
        let recovered: LogicalMessage = crate::read_frame(&mut client, maximum).await.unwrap();
        let LogicalMessage::Snapshot(snapshot) = recovered else {
            panic!("reconnect did not receive a complete snapshot");
        };
        snapshot.validate(limits).unwrap();
        assert_eq!(snapshot.products, expected);
        assert_eq!(snapshot.sequence, sequence);
        let mut reducer = eew_protocol::ClientReducer::new(limits);
        reducer.apply_snapshot(&snapshot).unwrap();
        assert_eq!(reducer.applied_sequence(), sequence);
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), exchange)
        .await
        .unwrap();
    drop(client);
    serving.await.unwrap().unwrap();
    drop(owner);
    task.await.unwrap()
}

#[tokio::test]
async fn scientific_growth_remains_reconnectable_at_every_accepted_cut() {
    let mut backend = service();
    backend.limits.maximum_message_bytes = 50_000;
    let mut accepted = 0;
    for index in 0..10 {
        let mut product = feed(&backend, 1);
        product.product_id = identity(&format!("scientific.capacity.{index}")).unwrap();
        product.payload = serde_json::json!({"padding": "x".repeat(12_000)});
        let before = products(&backend);
        let sequence = backend.sequence();
        let counter = backend.message_counter;
        let bytes = backend.store.encoded_product_bytes();
        let journal_bytes = backend.store.journal().retained_bytes();
        match backend.publish(vec![(Operation::Upsert, product.clone())]) {
            Ok(Some(delta)) => {
                delta.validate_publication_draft(backend.limits).unwrap();
                assert!(serde_json::to_vec(&delta).unwrap().len() < 50_000);
                assert!(backend.store.len() < backend.limits.maximum_snapshot_products as usize);
                assert_eq!(backend.store.get(&product.product_id), Some(&product));
                backend = reconnect(backend).await;
                accepted += 1;
            }
            Err(crate::BackendError::Publication { .. }) => {
                assert!(
                    accepted >= 2,
                    "exercise accumulated, individually valid deltas"
                );
                assert_eq!(products(&backend), before);
                assert_eq!(backend.sequence(), sequence);
                assert_eq!(backend.message_counter, counter);
                assert_eq!(backend.store.encoded_product_bytes(), bytes);
                assert_eq!(backend.store.journal().retained_bytes(), journal_bytes);
                assert!(!backend.pending_resnapshot);
                reconnect(backend).await;
                return;
            }
            other => panic!("unexpected publication result: {other:?}"),
        }
    }
    panic!("accumulated scientific state was never refused");
}
