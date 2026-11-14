#![allow(clippy::panic)]

use super::*;
use crate::execution::{Connection, Emission, ExecutionHandle, preparing};
use crate::test_support::{limits, origin, producer};
use eew_core::ManualClock;
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp};
use eew_protocol::{
    COMMAND_SCHEMA, CommandArguments, CommandResult, CommandStatus, CommandType,
    DeleteMonitoredSite, ErrorCategory, LocationSource, LogicalMessage, MonitoredSiteDraft,
    PROTOCOL_VERSION, ProductKind, Recoverability, ReplaceMonitoredSite, Revision,
    SitePersistencePolicy, SitePrivacyPolicy, Snapshot,
};
use std::path::Path;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

fn service(path: &Path, lost_ack: bool) -> BackendService {
    let mut registry =
        crate::SiteRegistry::load_local_file(path, limits().maximum_monitored_sites).unwrap();
    registry.fail_after_replacement = lost_ack;
    BackendService::new_with_site_registry(
        "service.site-write",
        "epoch.site-write",
        producer(),
        origin(),
        limits(),
        registry,
    )
    .unwrap()
}

fn command(id: &str, kind: CommandType) -> Command {
    Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: crate::identity(&format!("message.{id}")).unwrap(),
        command_id: crate::identity(id).unwrap(),
        generated_utc: origin(),
        client_instance_id: crate::identity("site-write.console").unwrap(),
        expected_service_instance_id: crate::identity("service.site-write").unwrap(),
        expected_stream_epoch: crate::identity("epoch.site-write").unwrap(),
        command_type: kind,
        arguments: CommandArguments::default(),
    }
}

fn draft() -> MonitoredSiteDraft {
    MonitoredSiteDraft {
        label: "Private site write fixture".to_owned(),
        latitude_degrees: 35.25,
        longitude_degrees: -117.75,
        elevation_metres: None,
        horizontal_uncertainty_metres: 50.0,
        location_source: LocationSource::Manual,
        location_provider: None,
        acquired_utc: origin(),
        persistence: SitePersistencePolicy::LocalFile,
        privacy: SitePrivacyPolicy::PrivateLocalExact,
        active: true,
        local_decision_profile_id: None,
    }
}

fn create(id: &str) -> Command {
    let mut request = command(id, CommandType::CreateMonitoredSite);
    request.arguments.create_monitored_site = Some(draft());
    request
}

fn prepare() -> Arc<preparing::Prepare> {
    Arc::new(crate::service::PreparedReplay::prepare_cancellable)
}

async fn connect(owner: &ExecutionHandle) -> (Connection, Snapshot) {
    let hello = crate::client_hello(
        "site-write.console",
        producer().build,
        origin(),
        limits().maximum_message_bytes,
    )
    .unwrap();
    let mut connection = owner.connect(hello).await.unwrap();
    let greeting = next(&mut connection).await;
    let snapshot = greeting
        .messages
        .iter()
        .find_map(|message| {
            if let LogicalMessage::Snapshot(snapshot) = message {
                Some(snapshot.as_ref().clone())
            } else {
                None
            }
        })
        .unwrap();
    snapshot.validate_publication_draft(limits()).unwrap();
    (connection, snapshot)
}

async fn next(connection: &mut Connection) -> Emission {
    tokio::time::timeout(std::time::Duration::from_secs(2), connection.output.recv())
        .await
        .unwrap()
        .unwrap()
}

async fn result(connection: &mut Connection, id: &str) -> (CommandResult, Option<Snapshot>) {
    loop {
        let emission = next(connection).await;
        if let Some(result) = emission.messages.iter().find_map(|message| {
            if let LogicalMessage::CommandResult(result) = message {
                (result.command_id.as_str() == id).then(|| result.as_ref().clone())
            } else {
                None
            }
        }) {
            let snapshot = emission.messages.iter().find_map(|message| {
                if let LogicalMessage::Snapshot(snapshot) = message {
                    Some(snapshot.as_ref().clone())
                } else {
                    None
                }
            });
            return (result, snapshot);
        }
    }
}

struct Gate {
    write: Arc<Write>,
    entered: tokio::sync::oneshot::Receiver<()>,
    release: std::sync::mpsc::SyncSender<()>,
    calls: Arc<AtomicUsize>,
}

