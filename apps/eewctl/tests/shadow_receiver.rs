//! Separate headless receiver processes over the actual platform-local transport.
use eew_backend::{BackendService, ClientSession};
use eew_core::{Clock, SystemClock};
use eew_protocol::{
    BuildIdentity, Limits, OpaqueId, ProducerIdentity, ProtocolTimestamp, Sha256Hex,
    signed::DevelopmentSigner,
};
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
use serde_json::Value;
use std::{
    error::Error,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

type TestError = Box<dyn Error + Send + Sync>;
struct Listener {
    endpoint: String,
    #[cfg(windows)]
    next: tokio::net::windows::named_pipe::NamedPipeServer,
    #[cfg(unix)]
    listener: tokio::net::UnixListener,
}
impl Listener {
    fn bind(root: &Path) -> Result<Self, TestError> {
        #[cfg(windows)]
        {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let endpoint = format!(
                r"\\.\pipe\eew-shadow-receiver-{}-{nonce}",
                std::process::id()
            );
            let next = tokio::net::windows::named_pipe::ServerOptions::new()
                .first_pipe_instance(true)
                .create(&endpoint)?;
            let _ = root;
            Ok(Self { endpoint, next })
        }
        #[cfg(unix)]
        {
            let path = root.join("receiver.sock");
            Ok(Self {
                endpoint: path.to_str().ok_or("socket path")?.to_owned(),
                listener: tokio::net::UnixListener::bind(path)?,
            })
        }
    }
    #[cfg(windows)]
    async fn accept(
        &mut self,
    ) -> Result<tokio::net::windows::named_pipe::NamedPipeServer, TestError> {
        self.next.connect().await?;
        let next = tokio::net::windows::named_pipe::ServerOptions::new().create(&self.endpoint)?;
        Ok(std::mem::replace(&mut self.next, next))
    }
    #[cfg(unix)]
    async fn accept(&mut self) -> Result<tokio::net::UnixStream, TestError> {
        Ok(self.listener.accept().await?.0)
    }
}

fn service() -> Result<BackendService, TestError> {
    let now = SystemClock::new().now()?;
    Ok(BackendService::new(
        "service.shadow-test",
        "epoch.shadow-test",
        ProducerIdentity {
            component: "authored".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build_id", "test.shadow")?,
                commit_sha: "0".repeat(40),
                version: "test".to_owned(),
                target: "local".to_owned(),
                dirty: true,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
        },
        ProtocolTimestamp::from_utc(now.utc.utc()),
        Limits {
            maximum_message_bytes: 16_777_216,
            maximum_snapshot_products: 10_000,
            maximum_delta_changes: 1024,
            maximum_waveform_viewport_samples: 262144,
            journal_capacity: 1024,
            maximum_monitored_sites: 32,
        },
    )?)
}

fn receiver(
    endpoint: &str,
    key: &str,
    out: &Path,
    updates: u32,
    sessions: u32,
) -> std::io::Result<std::process::Child> {
    receiver_command(endpoint, key, out, updates, sessions).spawn()
}

fn receiver_command(endpoint: &str, key: &str, out: &Path, updates: u32, sessions: u32) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_eewctl"));
    cmd.args([
        "--json",
        "decision",
        "receive-shadow",
        "--endpoint",
        endpoint,
        "--trusted-key",
        key,
        "--output",
    ])
    .arg(out)
    .args([
        "--maximum-updates",
        &updates.to_string(),
        "--maximum-sessions",
        &sessions.to_string(),
        "--deadline-millis",
        "8000",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

fn rows(path: &Path) -> Result<Vec<Value>, TestError> {
    Ok(std::fs::read_to_string(path)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?)
}

#[tokio::test]
async fn recorded_receiver_retries_the_next_cut_after_disconnect_and_refuses_wrong_cuts()
-> Result<(), TestError> {
    use eew_backend::{DEFAULT_MAX_FRAME_BYTES, read_frame, write_frame};
    use eew_protocol::{
        BackendMode, BackendPublication, HelloDirection, LogicalMessage, PROTOCOL_VERSION,
        SERVER_HELLO_SCHEMA, ServerHello,
        signed::{SignedSessionRequest, signed_frame_limit},
    };

    let temp = tempfile::tempdir()?;
    let mut listener = Listener::bind(temp.path())?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "test key")?;
    let signer = DevelopmentSigner::from_pkcs8(key.as_ref())?;
    let mut backend = service()?;
    let epoch = OpaqueId::new("stream_epoch", "recorded-policy.test")?;
    let transcript = temp.path().join("exact.jsonl");
    let child = receiver_command(
        &listener.endpoint,
        &signer.public_key_hex(),
        &transcript,
        2,
        4,
    )
    .args([
        "--recorded-policy-cut",
        "5",
        "--recorded-policy-epoch",
        epoch.as_str(),
    ])
    .spawn()?;
    let limit = signed_frame_limit(DEFAULT_MAX_FRAME_BYTES)?;
    let mut nonces = std::collections::BTreeSet::new();
    for (requested, sent, wrong_epoch) in
        [(5, 5, false), (6, 6, true), (6, 7, false), (6, 6, false)]
    {
        let mut stream = tokio::time::timeout(Duration::from_secs(7), listener.accept()).await??;
        let request: SignedSessionRequest =
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?;
        let selection = request
            .recorded_policy_start
            .ok_or("missing exact request")?;
        assert_eq!(selection.cut, requested);
        assert_eq!(selection.stream_epoch, epoch);
        assert!(nonces.insert(request.session_nonce.as_str().to_owned()));
        let mut sender = signer.session(request.session_nonce);
        let receipt = SystemClock::new().now()?;
        let now = ProtocolTimestamp::from_utc(receipt.utc.utc());
        let mut snapshot = backend.snapshot();
        snapshot.mode = BackendMode::ArchiveReplay;
        snapshot.capabilities.modes = vec![snapshot.mode];
        snapshot.stream_epoch = epoch.clone();
        if nonces.len() == 4 {
            snapshot.service_instance_id = OpaqueId::new("service_instance_id", "relay.restarted")?;
        }
        snapshot.message_id =
            OpaqueId::new("message_id", format!("policy.row.{sent}.after.0.message.1"))?;
        snapshot.generated_utc = now;
        snapshot.backend_publication =
            Some(BackendPublication::host_unqualified(now, receipt.monotonic));
        let hello = LogicalMessage::ServerHello(Box::new(ServerHello {
            schema_version: SERVER_HELLO_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            direction: HelloDirection::ServerToClient,
            message_id: OpaqueId::new("message_id", "recorded-policy.hello")?,
            generated_utc: now,
            service_instance_id: snapshot.service_instance_id.clone(),
            stream_epoch: if wrong_epoch {
                OpaqueId::new("stream_epoch", "recorded-policy.other")?
            } else {
                epoch.clone()
            },
            mode: snapshot.mode,
            build: request.hello.build,
            selected_protocol_version: PROTOCOL_VERSION.to_owned(),
            capabilities: snapshot.capabilities.clone(),
            resnapshot_required: true,
        }));
        write_frame(
            &mut stream,
            &sender.sign(&hello, now, DEFAULT_MAX_FRAME_BYTES)?,
            limit,
        )
        .await?;
        if !wrong_epoch {
            let message = LogicalMessage::Snapshot(Box::new(snapshot));
            write_frame(
                &mut stream,
                &sender.sign(&message, now, DEFAULT_MAX_FRAME_BYTES)?,
                limit,
            )
            .await?;
        }
    }
    let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let transcript = rows(&transcript)?;
    let updates = transcript
        .iter()
        .filter(|row| row["adopted"] == true)
        .map(|row| row["session"].as_u64().ok_or("session number"))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(updates, [1, 4]);
    assert_eq!(
        transcript
            .iter()
            .find(|row| row["session"] == 4 && row["adopted"] == true)
            .ok_or("resumed snapshot")?["continuity"],
        "same_cut_reconstructed"
    );
    assert!(transcript.iter().any(|row| {
        row["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("pinned recorded policy archive"))
    }));
    assert!(transcript.iter().any(|row| {
        row["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("requested recorded policy cut"))
    }));
    let footer = transcript.last().ok_or("footer")?;
    assert_eq!(footer["complete"], true);
    assert_eq!(footer["recorded_policy_next"]["cut"], 7);
    assert_eq!(
        footer["recorded_policy_next"]["stream_epoch"],
        epoch.as_str()
    );
    Ok(())
}

#[tokio::test]
async fn independent_signed_receiver_reconstructs_on_reconnect_and_process_restart()
-> Result<(), TestError> {
    let temp = tempfile::tempdir()?;
    let mut listener = Listener::bind(temp.path())?;
    let key =
        Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "generate test key")?;
    let signer = DevelopmentSigner::from_pkcs8(key.as_ref())?;
    let mut backend = service()?;
    let mut nonces = std::collections::BTreeSet::new();
    for (name, count) in [("first", 2_u32), ("restart", 1)] {
        let path = temp.path().join(format!("{name}.jsonl"));
        let child = receiver(
            &listener.endpoint,
            &signer.public_key_hex(),
            &path,
            count,
            count,
        )?;
        for _ in 0..count {
            let stream = tokio::time::timeout(Duration::from_secs(7), listener.accept()).await??;
            let session =
                ClientSession::handshake_with_signer(stream, &mut backend, Some(signer.clone()))
                    .await?;
            drop(session);
        }
        let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rows = rows(&path)?;
        let updates: Vec<_> = rows.iter().filter(|r| r["adopted"] == true).collect();
        assert_eq!(updates.len(), count as usize);
        assert_eq!(updates[0]["continuity"], "initial_snapshot");
        if count == 2 {
            assert_eq!(updates[1]["continuity"], "same_cut_reconstructed");
        }
        for row in rows
            .iter()
            .filter(|r| r["record_type"] == "session_request")
        {
            assert!(
                nonces.insert(
                    row["request"]["session_nonce"]
                        .as_str()
                        .ok_or("nonce")?
                        .to_owned()
                )
            );
        }
        for update in updates {
            assert_eq!(update["wire"]["signature_algorithm"], "ed25519");
            assert_eq!(update["wire"]["key_sha256"], signer.identity().to_hex());
            assert!(
                update["recorded_policy"]
                    .as_array()
                    .ok_or("recorded policy")?
                    .is_empty()
            );
        }
        assert_eq!(rows.last().ok_or("summary")?["complete"], true);
    }
    Ok(())
}

#[tokio::test]
async fn declaration_bound_receiver_rejects_a_lower_cut_after_relay_restart()
-> Result<(), TestError> {
    let temp = tempfile::tempdir()?;
    let mut listener = Listener::bind(temp.path())?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "test key")?;
    let signer = DevelopmentSigner::from_pkcs8(key.as_ref())?;
    let output_path = temp.path().join("regional-restart.jsonl");
    let child = receiver(
        &listener.endpoint,
        &signer.public_key_hex(),
        &output_path,
        2,
        2,
    )?;

    for ordinal in [3, 2] {
        regional_snapshot(&mut listener, &signer, ordinal).await?;
    }

    let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
    assert!(!output.status.success());
    let rows = rows(&output_path)?;
    let adopted: Vec<_> = rows.iter().filter(|row| row["adopted"] == true).collect();
    assert_eq!(adopted.len(), 1, "{rows:#?}");
    assert_eq!(adopted[0]["logical_sequence"], 3);
    assert_eq!(
        rows.last().ok_or("missing receiver summary")?["last_session_failure"],
        "same-authority logical cut moved backwards"
    );
    Ok(())
}

async fn regional_snapshot(
    listener: &mut Listener,
    signer: &DevelopmentSigner,
    ordinal: u64,
) -> Result<(), TestError> {
    regional_snapshot_with_owner(listener, signer, Some(ordinal), &"a".repeat(64), None).await
}

async fn regional_snapshot_with_owner(
    listener: &mut Listener,
    signer: &DevelopmentSigner,
    ordinal: Option<u64>,
    declaration: &str,
    owner: Option<eew_protocol::ProductEnvelope>,
) -> Result<(), TestError> {
    use eew_backend::{
        DEFAULT_MAX_FRAME_BYTES, decision::REGIONAL_DECISION_EPOCH_PREFIX, read_frame, write_frame,
    };
    use eew_protocol::{
        BackendMode, BackendPublication, HelloDirection, LogicalMessage, PROTOCOL_VERSION,
        SERVER_HELLO_SCHEMA, Sequence, ServerHello,
        signed::{SignedSessionRequest, signed_frame_limit},
    };

    let epoch = OpaqueId::new(
        "stream epoch",
        format!("{REGIONAL_DECISION_EPOCH_PREFIX}{declaration}"),
    )?;
    let maximum = signed_frame_limit(DEFAULT_MAX_FRAME_BYTES)?;

    let mut wire = tokio::time::timeout(Duration::from_secs(7), listener.accept()).await??;
    let request: SignedSessionRequest = read_frame(&mut wire, DEFAULT_MAX_FRAME_BYTES).await?;
    let mut session = signer.session(request.session_nonce);
    let mut backend = service()?;
    let mut snapshot = backend.snapshot();
    snapshot.service_instance_id =
        OpaqueId::new("service", format!("relay.{}", ordinal.unwrap_or_default()))?;
    snapshot.stream_epoch = epoch.clone();
    snapshot.mode = BackendMode::LiveShadow;
    snapshot.capabilities.modes = vec![snapshot.mode];
    snapshot.sequence = Sequence::new(ordinal.unwrap_or_default());
    snapshot.earliest_journal_sequence_available = snapshot.sequence;
    snapshot.products.clear();
    if let Some(owner) = owner {
        snapshot
            .capabilities
            .product_schema_versions
            .push(owner.payload_schema_version.clone());
        snapshot.products.push(owner);
    }
    let at = snapshot.generated_utc;
    snapshot.backend_publication = Some(BackendPublication::host_unqualified(
        at,
        SystemClock::new().now()?.monotonic,
    ));
    snapshot.validate(snapshot.capabilities.limits)?;
    let hello = ServerHello {
        schema_version: SERVER_HELLO_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        direction: HelloDirection::ServerToClient,
        message_id: OpaqueId::new("message", "authored.regional.restart")?,
        generated_utc: at,
        service_instance_id: snapshot.service_instance_id.clone(),
        stream_epoch: epoch.clone(),
        mode: snapshot.mode,
        build: backend.producer().build.clone(),
        selected_protocol_version: PROTOCOL_VERSION.to_owned(),
        capabilities: snapshot.capabilities.clone(),
        resnapshot_required: true,
    };
    let hello = LogicalMessage::ServerHello(Box::new(hello));
    let signed = session.sign(&hello, at, DEFAULT_MAX_FRAME_BYTES)?;
    write_frame(&mut wire, &signed, maximum).await?;
    if ordinal.is_some() {
        let snapshot = LogicalMessage::Snapshot(Box::new(snapshot));
        let signed = session.sign(&snapshot, at, DEFAULT_MAX_FRAME_BYTES)?;
        write_frame(&mut wire, &signed, maximum).await?;
    }
    Ok(())
}

#[tokio::test]
async fn restarted_observer_keeps_the_pinned_cut_and_accepts_forward_progress()
-> Result<(), TestError> {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir()?;
    let mut listener = Listener::bind(temp.path())?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "test key")?;
    let signer = DevelopmentSigner::from_pkcs8(key.as_ref())?;
    let public = signer.public_key_hex();
    let prior = temp.path().join("prior.jsonl");
    let first = receiver(&listener.endpoint, &public, &prior, 1, 1)?;
    regional_snapshot(&mut listener, &signer, 3).await?;
    let output = tokio::task::spawn_blocking(move || first.wait_with_output()).await??;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let original = std::fs::read(&prior)?;
    let digest = format!("{:x}", Sha256::digest(&original));

    for (key, expected, reason) in [
        (
            public.clone(),
            "0".repeat(64),
            "transcript SHA-256 mismatch",
        ),
        ("0".repeat(64), digest.clone(), "receiver key pin mismatch"),
    ] {
        let refused = temp.path().join("refused.jsonl");
        let child = receiver_command(&listener.endpoint, &key, &refused, 1, 1)
            .arg("--resume-from")
            .arg(&prior)
            .args(["--resume-sha256", &expected])
            .spawn()?;
        let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
        assert!(!output.status.success());
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(text.contains(reason), "{text}");
        assert!(!refused.exists());
    }

    let resumed = temp.path().join("resumed.jsonl");
    let receiver = receiver_command(&listener.endpoint, &public, &resumed, 1, 2)
        .arg("--resume-from")
        .arg(&prior)
        .args(["--resume-sha256", &digest])
        .spawn()?;
    for ordinal in [2, 4] {
        regional_snapshot(&mut listener, &signer, ordinal).await?;
    }
    let output = tokio::task::spawn_blocking(move || receiver.wait_with_output()).await??;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let received = rows(&resumed)?;
    assert_eq!(received[0]["resumed_transcript_sha256"], digest);
    assert!(
        received
            .iter()
            .any(|row| row["reason"] == "same-authority logical cut moved backwards")
    );
    let adopted: Vec<_> = received
        .iter()
        .filter(|row| row["adopted"] == true)
        .collect();
    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0]["logical_sequence"], 4);
    assert_eq!(adopted[0]["continuity"], "later_snapshot");
    assert_eq!(
        received.last().ok_or("receiver footer")?["regional_resume"]["cut"]["sequence"],
        4
    );
    assert_eq!(std::fs::read(&prior)?, original);
    Ok(())
}

