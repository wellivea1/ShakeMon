use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use eew_backend::{
    DEFAULT_MAX_FRAME_BYTES, client_hello,
    decision::{BackendDecision, DecisionViewScope},
    read_frame, write_frame,
};
use eew_core::{
    Clock, DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleProducer,
    DecisionPolicyClass, DecisionTargetRef, ManualClock, SystemClock,
};
use eew_domain::{
    DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp,
};
use eew_protocol::{
    LogicalMessage, Operation,
    signed::{
        DevelopmentSigner, ReceiveClock, SignedMessage, SignedReceiver, SignedSessionRequest,
        TrustedBackendKey, VerifiedMessage, signed_frame_limit,
    },
};
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
use serde_json::{Value, json};
use tokio::{
    io::DuplexStream,
    sync::{broadcast, watch},
    task::JoinHandle,
};

use super::super::Stream;
use super::*;
use eew_backend::decision::BackendDecisionSettings;

fn retain(root: &Path, bytes: &[u8]) -> Result<ContentHash> {
    let hash = digest(bytes);
    fs::write(
        root.join("content").join(format!("{}.bin", hash.to_hex())),
        bytes,
    )?;
    Ok(hash)
}

async fn acknowledged(owner: &mut BackendDecision) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(3), async {
        while owner.poll()?.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn regional_policy_chain_requires_exact_acknowledged_revisions_and_evidence() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("regional-observed-policy");
    fs::create_dir(&path)?;
    fs::create_dir(path.join("content"))?;
    let config = retain(&path, b"original authored configuration")?;
    let policy = retain(&path, b"original authored policy")?;
    let evaluation = retain(&path, b"original authored evaluation")?;
    let reference = retain(&path, b"original authored reference")?;
    let target = retain(&path, b"original authored nominal target")?;
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    ));
    let mut decision = BackendDecision::open_or_create(
        root.path().join("decision-ledger"),
        BackendDecisionSettings {
            evidence_class: EvidenceClass::ComponentOnly,
            producer: DecisionLifecycleProducer {
                software_sha256: digest(b"authored executable identity"),
                configuration_sha256: config,
            },
            max_decisions: 4,
            max_targets: 2,
            max_evidence_refs: 4,
            max_event_refs: 2,
            max_commits: 8,
            max_storage_bytes: 1024 * 1024,
        },
        digest(b"authored authority"),
        digest(b"authored clock epoch"),
        clock.clone(),
    )?;
    let declaration = serde_json::to_vec(&json!({
        "schema_version": "eew.development-regional.observed-policy/1",
        "authority": "authored.region",
        "original_config_sha256": config.to_hex(),
        "registration_sha256": decision.registration_sha256().to_hex(),
        "started_at": clock.now()?,
        "maximum_cuts": MAX_CUTS,
        "maximum_object_bytes": MAX_OBJECT_BYTES,
        "maximum_content_objects": MAX_CONTENT_OBJECTS,
        "maximum_publication_bytes": MAX_PUBLICATION_BYTES,
        "warning_capability": false,
    }))?;
    fs::write(path.join("declaration.json"), &declaration)?;
    let exact = digest(&declaration);
    assert!(Chain::open(&path, config).await.is_err());
    let mut chain = Chain::open(&path, exact).await?;
    let producer = super::super::super::development_producer()?;
    assert!(chain.next(&producer).await?.is_none());

    decision.submit(DecisionLifecycleCommand::Issue(DecisionDraft {
        basis: DecisionBasis {
            policy_sha256: policy,
            evaluation_sha256: evaluation,
            policy_class: DecisionPolicyClass::Human,
            targets: vec![DecisionTargetRef {
                identity_sha256: digest(b"authored site identity"),
                snapshot_sha256: target,
            }],
            evidence_refs: vec![reference],
            event_refs: Vec::new(),
        },
        level: 1,
        lease: DurationNanos::from_nanos(100),
    }))?;
    acknowledged(&mut decision).await?;
    let mut legacy = decision.view(BackendMode::LiveShadow)?;
    legacy.scope = DecisionViewScope::ModeMismatch;
    legacy.data = None;
    assert!(legacy.recorded_owner()?.is_none());
    let cut =
        |owner: &BackendDecision, ordinal: u64, previous: Option<ContentHash>| -> Result<Value> {
            Ok(json!({
                "schema_version": "eew.development-regional.observed-policy-cut/1",
                "ordinal": ordinal,
                "authority": "authored.region",
            "previous_cut_sha256": previous.map(|hash| hash.to_hex()),
                "trigger": "authored",
                "grid_admission_clock": null,
                "evaluation_clock": clock.now()?,
            "policy_sha256": policy.to_hex(),
            "evaluation_sha256": evaluation.to_hex(),
            "reference_payload_sha256": reference.to_hex(),
                "decision_view": owner.view(BackendMode::LiveShadow)?,
                "decision_revisions": owner.records().collect::<Vec<_>>(),
                "warning_capability": false,
            }))
        };
    let first = serde_json::to_vec(&cut(&decision, 1, None)?)?;
    let first_path = path.join("cut-00000001.json");
    let mut writer_mismatch: Value = serde_json::from_slice(&first)?;
    writer_mismatch["decision_view"]["current_writer"]["producer"]["configuration_sha256"] =
        json!(digest(b"another configuration"));
    let changed_view: DecisionView =
        serde_json::from_value(writer_mismatch["decision_view"].clone())?;
    assert!(changed_view.recorded_owner()?.is_some());
    fs::write(&first_path, serde_json::to_vec(&writer_mismatch)?)?;
    assert!(
        chain
            .next(&producer)
            .await
            .err()
            .context("accepted decision settings from a different configuration")?
            .to_string()
            .contains("regional decision acknowledgement")
    );
    let mut early_final: Value = serde_json::from_slice(&first)?;
    early_final["trigger"] = json!("upstream_lost");
    fs::write(&first_path, serde_json::to_vec(&early_final)?)?;
    assert!(
        chain
            .next(&producer)
            .await
            .err()
            .context("accepted terminal cut with an active decision")?
            .to_string()
            .contains("terminal cut retains a recorded active decision")
    );
    fs::write(&first_path, &first)?;
    let issued = chain.next(&producer).await?.context("verified issue")?;
    assert_eq!(issued.sequence, Sequence::new(1));
    assert_eq!(
        issued.envelope.payload["acknowledged_head"],
        json!(decision.head())
    );
    assert!(chain.next(&producer).await?.is_none());
    // A future ordinal with a missing predecessor must not be treated as
    // ordinary quiet intake when reopening the immutable prefix.
    let future_path = path.join("cut-00000003.json");
    fs::write(&future_path, &first)?;
    let mut gapped = Chain::open(&path, exact).await?;
    gapped
        .next(&producer)
        .await?
        .context("verified prefix before gap")?;
    assert!(gapped.next(&producer).await.is_err());
    fs::remove_file(&future_path)?;

    clock.advance(DurationNanos::from_nanos(100))?;
    decision.submit_expiry_if_due()?;
    acknowledged(&mut decision).await?;
    let next_path = path.join("cut-00000002.json");
    let exact_cut = cut(&decision, 2, Some(digest(&first)))?;
    // The legacy chain still requires the original cut shape. Independently
    // verify /2 service clocks against this actual admitted expiry revision.
    let mut timed = exact_cut.clone();
    timed["schema_version"] = json!("eew.development-regional.observed-policy-cut/2");
    let checked = clock.now()?;
    timed["decision_check_clock"] = json!(checked);
    timed["acknowledgement_observed_clock"] = json!(checked);
    assert_eq!(
        serde_json::from_value::<Cut>(timed.clone())?.last_service_clock()?,
        checked
    );
    for field in ["decision_check_clock", "acknowledgement_observed_clock"] {
        let mut missing = timed.clone();
        missing[field] = Value::Null;
        assert!(
            serde_json::from_value::<Cut>(missing)?
                .last_service_clock()
                .is_err()
        );
    }
    let mut reversed = timed.clone();
    reversed["acknowledgement_observed_clock"]["monotonic"] = json!(checked.monotonic.nanos() - 1);
    assert!(
        serde_json::from_value::<Cut>(reversed)?
            .last_service_clock()
            .is_err()
    );
    let mut wrong_submission = timed.clone();
    wrong_submission["decision_check_clock"]["utc"] = json!(checked.utc.utc().unix_nanos() + 1);
    assert!(
        serde_json::from_value::<Cut>(wrong_submission)?
            .last_service_clock()
            .is_err()
    );
    let mut unchanged = timed.clone();
    unchanged["decision_revisions"] = json!([]);
    assert!(
        serde_json::from_value::<Cut>(unchanged.clone())?
            .last_service_clock()
            .is_err()
    );
    unchanged["acknowledgement_observed_clock"] = Value::Null;
    assert_eq!(
        serde_json::from_value::<Cut>(unchanged)?.last_service_clock()?,
        checked
    );
    // Changing cut schema in the middle would permit dropping required clocks.
    fs::write(&next_path, serde_json::to_vec(&timed)?)?;
    assert!(chain.next(&producer).await.is_err());
    for malformed in [
        ("decision_check_clock", json!(checked)),
        ("acknowledgement_observed_clock", Value::Null),
        ("previous_cut_sha256", json!(config.to_hex())),
        ("reference_payload_sha256", json!(reference)),
        ("decision_revisions", json!([])),
        (
            "decision_view",
            json!(decision.view(BackendMode::OfflineDemo)?),
        ),
    ] {
        let mut changed = exact_cut.clone();
        changed[malformed.0] = malformed.1;
        fs::write(&next_path, serde_json::to_vec(&changed)?)?;
        assert!(
            chain.next(&producer).await.is_err(),
            "accepted {}",
            malformed.0
        );
    }

    let mut absent = exact_cut.clone();
    absent["evaluation_sha256"] = json!(digest(b"missing content").to_hex());
    fs::write(&next_path, serde_json::to_vec(&absent)?)?;
    let mut replay = Chain::open(&path, exact).await?;
    replay
        .next(&producer)
        .await?
        .context("verified original prefix")?;
    assert!(replay.next(&producer).await.is_err());

    fs::write(&next_path, serde_json::to_vec(&exact_cut)?)?;
    let expired = chain.next(&producer).await?.context("verified expiry")?;
    assert_eq!(expired.sequence, Sequence::new(2));
    assert_eq!(
        expired.envelope.payload["acknowledged_head"],
        json!(decision.head())
    );
    let view: DecisionView = serde_json::from_value(expired.envelope.payload.clone())?;
    let owner = view
        .recorded_owner()?
        .context("acknowledged terminal owner")?;
    assert!(owner.records().all(|record| record.state.is_terminal()));
    let mut restarted = Chain::open(&path, exact).await?;
    restarted
        .next(&producer)
        .await?
        .context("first persisted cut")?;
    assert_eq!(
        restarted
            .next(&producer)
            .await?
            .context("second persisted cut")?
            .envelope,
        expired.envelope,
    );
    let third_path = path.join("cut-00000003.json");
    let second_hash = digest(&fs::read(&next_path)?);
    let mut rewound = cut(&decision, 3, Some(second_hash))?;
    let old: Value = serde_json::from_slice(&first)?;
    rewound["decision_view"] = old["decision_view"].clone();
    rewound["decision_view"]["acknowledged_head"]["sequence"] = json!(decision.head().sequence + 1);
    rewound["decision_revisions"] = old["decision_revisions"].clone();
    fs::write(&third_path, serde_json::to_vec(&rewound)?)?;
    assert!(restarted.next(&producer).await.is_err());

    let mut closed = cut(&decision, 3, Some(second_hash))?;
    closed["trigger"] = json!("upstream_closed");
    closed["decision_revisions"] = json!([]);
    let closed = serde_json::to_vec(&closed)?;
    fs::write(&third_path, &closed)?;
    let finalized = restarted
        .next(&producer)
        .await?
        .context("verified final cut")?;
    assert_eq!(finalized.envelope.lifecycle, Lifecycle::Final);
    assert_eq!(
        finalized.envelope.status_reason.as_deref(),
        Some("upstream_closed")
    );
    fs::write(
        path.join("cut-00000004.json"),
        serde_json::to_vec(&cut(&decision, 4, Some(digest(&closed)))?)?,
    )?;
    assert!(
        restarted
            .next(&producer)
            .await
            .err()
            .context("accepted a cut after confirmed upstream termination")?
            .to_string()
            .contains("follows confirmed upstream termination")
    );
    signed_recovery(producer, issued, expired, finalized).await?;
    Ok(())
}