fn gated_writer() -> Gate {
    let (entered, receive) = tokio::sync::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    let (release, wait) = std::sync::mpsc::sync_channel(0);
    let wait = Mutex::new(wait);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let write: Arc<Write> = Arc::new(move |change| {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            entered.lock().unwrap().take().unwrap().send(()).unwrap();
            wait.lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
        }
        change.persist()
    });
    Gate {
        write,
        entered: receive,
        release,
        calls,
    }
}

#[tokio::test]
async fn durable_site_write_keeps_replay_reconnect_and_controls_live() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let mut backend = service(&path, false);
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(origin().utc()),
        MonotonicTimestamp::from_nanos(0),
    );
    let lifecycle = crate::lifecycle::BackendLifecycle::open_or_create(
        directory.path().join("lifecycle"),
        crate::lifecycle::tests::settings(),
        eew_domain::ContentHash::from_bytes([1; 32]),
        eew_domain::ContentHash::from_bytes([2; 32]),
        Arc::new(clock.clone()),
    )
    .unwrap();
    backend.attach_lifecycle(lifecycle).unwrap();
    backend
        .submit_lifecycle(eew_core::EventLifecycleCommand::Birth(
            eew_core::EventBirth {
                evidence_refs: vec![eew_domain::ContentHash::from_bytes([3; 32])],
                lease: DurationNanos::from_nanos(2_000_000_000),
            },
        ))
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while backend.lifecycle().unwrap().records().len() == 0 {
            backend.poll_lifecycle().unwrap();
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    backend
        .enable_backend_replay(Arc::new(clock.clone()))
        .unwrap();
    backend
        .handle(&command("start.play", CommandType::Play))
        .unwrap();
    let gate = gated_writer();
    let (owner, task) = ExecutionHandle::spawn_workers(backend, prepare(), gate.write);
    let (mut original, _) = connect(&owner).await;
    let request = create("pending.create");
    owner
        .command(original.generation, request.clone())
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), gate.entered)
        .await
        .unwrap()
        .unwrap();
    assert!(!path.exists(), "preflight must not write or adopt");

    clock
        .advance(DurationNanos::from_nanos(5_000_000_000))
        .unwrap();
    let mut progressed = false;
    let mut expired = false;
    while !progressed || !expired {
        let emission = next(&mut original).await;
        for message in &emission.messages {
            if let LogicalMessage::Delta(delta) = message {
                progressed |= delta.clock.replay_position_ns == Some(5_000_000_000);
                for change in &delta.changes {
                    if change.product.payload_schema_version
                        == crate::lifecycle::LIFECYCLE_VIEW_SCHEMA
                    {
                        let view: crate::lifecycle::LifecycleView =
                            serde_json::from_value(change.product.payload.clone()).unwrap();
                        if let Some(owner) = view.recorded_owner().unwrap() {
                            expired |= owner.records().any(|record| {
                                record.state == eew_core::EventLifecycleState::Expired
                            });
                        }
                    }
                }
            }
        }
    }
    let conflict = command("pending.create", CommandType::Pause);
    owner.command(original.generation, conflict).await.unwrap();
    let conflict = result(&mut original, "pending.create").await.0;
    assert_eq!(conflict.status, CommandStatus::Rejected);
    assert_eq!(
        conflict.error.unwrap().category,
        ErrorCategory::MalformedMessage
    );
    owner
        .command(original.generation, create("busy.create"))
        .await
        .unwrap();
    let busy = result(&mut original, "busy.create").await.0;
    assert_eq!(
        busy.error.unwrap().category,
        ErrorCategory::ResourceExhausted
    );
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);

    drop(original);
    let (mut recovered, snapshot) = connect(&owner).await;
    assert_eq!(snapshot.clock.replay_position_ns, Some(5_000_000_000));
    assert!(
        !snapshot
            .products
            .iter()
            .any(|p| p.product_kind == ProductKind::MonitoredSiteState)
    );
    owner
        .command(recovered.generation, request.clone())
        .await
        .unwrap();
    let rewind = command("during-write.reset", CommandType::Reset);
    owner.command(recovered.generation, rewind).await.unwrap();
    let (reset, reset_snapshot) = result(&mut recovered, "during-write.reset").await;
    assert_eq!(reset.status, CommandStatus::Completed);
    let epoch = reset_snapshot.unwrap().stream_epoch;
    let mut step = command("during-write.step", CommandType::Step);
    step.expected_stream_epoch = epoch.clone();
    step.arguments.step_duration_ns = Some(7_000_000_000);
    owner.command(recovered.generation, step).await.unwrap();
    assert_eq!(
        result(&mut recovered, "during-write.step").await.0.status,
        CommandStatus::Completed
    );

    gate.release.send(()).unwrap();
    let (completed, _) = result(&mut recovered, "pending.create").await;
    assert_eq!(completed.status, CommandStatus::Completed);
    assert_eq!(completed.stream_epoch, epoch);
    let site_id = completed.artifact.as_ref().unwrap().id.clone();
    owner.command(recovered.generation, request).await.unwrap();
    let (retried, retry_snapshot) = result(&mut recovered, "pending.create").await;
    assert_eq!(retried.artifact.unwrap().id, site_id);
    if let Some(snapshot) = retry_snapshot {
        assert_eq!(snapshot.clock.replay_position_ns, Some(7_000_000_000));
    }
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    drop(recovered);
    drop(owner);
    let mut backend = task.await.unwrap();
    assert_eq!(backend.position_ns(), 7_000_000_000);
    assert_eq!(backend.stream_epoch(), &epoch);
    assert_eq!(backend.site_registry().len(), 1);
    backend.close_lifecycle().await.unwrap();
    assert_eq!(
        crate::SiteRegistry::load_local_file(&path, limits().maximum_monitored_sites)
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn forward_cut_and_site_write_preserve_registry_in_either_completion_order() {
    use std::sync::atomic::AtomicBool;
    for write_first in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sites.json");
        let written = crate::demo_session::write(&directory.path().join("session")).unwrap();
        let mut backend = service(&path, false);
        let mut open = command("setup.open", CommandType::OpenVerifiedReplay);
        open.arguments.descriptor_path = Some(written.descriptor.to_string_lossy().into_owned());
        assert_eq!(
            backend.handle(&open).unwrap().result.status,
            CommandStatus::Completed
        );
        let epoch = backend.stream_epoch().clone();
        let gate = gated_writer();
        let release = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let ready = release.clone();
        let entered = started.clone();
        let advance: Arc<preparing::Advance> = Arc::new(move |work, target, stop| {
            entered.store(true, Ordering::SeqCst);
            while !ready.load(Ordering::SeqCst) && !stop() {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            work.advance(target, stop)
        });
        let (owner, task) =
            ExecutionHandle::spawn_workers_with_advance(backend, prepare(), gate.write, advance);
        let (mut connection, _) = connect(&owner).await;
        let mut create = create("pending.create");
        create.expected_stream_epoch = epoch.clone();
        owner.command(connection.generation, create).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), gate.entered)
            .await
            .unwrap()
            .unwrap();
        let mut seek = command("pending.seek", CommandType::Seek);
        seek.expected_stream_epoch = epoch;
        seek.arguments.seek_position_ns = Some(7_000_000_000);
        owner.command(connection.generation, seek).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !started.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
        if write_first {
            gate.release.send(()).unwrap();
            assert_eq!(
                result(&mut connection, "pending.create").await.0.status,
                CommandStatus::Completed
            );
            release.store(true, Ordering::SeqCst);
            assert_eq!(
                result(&mut connection, "pending.seek").await.0.status,
                CommandStatus::Rejected
            );
        } else {
            release.store(true, Ordering::SeqCst);
            assert_eq!(
                result(&mut connection, "pending.seek").await.0.status,
                CommandStatus::Completed
            );
            gate.release.send(()).unwrap();
            assert_eq!(
                result(&mut connection, "pending.create").await.0.status,
                CommandStatus::Completed
            );
        }
        drop(connection);
        drop(owner);
        let backend = task.await.unwrap();
        assert_eq!(
            backend.position_ns(),
            if write_first { 0 } else { 7_000_000_000 }
        );
        assert!(!backend.site_registry().recovery_required());
        let disk =
            crate::SiteRegistry::load_local_file(&path, limits().maximum_monitored_sites).unwrap();
        assert_eq!(backend.site_registry().sites(), disk.sites());
        assert_eq!(disk.len(), 1);
    }
}