#[tokio::test]
async fn interrupted_observer_reverifies_its_pinned_signed_prefix() -> Result<(), TestError> {
    use sha2::{Digest, Sha256};

    let temp = tempfile::tempdir()?;
    let mut listener = Listener::bind(temp.path())?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "test key")?;
    let signer = DevelopmentSigner::from_pkcs8(key.as_ref())?;
    let public = signer.public_key_hex();
    let prior = temp.path().join("prior.jsonl");
    let first = receiver(&listener.endpoint, &public, &prior, 2, 2)?;
    for ordinal in [3, 4] {
        regional_snapshot(&mut listener, &signer, ordinal).await?;
    }
    let output = tokio::task::spawn_blocking(move || first.wait_with_output()).await??;
    assert!(output.status.success(), "{output:?}");
    let prior_bytes = std::fs::read(&prior)?;
    let footer = prior_bytes[..prior_bytes.len() - 1]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .ok_or("prior transcript footer")?
        + 1;
    let partial = b"{\"record_type\":\"authenticated_message\",";
    let mut interrupted_bytes = prior_bytes[..footer].to_vec();
    interrupted_bytes.extend_from_slice(partial);
    let interrupted = temp.path().join("interrupted.jsonl");
    std::fs::write(&interrupted, &interrupted_bytes)?;
    let digest = format!("{:x}", Sha256::digest(&interrupted_bytes));

    let forged = temp.path().join("forged.jsonl");
    let mut altered = rows(&prior)?;
    altered.pop().ok_or("terminal row")?;
    let signed = altered
        .iter_mut()
        .find(|row| row["record_type"] == "authenticated_message")
        .ok_or("signed row")?;
    signed["wire"]["signature_hex"] = Value::String("0".repeat(128));
    let mut forged_bytes = Vec::new();
    for row in altered {
        serde_json::to_writer(&mut forged_bytes, &row)?;
        forged_bytes.push(b'\n');
    }
    std::fs::write(&forged, &forged_bytes)?;
    let forged_digest = format!("{:x}", Sha256::digest(&forged_bytes));
    let refused = temp.path().join("refused.jsonl");
    let wrong_pin = "0".repeat(64);
    for (input, pin, reason) in [
        (&interrupted, &wrong_pin, "transcript SHA-256 mismatch"),
        (&forged, &forged_digest, "signature"),
    ] {
        let child = receiver_command(&listener.endpoint, &public, &refused, 1, 1)
            .arg("--recover-interrupted")
            .arg("--resume-from")
            .arg(input)
            .args(["--resume-sha256", pin])
            .spawn()?;
        let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
        assert!(!output.status.success());
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(text.contains(reason), "{text}");
        assert!(!refused.exists());
    }

    let resumed = temp.path().join("resumed.jsonl");
    let child = receiver_command(&listener.endpoint, &public, &resumed, 1, 2)
        .arg("--recover-interrupted")
        .arg("--resume-from")
        .arg(&interrupted)
        .args(["--resume-sha256", &digest])
        .spawn()?;
    for ordinal in [3, 5] {
        regional_snapshot(&mut listener, &signer, ordinal).await?;
    }
    let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
    assert!(output.status.success(), "{output:?}");
    let received = rows(&resumed)?;
    let recovered = &received[0]["recovered_interrupted_prefix"];
    assert_eq!(received[0]["resumed_transcript_sha256"], digest);
    assert_eq!(recovered["authenticated_cut"], 4);
    assert_eq!(recovered["reverified_signed_messages"], 4);
    assert_eq!(recovered["withheld_tail_bytes"], partial.len());
    assert_eq!(recovered["closure"], "unconfirmed");
    assert!(
        received
            .iter()
            .any(|row| row["reason"] == "same-authority logical cut moved backwards")
    );
    assert!(
        received
            .iter()
            .any(|row| row["adopted"] == true && row["logical_sequence"] == 5)
    );
    assert_eq!(std::fs::read(&interrupted)?, interrupted_bytes);
    Ok(())
}