async fn read_signed(
    wire: &mut DuplexStream,
    verifier: &mut SignedReceiver,
    clock: &SystemClock,
) -> Result<LogicalMessage> {
    let frame: SignedMessage = tokio::time::timeout(
        Duration::from_secs(3),
        read_frame(wire, signed_frame_limit(DEFAULT_MAX_FRAME_BYTES)?),
    )
    .await??;
    let received = clock.now()?;
    match verifier.verify(
        &frame,
        ReceiveClock {
            utc: ProtocolTimestamp::from_utc(received.utc.utc()),
            monotonic: received.monotonic,
        },
    )? {
        VerifiedMessage::New(message) => Ok(*message),
        VerifiedMessage::Duplicate => anyhow::bail!("repeated test frame"),
    }
}

async fn attach(
    stream: &Arc<Stream>,
    signer: &DevelopmentSigner,
    clock: &SystemClock,
) -> Result<(DuplexStream, SignedReceiver, JoinHandle<Result<()>>)> {
    let (mut wire, server) = tokio::io::duplex(32 * 1024);
    let worker = {
        let stream = stream.clone();
        let signer = signer.clone();
        tokio::spawn(async move { stream.session(server, &signer).await })
    };
    let mut hello = client_hello(
        "authored.regional-receiver",
        stream.producer.build.clone(),
        ProtocolTimestamp::from_utc(clock.now()?.utc.utc()),
        u64::from(DEFAULT_MAX_FRAME_BYTES),
    )?;
    hello
        .supported_product_schema_versions
        .push(DECISION_VIEW_SCHEMA.to_owned());
    let request = SignedSessionRequest::new(hello)?;
    let mut verifier = SignedReceiver::new(
        vec![TrustedBackendKey::from_hex(&signer.public_key_hex())?],
        request.session_nonce,
        DEFAULT_MAX_FRAME_BYTES,
    )?;
    write_frame(&mut wire, &request, DEFAULT_MAX_FRAME_BYTES).await?;
    let LogicalMessage::ServerHello(hello) = read_signed(&mut wire, &mut verifier, clock).await?
    else {
        anyhow::bail!("missing authenticated regional hello");
    };
    assert_eq!(hello.mode, BackendMode::LiveShadow);
    Ok((wire, verifier, worker))
}

