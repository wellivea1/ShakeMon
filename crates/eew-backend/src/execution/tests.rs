// Unexpected protocol variants are assertion failures in these test fixtures.
#![allow(clippy::panic)]

use super::*;
use crate::test_support::{limits, origin, producer};
use eew_core::ManualClock;
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp};
use eew_protocol::{COMMAND_SCHEMA, ClientReducer, CommandArguments, CommandStatus};

fn service() -> BackendService {
    BackendService::new(
        "service.demo.1",
        "epoch.demo.1",
        producer(),
        origin(),
        limits(),
    )
    .unwrap()
}

fn hello() -> ClientHello {
    crate::client_hello(
        "console.1",
        producer().build,
        origin(),
        u64::from(crate::DEFAULT_MAX_FRAME_BYTES),
    )
    .unwrap()
}

fn command(id: &str, kind: CommandType) -> Command {
    Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: identity(&format!("message.{id}")).unwrap(),
        command_id: identity(id).unwrap(),
        generated_utc: origin(),
        client_instance_id: identity("console.1").unwrap(),
        expected_service_instance_id: identity("service.demo.1").unwrap(),
        expected_stream_epoch: identity("epoch.demo.1").unwrap(),
        command_type: kind,
        arguments: CommandArguments::default(),
    }
}

fn manual() -> ManualClock {
    ManualClock::new(
        ServerReceiptTimestamp::new(origin().utc()),
        MonotonicTimestamp::from_nanos(0),
    )
}

struct CountedClock {
    clock: ManualClock,
    reads: Arc<std::sync::atomic::AtomicUsize>,
}
impl eew_core::Clock for CountedClock {
    fn now(&self) -> Result<eew_core::ClockReading, eew_core::ClockError> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        eew_core::Clock::now(&self.clock)
    }
}

async fn next(connection: &mut Connection) -> Emission {
    tokio::time::timeout(std::time::Duration::from_secs(2), connection.output.recv())
        .await
        .unwrap()
        .unwrap()
}

#[test]
fn connection_closure_during_checkpoint_preserves_reconnect_and_writer_order() {
    for (replacement, deadline) in [(false, false), (true, false), (false, true)] {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let temp = tempfile::tempdir().unwrap();
            let (file, absent) = crate::reconstruction::ReconstructionFile::open(
                &temp.path().join("private-replay.json"),
                eew_domain::ContentHash::from_bytes([3; 32]),
            )
            .unwrap();
            let mut backend = BackendService::new_with_site_registry(
                "service.demo.1",
                "epoch.demo.1",
                producer(),
                origin(),
                limits(),
                crate::SiteRegistry::load_local_file(temp.path().join("private-sites.json"), 32)
                    .unwrap(),
            )
            .unwrap();
            backend
                .attach_reconstruction_file(file.clone(), absent)
                .unwrap();
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let occupying = tokio::task::spawn_blocking(move || {
                entered_tx.send(()).unwrap();
                release_rx
                    .recv_timeout(std::time::Duration::from_secs(15))
                    .unwrap();
            });
            entered_rx.await.unwrap();
            let (owner, task) = ExecutionHandle::spawn(backend);
            let (server, mut client) = tokio::io::duplex(8192);
            let handle = owner.clone();
            let serving =
                tokio::spawn(async move { session::serve_owned(server, &handle, None).await });
            crate::write_frame(
                &mut client,
                &LogicalMessage::ClientHello(Box::new(hello())),
                crate::DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .unwrap();
            let greeting: LogicalMessage =
                crate::read_frame(&mut client, crate::DEFAULT_MAX_FRAME_BYTES)
                    .await
                    .unwrap();
            assert!(matches!(greeting, LogicalMessage::ServerHello(_)));
            wait_for(|| file.writing()).await;
            let prior = if !replacement {
                drop(client);
                assert!(serving.await.unwrap().is_ok());
                None
            } else {
                // Keep A open: connecting B must cancel A's pending writer.
                Some((client, serving))
            };
            let (server, mut client) = tokio::io::duplex(8192);
            let handle = owner.clone();
            let serving =
                tokio::spawn(async move { session::serve_owned(server, &handle, None).await });
            crate::write_frame(
                &mut client,
                &LogicalMessage::ClientHello(Box::new(hello())),
                crate::DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .unwrap();
            let greeting: LogicalMessage =
                crate::read_frame(&mut client, crate::DEFAULT_MAX_FRAME_BYTES)
                    .await
                    .unwrap();
            assert!(matches!(greeting, LogicalMessage::ServerHello(_)));
            if let Some((prior_client, prior_serving)) = prior {
                assert!(matches!(
                    prior_serving.await.unwrap(),
                    Err(SessionError::OutputLagged)
                ));
                drop(prior_client);
            }
            if deadline {
                // The orphaned acknowledgement still has its original five-
                // second deadline. A genuine timeout must remain fatal even
                // if the blocking disk operation eventually succeeds.
                let refusal: LogicalMessage = tokio::time::timeout(
                    std::time::Duration::from_secs(6),
                    crate::read_frame(&mut client, crate::DEFAULT_MAX_FRAME_BYTES),
                )
                .await
                .unwrap()
                .unwrap();
                assert!(matches!(refusal, LogicalMessage::ProtocolError(error)
                    if error.error.category == eew_protocol::ErrorCategory::StorageFailure
                    && error.error.recoverability == eew_protocol::Recoverability::Fatal));
                assert!(matches!(
                    serving.await.unwrap(),
                    Err(SessionError::Reconstruction(_))
                ));
                drop(client);
                release_tx.send(()).unwrap();
                occupying.await.unwrap();
                wait_for(|| !file.writing()).await;
                drop(owner);
                let mut finished = task.await.unwrap();
                assert!(
                    file.start(&finished.reconstruction_checkpoint().unwrap().unwrap())
                        .is_err(),
                    "late success must not clear a real timeout latch"
                );
                return;
            }
            release_tx.send(()).unwrap();
            occupying.await.unwrap();
            let snapshot: LogicalMessage = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                crate::read_frame(&mut client, crate::DEFAULT_MAX_FRAME_BYTES),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(
                matches!(snapshot, LogicalMessage::Snapshot(_)),
                "successful pending checkpoint must not latch the shared file"
            );
            drop(client);
            assert!(serving.await.unwrap().is_ok());
            drop(owner);
            let mut finished = task.await.unwrap();
            file.start(&finished.reconstruction_checkpoint().unwrap().unwrap())
                .unwrap()
                .await
                .unwrap()
                .unwrap();
        });
    }
}

