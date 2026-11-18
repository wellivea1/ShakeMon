use std::{sync::Arc, time::Duration};

use eew_backend::decision::BackendDecision;
use eew_core::{
    Clock, DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleProducer,
    DecisionPolicyClass, DecisionTargetRef, ManualClock,
};
use eew_domain::{
    DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp,
};
use serde_json::{Value, json};

use super::*;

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
        "original_config_sha256": config,
        "registration_sha256": decision.registration_sha256(),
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
    let cut =
        |owner: &BackendDecision, ordinal: u64, previous: Option<ContentHash>| -> Result<Value> {
            Ok(json!({
                "schema_version": "eew.development-regional.observed-policy-cut/1",
                "ordinal": ordinal,
                "authority": "authored.region",
                "previous_cut_sha256": previous,
                "trigger": "authored",
                "grid_admission_clock": null,
                "evaluation_clock": clock.now()?,
                "policy_sha256": policy,
                "evaluation_sha256": evaluation,
                "reference_payload_sha256": reference,
                "decision_view": owner.view(BackendMode::LiveShadow)?,
                "decision_revisions": owner.records().collect::<Vec<_>>(),
                "warning_capability": false,
            }))
        };
    let first = serde_json::to_vec(&cut(&decision, 1, None)?)?;
    fs::write(path.join("cut-00000001.json"), &first)?;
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
    for malformed in [
        ("previous_cut_sha256", json!(config)),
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
    absent["evaluation_sha256"] = json!(digest(b"missing content"));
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
    Ok(())
}