#[tokio::test]
async fn receiver_follows_only_the_authenticated_successor_and_recovers_both_scopes()
-> Result<(), TestError> {
    use eew_backend::decision::{
        BackendDecision, BackendDecisionSettings, DECISION_VIEW_SCHEMA,
        REGIONAL_CLOCK_RECOVERY_LINEAGE, REGIONAL_CLOCK_RECOVERY_REASON,
        REGIONAL_SUCCESSOR_LINEAGE,
    };
    use eew_core::DecisionLifecycleProducer;
    use eew_domain::{ContentHash, EvidenceClass};
    use eew_protocol::{
        BackendMode, Lifecycle, LineageKind, LineageReference, PRODUCT_ENVELOPE_SCHEMA,
        ProductEnvelope, ProductKind, Revision,
    };
    use sha2::{Digest, Sha256};

    let temp = tempfile::tempdir()?;
    let before_socket = temp.path().join("previous-socket");
    let after_socket = temp.path().join("successor-socket");
    std::fs::create_dir(&before_socket)?;
    std::fs::create_dir(&after_socket)?;
    let mut before = Listener::bind(&before_socket)?;
    let mut after = Listener::bind(&after_socket)?;

    let old = "a".repeat(64);
    let new = "b".repeat(64);
    let unrelated = "c".repeat(64);
    let hash = |byte| ContentHash::from_bytes([byte; 32]);
    let at = ProtocolTimestamp::from_utc(SystemClock::new().now()?.utc.utc());
    let ledger = |name: &str, authority| {
        BackendDecision::open_or_create(
            temp.path().join(name),
            BackendDecisionSettings {
                evidence_class: EvidenceClass::ComponentOnly,
                producer: DecisionLifecycleProducer {
                    software_sha256: hash(1),
                    configuration_sha256: hash(2),
                },
                max_decisions: 4,
                max_targets: 4,
                max_evidence_refs: 4,
                max_event_refs: 4,
                max_commits: 8,
                max_storage_bytes: 1024 * 1024,
            },
            hash(authority),
            hash(4),
            std::sync::Arc::new(SystemClock::new()),
        )
    };
    let previous = ledger("previous-ledger", 3)?;
    let current = ledger("current-ledger", 9)?;
    let envelope = |decision: &BackendDecision, declaration: &str, revision, retiring| {
        let mut producer = service()?.producer().clone();
        producer.configuration_sha256 = Sha256Hex::parse(declaration)?;
        let (lifecycle, status_reason, lineage) = if retiring {
            (
                Lifecycle::Final,
                Some(REGIONAL_CLOCK_RECOVERY_REASON.to_owned()),
                vec![
                    LineageReference {
                        kind: LineageKind::Diagnostic,
                        id: OpaqueId::new("lineage", REGIONAL_CLOCK_RECOVERY_LINEAGE)?,
                        sha256: Some(Sha256Hex::from_content_hash(hash(16))),
                    },
                    LineageReference {
                        kind: LineageKind::Configuration,
                        id: OpaqueId::new("lineage", REGIONAL_SUCCESSOR_LINEAGE)?,
                        sha256: Some(Sha256Hex::parse(&new)?),
                    },
                ],
            )
        } else {
            (Lifecycle::Active, None, Vec::new())
        };
        Ok::<_, TestError>(ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: OpaqueId::new("decision", "decision.owner")?,
            product_kind: ProductKind::DiagnosticEvent,
            payload_schema_version: DECISION_VIEW_SCHEMA.to_owned(),
            revision: Revision::new(revision)?,
            lifecycle,
            created_utc: at,
            effective_utc: at,
            expiry_utc: None,
            producer,
            lineage,
            status_reason,
            canonical_content: None,
            payload: serde_json::to_value(decision.view(BackendMode::LiveShadow)?)?,
        })
    };
    let original = envelope(&previous, &old, 7, true)?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "test key")?;
    let signer = DevelopmentSigner::from_pkcs8(key.as_ref())?;
    let public = signer.public_key_hex();

    let rejected = temp.path().join("rejected.jsonl");
    let child = receiver_command(&before.endpoint, &public, &rejected, 2, 3)
        .args(["--follow-regional-successor", &after.endpoint])
        .spawn()?;
    regional_snapshot_with_owner(&mut before, &signer, Some(7), &old, Some(original.clone()))
        .await?;
    regional_snapshot_with_owner(&mut after, &signer, None, &unrelated, None).await?;
    regional_snapshot_with_owner(
        &mut after,
        &signer,
        Some(2),
        &new,
        Some(envelope(&previous, &new, 2, false)?),
    )
    .await?;
    assert!(
        !tokio::task::spawn_blocking(move || child.wait_with_output())
            .await??
            .status
            .success()
    );
    let refused = rows(&rejected)?;
    assert_eq!(
        refused.iter().filter(|row| row["adopted"] == true).count(),
        1
    );
    assert_eq!(
        refused.last().ok_or("footer")?["regional_successor_status"],
        "awaiting_linked_snapshot"
    );

    let complete = temp.path().join("linked.jsonl");
    let child = receiver_command(&before.endpoint, &public, &complete, 2, 2)
        .args(["--follow-regional-successor", &after.endpoint])
        .spawn()?;
    regional_snapshot_with_owner(&mut before, &signer, Some(7), &old, Some(original)).await?;
    regional_snapshot_with_owner(
        &mut after,
        &signer,
        Some(2),
        &new,
        Some(envelope(&current, &new, 2, false)?),
    )
    .await?;
    let outcome = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
    assert!(
        outcome.status.success(),
        "{}",
        String::from_utf8_lossy(&outcome.stderr)
    );
    let transcript = rows(&complete)?;
    let cut = transcript
        .iter()
        .find(|row| row["continuity"] == "linked_regional_successor")
        .ok_or("successor cut")?;
    assert_eq!(cut["logical_sequence"], 2);
    assert_eq!(
        transcript.last().ok_or("footer")?["regional_successor_status"],
        "adopted"
    );

    let interrupted = temp.path().join("interrupted.jsonl");
    let whole = std::fs::read(&complete)?;
    let bytes = whole.strip_suffix(b"\n").ok_or("closed transcript")?;
    let end = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .ok_or("footer boundary")?;
    std::fs::write(&interrupted, &bytes[..=end])?;
    let digest = format!("{:x}", Sha256::digest(&bytes[..=end]));
    let resumed = temp.path().join("resumed-successor.jsonl");
    let child = receiver_command(&after.endpoint, &public, &resumed, 1, 1)
        .arg("--resume-from")
        .arg(&interrupted)
        .args(["--resume-sha256", &digest, "--recover-interrupted"])
        .spawn()?;
    regional_snapshot_with_owner(
        &mut after,
        &signer,
        Some(3),
        &new,
        Some(envelope(&current, &new, 3, false)?),
    )
    .await?;
    let outcome = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
    assert!(
        outcome.status.success(),
        "{}",
        String::from_utf8_lossy(&outcome.stderr)
    );
    let recovered = rows(&resumed)?;
    assert_eq!(
        recovered[0]["recovered_interrupted_prefix"]["authenticated_cut"],
        2
    );
    assert_eq!(
        recovered.last().ok_or("resume footer")?["regional_resume"]["cut"]["regional_declaration"],
        new
    );
    assert_eq!(std::fs::read(interrupted)?, &bytes[..=end]);
    previous.close().await?;
    current.close().await?;
    Ok(())
}

