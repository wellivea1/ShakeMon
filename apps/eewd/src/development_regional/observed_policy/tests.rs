//! Force the policy consumer to stall after an acknowledged issue using an
//! authored prefix of original direct-motion journal rows.

use super::*;
use crate::development_regional::{Authority, start_selected_journal};
use eew_core::ManualClock;
use eew_protocol::OpaqueId;
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Mutex};
use tokio::sync::watch;

#[derive(Deserialize)]
struct Fixture {
    header: Value,
    updates: Vec<Value>,
    policy: String,
    started_at: ClockReading,
}

#[tokio::test]
async fn stopped_policy_replay_refuses_prospective_run_metadata() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("result.json");
    for (name, value) in [
        ("execution_mode", json!("registered_live")),
        ("evidence_class", json!("prospective")),
        ("prospective_metrics_eligible", json!(true)),
    ] {
        let mut result = json!({
            "schema_version":"eew.development-regional.result/1",
            "status":"stopped",
            "warning_capability":false,
        });
        result[name] = value;
        let bytes = serde_json::to_vec(&result)?;
        fs::write(&path, &bytes)?;
        let error = replay_observed_policy(&path, digest(&bytes))
            .await
            .err()
            .context("contradictory evidence metadata was accepted")?;
        assert!(
            error
                .to_string()
                .contains("conflicting regional development evidence provenance")
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires the original authored grid prefix specified by EEW_TEST_GRID_GAP_INPUT"]
async fn held_consumer_retracts_and_reissues_across_a_sealed_grid_gap() -> Result<()> {
    let input = std::env::var_os("EEW_TEST_GRID_GAP_INPUT").context("authored grid prefix")?;
    let fixture: Fixture = serde_json::from_slice(&read_bounded(Path::new(&input), MAX_OBJECT)?)?;
    ensure!(
        fixture.updates.len() == 19,
        "expected the 19-grid authored control"
    );
    let root = tempfile::tempdir()?;
    let epoch_span = 2;
    let epochs = serde_json::from_value(json!({"maximum_epochs":4,"cuts_per_epoch":epoch_span}))?;
    let original = fixture.policy.as_bytes();
    let policy = HostObservedPolicy::new(original, fixture.started_at)?;
    let manual = Arc::new(ManualClock::new(
        fixture.started_at.utc,
        fixture.started_at.monotonic,
    ));
    let authority = Arc::new(Authority {
        stop: watch::channel(false).0,
        failure: Mutex::default(),
        leases: Mutex::default(),
    });
    let clock = Arc::new(AuthorityClock {
        inner: manual.clone(),
        last: Mutex::default(),
        authority: authority.clone(),
    });
    let inbox = Inbox::new(clock.clone());
    let origin = PolicyOrigin {
        authority: "authored.grid-gap.stall",
        original,
        started: fixture.started_at,
        software: crate::current_binary_hash()?,
        epochs: Some(epochs),
    };
    let (mut worker, declaration) =
        Worker::open(root.path(), 0, policy, origin, clock, inbox.status.clone())?;
    worker.cut("started", &[], None, None)?;
    let storage = derived::journal_storage(0, None);
    let (grid_journal, written) = start_selected_journal(
        &root.path().join("regional-direct-motion.jsonl"),
        storage,
        authority,
        None,
    )?;
    ensure!(
        grid_journal.try_emit(fixture.header),
        "grid header admission refused"
    );
    let mut heads = BTreeMap::<OpaqueId, ProductEnvelope>::new();
    for (index, row) in fixture.updates.into_iter().enumerate() {
        let at: ClockReading = serde_json::from_value(row["processing_clock"].clone())?;
        let earlier = manual.now()?;
        manual.advance(DurationNanos::from_nanos(
            at.monotonic
                .nanos()
                .checked_sub(earlier.monotonic.nanos())
                .context("authored grid clocks regressed")?,
        ))?;
        assert_eq!(manual.now()?, at);
        let products: Vec<ProductEnvelope> = serde_json::from_value(row["products"].clone())?;
        for product in products {
            if product.lifecycle.is_current() {
                heads.insert(product.product_id.clone(), product);
            } else {
                heads.remove(&product.product_id);
            }
        }
        ensure!(grid_journal.try_emit(row), "grid update admission refused");
        inbox.offer(heads.values().cloned().collect());
        if index == 0 {
            let inbox::Work::Grid(batch) = inbox.receive(&worker.terminal)? else {
                anyhow::bail!("initial grid unavailable");
            };
            assert!(!worker.cut("grid", &batch.parents, Some(batch.offered_at), None)?);
            worker.processed_batches += 1;
            assert!(worker.live().is_some(), "initial grid did not issue");
        }
    }
    grid_journal.seal(json!({"record_type":"finalization","warning_capability":false}));
    let journal = written.await?;
    ensure!(journal.failure.is_none(), "grid writer failed");

    // The worker does no I/O or evaluation while inputs 2–18 overflow.
    // The final input is independently offered after the gap and is fresh.
    assert!(!worker.due(manual.now()?));
    worker.terminal.store(UPSTREAM_CLOSED, Ordering::Release);
    assert_eq!(worker.process(&inbox)?, "upstream_closed");
    let counts = inbox.counts();
    assert_eq!(counts.accepted, 18);
    assert_eq!(counts.refused, 1);
    assert_eq!(counts.discarded_accepted, 16);
    assert_eq!(worker.omitted_grid_batches, 17);
    assert_eq!(worker.processed_batches, 2);
    assert_eq!(worker.ordinal, 5);
    let gap = read_bounded(
        &epochs
            .cut_root(&worker.publication.root, 3)
            .join("cut-00000003.json"),
        MAX_OBJECT,
    )?;
    let gap: Value = serde_json::from_slice(&gap)?;
    assert_eq!(gap["decision_revisions"][0]["action"], "cancel");
    let fresh = read_bounded(
        &epochs
            .cut_root(&worker.publication.root, 4)
            .join("cut-00000004.json"),
        MAX_OBJECT,
    )?;
    let fresh: Value = serde_json::from_slice(&fresh)?;
    assert_eq!(fresh["decision_revisions"][0]["action"], "issue");
    assert_ne!(
        gap["decision_revisions"][0]["identity"]["decision_id"],
        fresh["decision_revisions"][0]["identity"]["decision_id"]
    );
    let observed = json!({
        "accepted_batches":counts.accepted,"processed_batches":2,"refused_batches":counts.refused,
        "discarded_accepted_batches":counts.discarded_accepted,"omitted_grid_batches":17,
        "unprocessed_accepted_batches":0,"cuts":worker.ordinal,"decision_revisions":worker.revisions,
        "last_cut_sha256":worker.previous,"declaration_sha256":digest(&serde_json::to_vec(&declaration)?).to_hex(),
        "terminal":"upstream_closed","failure":null,"warning_capability":false,
    });
    worker
        .decisions
        .take()
        .context("active decision ledger missing")?
        .close()
        .await?;
    let result = json!({
        "schema_version":"eew.development-regional.result/1","status":"stopped",
        "evidence_class":"component_only","warning_capability":false,"verified_observed_policy":observed,
        "verified_direct_motion":{"journal_terminal_state":"closed","journal":journal},
    });
    let path = root.path().join("result.json");
    let data = serde_json::to_vec(&result)?;
    fs::write(&path, &data)?;
    let replayed = replay_observed_policy(&path, digest(&data)).await?;
    assert_eq!(replayed["execution_mode"], "recorded_replay");
    assert_eq!(replayed["evidence_class"], "component_only");
    assert_eq!(replayed["prospective_metrics_eligible"], false);
    assert_eq!(replayed["terminal_cut_sha256"], observed["last_cut_sha256"]);
    assert_eq!(replayed["omitted_grid_batches"], 17);
    if let Some(path) = std::env::var_os("EEW_TEST_GRID_GAP_OUTPUT") {
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        serde_json::to_writer_pretty(
            file,
            &json!({
                "scratch":root.path(),"summary":{
                    "observed":observed,"observed_policy_cuts_per_epoch":epoch_span,
                },"replay":replayed
            }),
        )?;
        let _retained_fixture = root.keep();
    }
    Ok(())
}
