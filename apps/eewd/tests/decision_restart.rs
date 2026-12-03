//! Actual offline daemon ownership, expiry, restart and configuration refusal.

use eew_backend::decision::BackendDecision;
use eew_core::{DecisionLifecycleLedgerHead, DecisionLifecycleState, DecisionRevisionCause};
use eew_domain::{ContentHash, EvidenceClass};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _stop = self.0.kill();
        let _wait = self.0.wait();
    }
}
fn command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewd"));
    command.stdin(Stdio::null());
    command.env("RUST_LOG", "info");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}
fn endpoint(temp: &Path) -> Result<String, Box<dyn Error>> {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    #[cfg(windows)]
    {
        let _directory = temp;
        Ok(format!(
            r"\\.\pipe\eew-decision-test-{}-{nonce}",
            std::process::id()
        ))
    }
    #[cfg(not(windows))]
    {
        Ok(temp
            .join("ipc")
            // Short enough for the 104-byte macOS socket path.
            .join(format!("d-{nonce:x}.sock"))
            .to_string_lossy()
            .into_owned())
    }
}
fn start(root: &Path, endpoint: &str, demo: bool) -> Result<Daemon, Box<dyn Error>> {
    let mut command = command();
    command
        .args(["--serve", "--endpoint", endpoint, "--decision-root"])
        .arg(root)
        .stdout(fs::File::create(root.parent().ok_or("root parent")?.join(
            if demo {
                "decision-demo.jsonl"
            } else {
                "decision-restart.jsonl"
            },
        ))?)
        .stderr(Stdio::piped());
    if demo {
        command.arg("--decision-demo");
    }
    Ok(Daemon(command.spawn()?))
}
fn await_ack(
    daemon: &mut Daemon,
    root: &Path,
    ordinal: usize,
) -> Result<DecisionLifecycleLedgerHead, Box<dyn Error>> {
    let until = Instant::now() + Duration::from_secs(15);
    let path = root.join(format!("ack-{ordinal:04}.json"));
    loop {
        if let Some(status) = daemon.0.try_wait()? {
            return Err(format!("daemon exited before decision acknowledgement: {status}").into());
        }
        if path.exists() {
            let ack: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
            return Ok(serde_json::from_value(ack["head"].clone())?);
        }
        if Instant::now() >= until {
            return Err("decision acknowledgement timeout".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
type RetainedFiles = Vec<(PathBuf, Vec<u8>)>;

async fn replay_connection(
    endpoint: &str,
) -> Result<
    (
        impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        eew_protocol::Snapshot,
    ),
    Box<dyn Error>,
> {
    let mut stream = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            #[cfg(windows)]
            let connected = tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint);
            #[cfg(not(windows))]
            let connected = tokio::net::UnixStream::connect(endpoint).await;
            if let Ok(stream) = connected {
                break stream;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let hello = eew_backend::client_hello(
        "console.replay-test",
        eew_protocol::BuildIdentity {
            build_id: eew_protocol::OpaqueId::new("build", "test")?,
            commit_sha: "0".repeat(40),
            version: "test".to_owned(),
            target: "test".to_owned(),
            dirty: false,
        },
        eew_protocol::ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
        u64::from(eew_backend::DEFAULT_MAX_FRAME_BYTES),
    )?;
    eew_backend::write_frame(
        &mut stream,
        &eew_protocol::LogicalMessage::ClientHello(Box::new(hello)),
        eew_backend::DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    let _: eew_protocol::LogicalMessage =
        eew_backend::read_frame(&mut stream, eew_backend::DEFAULT_MAX_FRAME_BYTES).await?;
    let eew_protocol::LogicalMessage::Snapshot(snapshot) =
        eew_backend::read_frame(&mut stream, eew_backend::DEFAULT_MAX_FRAME_BYTES).await?
    else {
        return Err("replay snapshot missing".into());
    };
    Ok((stream, *snapshot))
}

async fn replay_command(
    stream: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin),
    snapshot: &mut eew_protocol::Snapshot,
    id: &str,
    kind: eew_protocol::CommandType,
    arguments: eew_protocol::CommandArguments,
) -> Result<(), Box<dyn Error>> {
    let mut reducer = eew_protocol::ClientReducer::new(snapshot.capabilities.limits);
    reducer.apply_snapshot(snapshot)?;
    let message = eew_protocol::Command {
        schema_version: eew_protocol::COMMAND_SCHEMA.to_owned(),
        protocol_version: eew_protocol::PROTOCOL_VERSION.to_owned(),
        message_id: eew_protocol::OpaqueId::new("message", id)?,
        command_id: eew_protocol::OpaqueId::new("command", id)?,
        generated_utc: snapshot.generated_utc,
        client_instance_id: eew_protocol::OpaqueId::new(
            "client_instance_id",
            "console.replay-test",
        )?,
        expected_service_instance_id: snapshot.service_instance_id.clone(),
        expected_stream_epoch: snapshot.stream_epoch.clone(),
        command_type: kind,
        arguments,
    };
    eew_backend::write_frame(
        stream,
        &eew_protocol::LogicalMessage::Command(Box::new(message)),
        eew_backend::DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    loop {
        match eew_backend::read_frame(stream, eew_backend::DEFAULT_MAX_FRAME_BYTES).await? {
            eew_protocol::LogicalMessage::Snapshot(current) => {
                reducer.apply_snapshot(&current)?;
                *snapshot = *current;
            }
            eew_protocol::LogicalMessage::Delta(delta) => {
                reducer.apply_delta(&delta)?;
                snapshot.clock = delta.clock;
                snapshot.sequence = delta.sequence;
                snapshot.products = reducer.products().into_iter().cloned().collect();
            }
            eew_protocol::LogicalMessage::CommandResult(result) => {
                assert_eq!(
                    result.status,
                    eew_protocol::CommandStatus::Completed,
                    "{result:?}"
                );
                return Ok(());
            }
            eew_protocol::LogicalMessage::ProtocolError(error) => {
                return Err(format!("{error:?}").into());
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn development_replay_reconstruction_survives_process_kill_and_refuses_changed_input()
-> Result<(), Box<dyn Error>> {
    tokio::time::timeout(Duration::from_secs(50), async {
        let temp = tempfile::TempDir::new()?;
        let sites = temp.path().join("private-sites.json");
        let checkpoint = temp.path().join("private-replay.json");
        let receipt = temp.path().join("authored-receipt.txt");
        let waveform = include_bytes!("../../../tests/fixtures/miniseed-differential/v1/records/v2-int32-little-corrected.mseed");
        let metadata = include_bytes!("../../../tests/fixtures/stationxml-xsd-reference/v1/cases/valid_stationxml_1_2.xml");
        fs::write(temp.path().join("authored.mseed"), waveform)?;
        fs::write(temp.path().join("authored.xml"), metadata)?;
        let descriptor = temp.path().join("session.json");
        let raw = b"authored replay restart receipt; no acquisition";
        fs::write(&receipt, raw)?;
        fs::write(&descriptor, serde_json::to_vec(&serde_json::json!({
            "schema_version":eew_backend::HISTORICAL_SESSION_SCHEMA,
            "session_id":"session.process-reconstruction", "evidence_class":"synthetic_fault_injection",
            "provider":"authored", "endpoint":"authored", "start_unix_nanos":1_786_669_323_000_000_000_i64,
            "end_exclusive_unix_nanos":1_786_669_383_000_000_000_i64, "channels":["FDSN:XF_DIF01_00_H_H_Z"],
            "files":[
                {"kind":"capture_receipt", "path":"authored-receipt.txt", "sha256":format!("{:x}",Sha256::digest(raw))},
                {"kind":"waveform_object", "path":"authored.mseed", "sha256":format!("{:x}",Sha256::digest(waveform)), "canonical_source":"FDSN:XF_DIF01_00_H_H_Z"},
                {"kind":"station_metadata", "path":"authored.xml", "sha256":format!("{:x}",Sha256::digest(metadata))}
            ]
        }))?)?;
        let launch = |endpoint: &str| -> Result<Daemon, Box<dyn Error>> {
            Ok(Daemon(command().args(["--serve", "--endpoint", endpoint, "--site-registry"])
                .arg(&sites).arg("--development-replay-checkpoint").arg(&checkpoint)
                .stdout(Stdio::null()).stderr(Stdio::null()).spawn()?))
        };
        let first_endpoint = endpoint(temp.path())?;
        let daemon = launch(&first_endpoint)?;
        let (mut stream, mut snapshot) = replay_connection(&first_endpoint).await?;
        replay_command(&mut stream, &mut snapshot, "open", eew_protocol::CommandType::OpenVerifiedReplay,
            eew_protocol::CommandArguments { descriptor_path:Some(descriptor.display().to_string()), ..Default::default() }).await?;
        replay_command(&mut stream, &mut snapshot, "seek", eew_protocol::CommandType::Seek,
            eew_protocol::CommandArguments { seek_position_ns:Some(12_000_000_000), ..Default::default() }).await?;
        assert_eq!(snapshot.clock.replay_position_ns, Some(12_000_000_000));
        let software = ContentHash::from_bytes(Sha256::digest(fs::read(env!("CARGO_BIN_EXE_eewd"))?).into());
        let retained = fs::read(&checkpoint)?;
        let recorded = eew_backend::reconstruction::ReconstructionCheckpoint::decode(&retained, software)?;
        let original = recorded.replay.ok_or("recorded replay")?;
        drop(stream);
        drop(daemon); // Actual process kill, wait and OS lease release.
        let restarted_endpoint = endpoint(temp.path())?;
        let daemon = launch(&restarted_endpoint)?;
        let (stream, recovered) = replay_connection(&restarted_endpoint).await?;
        assert_eq!(recovered.clock.replay_position_ns, Some(12_000_000_000));
        assert_eq!(recovered.sequence, eew_protocol::Sequence::ORIGIN);
        assert_eq!(recovered.clock.state, eew_protocol::ClockRunState::Paused);
        assert_ne!(recovered.stream_epoch, original.snapshot.stream_epoch);
        for product in &original.snapshot.products {
            assert!(recovered.products.contains(product), "original product must retain bytes/revision");
        }
        drop(stream);
        drop(daemon);
        let before_refusal = fs::read(&checkpoint)?;
        fs::write(&receipt, b"changed authored input")?;
        let mut refused = launch(&endpoint(temp.path())?)?;
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = refused.0.try_wait()? {
                assert!(!status.success(), "changed input must refuse startup");
                break;
            }
            if Instant::now() > until { return Err::<(), Box<dyn Error>>("refusal timeout".into()); }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(fs::read(&checkpoint)?, before_refusal);
        Ok::<(), Box<dyn Error>>(())
    }).await??;
    Ok(())
}

fn retained(root: &Path) -> Result<RetainedFiles, Box<dyn Error>> {
    let mut result = Vec::new();
    for directory in [root.to_owned(), root.join("ledger")] {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_file() && entry.file_name() != ".eew-local-decision.lock" {
                result.push((entry.path(), fs::read(entry.path())?));
            }
        }
    }
    result.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(result)
}

#[test]
fn authored_decision_expires_without_a_console_and_restarts_without_another_issue()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let root = temp.path().join("decisions");
    let endpoint = endpoint(temp.path())?;
    let mut daemon = start(&root, &endpoint, true)?;
    let head = await_ack(&mut daemon, &root, 3)?;
    let registration = fs::read(root.join("registration.json"))?;
    let registration_hash = ContentHash::from_bytes(Sha256::digest(&registration).into());
    // Reconnect after no-console expiry and read the complete acknowledged view.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let published = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                #[cfg(windows)]
                let mut stream =
                    tokio::net::windows::named_pipe::ClientOptions::new().open(&endpoint)?;
                #[cfg(not(windows))]
                let mut stream = tokio::net::UnixStream::connect(&endpoint).await?;
                let hello = eew_backend::client_hello(
                    "console.decision-test",
                    eew_protocol::BuildIdentity {
                        build_id: eew_protocol::OpaqueId::new("build", "test")?,
                        commit_sha: "0".repeat(40),
                        version: "test".to_owned(),
                        target: "test".to_owned(),
                        dirty: false,
                    },
                    eew_protocol::ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
                    u64::from(eew_backend::DEFAULT_MAX_FRAME_BYTES),
                )?;
                eew_backend::write_frame(
                    &mut stream,
                    &eew_protocol::LogicalMessage::ClientHello(Box::new(hello)),
                    eew_backend::DEFAULT_MAX_FRAME_BYTES,
                )
                .await?;
                let _: eew_protocol::LogicalMessage =
                    eew_backend::read_frame(&mut stream, eew_backend::DEFAULT_MAX_FRAME_BYTES)
                        .await?;
                let snapshot: eew_protocol::LogicalMessage =
                    eew_backend::read_frame(&mut stream, eew_backend::DEFAULT_MAX_FRAME_BYTES)
                        .await?;
                let eew_protocol::LogicalMessage::Snapshot(snapshot) = snapshot else {
                    return Err::<_, Box<dyn Error>>("snapshot".into());
                };
                let envelope = snapshot
                    .products
                    .iter()
                    .find(|product| {
                        product.payload_schema_version
                            == eew_backend::decision::DECISION_VIEW_SCHEMA
                    })
                    .ok_or("decision view")?;
                let view: eew_backend::decision::DecisionView =
                    serde_json::from_value(envelope.payload.clone())?;
                if view.acknowledged_head == head {
                    return Ok::<_, Box<dyn Error>>(view);
                }
                drop(stream);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
    })??;
    assert_eq!(published.registration_sha256, registration_hash);
    assert_eq!(published.acknowledged_head, head);
    assert_eq!(
        published
            .recorded_owner()?
            .ok_or("owner")?
            .records()
            .next()
            .ok_or("decision")?
            .state,
        DecisionLifecycleState::Expired
    );
    assert!(!published.warning_capability);
    let registered: serde_json::Value = serde_json::from_slice(&registration)?;
    let binary = fs::read(env!("CARGO_BIN_EXE_eewd"))?;
    assert_eq!(
        registered["settings"]["producer"]["software_sha256"],
        serde_json::json!(Sha256::digest(binary).to_vec())
    );
    assert_eq!(
        registered["schema_version"],
        "eew.backend-decision.registration/1"
    );
    drop(daemon);
    let startup = fs::read_to_string(temp.path().join("decision-demo.jsonl"))?
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .find(|record| record["fields"]["registration_sha256"].is_string())
        .ok_or("startup anchors")?;
    assert_eq!(
        startup["fields"]["registration_sha256"],
        registration_hash.to_hex()
    );
    let retained_startup_head = DecisionLifecycleLedgerHead {
        sequence: startup["fields"]["acknowledged_sequence"]
            .as_u64()
            .ok_or("startup sequence")?,
        commit_sha256: ContentHash::from_hex(
            startup["fields"]["acknowledged_commit_sha256"]
                .as_str()
                .ok_or("startup hash")?,
        )?,
    };
    let old = retained(&root)?;
    let snapshot = BackendDecision::read_snapshot(&root, registration_hash, retained_startup_head)?;
    assert_eq!(snapshot.acknowledged_head(), head);
    let owner = snapshot.ledger().owner();
    assert_eq!(
        owner.evidence_class(),
        EvidenceClass::SyntheticFaultInjection
    );
    let record = owner.records().next().ok_or("decision")?.clone();
    assert_eq!(owner.records().len(), 1);
    assert_eq!(record.identity.decision_id.sequence, 1);
    assert_eq!(record.identity.revision, 2);
    assert_eq!(record.state, DecisionLifecycleState::Expired);
    assert_eq!(record.cause, DecisionRevisionCause::LeaseExpired);
    assert!(record.basis.event_refs.is_empty());
    let issue_commit: serde_json::Value = serde_json::from_slice(&fs::read(
        root.join("ledger/commit-00000000000000000003.json"),
    )?)?;
    let issued: eew_core::DecisionLifecycleRecord =
        serde_json::from_value(issue_commit["revisions"][0].clone())?;
    assert_eq!(
        issued.expires_at_monotonic.nanos() - issued.generated_at_monotonic.nanos(),
        2_000_000_000
    );
    assert!(record.generated_at_monotonic >= issued.expires_at_monotonic);
    assert_eq!(record.basis, issued.basis);
    let authority = owner.authority_sha256();
    drop(snapshot);
    let refused = command()
        .args(["--serve", "--endpoint", &endpoint, "--decision-root"])
        .arg(&root)
        .arg("--decision-demo")
        .output()?;
    assert!(!refused.status.success());
    assert_eq!(retained(&root)?, old);
    #[cfg(not(windows))]
    if Path::new(&endpoint).exists() {
        fs::remove_file(&endpoint)?;
    }
    let mut restarted = start(&root, &endpoint, false)?;
    let recovered = await_ack(&mut restarted, &root, 4)?;
    assert_eq!(recovered.sequence, head.sequence + 1);
    drop(restarted);
    let snapshot = BackendDecision::read_snapshot(&root, registration_hash, recovered)?;
    assert_eq!(snapshot.ledger().owner().authority_sha256(), authority);
    assert_eq!(snapshot.ledger().owner().records().next(), Some(&record));
    for (path, bytes) in old {
        assert_eq!(fs::read(path)?, bytes);
    }
    assert_eq!(fs::read(root.join("registration.json"))?, registration);
    Ok(())
}

#[test]
fn overlapping_storage_and_unregistered_demo_roots_fail_before_creation()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let endpoint = endpoint(temp.path())?;
    let absent = temp.path().join("same");
    let alias = temp.path().join(".").join("same");
    let refused = command()
        .args(["--serve", "--endpoint", &endpoint, "--lifecycle-root"])
        .arg(&absent)
        .arg("--decision-root")
        .arg(&alias)
        .output()?;
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stdout).contains("separate and non-nested"));
    assert!(!absent.exists());
    let existing = temp.path().join("unregistered");
    fs::create_dir(&existing)?;
    fs::write(existing.join("owned.txt"), b"pre-existing bytes")?;
    let refused = command()
        .args(["--serve", "--endpoint", &endpoint, "--decision-root"])
        .arg(&existing)
        .arg("--decision-demo")
        .output()?;
    assert!(!refused.status.success());
    assert_eq!(fs::read(existing.join("owned.txt"))?, b"pre-existing bytes");
    assert_eq!(fs::read_dir(&existing)?.count(), 1);
    Ok(())
}

#[test]
fn continued_daemon_requires_predecessor_and_acknowledges_new_epoch_before_adoption()
-> Result<(), Box<dyn Error>> {
    let temp = tempfile::TempDir::new()?;
    let root = temp.path().join("decisions");
    let child = temp.path().join("successor");
    let first_endpoint = endpoint(temp.path())?;
    let mut daemon = start(&root, &first_endpoint, true)?;
    let head = await_ack(&mut daemon, &root, 2)?;
    drop(daemon);
    let registration_bytes = fs::read(root.join("registration.json"))?;
    let registration = ContentHash::from_bytes(Sha256::digest(&registration_bytes).into());
    let settings: eew_backend::decision::BackendDecisionSettings = serde_json::from_value(
        serde_json::from_slice::<serde_json::Value>(&registration_bytes)?["settings"].clone(),
    )?;
    let snapshot = BackendDecision::continue_registered(
        &root,
        registration,
        head,
        &[],
        &child,
        settings.producer,
    )?;
    let successor_registration = snapshot.registration_sha256();
    let record = snapshot
        .ledger()
        .owner()
        .records()
        .next()
        .ok_or("record")?
        .clone();
    assert_eq!(record.state, DecisionLifecycleState::Active);
    drop(snapshot);
    let original = retained(&root)?;
    let successor_before = retained(&child)?;
    let next_endpoint = endpoint(temp.path())?;
    let refused = command()
        .args(["--serve", "--endpoint", &next_endpoint, "--decision-root"])
        .arg(&child)
        .output()?;
    assert!(!refused.status.success());
    assert_eq!(retained(&child)?, successor_before);
    let process = command()
        .args(["--serve", "--endpoint", &next_endpoint, "--decision-root"])
        .arg(&child)
        .arg("--decision-predecessor-root")
        .arg(&root)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut daemon = Daemon(process);
    let recovered = await_ack(&mut daemon, &child, 1)?;
    assert_eq!(recovered.sequence, 2);
    drop(daemon);
    let snapshot = BackendDecision::read_snapshot_with_predecessors(
        &child,
        successor_registration,
        recovered,
        std::slice::from_ref(&root),
    )?;
    let expired = snapshot
        .ledger()
        .owner()
        .records()
        .next()
        .ok_or("expired")?;
    assert_eq!(expired.identity.decision_id, record.identity.decision_id);
    assert_eq!(expired.identity.revision, record.identity.revision + 1);
    assert_eq!(expired.cause, DecisionRevisionCause::ClockEpochChanged);
    assert_eq!(expired.state, DecisionLifecycleState::Expired);
    assert_eq!(expired.basis, record.basis);
    for (path, bytes) in original {
        assert_eq!(fs::read(path)?, bytes);
    }
    Ok(())
}