#[tokio::test]
async fn independent_receiver_adopts_only_acknowledged_decision_revisions() -> Result<(), TestError>
{
    use eew_backend::decision::{BackendDecision, BackendDecisionSettings};
    use eew_core::{
        DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleProducer,
        DecisionPolicyClass, DecisionTargetRef, ManualClock,
    };
    use eew_domain::{ContentHash, DurationNanos, EvidenceClass};
    use std::sync::Arc;

    let temp = tempfile::tempdir()?;
    let mut listener = Listener::bind(temp.path())?;
    let initial = SystemClock::new().now()?;
    let clock = Arc::new(ManualClock::new(initial.utc, initial.monotonic));
    let hash = |byte| ContentHash::from_bytes([byte; 32]);
    let mut decision = BackendDecision::open_or_create(
        temp.path().join("decisions"),
        BackendDecisionSettings {
            evidence_class: EvidenceClass::SyntheticFaultInjection,
            producer: DecisionLifecycleProducer {
                software_sha256: hash(1),
                configuration_sha256: hash(2),
            },
            max_decisions: 4,
            max_targets: 4,
            max_evidence_refs: 4,
            max_event_refs: 4,
            max_commits: 8,
            max_storage_bytes: 1024 * 1024,
        },
        hash(3),
        hash(4),
        clock.clone(),
    )?;
    decision.submit(DecisionLifecycleCommand::Issue(DecisionDraft {
        basis: DecisionBasis {
            policy_sha256: hash(5),
            evaluation_sha256: hash(6),
            policy_class: DecisionPolicyClass::Human,
            targets: vec![DecisionTargetRef {
                identity_sha256: hash(7),
                snapshot_sha256: hash(8),
            }],
            evidence_refs: vec![hash(9)],
            event_refs: Vec::new(),
        },
        level: 1,
        lease: DurationNanos::from_nanos(1_000_000_000),
    }))?;
    tokio::time::timeout(Duration::from_secs(3), async {
        while decision.poll()?.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, TestError>(())
    })
    .await??;
    let expected_issue = serde_json::to_value(decision.records().collect::<Vec<_>>())?;

    let mut backend = service()?;
    backend.attach_decisions(decision)?;
    let key =
        Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "generate test key")?;
    let signer = DevelopmentSigner::from_pkcs8(key.as_ref())?;
    let path = temp.path().join("acknowledged.jsonl");
    let child = receiver(&listener.endpoint, &signer.public_key_hex(), &path, 2, 1)?;
    let stream = tokio::time::timeout(Duration::from_secs(7), listener.accept()).await??;
    let mut session =
        ClientSession::handshake_with_signer(stream, &mut backend, Some(signer.clone())).await?;
    clock.advance(DurationNanos::from_nanos(1_000_000_000))?;
    let delta = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(delta) = backend.drive_lifecycle()? {
                break Ok::<_, TestError>(delta);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    let owner = backend.decisions().ok_or("decision authority")?;
    let expected_expiry = serde_json::to_value(owner.records().collect::<Vec<_>>())?;
    let expected_head = serde_json::to_value(owner.head())?;
    session.send_delta(&mut backend, &delta).await?;
    let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let transcript = rows(&path)?;
    let cuts: Vec<_> = transcript.iter().filter(|r| r["adopted"] == true).collect();
    assert_eq!(cuts.len(), 2);
    assert_eq!(
        cuts[0]["acknowledged_decision"]["recorded_records"],
        expected_issue
    );
    let final_cut = &cuts[1]["acknowledged_decision"];
    assert_eq!(final_cut["recorded_records"], expected_expiry);
    assert_eq!(final_cut["recorded_records"][0]["action"], "expire");
    assert_eq!(final_cut["acknowledged_head"], expected_head);
    assert_eq!(final_cut["current_leases_evaluated"], false);
    assert_eq!(final_cut["warning_capability"], false);
    Ok(())
}