#[tokio::test]
async fn durable_site_create_replace_delete_use_the_owner_and_retire_private_history() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let (owner, task) = ExecutionHandle::spawn(service(&path, false));
    let (mut connection, _) = connect(&owner).await;
    owner
        .command(connection.generation, create("cycle.create"))
        .await
        .unwrap();
    let created = result(&mut connection, "cycle.create").await.0;
    assert_eq!(created.status, CommandStatus::Completed);
    let site_id = created.artifact.unwrap().id;
    let mut replacement = draft();
    replacement.label = "Replacement private fixture".to_owned();
    let mut replace = command("cycle.replace", CommandType::ReplaceMonitoredSite);
    replace.arguments.replace_monitored_site = Some(ReplaceMonitoredSite {
        site_id: site_id.clone(),
        expected_revision: Revision::FIRST,
        replacement,
    });
    owner.command(connection.generation, replace).await.unwrap();
    assert_eq!(
        result(&mut connection, "cycle.replace").await.0.status,
        CommandStatus::Completed
    );
    let mut delete = command("cycle.delete", CommandType::DeleteMonitoredSite);
    delete.arguments.delete_monitored_site = Some(DeleteMonitoredSite {
        site_id,
        expected_revision: Revision::new(2).unwrap(),
    });
    owner.command(connection.generation, delete).await.unwrap();
    let (deleted, snapshot) = result(&mut connection, "cycle.delete").await;
    assert_eq!(deleted.status, CommandStatus::Completed);
    let snapshot = snapshot.unwrap();
    assert_ne!(snapshot.stream_epoch.as_str(), "epoch.site-write");
    assert!(
        !snapshot
            .products
            .iter()
            .any(|p| p.product_kind == ProductKind::MonitoredSiteState)
    );
    let bytes = serde_json::to_string(&snapshot).unwrap();
    assert!(!bytes.contains("Replacement private fixture"));
    assert!(!bytes.contains("Private site write fixture"));
    drop(connection);
    drop(owner);
    assert!(task.await.unwrap().site_registry().is_empty());
    assert!(
        crate::SiteRegistry::load_local_file(&path, limits().maximum_monitored_sites)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn durable_site_writer_distinguishes_known_failure_from_lost_replacement_ack() {
    for lost_ack in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let parent = directory.path().join("registry");
        if !lost_ack {
            std::fs::write(&parent, b"authored non-directory refusal").unwrap();
        }
        let path = parent.join("sites.json");
        let (owner, task) = ExecutionHandle::spawn(service(&path, lost_ack));
        let (mut connection, original) = connect(&owner).await;
        owner
            .command(connection.generation, create("failure.create"))
            .await
            .unwrap();
        let (failed, snapshot) = result(&mut connection, "failure.create").await;
        assert_eq!(failed.status, CommandStatus::Rejected);
        let failure = failed.error.unwrap();
        assert_eq!(failure.category, ErrorCategory::StorageFailure);
        assert_eq!(
            failure.recoverability,
            if lost_ack {
                Recoverability::Fatal
            } else {
                Recoverability::RetrySameConnection
            }
        );
        if lost_ack {
            let snapshot = snapshot.unwrap();
            assert!(
                snapshot
                    .qualification
                    .unwrap()
                    .contains("STORAGE OUTCOME UNCERTAIN")
            );
            assert_eq!(snapshot.products, original.products);
        } else {
            assert!(snapshot.is_none());
        }
        drop(connection);
        drop(owner);
        let backend = task.await.unwrap();
        assert!(backend.site_registry().is_empty());
        assert_eq!(backend.site_registry().recovery_required(), lost_ack);
        if lost_ack {
            assert_eq!(
                crate::SiteRegistry::load_local_file(&path, limits().maximum_monitored_sites)
                    .unwrap()
                    .len(),
                1
            );
        } else {
            assert!(!path.exists());
        }
    }
}

