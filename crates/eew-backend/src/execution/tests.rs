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
    let (mut connection, outbox) = connect(&mut backend, hello(), 1).unwrap();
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
