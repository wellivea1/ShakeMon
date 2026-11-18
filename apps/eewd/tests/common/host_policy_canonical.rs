//! Repeat the positive fixture from sealed grids and observed producer clocks.
use super::*;
use eew_backend::{
    decision::BackendDecisionSettings,
    site::policy::{HostAssessment, HostObservedPolicy},
};
use eew_core::{
    Clock, ClockError, DecisionBasis, DecisionDraft, DecisionLifecycleCommand,
    DecisionLifecycleRecord,
};
use eew_domain::{ContentHash, DurationNanos};
use eew_protocol::ProductEnvelope;
use std::collections::BTreeMap;
use std::sync::Mutex;

struct RecordedClock(Mutex<ClockReading>);
impl Clock for RecordedClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        self.0
            .lock()
            .map(|at| *at)
            .map_err(|_| ClockError::Poisoned)
    }
}
fn read(path: impl AsRef<Path>) -> Result<Value, Box<dyn Error>> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
fn id(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

/// The fixture has one positive human level. Derive its command independently
/// of the live worker and without reading a recorded command or revision.
fn expected_command(
    policy: &HostObservedPolicy,
    assessment: &HostAssessment,
    evaluation: ContentHash,
    previous: Option<&DecisionLifecycleRecord>,
    changed: bool,
    at: ClockReading,
) -> Option<DecisionLifecycleCommand> {
    if previous.is_some_and(|r| r.expires_at_monotonic <= at.monotonic) {
        return Some(DecisionLifecycleCommand::ExpireDue);
    }
    let mut evidence = vec![assessment.reference_payload_sha256];
    evidence.extend(assessment.parent_payload_sha256);
    evidence.sort_unstable();
    evidence.dedup();
    let basis = DecisionBasis {
        policy_sha256: policy.policy_sha256(),
        evaluation_sha256: evaluation,
        policy_class: policy.profile().policy_class,
        targets: vec![policy.target()],
        evidence_refs: evidence,
        event_refs: vec![],
    };
    let threshold = &policy.profile().levels[0];
    let qualified = assessment.score.value.is_some_and(|value| {
        value
            >= if previous.is_some() {
                threshold.retain_score
            } else {
                threshold.issue_score
            }
    });
    let remaining = assessment
        .valid_until_monotonic
        .zip(assessment.valid_until_utc_nanos)
        .and_then(|(end, utc)| {
            if at.utc < assessment.evaluated_at.utc {
                return None;
            }
            Some(
                end.nanos()
                    .checked_sub(at.monotonic.nanos())?
                    .min(u64::try_from(utc.checked_sub(at.utc.utc().unix_nanos())?).ok()?),
            )
        });
    if !qualified || remaining.is_none_or(|n| n == 0) {
        return previous.map(|old| DecisionLifecycleCommand::Cancel {
            expected: old.identity,
            basis,
        });
    }
    if !changed {
        return None;
    }
    let draft = DecisionDraft {
        basis,
        level: threshold.ordinal,
        lease: DurationNanos::from_nanos(remaining?),
    };
    Some(match previous {
        Some(old) => DecisionLifecycleCommand::Revise {
            expected: old.identity,
            action: DecisionAction::Update,
            draft,
        },
        None => DecisionLifecycleCommand::Issue(draft),
    })
}

pub(super) async fn repeat(run: &Path, result: &Value) -> Result<(), Box<dyn Error>> {
    let root = run.join("regional-observed-policy");
    let original = root.join("decisions");
    let declaration = read(root.join("declaration.json"))?;
    let config = declaration["original_config_sha256"]
        .as_str()
        .ok_or("configuration digest")?;
    let policy = HostObservedPolicy::new(
        &fs::read(root.join("content").join(format!("{config}.bin")))?,
        serde_json::from_value(declaration["started_at"].clone())?,
    )?;
    assert_eq!(policy.profile().levels.len(), 1);
    let registration = read(original.join("registration.json"))?;
    let startup = read(original.join("ledger/commit-00000000000000000002.json"))?;
    assert_eq!(startup["operation"]["kind"], "recovery");
    let clock = Arc::new(RecordedClock(Mutex::new(serde_json::from_value(
        startup["operation"]["at"].clone(),
    )?)));
    let fresh = TempDir::new()?;
    let destination = fresh.path().join("decisions");
    let mut manager = BackendDecision::open_or_create(
        &destination,
        serde_json::from_value::<BackendDecisionSettings>(registration["settings"].clone())?,
        serde_json::from_value(registration["authority_sha256"].clone())?,
        serde_json::from_value(registration["genesis_epoch_sha256"].clone())?,
        clock.clone(),
    )?;
    let rows = journal_rows(
        &run.join("regional-direct-motion.jsonl"),
        &result["verified_direct_motion"]["journal"],
        Some(8 * 1024 * 1024),
    )?;
    let mut changes = rows
        .iter()
        .filter(|r| r["record_type"] == "native_direct_motion_update");
    let mut heads = BTreeMap::new();
    let mut previous_hash = None;
    let mut retry = None;
    let count = result["verified_observed_policy"]["cuts"]
        .as_u64()
        .ok_or("cuts")?;
    for ordinal in 1..=count {
        let cut = read(root.join(format!("cut-{ordinal:08}.json")))?;
        let mut parents = Vec::<ProductEnvelope>::new();
        let admitted: Option<ClockReading> =
            serde_json::from_value(cut["grid_admission_clock"].clone())?;
        if cut["trigger"] == "grid" {
            if retry.is_none() || retry != admitted {
                let update = changes.next().ok_or("missing grid change")?;
                for p in serde_json::from_value::<Vec<ProductEnvelope>>(update["products"].clone())?
                {
                    if p.lifecycle.is_current() {
                        heads.insert(p.product_id.clone(), p);
                    } else {
                        heads.remove(&p.product_id);
                    }
                }
            }
            parents.extend(heads.values().cloned());
        }
        let (reference, assessment) = policy.assess(
            &parents,
            serde_json::from_value(cut["evaluation_clock"].clone())?,
        )?;
        let evaluation = id(&serde_json::to_vec(&assessment)?);
        assert_eq!(
            id(&serde_json::to_vec(&reference)?).to_hex(),
            cut["reference_payload_sha256"]
        );
        assert_eq!(evaluation.to_hex(), cut["evaluation_sha256"]);
        let at: ClockReading = serde_json::from_value(cut["decision_check_clock"].clone())?;
        *clock.0.lock().map_err(|_| "recorded clock poisoned")? = at;
        let previous = manager.records().find(|r| !r.state.is_terminal());
        let changed = assessment.parent_payload_sha256 != previous_hash;
        let command = expected_command(&policy, &assessment, evaluation, previous, changed, at);
        retry = if changed && matches!(command, Some(DecisionLifecycleCommand::ExpireDue)) {
            admitted
        } else {
            None
        };
        if retry.is_none() && cut["trigger"] != "lease_expiry" {
            previous_hash = assessment.parent_payload_sha256;
        }
        if manager.submit_measured(|stamp| {
            assert_eq!(at, stamp);
            command
        })? {
            tokio::time::timeout(Duration::from_secs(5), async {
                while manager.poll()?.is_none() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Ok::<_, eew_backend::decision::BackendDecisionError>(())
            })
            .await??;
        }
        let view: DecisionView = serde_json::from_value(cut["decision_view"].clone())?;
        assert_eq!(manager.head(), view.acknowledged_head);
        assert_eq!(manager.checkpoint_sha256(), view.checkpoint_sha256);
    }
    assert!(changes.next().is_none());
    let mut names = vec![String::from("registration.json")];
    for seq in 1..=manager.head().sequence {
        names.push(format!("ledger/commit-{seq:020}.json"));
        if seq > 1 {
            names.push(format!("ack-{:04}.json", seq - 1));
        }
    }
    for name in names {
        assert_eq!(
            fs::read(destination.join(&name))?,
            fs::read(original.join(&name))?,
            "{name}"
        );
    }
    Ok(())
}