async fn signed_recovery(
    producer: ProducerIdentity,
    issue: Publication,
    expire: Publication,
    finalized: Publication,
) -> Result<()> {
    let clock = SystemClock::new();
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
        .map_err(|_| anyhow::anyhow!("generate authored test key"))?;
    let signer = DevelopmentSigner::from_pkcs8(key.as_ref())?;
    let (mark_recovered, recovered) = watch::channel(false);
    let stream = Arc::new(Stream {
        latest: Mutex::new(None),
        updates: broadcast::channel(16).0,
        recovered,
        instance: OpaqueId::new("instance", "authored.regional-policy")?,
        epoch: OpaqueId::new("epoch", "authored.regional-policy")?,
        producer,
        clock: SystemClock::new(),
    });
    let mut pending = Box::pin(attach(&stream, &signer, &clock));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut pending)
            .await
            .is_err()
    );
    mark_recovered.send_replace(true);
    let (mut wire, mut verifier, worker) = pending.await?;
    let LogicalMessage::Snapshot(initial) = read_signed(&mut wire, &mut verifier, &clock).await?
    else {
        anyhow::bail!("missing initial regional snapshot");
    };
    assert_eq!(initial.sequence, Sequence::ORIGIN);
    assert!(initial.products.is_empty());

    let expected_terminal = finalized.envelope.clone();
    for (previous, operation, publication) in [
        (Sequence::ORIGIN, Operation::Upsert, issue),
        (Sequence::new(1), Operation::Upsert, expire),
        (Sequence::new(2), Operation::Finalize, finalized),
    ] {
        let sequence = publication.sequence;
        let expected = publication.envelope.clone();
        stream.publish(publication)?;
        let LogicalMessage::Delta(delta) = read_signed(&mut wire, &mut verifier, &clock).await?
        else {
            anyhow::bail!("missing advancing regional cut");
        };
        assert_eq!(delta.previous_sequence, previous);
        assert_eq!(delta.sequence, sequence);
        assert_eq!(delta.changes.len(), 1);
        assert_eq!(delta.changes[0].operation, operation);
        assert_eq!(delta.changes[0].product, expected);
    }
    worker.abort();
    let (mut wire, mut verifier, worker) = attach(&stream, &signer, &clock).await?;
    let LogicalMessage::Snapshot(terminal) = read_signed(&mut wire, &mut verifier, &clock).await?
    else {
        anyhow::bail!("missing recovered regional snapshot");
    };
    assert_eq!(terminal.sequence, Sequence::new(3));
    assert_eq!(terminal.products, vec![expected_terminal]);
    drop(wire);
    tokio::time::timeout(Duration::from_secs(1), worker)
        .await
        .context("idle signed peer did not release its session")???;
    Ok(())
}