#[tokio::test]
async fn durable_site_owner_shutdown_drains_the_admitted_write() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let gate = gated_writer();
    let (owner, task) =
        ExecutionHandle::spawn_workers(service(&path, false), prepare(), gate.write);
    let (connection, _) = connect(&owner).await;
    owner
        .command(connection.generation, create("shutdown.create"))
        .await
        .unwrap();
    gate.entered.await.unwrap();
    drop(connection);
    drop(owner);
    assert!(!task.is_finished());
    gate.release.send(()).unwrap();
    let backend = task.await.unwrap();
    assert_eq!(backend.site_registry().len(), 1);
    assert!(!backend.site_registry().recovery_required());
    assert_eq!(
        crate::SiteRegistry::load_local_file(&path, limits().maximum_monitored_sites)
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn durable_site_timeout_latches_and_does_not_adopt_late_success_or_start_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let mut backend = service(&path, false);
    let gate = gated_writer();
    let mut writes = SiteWrites::new(gate.write);
    assert!(
        writes
            .admit(&mut backend, 1, Box::new(create("deadline.create")))
            .is_empty()
    );
    gate.entered.await.unwrap();
    let timed_out = writes.timeout(&mut backend);
    assert_eq!(timed_out.len(), 1);
    assert_eq!(
        timed_out[0]
            .outcome
            .result
            .error
            .as_ref()
            .unwrap()
            .recoverability,
        Recoverability::Fatal
    );
    assert!(backend.site_registry().recovery_required());
    assert!(writes.has_worker());
    let terminal = timed_out[0].outcome.result.clone();
    let retry = writes.admit(&mut backend, 2, Box::new(create("deadline.create")));
    assert_eq!(retry[0].outcome.result, terminal);
    let reset = command("deadline.reset", CommandType::Reset);
    backend.handle(&reset).unwrap();
    let reset_epoch = backend.stream_epoch().clone();
    let retry = writes.admit(&mut backend, 2, Box::new(create("deadline.create")));
    assert_eq!(retry[0].outcome.result, terminal);
    assert_eq!(
        retry[0].outcome.snapshot.as_ref().unwrap().stream_epoch,
        reset_epoch
    );
    // Existing receipts reserve two entries and three maximum metadata blocks
    // for in-flight completions. Exercise actual retirement during the drain.
    for index in 0..4200 {
        let mut pause = command(&format!("deadline.pause.{index}"), CommandType::Pause);
        pause.expected_stream_epoch = backend.stream_epoch().clone();
        backend.handle(&pause).unwrap();
    }
    assert_ne!(backend.stream_epoch(), &reset_epoch);
    let retry = writes.admit(&mut backend, 3, Box::new(create("deadline.create")));
    assert_eq!(retry[0].outcome.result, terminal);
    assert_eq!(
        retry[0].outcome.snapshot.as_ref().unwrap().stream_epoch,
        *backend.stream_epoch()
    );
    let another = writes.admit(&mut backend, 2, Box::new(create("deadline.another")));
    assert_eq!(another[0].outcome.result.status, CommandStatus::Rejected);
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    gate.release.send(()).unwrap();
    let written = writes.wait().await;
    assert!(writes.finish(&mut backend, written).is_empty());
    assert!(!writes.has_worker());
    assert!(backend.site_registry().is_empty());
    assert!(backend.site_registry().recovery_required());
    assert_eq!(
        backend.handle(&create("deadline.create")).unwrap().result,
        terminal
    );
    assert_eq!(
        crate::SiteRegistry::load_local_file(&path, limits().maximum_monitored_sites)
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn durable_site_completion_observed_at_deadline_is_uncertain_regardless_of_select_order() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sites.json");
    let mut backend = service(&path, false);
    let mut writes = SiteWrites::new(Arc::new(PendingSiteChange::persist));
    assert!(
        writes
            .admit(&mut backend, 1, Box::new(create("both-ready.create")))
            .is_empty()
    );
    let written = writes.wait().await;
    assert!(written.is_ok());
    // Both the completed worker and deadline are ready. Force that ordering
    // without a scheduler-dependent sleep or changing the production deadline.
    writes.running.as_mut().unwrap().deadline = Some(tokio::time::Instant::now());
    let replies = writes.finish(&mut backend, written);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].outcome.result.status, CommandStatus::Rejected);
    assert_eq!(
        replies[0]
            .outcome
            .result
            .error
            .as_ref()
            .unwrap()
            .recoverability,
        Recoverability::Fatal
    );
    assert!(backend.site_registry().is_empty());
    assert!(backend.site_registry().recovery_required());
    assert_eq!(
        crate::SiteRegistry::load_local_file(&path, limits().maximum_monitored_sites)
            .unwrap()
            .len(),
        1
    );
}
