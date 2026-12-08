//! What a client actually experiences, over a real byte stream.
//!
//! These run over `tokio::io::duplex`, which is a pipe with the same ordering
//! and back-pressure behaviour as a socket without needing a platform endpoint
//! or a spare port. What they exercise is the part that is easy to get wrong
//! and invisible in unit tests: what the client is sent first, in what order,
//! and what happens when it sends something the backend was not expecting.

use std::{
    collections::VecDeque,
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use eew_backend::{
    BackendService, ClientSession, DEFAULT_MAX_FRAME_BYTES, DURATION_NS, FrameError, QUALIFICATION,
    Served, SessionError, client_hello, read_frame, write_frame,
};
use eew_core::{Clock, ClockError, ClockReading, ManualClock};
use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_protocol::{
    BackendPublication, BoundaryClockQuality, BuildIdentity, COMMAND_SCHEMA, ClientHello,
    ClientReducer, ClockRunState, Command, CommandArguments, CommandStatus, CommandType,
    DeleteMonitoredSite, HelloDirection, Limits, LocationSource, LogicalMessage,
    MonitoredSiteDraft, OpaqueId, PROTOCOL_VERSION, ProducerIdentity, ProductKind,
    ProtocolTimestamp, ReducerState, Revision, Sha256Hex, SitePersistencePolicy, SitePrivacyPolicy,
};
use tokio::io::{DuplexStream, duplex};

fn id(value: &str) -> Result<OpaqueId, Box<dyn Error>> {
    Ok(OpaqueId::new("test", value)?)
}

fn origin() -> Result<ProtocolTimestamp, Box<dyn Error>> {
    Ok(ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?)
}

fn build() -> Result<BuildIdentity, Box<dyn Error>> {
    Ok(BuildIdentity {
        build_id: id("build.test")?,
        commit_sha: "0".repeat(40),
        version: "0.1.0-dev".to_owned(),
        target: "x86_64-pc-windows-msvc".to_owned(),
        dirty: false,
    })
}

fn producer() -> Result<ProducerIdentity, Box<dyn Error>> {
    Ok(ProducerIdentity {
        component: "eew-backend".to_owned(),
        build: build()?,
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
    })
}

const fn limits() -> Limits {
    Limits {
        maximum_message_bytes: 16_777_216,
        maximum_snapshot_products: 10_000,
        maximum_delta_changes: 1_024,
        maximum_waveform_viewport_samples: 262_144,
        journal_capacity: 100_000,
        maximum_monitored_sites: 32,
    }
}

async fn verified_frame(
    stream: &mut DuplexStream,
    receiver: &mut eew_protocol::signed::SignedReceiver,
    clock: &eew_core::SystemClock,
) -> Result<LogicalMessage, Box<dyn Error>> {
    use eew_protocol::signed::{ReceiveClock, SignedMessage, VerifiedMessage, signed_frame_limit};
    let signed: SignedMessage =
        read_frame(stream, signed_frame_limit(DEFAULT_MAX_FRAME_BYTES)?).await?;
    let at = clock.now()?;
    let VerifiedMessage::New(message) = receiver.verify(
        &signed,
        ReceiveClock {
            utc: ProtocolTimestamp::from_utc(at.utc.utc()),
            monotonic: at.monotonic,
        },
    )?
    else {
        return Err("expected new signed frame".into());
    };
    Ok(*message)
}

#[tokio::test]
async fn replay_reconstruction_storage_failure_sends_signed_refusal_without_snapshot()
-> Result<(), Box<dyn Error>> {
    reconstruction_storage_failure(false).await
}

#[tokio::test]
async fn owned_reconstruction_storage_failure_sends_signed_refusal_without_snapshot()
-> Result<(), Box<dyn Error>> {
    reconstruction_storage_failure(true).await
}

async fn reconstruction_storage_failure(owned: bool) -> Result<(), Box<dyn Error>> {
    use eew_backend::reconstruction::{ReconstructionCheckpoint, ReconstructionFile};
    use eew_protocol::signed::{
        DevelopmentSigner, SignedReceiver, SignedSessionRequest, TrustedBackendKey,
    };
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("private-replay.json");
    let software = eew_domain::ContentHash::from_bytes([3; 32]);
    let (file, absent) = ReconstructionFile::open(&path, software)?;
    let record = ReconstructionCheckpoint {
        schema_version: eew_backend::reconstruction::SCHEMA.to_owned(),
        software_sha256: software,
        replay: None,
        qualification: eew_backend::reconstruction::QUALIFICATION.to_owned(),
    };
    file.start(&record)?.await??;
    let mut backend = BackendService::new_with_site_registry(
        "service.demo.1",
        "epoch.demo.1",
        producer()?,
        origin()?,
        limits(),
        eew_backend::SiteRegistry::load_local_file(temp.path().join("private-sites.json"), 32)?,
    )?;
    backend.attach_reconstruction_file(file.clone(), absent)?;
    std::fs::write(&path, b"unrelated private data")?;
    let document =
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
            .map_err(|_| "test signing key")?;
    let signer = DevelopmentSigner::from_pkcs8(document.as_ref())?;
    let request = SignedSessionRequest::new(client_hello(
        "console.1",
        build()?,
        origin()?,
        u64::from(DEFAULT_MAX_FRAME_BYTES),
    )?)?;
    let mut receiver = SignedReceiver::new(
        vec![TrustedBackendKey::from_hex(&signer.public_key_hex())?],
        request.session_nonce,
        DEFAULT_MAX_FRAME_BYTES,
    )?;
    let clock = eew_core::SystemClock::new();
    let (server, mut client) = duplex(4096);
    write_frame(&mut client, &request, DEFAULT_MAX_FRAME_BYTES).await?;
    let reader = async {
        assert!(matches!(
            verified_frame(&mut client, &mut receiver, &clock).await?,
            LogicalMessage::ServerHello(_)
        ));
        let LogicalMessage::ProtocolError(error) =
            verified_frame(&mut client, &mut receiver, &clock).await?
        else {
            return Err::<(), Box<dyn Error>>("storage refusal must precede any snapshot".into());
        };
        assert_eq!(
            error.error.category,
            eew_protocol::ErrorCategory::StorageFailure
        );
        assert_eq!(
            error.error.recoverability,
            eew_protocol::Recoverability::Fatal
        );
        Ok::<(), Box<dyn Error>>(())
    };
    let (handshake, publication) = tokio::join!(
        async {
            if owned {
                let (owner, task) = eew_backend::execution::ExecutionHandle::spawn(backend);
                let outcome = eew_backend::session::serve_owned(server, &owner, Some(signer)).await;
                drop(owner);
                task.await.map_err(|_| SessionError::ExecutionUnavailable)?;
                outcome
            } else {
                ClientSession::handshake_with_signer(server, &mut backend, Some(signer))
                    .await
                    .map(|_| ())
            }
        },
        reader
    );
    publication?;
    assert!(matches!(handshake, Err(SessionError::Reconstruction(_))));
    assert_eq!(std::fs::read(&path)?, b"unrelated private data");
    assert!(file.start(&record).is_err());
    Ok(())
}

#[tokio::test]
async fn signed_local_commands_remain_ordered_and_reconnect_reconstructs_original_state()
-> Result<(), Box<dyn Error>> {
    use eew_protocol::signed::{
        DevelopmentSigner, SignedReceiver, SignedSessionRequest, TrustedBackendKey,
    };
    let document =
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
            .map_err(|_| "test signing key")?;
    let signer = DevelopmentSigner::from_pkcs8(document.as_ref())?;
    let key = TrustedBackendKey::from_hex(&signer.public_key_hex())?;
    let mut backend = service()?;
    let mut expected = Vec::new();
    for reconnect in [false, true] {
        let (server, mut client) = duplex(4096);
        let request = SignedSessionRequest::new(client_hello(
            "console.1",
            build()?,
            origin()?,
            u64::from(DEFAULT_MAX_FRAME_BYTES),
        )?)?;
        let mut receiver = SignedReceiver::new(
            vec![key.clone()],
            request.session_nonce,
            DEFAULT_MAX_FRAME_BYTES,
        )?;
        let clock = eew_core::SystemClock::new();
        write_frame(&mut client, &request, DEFAULT_MAX_FRAME_BYTES).await?;
        let reader = async {
            assert!(matches!(
                verified_frame(&mut client, &mut receiver, &clock).await?,
                LogicalMessage::ServerHello(_)
            ));
            let LogicalMessage::Snapshot(snapshot) =
                verified_frame(&mut client, &mut receiver, &clock).await?
            else {
                return Err::<_, Box<dyn Error>>("signed snapshot".into());
            };
            Ok::<_, Box<dyn Error>>(snapshot)
        };
        let (session, snapshot) = tokio::join!(
            ClientSession::handshake_with_signer(server, &mut backend, Some(signer.clone())),
            reader
        );
        let mut session = session?;
        let snapshot = snapshot?;
        let mut reducer = ClientReducer::new(snapshot.capabilities.limits);
        reducer.apply_snapshot(&snapshot)?;
        if reconnect {
            let received: Vec<_> = reducer.products().into_iter().cloned().collect();
            assert_eq!(
                received, expected,
                "fresh signed snapshot reconstructs exact current envelopes"
            );
        } else {
            write_frame(
                &mut client,
                &LogicalMessage::Command(Box::new(command(
                    "signed.play",
                    CommandType::Play,
                    CommandArguments::default(),
                )?)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await?;
            let reader = async {
                let LogicalMessage::Delta(delta) =
                    verified_frame(&mut client, &mut receiver, &clock).await?
                else {
                    return Err::<_, Box<dyn Error>>("signed delta precedes answer".into());
                };
                reducer.apply_delta(&delta)?;
                let LogicalMessage::CommandResult(result) =
                    verified_frame(&mut client, &mut receiver, &clock).await?
                else {
                    return Err("signed command result".into());
                };
                assert_eq!(result.status, CommandStatus::Completed);
                Ok::<_, Box<dyn Error>>(())
            };
            let (served, received) = tokio::join!(session.serve_next(&mut backend), reader);
            assert_eq!(served?, Served::Command);
            received?;
            expected = reducer.products().into_iter().cloned().collect();
        }
        drop(session);
    }
    // Signed mode refuses an ordinary hello, rather than negotiating down.
    let (server, mut client) = duplex(4096);
    write_frame(
        &mut client,
        &LogicalMessage::ClientHello(Box::new(client_hello(
            "console.1",
            build()?,
            origin()?,
            4096,
        )?)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    assert!(
        ClientSession::handshake_with_signer(server, &mut backend, Some(signer))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn live_station_signed_idle_update_and_reconnect_preserve_background_state()
-> Result<(), Box<dyn Error>> {
    use eew_backend::live_station::{
        DevelopmentStationProcessor,
        view::{Health, InputMode, SCHEMA, View},
    };
    use eew_protocol::signed::{
        DevelopmentSigner, SignedReceiver, SignedSessionRequest, TrustedBackendKey,
    };
    let document =
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
            .map_err(|_| "test key")?;
    let signer = DevelopmentSigner::from_pkcs8(document.as_ref())?;
    let key = TrustedBackendKey::from_hex(&signer.public_key_hex())?;
    let clock = Arc::new(eew_core::SystemClock::new());
    let mut backend = service_with_clock(clock.clone())?;
    let processing = DevelopmentStationProcessor::new(producer()?)?
        .summary()
        .clone();
    let mut view = View {
        version: 0,
        products: Arc::from([]),
        active_transport_session: None,
        count_lane: None,
        vertical_motion: None,
        display_ratio: None,
        waveform_support: Vec::new(),
        health: Health {
            observed: clock.now()?,
            schema_version: SCHEMA.to_owned(),
            input_mode: InputMode::InjectedFixture,
            processing,
            motion: None,
            nowcast: None,
            source: None,
            channels: Vec::new(),
            configured_sources: vec!["FDSN:XF_DIF01_00_H_H_Z".to_owned()],
            receipt_stale_after_nanos: 5_000_000_000,
            transport_link: eew_backend::LinkState::Reconnecting,
            known_loss_events: 0,
            retained_products: 0,
            discarded_batches: 0,
            failure_category: None,
            finished: false,
            clock_quality: eew_backend::ClockQuality::HostUnqualified,
            data_age_qualified: false,
            warning_capability: false,
        },
    };
    let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
    backend.attach_development_live_station(receiver)?;
    let mut expected = Vec::new();
    for reconnect in [false, true] {
        let (server, mut client) = duplex(4096);
        let request = SignedSessionRequest::new(client_hello(
            "console.1",
            build()?,
            origin()?,
            u64::from(DEFAULT_MAX_FRAME_BYTES),
        )?)?;
        let mut receiver = SignedReceiver::new(
            vec![key.clone()],
            request.session_nonce,
            DEFAULT_MAX_FRAME_BYTES,
        )?;
        write_frame(&mut client, &request, DEFAULT_MAX_FRAME_BYTES).await?;
        let opening = async {
            let LogicalMessage::ServerHello(hello) =
                verified_frame(&mut client, &mut receiver, clock.as_ref()).await?
            else {
                return Err::<_, Box<dyn Error>>("hello".into());
            };
            assert_eq!(
                hello.capabilities.modes,
                vec![eew_protocol::BackendMode::LiveShadow]
            );
            let LogicalMessage::Snapshot(snapshot) =
                verified_frame(&mut client, &mut receiver, clock.as_ref()).await?
            else {
                return Err("snapshot".into());
            };
            Ok(snapshot)
        };
        let (session, snapshot) = tokio::join!(
            ClientSession::handshake_with_signer(server, &mut backend, Some(signer.clone())),
            opening
        );
        let mut session = session?;
        let snapshot = snapshot?;
        assert_eq!(snapshot.mode, eew_protocol::BackendMode::LiveShadow);
        let mut reducer = ClientReducer::new(snapshot.capabilities.limits);
        reducer.apply_snapshot(&snapshot)?;
        if reconnect {
            assert_eq!(
                reducer.products().into_iter().cloned().collect::<Vec<_>>(),
                expected
            );
            break;
        }
        view.version = 1;
        view.health.known_loss_events = 1;
        sender.send_replace(Arc::new(view.clone()));
        let reading = async {
            let LogicalMessage::Delta(delta) =
                verified_frame(&mut client, &mut receiver, clock.as_ref()).await?
            else {
                return Err::<_, Box<dyn Error>>("idle delta".into());
            };
            reducer.apply_delta(&delta)?;
            drop(client); // UI closure ends only the connection.
            Ok(())
        };
        let (served, received) = tokio::join!(session.serve_next(&mut backend), reading);
        assert_eq!(served?, Served::Finished);
        received?;
        drop(session);
        view.version = 2;
        view.health.finished = true;
        sender.send_replace(Arc::new(view.clone()));
        backend
            .drive_lifecycle()?
            .ok_or("background update without a UI")?;
        expected = backend.store().products().into_iter().cloned().collect();
    }
    assert_eq!(expected.len(), 2);
    Ok(())
}

#[tokio::test]
async fn lifecycle_expiry_crosses_an_idle_partial_frame_without_losing_header_bytes()
-> Result<(), Box<dyn Error>> {
    use eew_backend::lifecycle::{
        BackendLifecycle, BackendLifecycleSettings, LIFECYCLE_VIEW_SCHEMA, LifecycleView,
    };
    use eew_core::{
        EventBirth, EventLifecycleCommand, EventLifecycleProducer, EventLifecycleState,
    };
    use eew_domain::{ContentHash, DurationNanos, EvidenceClass};
    use tokio::io::AsyncWriteExt;
    let digest = |value| ContentHash::from_bytes([value; 32]);
    let temp = tempfile::TempDir::new()?;
    let manual = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(origin()?.utc()),
        MonotonicTimestamp::from_nanos(10),
    ));
    let settings = BackendLifecycleSettings {
        evidence_class: EvidenceClass::SyntheticFaultInjection,
        producer: EventLifecycleProducer {
            software_sha256: digest(3),
            configuration_sha256: digest(4),
        },
        max_events: 8,
        max_evidence_refs: 4,
        max_lineage_refs: 4,
        max_commits: 32,
        max_storage_bytes: 1_048_576,
    };
    let mut manager = BackendLifecycle::open_or_create(
        temp.path().join("life"),
        settings,
        digest(1),
        digest(2),
        manual.clone(),
    )?;
    manager.submit(EventLifecycleCommand::Birth(EventBirth {
        evidence_refs: vec![digest(5)],
        lease: DurationNanos::from_nanos(100),
    }))?;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if manager.poll()?.is_some() {
                return Ok::<_, eew_backend::lifecycle::BackendLifecycleError>(());
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await??;
    let mut service = service()?;
    service.attach_lifecycle(manager)?;
    let (mut session, mut client) = connect(&mut service).await?;
    let _: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let _: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let requested = command(
        "resnapshot.partial",
        CommandType::RequestResnapshot,
        CommandArguments::default(),
    )?;
    let body = serde_json::to_vec(&LogicalMessage::Command(Box::new(requested)))?;
    let header = u32::try_from(body.len())?.to_be_bytes();
    client.write_all(&header[..2]).await?;
    let server = tokio::spawn(async move {
        let result = session.serve_next(&mut service).await?;
        service
            .close_lifecycle()
            .await
            .map_err(|error| SessionError::Backend(error.into()))?;
        Ok::<_, SessionError>(result)
    });
    manual.advance(DurationNanos::from_nanos(200))?;
    let next: LogicalMessage = tokio::time::timeout(
        Duration::from_secs(5),
        read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES),
    )
    .await??;
    let LogicalMessage::Delta(delta) = next else {
        return Err("expiry must arrive as a delta before the incomplete command".into());
    };
    assert_eq!(delta.changes.len(), 1);
    assert_eq!(
        delta.changes[0].product.payload_schema_version,
        LIFECYCLE_VIEW_SCHEMA
    );
    let expired: LifecycleView = serde_json::from_value(delta.changes[0].product.payload.clone())?;
    assert_eq!(
        expired
            .recorded_owner()?
            .ok_or("owner")?
            .records()
            .next()
            .ok_or("record")?
            .state,
        EventLifecycleState::Expired
    );
    client.write_all(&header[2..]).await?;
    client.write_all(&body).await?;
    let response: LogicalMessage = tokio::time::timeout(
        Duration::from_secs(5),
        read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES),
    )
    .await??;
    assert!(matches!(response, LogicalMessage::CommandResult(_)));
    let snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    assert!(matches!(snapshot, LogicalMessage::Snapshot(_)));
    assert_eq!(server.await??, Served::Resnapshot);
    Ok(())
}

#[tokio::test]
async fn decision_expiry_is_committed_while_a_client_frame_is_incomplete()
-> Result<(), Box<dyn Error>> {
    use eew_backend::decision::{BackendDecision, BackendDecisionSettings};
    use eew_core::{
        DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleProducer,
        DecisionLifecycleState, DecisionPolicyClass, DecisionTargetRef,
    };
    use eew_domain::{ContentHash, DurationNanos, EvidenceClass};
    use tokio::io::AsyncWriteExt;
    let digest = |value| ContentHash::from_bytes([value; 32]);
    let temp = tempfile::TempDir::new()?;
    let root = temp.path().join("decisions");
    let manual = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(origin()?.utc()),
        MonotonicTimestamp::from_nanos(10),
    ));
    let mut manager = BackendDecision::open_or_create(
        &root,
        BackendDecisionSettings {
            evidence_class: EvidenceClass::SyntheticFaultInjection,
            producer: DecisionLifecycleProducer {
                software_sha256: digest(3),
                configuration_sha256: digest(4),
            },
            max_decisions: 4,
            max_targets: 4,
            max_evidence_refs: 4,
            max_event_refs: 0,
            max_commits: 16,
            max_storage_bytes: 1_048_576,
        },
        digest(1),
        digest(2),
        manual.clone(),
    )?;
    manager.submit(DecisionLifecycleCommand::Issue(DecisionDraft {
        basis: DecisionBasis {
            policy_sha256: digest(5),
            evaluation_sha256: digest(6),
            policy_class: DecisionPolicyClass::Human,
            targets: vec![DecisionTargetRef {
                identity_sha256: digest(7),
                snapshot_sha256: digest(8),
            }],
            evidence_refs: vec![digest(9)],
            event_refs: vec![],
        },
        level: 2,
        lease: DurationNanos::from_nanos(100),
    }))?;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if manager.poll()?.is_some() {
                return Ok::<_, eew_backend::decision::BackendDecisionError>(());
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await??;
    let mut service = service()?;
    assert!(service.lifecycle().is_none());
    service.attach_decisions(manager)?;
    let products = service.snapshot().products;
    let (mut session, mut client) = connect(&mut service).await?;
    let _: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let _: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let body = serde_json::to_vec(&LogicalMessage::Command(Box::new(command(
        "decision.partial",
        CommandType::RequestResnapshot,
        CommandArguments::default(),
    )?)))?;
    let header = u32::try_from(body.len())?.to_be_bytes();
    client.write_all(&header[..2]).await?;
    let server = tokio::spawn(async move {
        let served = session.serve_next(&mut service).await?;
        // The ordinary service poll adopts the already persisted expiry receipt.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                service.drive_lifecycle()?;
                if service.decisions().is_some_and(|owner| {
                    owner
                        .records()
                        .all(|record| record.state == DecisionLifecycleState::Expired)
                }) {
                    return Ok::<_, eew_backend::BackendError>(());
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .map_err(|_| SessionError::Timeout {
            operation: "adopting decision expiry",
        })??;
        let current = service.snapshot().products;
        service
            .close_decisions()
            .await
            .map_err(|error| SessionError::Backend(error.into()))?;
        Ok::<_, SessionError>((served, current))
    });
    manual.advance(DurationNanos::from_nanos(200))?;
    // Observe the durable expiry before delivering the remaining frame bytes.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !root.join("ack-0003.json").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    let commit: serde_json::Value = serde_json::from_slice(&std::fs::read(
        root.join("ledger/commit-00000000000000000004.json"),
    )?)?;
    assert_eq!(commit["revisions"][0]["state"], "expired");
    let expiry: LogicalMessage = tokio::time::timeout(
        Duration::from_secs(5),
        read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES),
    )
    .await??;
    let LogicalMessage::Delta(expiry) = expiry else {
        return Err("decision expiry delta before completing the frame".into());
    };
    let projected: eew_backend::decision::DecisionView =
        serde_json::from_value(expiry.changes[0].product.payload.clone())?;
    assert_eq!(
        projected
            .recorded_owner()?
            .ok_or("owner")?
            .records()
            .next()
            .ok_or("decision")?
            .state,
        DecisionLifecycleState::Expired
    );
    client.write_all(&header[2..]).await?;
    client.write_all(&body).await?;
    let response: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    assert!(matches!(response, LogicalMessage::CommandResult(_)));
    let snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    assert!(matches!(snapshot, LogicalMessage::Snapshot(_)));
    let (served, current) = server.await??;
    assert_eq!(served, Served::Resnapshot);
    let scientific = |items: Vec<eew_protocol::ProductEnvelope>| {
        items
            .into_iter()
            .filter(|item| {
                item.payload_schema_version != eew_backend::decision::DECISION_VIEW_SCHEMA
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(scientific(current), scientific(products));
    Ok(())
}

fn service() -> Result<BackendService, Box<dyn Error>> {
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(origin()?.unix_nanos())?),
        MonotonicTimestamp::from_nanos(1_000),
    ));
    service_with_clock(clock)
}

fn service_with_clock(clock: Arc<dyn Clock>) -> Result<BackendService, Box<dyn Error>> {
    Ok(BackendService::new_with_publication_clock(
        "service.demo.1",
        "epoch.demo.1",
        producer()?,
        origin()?,
        limits(),
        clock,
    )?)
}

#[derive(Debug)]
struct ScriptClock {
    readings: Mutex<VecDeque<Result<ClockReading, ClockError>>>,
    calls: AtomicUsize,
}

impl ScriptClock {
    fn new(readings: Vec<Result<ClockReading, ClockError>>) -> Self {
        Self {
            readings: Mutex::new(VecDeque::from(readings)),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Clock for ScriptClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.readings
            .lock()
            .map_err(|_| ClockError::Poisoned)?
            .pop_front()
            .unwrap_or(Err(ClockError::Overflow))
    }
}

fn reading(utc_offset_nanos: i64, monotonic_nanos: u64) -> Result<ClockReading, Box<dyn Error>> {
    Ok(ClockReading {
        utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            origin()?.unix_nanos() + utc_offset_nanos,
        )?),
        monotonic: MonotonicTimestamp::from_nanos(monotonic_nanos),
    })
}