#[tokio::test]
async fn blocked_transport_does_not_stop_owner_and_reconnect_has_exact_native_state() {
    use tokio::io::AsyncReadExt;
    let clock = manual();
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut backend = service();
    backend
        .enable_backend_replay(Arc::new(CountedClock {
            clock: clock.clone(),
            reads: reads.clone(),
        }))
        .unwrap();
    backend.handle(&command("play", CommandType::Play)).unwrap();
    let (owner, task) = ExecutionHandle::spawn(backend);
    let (server, mut client) = tokio::io::duplex(128);
    let serving_owner = owner.clone();
    let serving =
        tokio::spawn(async move { session::serve_owned(server, &serving_owner, None).await });
    crate::write_frame(
        &mut client,
        &LogicalMessage::ClientHello(Box::new(hello())),
        crate::DEFAULT_MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    // Observe only the length header, proving the greeting write has begun.
    // Its body remains blocked on the 128-byte pipe.
    client.read_u32().await.unwrap();
    let before = reads.load(std::sync::atomic::Ordering::SeqCst);
    clock
        .advance(DurationNanos::from_nanos(7_000_000_000))
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert!(
        reads.load(std::sync::atomic::Ordering::SeqCst) > before,
        "owner did not service replay while the greeting writer was blocked"
    );
    let mut reconnect = owner.connect(hello()).await.unwrap();
    let emission = next(&mut reconnect).await;
    let LogicalMessage::Snapshot(snapshot) = &emission.messages[1] else {
        panic!("snapshot");
    };
    assert_eq!(snapshot.clock.replay_position_ns, Some(7_000_000_000));
    let mut expected = service();
    expected.advance_to(7_000_000_000).unwrap();
    assert_eq!(snapshot.products, expected.snapshot().products);
    assert!(matches!(
        serving.await.unwrap(),
        Err(SessionError::OutputLagged)
    ));
    drop(emission);
    drop(reconnect);
    drop(owner);
    let finished = task.await.unwrap();
    assert_eq!(finished.position_ns(), 7_000_000_000);
}

#[tokio::test]
async fn legacy_borrowed_session_stalls_replay_during_the_same_blocked_greeting() {
    use tokio::io::AsyncReadExt;
    let clock = manual();
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut backend = service();
    backend
        .enable_backend_replay(Arc::new(CountedClock {
            clock: clock.clone(),
            reads: reads.clone(),
        }))
        .unwrap();
    backend.handle(&command("play", CommandType::Play)).unwrap();
    let (server, mut client) = tokio::io::duplex(128);
    let serving = tokio::spawn(async move {
        let outcome = crate::ClientSession::handshake(server, &mut backend).await;
        assert!(outcome.is_err());
        drop(outcome);
        backend
    });
    crate::write_frame(
        &mut client,
        &LogicalMessage::ClientHello(Box::new(hello())),
        crate::DEFAULT_MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    client.read_u32().await.unwrap();
    let before = reads.load(std::sync::atomic::Ordering::SeqCst);
    clock
        .advance(DurationNanos::from_nanos(7_000_000_000))
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), before);
    drop(client);
    assert_eq!(serving.await.unwrap().position_ns(), 0);
}

#[tokio::test]
async fn backlog_count_disconnects_client_but_owner_keeps_running() {
    let clock = manual();
    let mut backend = service();
    backend
        .enable_backend_replay(Arc::new(clock.clone()))
        .unwrap();
    let (owner, task) = ExecutionHandle::spawn(backend);
    let mut connection = owner.connect(hello()).await.unwrap();
    drop(next(&mut connection).await);
    owner
        .command(connection.generation, command("play", CommandType::Play))
        .await
        .unwrap();
    for index in 0..OUTPUT_CAPACITY {
        owner
            .command(
                connection.generation,
                command(&format!("snapshot.{index}"), CommandType::RequestResnapshot),
            )
            .await
            .unwrap();
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        connection.failure.changed(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        *connection.failure.borrow(),
        Some(Failure::Lagged)
    ));
    clock
        .advance(DurationNanos::from_nanos(5_000_000_000))
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    drop(connection);
    drop(owner);
    assert_eq!(task.await.unwrap().position_ns(), 5_000_000_000);
}

#[tokio::test]
async fn encoded_byte_budget_includes_inflight_output_and_releases_on_drop() {
    let mut backend = service();
    let mut preparations = Preparations::new(Arc::new(
        crate::service::PreparedReplay::prepare_cancellable,
    ));
    let (mut connection, outbox) = connect(&mut backend, &mut preparations, hello(), 1).unwrap();
    let outbox = outbox.unwrap();
    drop(next(&mut connection).await);
    let mut error = session::protocol_error(
        &mut backend,
        eew_protocol::ErrorCategory::MalformedMessage,
        "test",
        eew_protocol::Recoverability::RetrySameConnection,
    )
    .unwrap();
    error.error.details =
        Some(serde_json::json!({"padding": "x".repeat(16 * 1024 * 1024 - 64 * 1024)}));
    let message = LogicalMessage::ProtocolError(Box::new(error));
    assert!(
        outbox
            .enqueue(&mut backend, vec![message.clone()], false)
            .unwrap()
    );
    let writing = next(&mut connection).await;
    let charged = OUTPUT_BYTES - outbox.bytes.available_permits();
    assert!(charged > 15 * 1024 * 1024);
    assert!(
        outbox
            .enqueue(&mut backend, vec![message.clone()], false)
            .unwrap()
    );
    assert!(
        outbox
            .enqueue(&mut backend, vec![message.clone()], false)
            .unwrap()
    );
    assert!(
        outbox
            .enqueue(&mut backend, vec![message.clone()], false)
            .unwrap()
    );
    assert!(!outbox.enqueue(&mut backend, vec![message], false).unwrap());
    assert!(matches!(
        *connection.failure.borrow(),
        Some(Failure::Lagged)
    ));
    let before = outbox.bytes.available_permits();
    drop(writing);
    assert_eq!(outbox.bytes.available_permits(), before + charged);
}