#[test]
fn epoch_gap_refuses_later_scope_without_the_expected_cut() -> Result<()> {
    let root = tempfile::tempdir()?;
    let layout: PublicationEpochs = serde_json::from_value(json!({
        "maximum_epochs":3,
        "cuts_per_epoch":2,
    }))?;
    let first = PublicationEpochs::epoch_root(root.path(), 0);
    let second = PublicationEpochs::epoch_root(root.path(), 1);
    fs::create_dir(&first)?;
    assert!(check_epoch_gap(root.path(), layout, 2).is_ok());
    fs::create_dir(&second)?;
    fs::write(second.join("cut-00000003.json"), b"later cut")?;
    assert!(
        check_epoch_gap(root.path(), layout, 2)
            .err()
            .context("future epoch concealed a missing cut")?
            .to_string()
            .contains("cut 2 is missing")
    );
    fs::write(first.join("cut-00000002.json"), b"just promoted")?;
    assert!(check_epoch_gap(root.path(), layout, 2).is_ok());
    assert!(check_epoch_gap(root.path(), layout, 5).is_ok());
    fs::create_dir(PublicationEpochs::epoch_root(root.path(), 3))?;
    assert!(
        check_epoch_gap(root.path(), layout, 5)
            .err()
            .context("accepted extra epoch directory")?
            .to_string()
            .contains("outside the declared bounds")
    );
    Ok(())
}