fn command(
    id_text: &str,
    command_type: CommandType,
    arguments: CommandArguments,
) -> Result<Command, Box<dyn Error>> {
    Ok(Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: id(&format!("message.{id_text}"))?,
        command_id: id(id_text)?,
        generated_utc: origin()?,
        client_instance_id: id("console.1")?,
        expected_service_instance_id: id("service.demo.1")?,
        expected_stream_epoch: id("epoch.demo.1")?,
        command_type,
        arguments,
    })
}

/// Connects one client, returning the client's end of the stream.
async fn connect(
    service: &mut BackendService,
) -> Result<(ClientSession<DuplexStream>, DuplexStream), Box<dyn Error>> {
    let (server_end, mut client_end) = duplex(1 << 20);
    let hello = client_hello("console.1", build()?, origin()?, 1 << 20)?;
    write_frame(
        &mut client_end,
        &LogicalMessage::ClientHello(Box::new(hello)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    let session = ClientSession::handshake(server_end, service).await?;
    Ok((session, client_end))
}

#[tokio::test]
async fn a_client_is_told_who_it_reached_and_then_given_a_snapshot() -> Result<(), Box<dyn Error>> {
    let mut service = service()?;
    let (session, mut client) = connect(&mut service).await?;
    assert_eq!(session.client_instance_id().as_str(), "console.1");

    let hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::ServerHello(hello) = hello else {
        return Err("the first message must be the server hello".into());
    };
    assert_eq!(hello.direction, HelloDirection::ServerToClient);
    assert_eq!(hello.selected_protocol_version, PROTOCOL_VERSION);
    // The backend states that a snapshot is required rather than leaving the
    // client to assume it.
    assert!(hello.resnapshot_required);

    let snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Snapshot(snapshot) = snapshot else {
        return Err("a snapshot must follow the hello".into());
    };
    assert_eq!(snapshot.qualification.as_deref(), Some(QUALIFICATION));
    assert!(
        !snapshot.products.is_empty(),
        "the opening state reaches the client without it asking"
    );
    let publication = snapshot
        .backend_publication
        .as_ref()
        .ok_or("the wire snapshot is missing backend publication")?;
    publication.validate()?;
    assert_eq!(publication.at_monotonic.nanos(), 1_000);
    assert_eq!(
        publication.utc_clock.quality,
        BoundaryClockQuality::HostUnqualified
    );
    assert!(publication.utc_clock.uncertainty.is_none());
    Ok(())
}

#[tokio::test]
async fn state_message_preflight_happens_before_publication_clock_admission()
-> Result<(), Box<dyn Error>> {
    let clock = Arc::new(ScriptClock::new(vec![
        Ok(reading(10, 100)?),
        Ok(reading(20, 200)?),
    ]));
    let mut service = service_with_clock(clock.clone())?;
    let (mut session, mut client) = connect(&mut service).await?;
    let _hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let _snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    assert_eq!(clock.calls(), 1, "only the opening snapshot used the clock");

    let mut draft = service
        .advance_to(6_000_000_000)?
        .ok_or("the scenario must publish at six seconds")?;
    draft.backend_publication = Some(BackendPublication::host_unqualified(
        origin()?,
        MonotonicTimestamp::from_nanos(999),
    ));
    assert!(session.send_delta(&mut service, &draft).await.is_err());
    assert_eq!(
        clock.calls(),
        1,
        "an already-stamped invalid draft must fail before reading the clock"
    );

    draft.backend_publication = None;
    session.send_delta(&mut service, &draft).await?;
    assert_eq!(clock.calls(), 2);
    let message: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Delta(delta) = message else {
        return Err("the valid draft must cross as a delta".into());
    };
    assert_eq!(
        delta
            .backend_publication
            .as_ref()
            .ok_or("publication missing")?
            .at_monotonic
            .nanos(),
        200
    );
    Ok(())
}

#[tokio::test]
async fn a_backwards_publication_clock_writes_no_frame_and_reconnects_from_state()
-> Result<(), Box<dyn Error>> {
    let clock = Arc::new(ScriptClock::new(vec![
        Ok(reading(10, 100)?),
        Ok(reading(20, 90)?),
        Ok(reading(30, 200)?),
    ]));
    let mut service = service_with_clock(clock)?;
    let (mut session, mut client) = connect(&mut service).await?;
    let _hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let _snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;

    let draft = service
        .advance_to(6_000_000_000)?
        .ok_or("the scenario must publish at six seconds")?;
    let sequence_after_commit = service.sequence();
    let error = session
        .send_delta(&mut service, &draft)
        .await
        .expect_err("a backwards clock must stop publication");
    assert!(error.to_string().contains("moved backwards"));
    drop(session);
    let unread: Result<LogicalMessage, FrameError> =
        read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await;
    assert!(matches!(unread, Err(FrameError::Closed)));
    drop(client);

    let (_replacement_session, mut replacement_client) = connect(&mut service).await?;
    let _hello: LogicalMessage =
        read_frame(&mut replacement_client, DEFAULT_MAX_FRAME_BYTES).await?;
    let replacement: LogicalMessage =
        read_frame(&mut replacement_client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Snapshot(replacement) = replacement else {
        return Err("reconnect must receive a coherent snapshot".into());
    };
    assert_eq!(replacement.sequence, sequence_after_commit);
    assert_eq!(
        replacement
            .backend_publication
            .as_ref()
            .ok_or("replacement publication missing")?
            .at_monotonic
            .nanos(),
        200
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_publication_clock_writes_no_state_frame() -> Result<(), Box<dyn Error>> {
    let clock = Arc::new(ScriptClock::new(vec![
        Ok(reading(10, 100)?),
        Err(ClockError::Poisoned),
    ]));
    let mut service = service_with_clock(clock)?;
    let (mut session, mut client) = connect(&mut service).await?;
    let _hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let _snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;

    let draft = service
        .advance_to(6_000_000_000)?
        .ok_or("the scenario must publish at six seconds")?;
    let error = session
        .send_delta(&mut service, &draft)
        .await
        .expect_err("a failed clock must stop publication");
    assert!(error.to_string().contains("clock"));
    drop(session);
    let unread: Result<LogicalMessage, FrameError> =
        read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await;
    assert!(matches!(unread, Err(FrameError::Closed)));
    Ok(())
}

#[tokio::test]
async fn a_writer_timeout_preserves_committed_state_for_a_fresh_snapshot()
-> Result<(), Box<dyn Error>> {
    let mut service = service()?;
    let (mut session, mut client) = connect(&mut service).await?;
    let _hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let _snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;

    let draft = service
        .advance_to(6_000_000_000)?
        .ok_or("the scenario must publish at six seconds")?;
    let committed_sequence = service.sequence();
    let timeout = tokio::time::timeout(Duration::from_secs(7), async {
        for _attempt in 0..4_096 {
            if let Err(error) = session.send_delta(&mut service, &draft).await {
                return Some(error);
            }
        }
        None
    })
    .await
    .map_err(|_| "the bounded writer did not return within seven seconds")?
    .ok_or("the unread bounded pipe never produced a writer failure")?;
    assert!(matches!(
        timeout,
        SessionError::Timeout {
            operation: "writing a frame"
        }
    ));
    drop(session);
    drop(client);

    let (_replacement_session, mut replacement_client) = connect(&mut service).await?;
    let _hello: LogicalMessage =
        read_frame(&mut replacement_client, DEFAULT_MAX_FRAME_BYTES).await?;
    let replacement: LogicalMessage =
        read_frame(&mut replacement_client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Snapshot(replacement) = replacement else {
        return Err("reconnect must receive a coherent snapshot".into());
    };
    assert_eq!(replacement.sequence, committed_sequence);
    assert!(replacement.backend_publication.is_some());
    Ok(())
}

#[tokio::test]
async fn a_client_speaking_no_common_version_is_told_before_the_stream_closes()
-> Result<(), Box<dyn Error>> {
    let mut service = service()?;
    let (server_end, mut client_end) = duplex(1 << 16);
    let mut hello: ClientHello = client_hello("console.1", build()?, origin()?, 1 << 16)?;
    hello.supported_protocol_versions = vec!["eew.local-client.protocol/99".to_owned()];
    write_frame(
        &mut client_end,
        &LogicalMessage::ClientHello(Box::new(hello)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;

    let outcome = ClientSession::handshake(server_end, &mut service).await;
    assert!(outcome.is_err(), "an incompatible client is refused");

    // And it is told why. A client that is simply dropped cannot distinguish an
    // incompatible backend from a crashed one.
    let refusal: LogicalMessage = read_frame(&mut client_end, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::ProtocolError(refusal) = refusal else {
        return Err("the refusal must be a typed protocol error".into());
    };
    assert_eq!(
        refusal.error.category,
        eew_protocol::ErrorCategory::UnsupportedProtocol
    );
    assert_eq!(
        refusal.error.recoverability,
        eew_protocol::Recoverability::Fatal
    );
    Ok(())
}

#[tokio::test]
async fn a_command_is_answered_with_its_delta_first_then_its_result() -> Result<(), Box<dyn Error>>
{
    let mut service = service()?;
    let (mut session, mut client) = connect(&mut service).await?;
    // Drain the hello and the opening snapshot.
    let _hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let _snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;

    write_frame(
        &mut client,
        &LogicalMessage::Command(Box::new(command(
            "c.step",
            CommandType::Step,
            CommandArguments {
                step_duration_ns: Some(6_000_000_000),
                ..CommandArguments::default()
            },
        )?)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    assert_eq!(session.serve_next(&mut service).await?, Served::Command);

    let delta: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Delta(delta) = delta else {
        return Err("the delta must arrive before the result".into());
    };
    let result: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::CommandResult(result) = result else {
        return Err("the result must follow the delta".into());
    };
    assert_eq!(result.status, CommandStatus::Completed);
    // The result names a sequence the client has already reached, which is the
    // reason the ordering matters.
    assert_eq!(result.resulting_sequence, Some(delta.sequence));
    Ok(())
}

#[tokio::test]
async fn private_site_commands_cross_the_pipe_and_deletion_resnapshots()
-> Result<(), Box<dyn Error>> {
    let mut service = service()?;
    let (mut session, mut client) = connect(&mut service).await?;
    let _hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let opening: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Snapshot(opening) = opening else {
        return Err("a snapshot must follow the hello".into());
    };

    let create = command(
        "c.site.create",
        CommandType::CreateMonitoredSite,
        CommandArguments {
            create_monitored_site: Some(MonitoredSiteDraft {
                label: "Pipe fixture".to_owned(),
                latitude_degrees: 35.25,
                longitude_degrees: -117.75,
                elevation_metres: None,
                horizontal_uncertainty_metres: 50.0,
                location_source: LocationSource::MapClick,
                location_provider: None,
                acquired_utc: origin()?,
                persistence: SitePersistencePolicy::SessionOnly,
                privacy: SitePrivacyPolicy::PrivateLocalExact,
                active: true,
                local_decision_profile_id: None,
            }),
            ..CommandArguments::default()
        },
    )?;
    write_frame(
        &mut client,
        &LogicalMessage::Command(Box::new(create)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    assert_eq!(session.serve_next(&mut service).await?, Served::Command);
    let update: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Delta(update) = update else {
        return Err("site creation must publish a delta first".into());
    };
    assert_eq!(update.changes.len(), 2);
    assert!(
        update
            .changes
            .iter()
            .any(|change| { change.product.product_kind == ProductKind::MonitoredSiteState })
    );
    assert!(
        update
            .changes
            .iter()
            .any(|change| change.product.product_kind == ProductKind::SiteImpact)
    );
    let result: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::CommandResult(result) = result else {
        return Err("site creation result must follow its delta".into());
    };
    let site_id = result.artifact.ok_or("site artifact missing")?.id;

    let deletion = command(
        "c.site.delete",
        CommandType::DeleteMonitoredSite,
        CommandArguments {
            delete_monitored_site: Some(DeleteMonitoredSite {
                site_id,
                expected_revision: Revision::FIRST,
            }),
            ..CommandArguments::default()
        },
    )?;
    write_frame(
        &mut client,
        &LogicalMessage::Command(Box::new(deletion)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    assert_eq!(session.serve_next(&mut service).await?, Served::Command);
    let replacement: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Snapshot(replacement) = replacement else {
        return Err("privacy deletion must send a replacement snapshot first".into());
    };
    assert_ne!(replacement.stream_epoch, opening.stream_epoch);
    assert!(replacement.products.iter().all(|product| !matches!(
        product.product_kind,
        ProductKind::MonitoredSiteState | ProductKind::SiteImpact
    )));
    let result: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    assert!(matches!(result, LogicalMessage::CommandResult(_)));
    Ok(())
}

#[tokio::test]
async fn play_publishes_a_clock_update_before_its_result() -> Result<(), Box<dyn Error>> {
    let mut service = service()?;
    let (mut session, mut client) = connect(&mut service).await?;
    let _hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let opening: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Snapshot(opening) = opening else {
        return Err("a snapshot must follow the hello".into());
    };

    write_frame(
        &mut client,
        &LogicalMessage::Command(Box::new(command(
            "c.play",
            CommandType::Play,
            CommandArguments::default(),
        )?)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    session.serve_next(&mut service).await?;

    let update: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Delta(update) = update else {
        return Err("play must publish its changed clock".into());
    };
    assert!(update.changes.is_empty());
    assert_eq!(update.previous_sequence, opening.sequence);
    assert_eq!(update.sequence, opening.sequence);
    assert_eq!(update.clock.state, ClockRunState::Running);

    let result: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    assert!(matches!(result, LogicalMessage::CommandResult(_)));
    Ok(())
}

#[tokio::test]
async fn a_client_that_follows_the_stream_holds_what_the_backend_holds()
-> Result<(), Box<dyn Error>> {
    let mut service = service()?;
    let (mut session, mut client) = connect(&mut service).await?;
    let mut reducer = ClientReducer::new(limits());

    let _hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Snapshot(snapshot) = snapshot else {
        return Err("a snapshot must follow the hello".into());
    };
    reducer.apply_snapshot(&snapshot)?;
    assert_eq!(reducer.state(), ReducerState::Coherent);

    // Play the whole scenario through in steps, applying everything sent.
    let mut saw_detection = false;
    let mut saw_pick = false;
    for step in 1..=8_u64 {
        write_frame(
            &mut client,
            &LogicalMessage::Command(Box::new(command(
                &format!("c.step.{step}"),
                CommandType::Step,
                CommandArguments {
                    step_duration_ns: Some(DURATION_NS / 8),
                    ..CommandArguments::default()
                },
            )?)),
            DEFAULT_MAX_FRAME_BYTES,
        )
        .await?;
        session.serve_next(&mut service).await?;

        loop {
            let message: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
            match message {
                LogicalMessage::Delta(delta) => {
                    delta
                        .backend_publication
                        .as_ref()
                        .ok_or("every wire delta needs publication")?
                        .validate()?;
                    for change in &delta.changes {
                        saw_detection |=
                            change.product.product_kind == ProductKind::DetectionObservation;
                        saw_pick |= change.product.product_kind == ProductKind::PhasePick;
                    }
                    reducer.apply_delta(&delta)?;
                }
                LogicalMessage::CommandResult(_) => break,
                other => return Err(format!("unexpected message: {other:?}").into()),
            }
        }
    }

    assert_eq!(reducer.applied_sequence(), service.sequence());
    let held = reducer.products().len();
    assert_eq!(held, service.store().products().len());
    assert!(held > 0, "the demo publishes something");
    assert!(
        saw_detection,
        "a backend detection crossed the framed session"
    );
    assert!(saw_pick, "a backend phase pick crossed the framed session");
    Ok(())
}

#[tokio::test]
async fn a_resnapshot_request_is_answered_with_a_fresh_coherent_snapshot()
-> Result<(), Box<dyn Error>> {
    let mut service = service()?;
    let (mut session, mut client) = connect(&mut service).await?;
    let _hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let _first: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;

    service.advance_to(DURATION_NS)?;
    write_frame(
        &mut client,
        &LogicalMessage::Command(Box::new(command(
            "c.resnap",
            CommandType::RequestResnapshot,
            CommandArguments::default(),
        )?)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    assert_eq!(session.serve_next(&mut service).await?, Served::Resnapshot);

    let _result: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::Snapshot(snapshot) = snapshot else {
        return Err("a resnapshot must produce a snapshot".into());
    };
    // Coherent at where the backend actually is, not where the client last was.
    assert_eq!(snapshot.sequence, service.sequence());

    // And a client that had nothing can start from it alone.
    let mut fresh = ClientReducer::new(limits());
    fresh.apply_snapshot(&snapshot)?;
    assert_eq!(fresh.applied_sequence(), service.sequence());
    Ok(())
}

#[tokio::test]
async fn a_client_sending_something_that_is_not_a_command_is_corrected_not_dropped()
-> Result<(), Box<dyn Error>> {
    let mut service = service()?;
    let (mut session, mut client) = connect(&mut service).await?;
    let _hello: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    let _snapshot: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;

    // A client echoing a hello back after the handshake. Well framed, wrong
    // message: the framing is still trustworthy, so the connection survives.
    write_frame(
        &mut client,
        &LogicalMessage::ClientHello(Box::new(client_hello(
            "console.1",
            build()?,
            origin()?,
            1 << 20,
        )?)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    assert_eq!(session.serve_next(&mut service).await?, Served::Command);
    let error: LogicalMessage = read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES).await?;
    assert!(matches!(error, LogicalMessage::ProtocolError(_)));

    // The session still works afterwards.
    write_frame(
        &mut client,
        &LogicalMessage::Command(Box::new(command(
            "c.pause",
            CommandType::Pause,
            CommandArguments::default(),
        )?)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    assert_eq!(session.serve_next(&mut service).await?, Served::Command);
    Ok(())
}

#[tokio::test]
async fn a_closed_stream_ends_the_session_without_an_error() -> Result<(), Box<dyn Error>> {
    let mut service = service()?;
    let (mut session, client) = connect(&mut service).await?;
    // The console process died. That is an ordinary end to a session, not a
    // backend fault: the service must outlive its clients.
    drop(client);
    assert_eq!(session.serve_next(&mut service).await?, Served::Finished);
    // And the backend is still usable.
    assert!(service.advance_to(DURATION_NS)?.is_some());
    Ok(())
}