#[tokio::test]
async fn untrusted_signed_session_never_supplies_a_shadow_cut() -> Result<(), TestError> {
    let temp = tempfile::tempdir()?;
    let mut listener = Listener::bind(temp.path())?;
    let generate = || -> Result<DevelopmentSigner, TestError> {
        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| "generate test key")?;
        Ok(DevelopmentSigner::from_pkcs8(key.as_ref())?)
    };
    let trusted = generate()?;
    let other = generate()?;
    let path = temp.path().join("refused.jsonl");
    let child = receiver(&listener.endpoint, &trusted.public_key_hex(), &path, 1, 1)?;
    let stream = tokio::time::timeout(Duration::from_secs(7), listener.accept()).await??;
    // The receiver is free to close immediately after the untrusted hello.
    let _session = ClientSession::handshake_with_signer(stream, &mut service()?, Some(other)).await;
    let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
    assert!(!output.status.success());
    let rows = rows(&path)?;
    assert_eq!(rows.last().ok_or("failure")?["complete"], false);
    assert_eq!(rows.last().ok_or("failure")?["state_updates"], 0);
    assert!(
        !rows
            .iter()
            .any(|r| r["record_type"] == "authenticated_message")
    );
    Ok(())
}

#[tokio::test]
async fn authenticated_retries_leave_one_cut_and_stale_or_reordered_frames_leave_none()
-> Result<(), TestError> {
    use eew_backend::{DEFAULT_MAX_FRAME_BYTES, read_frame, write_frame};
    use eew_protocol::signed::{SignedMessage, SignedSessionRequest, signed_frame_limit};
    let temp = tempfile::tempdir()?;
    let mut listener = Listener::bind(temp.path())?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "test key")?;
    let signer = DevelopmentSigner::from_pkcs8(key.as_ref())?;
    let maximum = signed_frame_limit(DEFAULT_MAX_FRAME_BYTES)?;
    for case in ["retry", "reordered", "expired", "old_session"] {
        let file = temp.path().join(format!("{case}.jsonl"));
        let child = receiver(&listener.endpoint, &signer.public_key_hex(), &file, 1, 1)?;
        let mut stream = tokio::time::timeout(Duration::from_secs(7), listener.accept()).await??;
        let request: SignedSessionRequest =
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?;
        let (server, mut intermediate) = tokio::io::duplex(1_048_576);
        let source = signer.clone();
        let backend = tokio::spawn(async move {
            let mut backend = service()?;
            ClientSession::handshake_with_signer(server, &mut backend, Some(source)).await?;
            Ok::<(), TestError>(())
        });
        write_frame(&mut intermediate, &request, DEFAULT_MAX_FRAME_BYTES).await?;
        let hello: SignedMessage = read_frame(&mut intermediate, maximum).await?;
        let snapshot: SignedMessage = read_frame(&mut intermediate, maximum).await?;
        backend.await??;
        match case {
            "retry" => {
                write_frame(&mut stream, &hello, maximum).await?;
                write_frame(&mut stream, &hello, maximum).await?;
                write_frame(&mut stream, &snapshot, maximum).await?;
            }
            "reordered" => write_frame(&mut stream, &snapshot, maximum).await?,
            "expired" => {
                let expired = signer.session(request.session_nonce).sign(
                    &serde_json::from_str(&hello.message_utf8)?,
                    ProtocolTimestamp::parse("2017-01-01T00:00:00Z")?,
                    DEFAULT_MAX_FRAME_BYTES,
                )?;
                write_frame(&mut stream, &expired, maximum).await?;
            }
            "old_session" => {
                let other = SignedSessionRequest::new(request.hello)?;
                assert_ne!(other.session_nonce, request.session_nonce);
                let old = signer.session(other.session_nonce).sign(
                    &serde_json::from_str(&hello.message_utf8)?,
                    hello.issued_utc,
                    DEFAULT_MAX_FRAME_BYTES,
                )?;
                write_frame(&mut stream, &old, maximum).await?;
            }
            _ => unreachable!(),
        }
        drop(stream);
        let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
        assert_eq!(output.status.success(), case == "retry");
        let rows = rows(&file)?;
        assert_eq!(
            rows.iter().filter(|r| r["adopted"] == true).count(),
            usize::from(case == "retry")
        );
        assert_eq!(
            rows.iter()
                .filter(|r| r["record_type"] == "duplicate")
                .count(),
            usize::from(case == "retry")
        );
    }
    Ok(())
}