#[tokio::test]
async fn owner_transport_orders_state_before_result_and_preserves_partial_reads() {
    use tokio::io::AsyncWriteExt;
    let clock = manual();
    let mut backend = service();
    backend
        .enable_backend_replay(Arc::new(clock.clone()))
        .unwrap();
    let (owner, task) = ExecutionHandle::spawn(backend);
    let (server, mut client) = tokio::io::duplex(4096);
    let serving_owner = owner.clone();
    let serving =
        tokio::spawn(async move { session::serve_owned(server, &serving_owner, None).await });
    crate::write_frame(
        &mut client,
        &LogicalMessage::ClientHello(Box::new(hello())),
        crate::DEFAULT_MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let greeting: LogicalMessage = crate::read_frame(&mut client, crate::DEFAULT_MAX_FRAME_BYTES)
        .await
        .unwrap();
    assert!(matches!(greeting, LogicalMessage::ServerHello(_)));
    let initial: LogicalMessage = crate::read_frame(&mut client, crate::DEFAULT_MAX_FRAME_BYTES)
        .await
        .unwrap();
    let LogicalMessage::Snapshot(initial) = initial else {
        panic!("snapshot");
    };
    let mut reducer = ClientReducer::new(limits());
    reducer.apply_snapshot(&initial).unwrap();
    crate::write_frame(
        &mut client,
        &LogicalMessage::Command(Box::new(command("play", CommandType::Play))),
        crate::DEFAULT_MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    read_result(&mut client, &mut reducer, "play").await;
    let pending = LogicalMessage::Command(Box::new(command(
        "resnapshot",
        CommandType::RequestResnapshot,
    )));
    let body = serde_json::to_vec(&pending).unwrap();
    let header = u32::try_from(body.len()).unwrap().to_be_bytes();
    client.write_all(&header[..2]).await.unwrap();
    clock
        .advance(DurationNanos::from_nanos(1_000_000_000))
        .unwrap();
    let updated: LogicalMessage = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        crate::read_frame(&mut client, crate::DEFAULT_MAX_FRAME_BYTES),
    )
    .await
    .unwrap()
    .unwrap();
    let LogicalMessage::Delta(delta) = updated else {
        panic!("tick delta during partial frame");
    };
    reducer.apply_delta(&delta).unwrap();
    client.write_all(&header[2..]).await.unwrap();
    client.write_all(&body).await.unwrap();
    read_result(&mut client, &mut reducer, "resnapshot").await;
    let snapshot: LogicalMessage = crate::read_frame(&mut client, crate::DEFAULT_MAX_FRAME_BYTES)
        .await
        .unwrap();
    let LogicalMessage::Snapshot(snapshot) = snapshot else {
        panic!("requested snapshot");
    };
    reducer.apply_snapshot(&snapshot).unwrap();
    assert_eq!(snapshot.clock.replay_position_ns, Some(1_000_000_000));
    crate::write_frame(
        &mut client,
        &LogicalMessage::Command(Box::new(command("disconnect", CommandType::Disconnect))),
        crate::DEFAULT_MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    read_result(&mut client, &mut reducer, "disconnect").await;
    drop(client);
    serving.await.unwrap().unwrap();
    drop(owner);
    assert_eq!(task.await.unwrap().position_ns(), 1_000_000_000);
}

#[tokio::test]
async fn publication_clock_is_sampled_after_greeting_write_at_state_writer_admission() {
    use tokio::io::AsyncReadExt;
    let clock = manual();
    let backend = BackendService::new_with_publication_clock(
        "service.demo.1",
        "epoch.demo.1",
        producer(),
        origin(),
        limits(),
        Arc::new(clock.clone()),
    )
    .unwrap();
    let (owner, task) = ExecutionHandle::spawn(backend);
    let (server, mut client) = tokio::io::duplex(128);
    let serving_owner = owner.clone();
    let serving =
        tokio::spawn(async move { session::serve_owned(server, &serving_owner, None).await });
    crate::write_frame(
        &mut client,
        &LogicalMessage::ClientHello(Box::new(hello())),
        crate::DEFAULT_MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let length = client.read_u32().await.unwrap();
    clock
        .advance(DurationNanos::from_nanos(21_000_000_000))
        .unwrap();
    let mut body = vec![0; length as usize];
    client.read_exact(&mut body).await.unwrap();
    let greeting: LogicalMessage = serde_json::from_slice(&body).unwrap();
    assert!(matches!(greeting, LogicalMessage::ServerHello(_)));
    let snapshot: LogicalMessage = crate::read_frame(&mut client, crate::DEFAULT_MAX_FRAME_BYTES)
        .await
        .unwrap();
    let LogicalMessage::Snapshot(snapshot) = snapshot else {
        panic!("snapshot");
    };
    assert_eq!(
        snapshot.backend_publication.unwrap().at_monotonic.nanos(),
        21_000_000_000
    );
    assert_eq!(snapshot.clock.replay_position_ns, Some(0));
    drop(client);
    serving.await.unwrap().unwrap();
    drop(owner);
    task.await.unwrap();
}

async fn read_result(client: &mut tokio::io::DuplexStream, reducer: &mut ClientReducer, id: &str) {
    loop {
        let message: LogicalMessage = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            crate::read_frame(client, crate::DEFAULT_MAX_FRAME_BYTES),
        )
        .await
        .unwrap()
        .unwrap();
        match message {
            LogicalMessage::Delta(delta) => {
                reducer.apply_delta(&delta).unwrap();
            }
            LogicalMessage::CommandResult(result) => {
                assert_eq!(result.command_id.as_str(), id);
                assert_eq!(result.status, CommandStatus::Completed);
                break;
            }
            _ => panic!("unexpected command response"),
        }
    }
}

#[tokio::test]
async fn signed_owner_transport_orders_products_and_reconnects_without_unsigned_fallback() {
    use eew_protocol::signed::{
        DevelopmentSigner, SignedReceiver, SignedSessionRequest, TrustedBackendKey,
    };
    let document =
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    let signer = DevelopmentSigner::from_pkcs8(document.as_ref()).unwrap();
    let key = TrustedBackendKey::from_hex(&signer.public_key_hex()).unwrap();
    let (owner, task) = ExecutionHandle::spawn(service());
    let mut expected = Vec::new();
    for reconnect in [false, true] {
        let request = SignedSessionRequest::new(hello()).unwrap();
        // All receipt readings for this verifier share one monotonic epoch.
        let receipt_clock = eew_core::SystemClock::new();
        let mut verifier = SignedReceiver::new(
            vec![key.clone()],
            request.session_nonce,
            crate::DEFAULT_MAX_FRAME_BYTES,
        )
        .unwrap();
        let (server, mut client) = tokio::io::duplex(4096);
        let serving_owner = owner.clone();
        let signing = signer.clone();
        let serving = tokio::spawn(async move {
            session::serve_owned(server, &serving_owner, Some(signing)).await
        });
        crate::write_frame(&mut client, &request, crate::DEFAULT_MAX_FRAME_BYTES)
            .await
            .unwrap();
        assert!(matches!(
            signed_frame(&mut client, &mut verifier, &receipt_clock).await,
            LogicalMessage::ServerHello(_)
        ));
        let LogicalMessage::Snapshot(snapshot) =
            signed_frame(&mut client, &mut verifier, &receipt_clock).await
        else {
            panic!("snapshot");
        };
        let mut reducer = ClientReducer::new(limits());
        reducer.apply_snapshot(&snapshot).unwrap();
        if reconnect {
            assert_eq!(snapshot.products, expected);
        } else {
            let mut step = command("signed.step", CommandType::Step);
            step.arguments.step_duration_ns = Some(7_000_000_000);
            crate::write_frame(
                &mut client,
                &LogicalMessage::Command(Box::new(step)),
                crate::DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .unwrap();
            let LogicalMessage::Delta(delta) =
                signed_frame(&mut client, &mut verifier, &receipt_clock).await
            else {
                panic!("delta before result");
            };
            assert!(!delta.changes.is_empty());
            reducer.apply_delta(&delta).unwrap();
            let LogicalMessage::CommandResult(result) =
                signed_frame(&mut client, &mut verifier, &receipt_clock).await
            else {
                panic!("result");
            };
            assert_eq!(result.status, CommandStatus::Completed);
            expected = reducer.products().into_iter().cloned().collect();
        }
        drop(client);
        serving.await.unwrap().unwrap();
    }
    let (server, mut client) = tokio::io::duplex(4096);
    crate::write_frame(
        &mut client,
        &LogicalMessage::ClientHello(Box::new(hello())),
        crate::DEFAULT_MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    assert!(
        session::serve_owned(server, &owner, Some(signer))
            .await
            .is_err()
    );
    drop(owner);
    task.await.unwrap();
}

async fn signed_frame(
    client: &mut tokio::io::DuplexStream,
    verifier: &mut eew_protocol::signed::SignedReceiver,
    clock: &eew_core::SystemClock,
) -> LogicalMessage {
    use eew_core::Clock;
    use eew_protocol::signed::{ReceiveClock, SignedMessage, VerifiedMessage, signed_frame_limit};
    let frame: SignedMessage = crate::read_frame(
        client,
        signed_frame_limit(crate::DEFAULT_MAX_FRAME_BYTES).unwrap(),
    )
    .await
    .unwrap();
    let now = clock.now().unwrap();
    let VerifiedMessage::New(message) = verifier
        .verify(
            &frame,
            ReceiveClock {
                utc: eew_protocol::ProtocolTimestamp::from_utc(now.utc.utc()),
                monotonic: now.monotonic,
            },
        )
        .unwrap()
    else {
        panic!("new signed message");
    };
    *message
}

fn open(id: &str, path: &std::path::Path) -> Command {
    let mut command = command(id, CommandType::OpenVerifiedReplay);
    command.arguments.descriptor_path = Some(path.display().to_string());
    command
}

async fn wait_for(test: impl Fn() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !test() {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn actor_refuses_a_mismatched_descriptor_before_reading_its_references() {
    let directory = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(directory.path()).unwrap();
    let mut backend = service();
    let opened = backend
        .handle(&open("setup.digest", &written.descriptor))
        .unwrap();
    assert_eq!(opened.result.status, CommandStatus::Completed);
    let epoch = backend.stream_epoch().clone();
    let retained_digest = backend
        .session()
        .unwrap()
        .verified
        .descriptor_origin()
        .unwrap()
        .1;
    let mut substituted: crate::historical::HistoricalSession =
        serde_json::from_slice(&std::fs::read(&written.descriptor).unwrap()).unwrap();
    substituted.files[0].path = "absent-authored-reference.mseed".into();
    std::fs::write(
        &written.descriptor,
        serde_json::to_vec(&substituted).unwrap(),
    )
    .unwrap();

    let (owner, task) = ExecutionHandle::spawn(backend);
    let mut connection = owner.connect(hello()).await.unwrap();
    drop(next(&mut connection).await);

    let mut request = open("replacement.digest", &written.descriptor);
    request.expected_stream_epoch = epoch.clone();
    request.arguments.expected_descriptor_sha256 = Some(retained_digest);
    owner.command(connection.generation, request).await.unwrap();
    loop {
        let emission = next(&mut connection).await;
        assert!(
            !emission
                .messages
                .iter()
                .any(|message| matches!(message, LogicalMessage::Snapshot(_)))
        );
        if let Some(result) = emission.messages.iter().find_map(|message| match message {
            LogicalMessage::CommandResult(result)
                if result.command_id.as_str() == "replacement.digest" =>
            {
                Some(result)
            }
            _ => None,
        }) {
            assert_eq!(result.status, CommandStatus::Rejected);
            assert_eq!(result.stream_epoch, epoch);
            assert!(
                result
                    .error
                    .as_ref()
                    .is_some_and(|error| error.message.contains("descriptor SHA-256"))
            );
            break;
        }
    }

    drop(connection);
    drop(owner);
    let backend = task.await.unwrap();
    assert_eq!(backend.stream_epoch(), &epoch);
    assert_eq!(
        backend
            .session()
            .unwrap()
            .verified
            .descriptor_origin()
            .unwrap()
            .1,
        retained_digest,
    );
}

#[tokio::test]
async fn reconnect_retires_an_unadopted_pinned_open_before_the_snapshot() {
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant},
    };
    let ready = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let saw_cancel = Arc::new(AtomicBool::new(false));
    let entered = ready.clone();
    let gate = release.clone();
    let cancelled = saw_cancel.clone();
    let prepare: Arc<preparing::Prepare> = Arc::new(move |producer, path, descriptor_pin, stop| {
        // Model a worker whose last I/O completes successfully after its
        // cancellation signal. The result must still be ineligible for adoption.
        let prepared = crate::service::PreparedReplay::prepare_cancellable(
            producer,
            path,
            descriptor_pin,
            &|| false,
        )?;
        entered.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !gate.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        if !gate.load(Ordering::SeqCst) {
            return Err("authored blocked preparation exceeded its test deadline".to_owned());
        }
        cancelled.store(stop(), Ordering::SeqCst);
        Ok(prepared)
    });
    let directory = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(directory.path()).unwrap();
    let mut backend = service();
    let prior = backend
        .handle(&open("setup.reconnect.digest", &written.descriptor))
        .unwrap()
        .snapshot
        .unwrap();
    let epoch = prior.stream_epoch.clone();
    let digest = backend
        .session()
        .unwrap()
        .verified
        .descriptor_origin()
        .unwrap()
        .1;

    let (owner, task) = ExecutionHandle::spawn_preparer(backend, prepare);
    let mut original = owner.connect(hello()).await.unwrap();
    drop(next(&mut original).await);
    let mut request = open("reconnect.pinned", &written.descriptor);
    request.expected_stream_epoch = epoch.clone();
    request.arguments.expected_descriptor_sha256 = Some(digest);
    owner
        .command(original.generation, request.clone())
        .await
        .unwrap();
    wait_for(|| ready.load(Ordering::SeqCst)).await;
    drop(original);

    let mut reconnected = owner.connect(hello()).await.unwrap();
    let greeting = next(&mut reconnected).await;
    let greeting_snapshot = greeting
        .messages
        .iter()
        .find_map(|message| match message {
            LogicalMessage::Snapshot(snapshot) => Some(snapshot),
            _ => None,
        })
        .unwrap();
    assert_eq!(greeting_snapshot.stream_epoch, epoch);
    assert_eq!(greeting_snapshot.products, prior.products);

    owner
        .command(reconnected.generation, request)
        .await
        .unwrap();
    let retry = next(&mut reconnected).await;
    assert!(retry.messages.iter().any(|message| matches!(
        message,
        LogicalMessage::CommandResult(result)
            if result.command_id.as_str() == "reconnect.pinned"
                && result.status == CommandStatus::Superseded
                && result.stream_epoch == epoch
    )));
    release.store(true, Ordering::SeqCst);
    wait_for(|| saw_cancel.load(Ordering::SeqCst)).await;
    drop(reconnected);
    drop(owner);
    let mut backend = task.await.unwrap();
    assert_eq!(backend.stream_epoch(), &epoch);
    assert_eq!(backend.snapshot().products, prior.products);
}

#[tokio::test]
async fn slow_preparation_does_not_stop_replay_and_reset_cancels_without_activation() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let started = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::new(AtomicBool::new(false));
    let entering = started.clone();
    let stopped = cancelled.clone();
    let prepare: Arc<preparing::Prepare> =
        Arc::new(move |_producer, _path, _descriptor_pin, stop| {
            entering.store(true, Ordering::SeqCst);
            while !stop() {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            stopped.store(true, Ordering::SeqCst);
            Err("cancelled authored slow-preparation fault".to_owned())
        });
    let clock = manual();
    let mut backend = service();
    backend
        .enable_backend_replay(Arc::new(clock.clone()))
        .unwrap();
    backend.handle(&command("play", CommandType::Play)).unwrap();
    let (owner, task) = ExecutionHandle::spawn_preparer(backend, prepare);
    let mut connection = owner.connect(hello()).await.unwrap();
    drop(next(&mut connection).await);
    owner
        .command(
            connection.generation,
            open(
                "slow.open",
                std::path::Path::new("authored-slow-preparation.json"),
            ),
        )
        .await
        .unwrap();
    wait_for(|| started.load(Ordering::SeqCst)).await;
    clock
        .advance(DurationNanos::from_nanos(5_000_000_000))
        .unwrap();
    loop {
        let emission = next(&mut connection).await;
        if emission.messages.iter().any(|m| matches!(m, LogicalMessage::Delta(d) if d.clock.replay_position_ns==Some(5_000_000_000))) { break; }
    }
    owner
        .command(connection.generation, command("reset", CommandType::Reset))
        .await
        .unwrap();
    let mut superseded = false;
    loop {
        let emission = next(&mut connection).await;
        let mut reset = false;
        for message in emission.messages.iter() {
            if let LogicalMessage::CommandResult(result) = message {
                if result.command_id.as_str() == "slow.open" {
                    assert_eq!(result.status, CommandStatus::Superseded);
                    superseded = true;
                }
                if result.command_id.as_str() == "reset" {
                    assert_eq!(result.status, CommandStatus::Completed);
                    reset = true;
                }
            }
        }
        if reset {
            break;
        }
    }
    assert!(superseded);
    wait_for(|| cancelled.load(Ordering::SeqCst)).await;
    drop(connection);
    drop(owner);
    let finished = task.await.unwrap();
    assert!(finished.session().is_none());
    assert_eq!(finished.mode(), eew_protocol::BackendMode::OfflineDemo);
    assert_eq!(finished.position_ns(), 0);
}

#[tokio::test]
async fn superseded_worker_must_finish_before_latest_replacement_starts() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let release = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let counts = calls.clone();
    let live = active.clone();
    let peak = maximum.clone();
    let gate = release.clone();
    let prepare: Arc<preparing::Prepare> = Arc::new(move |producer, path, descriptor_pin, stop| {
        let index = counts.fetch_add(1, Ordering::SeqCst);
        let now = live.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(now, Ordering::SeqCst);
        if index == 0 {
            while !gate.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        let result = crate::service::PreparedReplay::prepare_cancellable(
            producer,
            path,
            descriptor_pin,
            stop,
        );
        live.fetch_sub(1, Ordering::SeqCst);
        result
    });
    let mut lane = preparing::Preparations::new(prepare);
    let mut backend = service();
    let dir = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(dir.path()).unwrap();
    assert!(
        lane.admit(
            &mut backend,
            1,
            Box::new(open("first", &written.descriptor))
        )
        .is_empty()
    );
    wait_for(|| calls.load(Ordering::SeqCst) == 1).await;
    let second = lane.admit(
        &mut backend,
        1,
        Box::new(open("second", &written.descriptor)),
    );
    assert_eq!(second[0].outcome.result.status, CommandStatus::Superseded);
    let third = lane.admit(
        &mut backend,
        1,
        Box::new(open("third", &written.descriptor)),
    );
    assert_eq!(third[0].outcome.result.command_id.as_str(), "second");
    assert_eq!(third[0].outcome.result.status, CommandStatus::Superseded);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(backend.session().is_none());
    release.store(true, Ordering::SeqCst);
    let obsolete = lane.wait().await;
    assert!(obsolete.is_err());
    assert!(lane.finish(&mut backend, obsolete).is_empty());
    let latest = lane.wait().await;
    let completed = lane.finish(&mut backend, latest);
    assert_eq!(completed[0].outcome.result.command_id.as_str(), "third");
    assert_eq!(completed[0].outcome.result.status, CommandStatus::Completed);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(maximum.load(Ordering::SeqCst), 1);
    assert!(backend.session().is_some());
    assert!(!lane.has_worker());
}

#[tokio::test]
async fn pending_and_completed_open_retries_prepare_once_and_preserve_identity() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let release = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let gate = release.clone();
    let count = calls.clone();
    let prepare: Arc<preparing::Prepare> = Arc::new(move |producer, path, descriptor_pin, stop| {
        count.fetch_add(1, Ordering::SeqCst);
        while !gate.load(Ordering::SeqCst) && !stop() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        crate::service::PreparedReplay::prepare_cancellable(producer, path, descriptor_pin, stop)
    });
    let mut lane = preparing::Preparations::new(prepare);
    let mut backend = service();
    let dir = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(dir.path()).unwrap();
    let request = open("once", &written.descriptor);
    assert!(
        lane.admit(&mut backend, 1, Box::new(request.clone()))
            .is_empty()
    );
    wait_for(|| calls.load(Ordering::SeqCst) == 1).await;
    assert!(
        lane.admit(&mut backend, 2, Box::new(request.clone()))
            .is_empty()
    );
    let mut conflict = request.clone();
    conflict.arguments.descriptor_path = Some("different.json".to_owned());
    let refused = lane.admit(&mut backend, 2, Box::new(conflict));
    assert_eq!(refused[0].outcome.result.status, CommandStatus::Rejected);
    release.store(true, Ordering::SeqCst);
    let result = lane.wait().await;
    let completed = lane.finish(&mut backend, result);
    assert_eq!(completed[0].generation, 2);
    assert_eq!(completed[0].outcome.result.status, CommandStatus::Completed);
    let retried = lane.admit(&mut backend, 2, Box::new(request));
    assert_eq!(retried[0].outcome, completed[0].outcome);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn old_archive_steps_cannot_supersede_a_pending_open() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let release = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let gate = release.clone();
    let entered = started.clone();
    let prepare: Arc<preparing::Prepare> = Arc::new(move |producer, path, descriptor_pin, stop| {
        entered.store(true, Ordering::SeqCst);
        while !gate.load(Ordering::SeqCst) && !stop() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        crate::service::PreparedReplay::prepare_cancellable(producer, path, descriptor_pin, stop)
    });
    let directory = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(directory.path()).unwrap();
    let mut backend = service();
    assert_eq!(
        backend
            .handle(&open("setup.open", &written.descriptor))
            .unwrap()
            .result
            .status,
        CommandStatus::Completed
    );
    let epoch = backend.stream_epoch().clone();
    let (owner, task) = ExecutionHandle::spawn_preparer(backend, prepare);
    let mut connection = owner.connect(hello()).await.unwrap();
    drop(next(&mut connection).await);
    let mut pending = open("replacement.open", &written.descriptor);
    pending.expected_stream_epoch = epoch.clone();
    owner.command(connection.generation, pending).await.unwrap();
    wait_for(|| started.load(Ordering::SeqCst)).await;
    let mut step = command("old.step", CommandType::Step);
    step.expected_stream_epoch = epoch;
    step.arguments.step_duration_ns = Some(1_000_000_000);
    step.validate(limits()).unwrap();
    owner.command(connection.generation, step).await.unwrap();
    let refused = loop {
        let emission = next(&mut connection).await;
        if emission
            .messages
            .iter()
            .any(|m| matches!(m, LogicalMessage::CommandResult(_)))
        {
            break emission;
        }
    };
    assert!(refused.messages.iter().any(|m| matches!(m,
        LogicalMessage::CommandResult(r) if r.command_id.as_str()=="old.step"
            && r.status==CommandStatus::Rejected
            && r.error.as_ref().is_some_and(|e| e.recoverability==eew_protocol::Recoverability::RetrySameConnection)
    )), "an old-session step must leave the requested open pending: {:?}", refused.messages);
    assert!(!refused.messages.iter().any(|m| matches!(m,
        LogicalMessage::CommandResult(r) if r.command_id.as_str()=="replacement.open"
    )));
    drop(refused);
    release.store(true, Ordering::SeqCst);
    let completed = loop {
        let emission = next(&mut connection).await;
        if emission.messages.iter().any(|m| {
            matches!(m,
            LogicalMessage::CommandResult(r) if r.command_id.as_str()=="replacement.open")
        }) {
            break emission;
        }
    };
    assert!(completed.messages.iter().any(|m| matches!(m,
        LogicalMessage::CommandResult(r) if r.command_id.as_str()=="replacement.open" && r.status==CommandStatus::Completed
    )));
    drop(completed);
    drop(connection);
    drop(owner);
    assert!(task.await.unwrap().session().is_some());
}

#[tokio::test]
async fn blocked_forward_work_keeps_pause_reconnect_and_retry_delivery_responsive() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let release = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let gate = release.clone();
    let count = calls.clone();
    let advance: Arc<preparing::Advance> = Arc::new(move |work, target, stop| {
        count.fetch_add(1, Ordering::SeqCst);
        while !gate.load(Ordering::SeqCst) && !stop() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        work.advance(target, stop)
    });
    let dir = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(dir.path()).unwrap();
    let mut backend = service();
    assert_eq!(
        backend
            .handle(&open("setup.open", &written.descriptor))
            .unwrap()
            .result
            .status,
        CommandStatus::Completed
    );
    let epoch = backend.stream_epoch().clone();
    let request = |id, kind| {
        let mut request = command(id, kind);
        request.expected_stream_epoch = epoch.clone();
        request
    };
    let (owner, task) = ExecutionHandle::spawn_workers_with_advance(
        backend,
        Arc::new(crate::service::PreparedReplay::prepare_cancellable),
        Arc::new(crate::service::PendingSiteChange::persist),
        advance,
    );
    let mut original = owner.connect(hello()).await.unwrap();
    drop(next(&mut original).await);
    let mut seek = request("blocked.seek", CommandType::Seek);
    seek.arguments.seek_position_ns = Some(7_000_000_000);
    owner
        .command(original.generation, seek.clone())
        .await
        .unwrap();
    wait_for(|| calls.load(Ordering::SeqCst) == 1).await;
    owner
        .command(
            original.generation,
            request("during.pause", CommandType::Pause),
        )
        .await
        .unwrap();
    let paused = next(&mut original).await;
    assert!(paused.messages.iter().any(|m| matches!(m, LogicalMessage::CommandResult(r) if r.command_id.as_str()=="during.pause" && r.status==CommandStatus::Completed)));
    assert!(paused.messages.iter().any(|m| matches!(m, LogicalMessage::Delta(d) if d.clock.replay_position_ns==Some(0) && d.clock.state==eew_protocol::ClockRunState::Paused)));
    drop(paused);
    let mut current = owner.connect(hello()).await.unwrap();
    let initial = next(&mut current).await;
    assert!(
        initial.messages.iter().any(
            |m| matches!(m, LogicalMessage::Snapshot(s) if s.clock.replay_position_ns==Some(0))
        )
    );
    drop(initial);
    // The pending request is owned by the backend; a reconnect retry only takes
    // over its terminal receipt and cannot schedule another computation.
    owner
        .command(current.generation, seek.clone())
        .await
        .unwrap();
    let mut conflict = seek.clone();
    conflict.arguments.seek_position_ns = Some(8_000_000_000);
    owner.command(current.generation, conflict).await.unwrap();
    let rejected = next(&mut current).await;
    assert!(
        matches!(&rejected.messages[0], LogicalMessage::CommandResult(r) if r.status==CommandStatus::Rejected)
    );
    drop(rejected);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release.store(true, Ordering::SeqCst);
    let completed = next(&mut current).await;
    assert_eq!(completed.messages.len(), 2);
    assert!(
        matches!(&completed.messages[0], LogicalMessage::Snapshot(s) if s.clock.replay_position_ns==Some(7_000_000_000))
    );
    assert!(
        matches!(&completed.messages[1], LogicalMessage::CommandResult(r) if r.command_id==seek.command_id && r.status==CommandStatus::Completed)
    );
    drop(completed);
    owner
        .command(current.generation, seek.clone())
        .await
        .unwrap();
    let retried = next(&mut current).await;
    assert!(retried.messages.iter().any(|m| matches!(m, LogicalMessage::CommandResult(r) if r.command_id==seek.command_id && r.status==CommandStatus::Completed)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    drop(retried);
    // A different connection does not need the old command identity to receive
    // its eventual state cut; only the old terminal receipt is generation-bound.
    release.store(false, Ordering::SeqCst);
    let mut final_seek = request("fresh.seek", CommandType::Seek);
    final_seek.arguments.seek_position_ns = Some(8_000_000_000);
    owner.command(current.generation, final_seek).await.unwrap();
    wait_for(|| calls.load(Ordering::SeqCst) == 2).await;
    let mut fresh = owner.connect(hello()).await.unwrap();
    let greeting = next(&mut fresh).await;
    assert!(greeting.messages.iter().any(|m| matches!(m,
        LogicalMessage::Snapshot(s) if s.clock.replay_position_ns==Some(7_000_000_000)
    )));
    drop(greeting);
    release.store(true, Ordering::SeqCst);
    let adopted = next(&mut fresh).await;
    assert_eq!(adopted.messages.len(), 1);
    assert!(matches!(&adopted.messages[0],
        LogicalMessage::Snapshot(s) if s.clock.replay_position_ns==Some(8_000_000_000)
    ));
    drop(adopted);
    drop(fresh);
    drop(original);
    drop(current);
    drop(owner);
    let finished = task.await.unwrap();
    assert_eq!(finished.position_ns(), 8_000_000_000);
}

#[tokio::test]
async fn reset_and_shutdown_cancel_blocked_forward_work_without_late_adoption() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for reset in [true, false] {
        let started = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let entered = started.clone();
        let cancelled = stopped.clone();
        let advance: Arc<preparing::Advance> = Arc::new(move |work, target, stop| {
            entered.store(true, Ordering::SeqCst);
            while !stop() {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            cancelled.store(true, Ordering::SeqCst);
            work.advance(target, stop)
        });
        let dir = tempfile::tempdir().unwrap();
        let written = crate::demo_session::write(dir.path()).unwrap();
        let mut backend = service();
        assert_eq!(
            backend
                .handle(&open("setup.open", &written.descriptor))
                .unwrap()
                .result
                .status,
            CommandStatus::Completed
        );
        let epoch = backend.stream_epoch().clone();
        let (owner, task) = ExecutionHandle::spawn_workers_with_advance(
            backend,
            Arc::new(crate::service::PreparedReplay::prepare_cancellable),
            Arc::new(crate::service::PendingSiteChange::persist),
            advance,
        );
        let mut connection = owner.connect(hello()).await.unwrap();
        drop(next(&mut connection).await);
        let mut seek = command("cancel.seek", CommandType::Seek);
        seek.expected_stream_epoch = epoch.clone();
        seek.arguments.seek_position_ns = Some(7_000_000_000);
        owner.command(connection.generation, seek).await.unwrap();
        wait_for(|| started.load(Ordering::SeqCst)).await;
        if reset {
            let mut request = command("cancel.reset", CommandType::Reset);
            request.expected_stream_epoch = epoch;
            owner.command(connection.generation, request).await.unwrap();
            let superseded = next(&mut connection).await;
            assert!(superseded.messages.iter().any(|m| matches!(m, LogicalMessage::CommandResult(r) if r.command_id.as_str()=="cancel.seek" && r.status==CommandStatus::Superseded)));
            drop(superseded);
            let reset_result = next(&mut connection).await;
            assert!(reset_result.messages.iter().any(|m| matches!(m, LogicalMessage::CommandResult(r) if r.command_id.as_str()=="cancel.reset" && r.status==CommandStatus::Completed)));
            drop(reset_result);
        }
        drop(connection);
        drop(owner);
        let finished = task.await.unwrap();
        wait_for(|| stopped.load(Ordering::SeqCst)).await;
        assert_eq!(finished.position_ns(), 0);
        assert_eq!(finished.clock().state, eew_protocol::ClockRunState::Paused);
    }
}

#[tokio::test]
async fn admitted_open_survives_connection_change_and_new_client_receives_only_new_state() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let started = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let entering = started.clone();
    let gate = release.clone();
    let prepare: Arc<preparing::Prepare> = Arc::new(move |producer, path, descriptor_pin, stop| {
        entering.store(true, Ordering::SeqCst);
        while !gate.load(Ordering::SeqCst) && !stop() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        crate::service::PreparedReplay::prepare_cancellable(producer, path, descriptor_pin, stop)
    });
    let (owner, task) = ExecutionHandle::spawn_preparer(service(), prepare);
    let mut original = owner.connect(hello()).await.unwrap();
    drop(next(&mut original).await);
    let dir = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(dir.path()).unwrap();
    let request = open("survives", &written.descriptor);
    owner
        .command(original.generation, request.clone())
        .await
        .unwrap();
    wait_for(|| started.load(Ordering::SeqCst)).await;
    drop(original);
    let mut current = owner.connect(hello()).await.unwrap();
    let initial = next(&mut current).await;
    assert!(initial.messages.iter().any(|m|matches!(m,LogicalMessage::Snapshot(s) if s.mode==eew_protocol::BackendMode::OfflineDemo)));
    drop(initial);
    release.store(true, Ordering::SeqCst);
    let completed = next(&mut current).await;
    assert_eq!(completed.messages.len(), 1);
    assert!(
        matches!(&completed.messages[0],LogicalMessage::Snapshot(s) if s.mode==eew_protocol::BackendMode::ArchiveReplay)
    );
    let LogicalMessage::Snapshot(activated) = &completed.messages[0] else {
        unreachable!("checked activation snapshot");
    };
    let mut step = command("survives.advance", CommandType::Step);
    step.expected_stream_epoch = activated.stream_epoch.clone();
    step.arguments.step_duration_ns = Some(7_000_000_000);
    drop(completed);
    owner.command(current.generation, step).await.unwrap();
    let advanced = next(&mut current).await;
    let LogicalMessage::Snapshot(cut) = &advanced.messages[0] else {
        panic!("private replay cut publishes one complete snapshot");
    };
    let (sequence, clock) = (cut.sequence, cut.clock);
    assert_eq!(clock.replay_position_ns, Some(7_000_000_000));
    drop(advanced);
    let mut retry = request.clone();
    retry.message_id = identity("message.survives.retry-after-progress").unwrap();
    owner.command(current.generation, retry).await.unwrap();
    let recovered = next(&mut current).await;
    assert_eq!(recovered.messages.len(), 2);
    let LogicalMessage::Snapshot(snapshot) = &recovered.messages[0] else {
        panic!("retry must recover the current cut rather than replay the activation");
    };
    assert_eq!(snapshot.sequence, sequence);
    assert_eq!(snapshot.clock, clock);
    assert!(
        matches!(&recovered.messages[1], LogicalMessage::CommandResult(result)
        if result.command_id == request.command_id && result.status == CommandStatus::Completed)
    );
    drop(recovered);
    drop(current);
    drop(owner);
    let mut finished = task.await.unwrap();
    assert_eq!(
        finished.handle(&request).unwrap().result.status,
        CommandStatus::Completed
    );
    assert_eq!(
        finished
            .session()
            .unwrap()
            .verified
            .descriptor_origin()
            .unwrap()
            .0,
        &written.descriptor
    );
}

#[tokio::test]
async fn oversized_timed_replay_cut_delivers_snapshot_and_keeps_running() {
    let mut limits = crate::test_support::limits();
    limits.maximum_delta_changes = 1;
    let mut backend = BackendService::new(
        "service.demo.1",
        "epoch.demo.1",
        crate::test_support::producer(),
        crate::test_support::origin(),
        limits,
    )
    .unwrap();
    let clock = manual();
    backend
        .enable_backend_replay(Arc::new(clock.clone()))
        .unwrap();
    let epoch = backend.stream_epoch().clone();
    let (owner, task) = ExecutionHandle::spawn(backend);
    let mut connection = owner.connect(hello()).await.unwrap();
    drop(next(&mut connection).await);
    owner
        .command(
            connection.generation,
            command("play-large-cut", CommandType::Play),
        )
        .await
        .unwrap();
    drop(next(&mut connection).await);
    clock
        .advance(DurationNanos::from_nanos(7_000_000_000))
        .unwrap();
    let mut ready = None;
    for _ in 0..=OUTPUT_CAPACITY {
        let emission = next(&mut connection).await;
        if emission
            .messages
            .iter()
            .any(|message| matches!(message, LogicalMessage::Snapshot(_)))
        {
            ready = Some(emission);
            break;
        }
        // An already queued zero-time heartbeat may precede the advanced cut.
        // Accept no scientific changes or nonzero-position delta in its place.
        assert_eq!(emission.messages.len(), 1);
        assert!(matches!(&emission.messages[0], LogicalMessage::Delta(delta)
            if delta.changes.is_empty() && delta.sequence == delta.previous_sequence
            && delta.clock.replay_position_ns == Some(0)));
    }
    let cut = ready.expect("complete replay cut required within the bounded mailbox");
    assert_eq!(cut.messages.len(), 1);
    let LogicalMessage::Snapshot(snapshot) = &cut.messages[0] else {
        unreachable!("checked snapshot");
    };
    snapshot.validate_publication_draft(limits).unwrap();
    assert_eq!(snapshot.stream_epoch, epoch);
    assert_eq!(snapshot.clock.replay_position_ns, Some(7_000_000_000));
    assert_eq!(snapshot.clock.state, eew_protocol::ClockRunState::Running);
    drop(cut);
    drop(connection);
    drop(owner);
    assert_eq!(task.await.unwrap().position_ns(), 7_000_000_000);
}
