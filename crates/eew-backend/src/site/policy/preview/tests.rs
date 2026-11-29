use super::*;
use crate::site::motion::{
    self,
    tests::{authored_parents, direct_parent, instant, site, store},
};
use crate::site::policy::{ConditionUnavailable, PolicyLevel};
use crate::test_support::producer;
use eew_core::DecisionPolicyClass;
use eew_products::arrival::VelocityModel;
use eew_protocol::{Operation, Revision};

fn profile(class: DecisionPolicyClass) -> PolicyProfile {
    PolicyProfile {
        policy_id: format!("authored.{class:?}"),
        policy_class: class,
        measure: MotionMeasure::Pga,
        rule: PolicyRule::ObservedFiniteWindow,
        levels: vec![
            PolicyLevel {
                ordinal: 1,
                issue_score: 1.0,
                retain_score: 0.8,
            },
            PolicyLevel {
                ordinal: 2,
                issue_score: 2.0,
                retain_score: 1.5,
            },
        ],
        maximum_lease_nanos: 10_000_000_000,
    }
}

fn custody_cut(
    runtime: &mut Runtime,
    store: &mut ProductStore,
    site: &MonitoredSite,
    at: u64,
    budget: usize,
    capacity: usize,
) -> Vec<ProductEnvelope> {
    let now = instant(i64::try_from(at).unwrap());
    for (operation, product) in
        motion::products(store, &[site], &producer(), now, at, 1_048_576, None).unwrap()
    {
        store.apply(operation, product).unwrap();
    }
    let products = runtime
        .products(store, &[site], &producer(), now, at, (budget, capacity))
        .unwrap();
    for product in &products {
        store.apply(Operation::Upsert, product.clone()).unwrap();
    }
    products
}

fn custody_pair(products: &[ProductEnvelope]) -> (PolicyPreview, EvaluationHistory) {
    let preview: PolicyPreview = serde_json::from_value(
        products
            .iter()
            .find(|p| p.payload_schema_version == PREVIEW_SCHEMA)
            .unwrap()
            .payload
            .clone(),
    )
    .unwrap();
    let history = EvaluationHistory::from_envelope(
        products
            .iter()
            .find(|p| p.payload_schema_version == EVALUATIONS_SCHEMA)
            .unwrap(),
        &preview,
    )
    .unwrap();
    (preview, history)
}

#[test]
fn evaluation_custody_preserves_earlier_scores_and_original_hashes_through_recovery() {
    let config = PolicyConfig {
        profiles: vec![profile(DecisionPolicyClass::Human)],
    };
    let target = site();
    let mut products = store();
    let mut runtime = Runtime::new(
        config.clone(),
        "custody.epoch",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    physical(&mut products, 1.1, 1);
    let (first, first_history) = custody_pair(&custody_cut(
        &mut runtime,
        &mut products,
        &target,
        2_000_000_001,
        1_048_576,
        2,
    ));
    let digest = first.history[0].basis.evaluation_sha256;
    let original = first_history.evaluation_for(digest).unwrap().clone();
    physical(&mut products, 2.1, 2);
    let (second, second_history) = custody_pair(&custody_cut(
        &mut runtime,
        &mut products,
        &target,
        2_000_000_002,
        1_048_576,
        2,
    ));
    assert!(second.history.len() > first.history.len());
    assert_ne!(original.score.value, second.rows[0].evaluation.score.value);
    assert_eq!(second_history.evaluation_for(digest), Some(&original));
    assert!(second_history.missing_evaluation_sha256.is_empty());
    let bytes = serde_json::to_vec(&second_history).unwrap();
    let decoded: EvaluationHistory = serde_json::from_slice(&bytes).unwrap();
    decoded.validate_against(&second).unwrap();
    let mut restored = Runtime::restore(config.clone(), "custody.epoch", &second).unwrap();
    restored.restore_evaluations(&decoded, &second).unwrap();
    let mut resumed_store = ProductStore::with_initial_products(
        eew_protocol::RevisionJournal::new(
            identity("service.resumed").unwrap(),
            identity("epoch.resumed").unwrap(),
            1000,
        )
        .unwrap(),
        products.products().into_iter().cloned().collect(),
    )
    .unwrap();
    let (_, resumed) = custody_pair(&custody_cut(
        &mut restored,
        &mut resumed_store,
        &target,
        2_000_000_003,
        1_048_576,
        2,
    ));
    assert_eq!(resumed.evaluation_for(digest), Some(&original));
    assert!(resumed.missing_evaluation_sha256.is_empty());
    let mut legacy = Runtime::restore(config, "custody.epoch", &second).unwrap();
    let mut legacy_store = ProductStore::with_initial_products(
        eew_protocol::RevisionJournal::new(
            identity("service.legacy").unwrap(),
            identity("epoch.legacy").unwrap(),
            1000,
        )
        .unwrap(),
        products
            .products()
            .into_iter()
            .filter(|p| p.payload_schema_version != EVALUATIONS_SCHEMA)
            .cloned()
            .collect(),
    )
    .unwrap();
    let (_, absent) = custody_pair(&custody_cut(
        &mut legacy,
        &mut legacy_store,
        &target,
        2_000_000_004,
        1_048_576,
        2,
    ));
    assert!(absent.missing_evaluation_sha256.contains(&digest));
    assert!(
        absent.evaluation_for(digest).is_none(),
        "later scores cannot invent an earlier body"
    );
    let mut corrupt = decoded.clone();
    corrupt.evaluations[0].score.value = Some(999.0);
    assert!(corrupt.validate_against(&second).is_err());
    corrupt = decoded.clone();
    corrupt.missing_evaluation_sha256.push(digest);
    assert!(corrupt.validate_against(&second).is_err());
    corrupt = decoded;
    corrupt.warning_capability = true;
    assert!(corrupt.validate_against(&second).is_err());
}

#[test]
fn evaluation_custody_byte_and_slot_refusal_do_not_adopt_decisions_or_bodies() {
    let config = PolicyConfig {
        profiles: vec![profile(DecisionPolicyClass::Human)],
    };
    let target = site();
    for slots in [1, 2] {
        let mut products = store();
        physical(&mut products, 2.1, 1);
        let mut runtime = Runtime::new(
            config.clone(),
            "custody.budget",
            EvidenceClass::SyntheticFaultInjection,
        )
        .unwrap();
        let checkpoint = runtime.owner.checkpoint_bytes().unwrap();
        let mut probe = runtime.clone();
        let mut probe_store = store();
        physical(&mut probe_store, 2.1, 1);
        let good = custody_cut(
            &mut probe,
            &mut probe_store,
            &target,
            2_000_000_001,
            1_048_576,
            2,
        );
        let budget = if slots == 1 {
            1_048_576
        } else {
            serde_json::to_vec(&good[0]).unwrap().len()
        };
        let refused = custody_cut(
            &mut runtime,
            &mut products,
            &target,
            2_000_000_001,
            budget,
            slots,
        );
        assert_eq!(refused.len(), 1);
        let preview: PolicyPreview = serde_json::from_value(refused[0].payload.clone()).unwrap();
        assert_eq!(preview.scope, PreviewScope::MessageBudgetExceeded);
        assert!(preview.history.is_empty() && preview.rows.is_empty());
        assert_eq!(runtime.owner.checkpoint_bytes().unwrap(), checkpoint);
        assert!(runtime.evaluations.is_empty() && runtime.recorded_context().is_none());
    }
}

#[test]
fn reconstruction_preserves_allocation_hysteresis_expiry_and_history_and_refuses_bad_bindings() {
    let config = PolicyConfig {
        profiles: vec![profile(DecisionPolicyClass::Human)],
    };
    let mut original = Runtime::new(
        config.clone(),
        "recorded.epoch",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let site = site();
    let mut original_store = store();
    physical(&mut original_store, 2.1, 1);
    let first = advance(&mut original, &mut original_store, &site, 2_000_000_001);
    let encoded = serde_json::to_vec(&first).unwrap();
    let recorded: PolicyPreview = serde_json::from_slice(&encoded).unwrap();
    let mut resumed = Runtime::restore(config.clone(), "recorded.epoch", &recorded).unwrap();
    let mut resumed_store = ProductStore::with_initial_products(
        eew_protocol::RevisionJournal::new(
            identity("service.test").unwrap(),
            identity("epoch.test").unwrap(),
            1000,
        )
        .unwrap(),
        original_store.products().into_iter().cloned().collect(),
    )
    .unwrap();
    let same = advance(&mut resumed, &mut resumed_store, &site, 2_000_000_001);
    assert_eq!(same.history, first.history);
    assert_eq!(
        same.checkpoint, first.checkpoint,
        "read-back must not renew the lease"
    );
    for (revision, amplitude) in [(2, 1.6), (3, 1.2), (4, 0.7), (5, 2.1)] {
        physical(&mut original_store, amplitude, revision);
        physical(&mut resumed_store, amplitude, revision);
        let expected = advance(
            &mut original,
            &mut original_store,
            &site,
            2_000_000_000 + revision,
        );
        let actual = advance(
            &mut resumed,
            &mut resumed_store,
            &site,
            2_000_000_000 + revision,
        );
        assert_eq!(actual.checkpoint, expected.checkpoint);
        assert_eq!(actual.history, expected.history);
        assert_eq!(actual.rows, expected.rows);
    }
    let expected = advance(&mut original, &mut original_store, &site, 12_000_000_006);
    let actual = advance(&mut resumed, &mut resumed_store, &site, 12_000_000_006);
    assert_eq!(actual.checkpoint, expected.checkpoint);
    assert_eq!(actual.history, expected.history);
    let mut terminal = Runtime::restore(config.clone(), "recorded.epoch", &actual).unwrap();
    let reloaded = advance(&mut terminal, &mut resumed_store, &site, 12_000_000_006);
    assert_eq!(reloaded.checkpoint, actual.checkpoint);
    assert_eq!(
        reloaded.history, actual.history,
        "terminal read-back must not reissue"
    );
    assert!(Runtime::restore(config.clone(), "another.epoch", &recorded).is_err());
    let mut orphaned = recorded.clone();
    orphaned.rows.clear();
    assert!(Runtime::restore(config.clone(), "recorded.epoch", &orphaned).is_err());
    let mut corrupt = recorded.clone();
    corrupt.history[0].level = 0;
    assert!(corrupt.recorded_owner().is_err());
    assert_eq!(serde_json::to_vec(&recorded).unwrap(), encoded);
}
fn physical(store: &mut ProductStore, amplitude: f64, revision: u64) {
    let mut e = direct_parent(amplitude);
    let mut frame: DirectMotionNowcast = serde_json::from_value(e.payload).unwrap();
    frame.revision = revision;
    frame.inputs[0].revision = revision;
    frame.inputs[0].motion.observation_id = format!("motion.authored.{revision}");
    frame.inputs[0].payload_sha256 = hash(&serde_json::to_value(&frame.inputs[0].motion).unwrap())
        .unwrap()
        .to_hex();
    e.payload = serde_json::to_value(frame).unwrap();
    e.revision = Revision::new(revision).unwrap();
    e.producer.configuration_sha256 = Sha256Hex::parse(&"a".repeat(64)).unwrap();
    store.apply(Operation::Upsert, e).unwrap();
}
fn advance(
    runtime: &mut Runtime,
    store: &mut ProductStore,
    site: &MonitoredSite,
    at: u64,
) -> PolicyPreview {
    for (operation, e) in motion::products(
        store,
        &[site],
        &producer(),
        instant(i64::try_from(at).unwrap()),
        at,
        1_048_576,
        None,
    )
    .unwrap()
    {
        store.apply(operation, e).unwrap();
    }
    let output = runtime
        .product(
            store,
            &[site],
            &producer(),
            instant(i64::try_from(at).unwrap()),
            at,
            1_048_576,
        )
        .unwrap();
    let id = identity(&format!(
        "site-policy-preview/{}",
        runtime.owner.authority_sha256().to_hex()
    ))
    .unwrap();
    if let Some(e) = output {
        store.apply(Operation::Upsert, e).unwrap();
    }
    let payload: PolicyPreview =
        serde_json::from_value(store.get(&id).unwrap().payload.clone()).unwrap();
    payload.recorded_owner().unwrap();
    payload
}

#[test]
fn replay_policy_consumes_actual_tracks_and_hysteresis_actions_without_notifications() {
    let mut store = store();
    let site = site();
    let config = PolicyConfig {
        profiles: vec![profile(DecisionPolicyClass::Human)],
    };
    let mut runtime = Runtime::new(
        config,
        "authored.epoch",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    for (revision, amp, action, level) in [
        (1, 1.1, DecisionAction::Issue, 1),
        (2, 2.1, DecisionAction::Escalate, 2),
        (3, 1.6, DecisionAction::Update, 2),
        (4, 1.2, DecisionAction::Downgrade, 1),
        (5, 0.9, DecisionAction::Update, 1),
        (6, 0.7, DecisionAction::Cancel, 1),
    ] {
        physical(&mut store, amp, revision);
        let p = advance(&mut runtime, &mut store, &site, 2_000_000_000 + revision);
        assert_eq!(p.history.last().unwrap().action, action);
        assert_eq!(p.history.last().unwrap().level, level);
        assert_eq!(p.evidence_class, EvidenceClass::SyntheticFaultInjection);
        assert!(!p.warning_capability && !p.protective_action_capability);
        assert!(
            p.rows
                .iter()
                .all(|r| !r.evaluation.score.total_uncertainty_known
                    && r.evaluation.score.physically_unwarnable.is_none())
        );
        let repeated = advance(&mut runtime, &mut store, &site, 2_000_000_000 + revision);
        assert_eq!(repeated.revision, p.revision);
        assert_eq!(
            repeated.history, p.history,
            "retry must not invent an update"
        );
    }
    // A supported zero is present, not a missing sample; it cannot meet this profile.
    physical(&mut store, 0.0, 7);
    let p = advance(&mut runtime, &mut store, &site, 2_000_000_008);
    assert_eq!(p.rows[0].evaluation.score.value, Some(0.0));
    assert!(p.rows[0].desired_level.is_none());
    assert_eq!(p.rows[0].evaluation.score.unavailable, None);
}

#[test]
fn owner_requires_each_scientific_input_cut_to_retain_threshold_excursions() {
    let config = PolicyConfig {
        profiles: vec![profile(DecisionPolicyClass::Human)],
    };
    let target = site();
    let mut visited = Runtime::new(
        config.clone(),
        "visited.epoch",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let mut visited_store = store();
    physical(&mut visited_store, 1.1, 1);
    let issued = advance(&mut visited, &mut visited_store, &target, 2_000_000_001);
    assert_eq!(issued.history[0].action, DecisionAction::Issue);
    physical(&mut visited_store, 0.9, 2);
    let retained = advance(&mut visited, &mut visited_store, &target, 2_000_000_002);
    assert_eq!(retained.rows[0].desired_level, Some(1));
    assert_eq!(
        retained.history.last().unwrap().action,
        DecisionAction::Update
    );

    // The owner alone cannot recover a body already replaced in the store.
    // Forward archive publication must supply each grouped scientific input cut.
    // Rewind still starts a fresh preview authority at its target cut.
    for epoch in ["visited.epoch", "rewound.epoch"] {
        let mut skipped = Runtime::new(
            config.clone(),
            epoch,
            EvidenceClass::SyntheticFaultInjection,
        )
        .unwrap();
        let mut skipped_store = store();
        physical(&mut skipped_store, 1.1, 1);
        physical(&mut skipped_store, 0.9, 2);
        let final_cut = advance(&mut skipped, &mut skipped_store, &target, 2_000_000_002);
        let parent_id = direct_parent(0.9).product_id;
        assert_eq!(visited_store.get(&parent_id), skipped_store.get(&parent_id));
        assert_eq!(
            final_cut.rows[0].evaluation.score.value,
            retained.rows[0].evaluation.score.value
        );
        assert_eq!(final_cut.rows[0].desired_level, None);
        assert!(final_cut.history.is_empty());
        assert!(!final_cut.warning_capability && !final_cut.protective_action_capability);
    }
}

#[test]
fn capacity_refuses_all_rows_and_replacement_prunes_before_allocating_with_bounded_history() {
    let mut store = store();
    physical(&mut store, 1.1, 1);
    let mut sites: Vec<_> = (0..9)
        .map(|i| {
            let mut s = site();
            s.site_id = identity(&format!("site.capacity.{i}")).unwrap();
            s
        })
        .collect();
    let config = PolicyConfig {
        profiles: (0..16)
            .map(|i| {
                let mut p = profile(DecisionPolicyClass::Human);
                p.policy_id = format!("authored.capacity.{i}");
                p
            })
            .collect(),
    };
    let mut runtime = Runtime::new(
        config,
        "authored.capacity",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let at = 2_000_000_000;
    let render = |runtime: &mut Runtime, store: &mut ProductStore, sites: &[MonitoredSite]| {
        let sites: Vec<_> = sites.iter().collect();
        for (operation, e) in motion::products(
            store,
            &sites,
            &producer(),
            instant(at),
            u64::try_from(at).unwrap(),
            16_777_216,
            None,
        )
        .unwrap()
        {
            store.apply(operation, e).unwrap();
        }
        let e = runtime
            .product(
                store,
                &sites,
                &producer(),
                instant(at),
                u64::try_from(at).unwrap(),
                16_777_216,
            )
            .unwrap()
            .unwrap();
        let p: PolicyPreview = serde_json::from_value(e.payload.clone()).unwrap();
        p.recorded_owner().unwrap();
        store.apply(Operation::Upsert, e).unwrap();
        p
    };
    let before = runtime.owner.checkpoint_bytes().unwrap();
    let refused = render(&mut runtime, &mut store, &sites);
    assert_eq!(refused.scope, PreviewScope::CapacityExceeded);
    assert!(refused.rows.is_empty() && refused.history.is_empty());
    assert_eq!(runtime.owner.checkpoint_bytes().unwrap(), before);
    sites.pop();
    let admitted = render(&mut runtime, &mut store, &sites);
    assert_eq!(admitted.rows.len(), MAX_EPISODES);
    assert_eq!(admitted.history.len(), MAX_EPISODES);
    for revision in [2, 3] {
        for s in &mut sites {
            s.revision = Revision::new(revision).unwrap();
        }
        let replaced = render(&mut runtime, &mut store, &sites);
        assert_eq!(replaced.rows.len(), MAX_EPISODES);
        assert_eq!(
            replaced
                .recorded_owner()
                .unwrap()
                .unwrap()
                .records()
                .count(),
            MAX_EPISODES
        );
        assert!(
            replaced
                .rows
                .iter()
                .all(|r| r.evaluation.site_revision == revision)
        );
        assert!(replaced.history.len() <= MAX_HISTORY);
        assert!(runtime.evaluations.len() <= MAX_HISTORY + MAX_EPISODES);
        if revision == 3 {
            assert_eq!(replaced.history.len(), MAX_HISTORY);
            assert_eq!(replaced.dropped_history_records, 128);
        }
    }
    let removed = render(&mut runtime, &mut store, &[]);
    assert!(removed.rows.is_empty());
    assert!(
        removed
            .recorded_owner()
            .unwrap()
            .unwrap()
            .records()
            .next()
            .is_none()
    );
    assert_eq!(
        removed.history.last().unwrap().action,
        DecisionAction::Cancel
    );
}

#[test]
fn replay_expiry_uses_the_modeled_deadline_across_coarse_cuts_and_restoration() {
    let target = site();
    let mut initial_store = store();
    physical(&mut initial_store, 1.1, 1);
    let mut policy = profile(DecisionPolicyClass::Human);
    policy.maximum_lease_nanos = 1_000_000_000;
    let config = PolicyConfig {
        profiles: vec![policy],
    };
    let mut initial = Runtime::new(
        config.clone(),
        "authored.expiry.timeline",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let issued = advance(&mut initial, &mut initial_store, &target, 2_000_000_000);
    let mut fine = initial.clone();
    let at_deadline = advance(&mut fine, &mut initial_store, &target, 3_000_000_000);
    let expected = advance(&mut fine, &mut initial_store, &target, 5_000_000_000);
    assert_eq!(at_deadline.history, expected.history);
    assert_eq!(expected.history.len(), 2);
    assert_eq!(expected.history[1].action, DecisionAction::Expire);
    assert_eq!(
        expected.history[1].generated_at_monotonic.nanos(),
        3_000_000_000
    );
    assert_eq!(
        expected.history[1].generated_at_utc.utc(),
        instant(3_000_000_000).utc()
    );
    for mut coarse in [
        initial,
        Runtime::restore(config, "authored.expiry.timeline", &issued).unwrap(),
    ] {
        let mut coarse_store = store();
        physical(&mut coarse_store, 1.1, 1);
        let final_cut = advance(&mut coarse, &mut coarse_store, &target, 5_000_000_000);
        assert_eq!(final_cut.history, expected.history);
        assert_eq!(
            coarse.owner.checkpoint_bytes().unwrap(),
            fine.owner.checkpoint_bytes().unwrap(),
        );
        assert!(final_cut.rows[0].desired_level.is_some());
        assert_eq!(final_cut.rows[0].decision, expected.rows[0].decision);
        assert!(coarse.owner.records().all(|r| r.state.is_terminal()));
    }
}

fn receipt_clock(utc_offset: i64, monotonic: u64) -> ClockReading {
    ClockReading {
        utc: ServerReceiptTimestamp::new(instant(utc_offset).utc()),
        monotonic: MonotonicTimestamp::from_nanos(monotonic),
    }
}

fn recorded_observed_policy_configuration() -> Vec<u8> {
    let mut p = profile(DecisionPolicyClass::Human);
    p.maximum_lease_nanos = 1_000_000_000;
    serde_json::to_vec(&serde_json::json!({
        "site": site(),
        "policy": PolicyConfig { profiles: vec![p] },
        "evidence_class": EvidenceClass::SyntheticFaultInjection,
    }))
    .unwrap()
}

fn receipt_policy(result_identity: u8) -> crate::site::policy::RecordedObservedPolicy {
    crate::site::policy::RecordedObservedPolicy::new_with_original_receipts(
        producer(),
        &recorded_observed_policy_configuration(),
        "recorded.receipt.policy",
        receipt_clock(0, 0),
        ContentHash::from_bytes([result_identity; 32]),
    )
    .unwrap()
}

fn original_direct_grid(revision: u64, available: ClockReading) -> ProductEnvelope {
    let mut product = direct_parent(1.2);
    let mut frame: DirectMotionNowcast = serde_json::from_value(product.payload).unwrap();
    frame.revision = revision;
    frame.schema_version = direct_motion::LIVE_SCHEMA.to_owned();
    frame.available_at_unix_nanos = available.utc.utc().unix_nanos();
    let remaining = u64::try_from(frame.expiry_unix_nanos - frame.available_at_unix_nanos).unwrap();
    frame.live_timing = Some(direct_motion::LiveTiming {
        evaluation_utc: available.utc.utc(),
        evaluation_monotonic: available.monotonic,
        completed_utc: available.utc.utc(),
        completed_monotonic: available.monotonic,
        expiry_monotonic: MonotonicTimestamp::from_nanos(available.monotonic.nanos() + remaining),
        clock_basis: direct_motion::LIVE_CLOCK_BASIS.to_owned(),
        data_age_qualified: false,
    });
    frame.cells = direct_motion::compute_cells(
        &frame.config,
        frame.measure,
        frame.evaluation_unix_nanos(),
        &frame.inputs,
        frame.include_mmi,
    )
    .unwrap();
    frame.validate().unwrap();
    product.payload_schema_version = frame.schema_version.clone();
    product.producer.configuration_sha256 = Sha256Hex::parse(&frame.configuration_sha256).unwrap();
    product.revision = Revision::new(revision).unwrap();
    product.created_utc = ProtocolTimestamp::from_utc(available.utc.utc());
    product.effective_utc = product.created_utc;
    product.payload = serde_json::to_value(frame).unwrap();
    product
}

#[test]
fn original_receipt_expiry_uses_the_visited_pair_and_a_distinct_epoch() {
    let origin = receipt_clock(0, 0);
    let first = receipt_clock(2_000_000_000, 2_000_000_000);
    let parent = original_direct_grid(1, first);
    let mut original = receipt_policy(1);
    let mut other_result = receipt_policy(2);
    let mut authored = crate::site::policy::RecordedObservedPolicy::new(
        producer(),
        &recorded_observed_policy_configuration(),
        "recorded.receipt.policy",
        origin,
    )
    .unwrap();
    let (issued, _) = custody_pair(&original.update([parent.clone()], first).unwrap());
    let (other, _) = custody_pair(&other_result.update([parent.clone()], first).unwrap());
    let (modeled, _) = custody_pair(&authored.update([parent.clone()], first).unwrap());
    let issue = &issued.history[0];
    assert_eq!(issue.action, DecisionAction::Issue);
    assert_ne!(
        issue.clock_epoch_sha256,
        other.history[0].clock_epoch_sha256
    );
    assert_ne!(
        issue.clock_epoch_sha256,
        modeled.history[0].clock_epoch_sha256
    );
    assert_ne!(issued.product_id, other.product_id);
    assert_ne!(issued.product_id, modeled.product_id);
    assert!(!issued.warning_capability && !issued.protective_action_capability);

    let observed = receipt_clock(5_100_000_000, 5_000_000_000);
    assert!(original.expiry_due(observed));
    let (expired, _) = custody_pair(&original.update([parent.clone()], observed).unwrap());
    assert_eq!(expired.history.len(), 2);
    let terminal = &expired.history[1];
    assert_eq!(terminal.action, DecisionAction::Expire);
    assert_eq!(terminal.identity.decision_id, issue.identity.decision_id);
    assert_eq!(terminal.generated_at_utc, observed.utc);
    assert_eq!(terminal.generated_at_monotonic, observed.monotonic);
    assert_eq!(terminal.expires_at_monotonic, observed.monotonic);

    assert!(authored.update([parent.clone()], observed).is_err());
    let (modeled_expiry, _) = custody_pair(
        &authored
            .update([parent], receipt_clock(5_000_000_000, 5_000_000_000))
            .unwrap(),
    );
    let modeled_terminal = &modeled_expiry.history[1];
    let authored_deadline = receipt_clock(3_000_000_000, 3_000_000_000);
    assert_eq!(modeled_terminal.action, DecisionAction::Expire);
    assert_eq!(modeled_terminal.generated_at_utc, authored_deadline.utc);
    assert_eq!(
        modeled_terminal.generated_at_monotonic,
        authored_deadline.monotonic
    );
}

#[test]
fn original_receipt_utc_cutoff_withholds_the_same_signal_after_a_gap() {
    let first = receipt_clock(2_000_000_000, 2_000_000_000);
    let parent = original_direct_grid(1, first);
    let mut policy = receipt_policy(1);
    let (issued, _) = custody_pair(&policy.update([parent.clone()], first).unwrap());

    let renewed_reference = receipt_clock(2_750_000_000, 2_500_000_000);
    assert!(!policy.expiry_due(renewed_reference));
    let (rebound, _) = custody_pair(&policy.update([parent.clone()], renewed_reference).unwrap());
    let live = rebound.history.last().unwrap();
    assert_eq!(live.action, DecisionAction::Update);
    assert_eq!(live.expires_at_monotonic.nanos(), 2_750_000_000);

    let cutoff = receipt_clock(3_000_000_000, 2_600_000_000);
    assert!(policy.expiry_due(cutoff));
    let (cancelled, history) = custody_pair(&policy.update([parent.clone()], cutoff).unwrap());
    assert_eq!(cancelled.history.len(), 3);
    let terminal = &cancelled.history[2];
    assert_eq!(terminal.action, DecisionAction::Cancel);
    assert_eq!(
        terminal.identity.decision_id,
        issued.history[0].identity.decision_id
    );
    assert_eq!(terminal.expires_at_monotonic, live.expires_at_monotonic);
    assert_eq!(terminal.generated_at_utc, cutoff.utc);
    assert_eq!(terminal.generated_at_monotonic, cutoff.monotonic);
    let unavailable = history
        .evaluation_for(terminal.basis.evaluation_sha256)
        .unwrap();
    assert_eq!(
        unavailable.score.unavailable,
        Some(ConditionUnavailable::InputLeaseUnavailable)
    );
    assert_eq!(
        unavailable.evaluated_unix_nanos,
        cutoff.utc.utc().unix_nanos()
    );
    assert_eq!(unavailable.evaluated_replay_nanos, cutoff.monotonic.nanos());
    assert_eq!(cancelled.rows[0].decision, Some(terminal.identity));
    assert_eq!(cancelled.rows[0].desired_level, None);

    policy
        .update([], receipt_clock(3_100_000_000, 2_650_000_000))
        .unwrap();
    let (returned, _) = custody_pair(
        &policy
            .update([parent], receipt_clock(3_200_000_000, 2_700_000_000))
            .unwrap(),
    );
    assert!(
        returned
            .recorded_owner()
            .unwrap()
            .unwrap()
            .records()
            .next()
            .is_none()
    );
    assert_eq!(returned.history.len(), cancelled.history.len());
    assert_eq!(
        returned.rows[0].evaluation.score.unavailable,
        Some(ConditionUnavailable::InputLeaseUnavailable)
    );
    assert_eq!(returned.rows[0].desired_level, None);
}

#[test]
fn original_receipt_utc_cutoff_cancels_before_admitting_a_new_signal() {
    let first = receipt_clock(2_000_000_000, 2_000_000_000);
    let mut policy = receipt_policy(1);
    policy
        .update([original_direct_grid(1, first)], first)
        .unwrap();
    let cutoff = receipt_clock(3_100_000_000, 2_500_000_000);
    let newer = original_direct_grid(2, receipt_clock(3_000_000_000, 2_450_000_000));
    let (current, history) = custody_pair(&policy.update([newer], cutoff).unwrap());

    let [initial, ended, replacement] = <&[_; 3]>::try_from(current.history.as_slice()).unwrap();
    assert_eq!(initial.action, DecisionAction::Issue);
    assert_eq!(ended.action, DecisionAction::Cancel);
    assert_eq!(replacement.action, DecisionAction::Issue);
    assert_eq!(ended.identity.decision_id, initial.identity.decision_id);
    assert_ne!(replacement.identity.decision_id, ended.identity.decision_id);
    assert_eq!(ended.generated_at_utc, cutoff.utc);
    assert_eq!(ended.generated_at_monotonic, cutoff.monotonic);
    assert_eq!(replacement.generated_at_utc, cutoff.utc);
    assert_eq!(replacement.generated_at_monotonic, cutoff.monotonic);
    let original = history
        .evaluation_for(ended.basis.evaluation_sha256)
        .unwrap();
    assert_eq!(original.parent_revision, 1);
    assert_eq!(
        original.score.unavailable,
        Some(ConditionUnavailable::InputLeaseUnavailable)
    );
    assert_eq!(current.rows[0].evaluation.parent_revision, 2);
    assert_eq!(current.rows[0].decision, Some(replacement.identity));
}

#[test]
fn original_receipt_clock_regression_keeps_the_last_good_cut() {
    let first = receipt_clock(2_000_000_000, 2_000_000_000);
    let parent = original_direct_grid(1, first);
    let mut expected = receipt_policy(1);
    let mut actual = receipt_policy(1);
    for reading in [first, receipt_clock(2_300_000_000, 2_200_000_000)] {
        actual.update([parent.clone()], reading).unwrap();
        expected.update([parent.clone()], reading).unwrap();
    }
    for failed in [
        receipt_clock(2_299_999_999, 2_950_000_000),
        receipt_clock(3_900_000_000, 2_199_999_999),
    ] {
        assert!(actual.update([parent.clone()], failed).is_err_and(|error| {
            error
                .to_string()
                .contains("original receipt clock regressed")
        }));
    }
    let good = receipt_clock(2_500_000_000, 2_340_000_000);
    assert_eq!(
        actual.update([parent.clone()], good).unwrap(),
        expected.update([parent], good).unwrap(),
    );
}

#[test]
fn sub_lease_playback_visits_do_not_renew_unchanged_scientific_evidence() {
    let target = site();
    let mut products = store();
    physical(&mut products, 1.1, 1);
    let mut policy = profile(DecisionPolicyClass::Human);
    policy.maximum_lease_nanos = 1_000_000_000;
    let mut runtime = Runtime::new(
        PolicyConfig {
            profiles: vec![policy],
        },
        "authored.unchanged.lease",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let first = advance(&mut runtime, &mut products, &target, 2_000_000_000);
    let decision = first.rows[0].decision.unwrap().decision_id;
    for at in (2_500_000_000..=5_000_000_000).step_by(500_000_000) {
        let current = advance(&mut runtime, &mut products, &target, at);
        let record = runtime.owner.record(decision).unwrap();
        assert_eq!(
            record.expires_at_monotonic.nanos(),
            3_000_000_000,
            "an extra playback visit renewed unchanged evidence"
        );
        assert_eq!(record.state.is_terminal(), at >= 3_000_000_000);
        assert_eq!(current.rows[0].decision.unwrap().decision_id, decision);
    }
    assert_eq!(
        runtime
            .history
            .iter()
            .filter(|r| r.action == DecisionAction::Issue)
            .count(),
        1
    );
    assert_eq!(
        runtime
            .history
            .iter()
            .filter(|r| r.action == DecisionAction::Expire)
            .count(),
        1
    );
}

#[test]
fn crossed_replay_expiries_are_ordered_and_publication_refusal_keeps_the_old_owner() {
    let target = site();
    let mut products = store();
    physical(&mut products, 1.1, 1);
    let mut runtime = Runtime::new(
        PolicyConfig {
            profiles: [
                (DecisionPolicyClass::Human, 1_000_000_000),
                (DecisionPolicyClass::FixedAsset, 2_000_000_000),
                (DecisionPolicyClass::ProtectiveAction, 2_000_000_000),
            ]
            .into_iter()
            .map(|(class, lease)| {
                let mut p = profile(class);
                p.maximum_lease_nanos = lease;
                p
            })
            .collect(),
        },
        "authored.expiry.order",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let issued = custody_cut(
        &mut runtime,
        &mut products,
        &target,
        2_000_000_000,
        1_048_576,
        2,
    );
    let (issued, _) = custody_pair(&issued);
    assert_eq!(issued.history.len(), 3);
    let checkpoint = runtime.owner.checkpoint_bytes().unwrap();
    let refused = custody_cut(
        &mut runtime,
        &mut products,
        &target,
        5_000_000_000,
        1_048_576,
        1,
    );
    let refused: PolicyPreview = serde_json::from_value(refused[0].payload.clone()).unwrap();
    assert_eq!(refused.scope, PreviewScope::MessageBudgetExceeded);
    assert_eq!(runtime.owner.checkpoint_bytes().unwrap(), checkpoint);
    assert_eq!(runtime.history, issued.history);
    let admitted = custody_cut(
        &mut runtime,
        &mut products,
        &target,
        5_000_000_000,
        1_048_576,
        2,
    );
    let (preview, evaluations) = custody_pair(&admitted);
    let expiries: Vec<_> = preview
        .history
        .iter()
        .filter(|record| record.action == DecisionAction::Expire)
        .collect();
    assert_eq!(preview.history.len(), 6);
    assert_eq!(expiries.len(), 3);
    assert_eq!(
        expiries
            .iter()
            .map(|record| record.generated_at_monotonic.nanos())
            .collect::<Vec<_>>(),
        vec![3_000_000_000, 4_000_000_000, 4_000_000_000],
    );
    for record in expiries {
        assert_eq!(record.expires_at_monotonic, record.generated_at_monotonic);
        assert_eq!(
            record.generated_at_utc.utc(),
            instant(i64::try_from(record.generated_at_monotonic.nanos()).unwrap()).utc(),
        );
        assert!(
            evaluations
                .evaluation_for(record.basis.evaluation_sha256)
                .is_some()
        );
    }
    assert_eq!(
        runtime.owner.last_processed_monotonic(),
        Some(MonotonicTimestamp::from_nanos(5_000_000_000))
    );
    let checkpoint = runtime.owner.checkpoint_bytes().unwrap();
    assert!(
        runtime
            .product(
                &products,
                &[&target],
                &producer(),
                instant(4_000_000_000),
                4_000_000_000,
                1_048_576
            )
            .is_err()
    );
    assert_eq!(runtime.owner.checkpoint_bytes().unwrap(), checkpoint);
}

#[test]
#[ignore = "requires a retained historical-development snapshot and its SHA-256 in EEW_SITE_POLICY_SNAPSHOT / EEW_SITE_POLICY_SNAPSHOT_SHA256; no acquisition"]
fn retained_natural_motion_preserves_original_parents_across_modeled_policy_expiry()
-> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read(std::env::var("EEW_SITE_POLICY_SNAPSHOT")?)?;
    let input_sha256 = format!("{:x}", Sha256::digest(&bytes));
    assert_eq!(
        input_sha256,
        std::env::var("EEW_SITE_POLICY_SNAPSHOT_SHA256")?
    );
    let snapshots: Vec<eew_protocol::Snapshot> = serde_json::from_slice(&bytes)?;
    let snapshot = snapshots
        .iter()
        .find(|s| s.clock.replay_position_ns == Some(545_000_000_000))
        .ok_or("545-second retained cut missing")?;
    let origin = snapshot.clock.data_time_utc.ok_or("modeled UTC missing")?;
    let mut products = ProductStore::with_initial_products(
        eew_protocol::RevisionJournal::new(
            identity("service.natural.policy")?,
            identity("epoch.natural.policy")?,
            1000,
        )?,
        snapshot.products.clone(),
    )?;
    let mut target = site();
    target.latitude_degrees = 33.875;
    target.longitude_degrees = -118.4375;
    let mut p = profile(DecisionPolicyClass::Human);
    // Explicit authored engineering thresholds, not selected natural-data policy.
    p.levels = vec![PolicyLevel {
        ordinal: 1,
        issue_score: 1e-12,
        retain_score: 5e-13,
    }];
    p.maximum_lease_nanos = 1_000_000_000;
    let mut runtime = Runtime::new(
        PolicyConfig { profiles: vec![p] },
        "natural.authored.policy.expiry",
        EvidenceClass::HistoricalScientificReplay,
    )?;
    for elapsed in [0_i64, 5_000_000_000] {
        // Age the same captured native parents; this is not a 550-second replay
        // reconstruction and does not invent intermediate scientific revisions.
        let now = ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(
            origin.unix_nanos() + elapsed,
        )?);
        let position = 545_000_000_000 + u64::try_from(elapsed)?;
        for (operation, product) in motion::products(
            &products,
            &[&target],
            &producer(),
            now,
            position,
            1_048_576,
            None,
        )? {
            products.apply(operation, product)?;
        }
        let outputs = runtime.products(
            &products,
            &[&target],
            &producer(),
            now,
            position,
            (1_048_576, 2),
        )?;
        let (preview, custody) = custody_pair(&outputs);
        assert_eq!(preview.rows.len(), 1);
        let evaluation = &preview.rows[0].evaluation;
        let parent = snapshot
            .products
            .iter()
            .find(|p| p.product_id.as_str() == evaluation.parent_product_id)
            .ok_or("original natural parent missing")?;
        assert_eq!(evaluation.parent_revision, parent.revision.get());
        assert_eq!(
            evaluation.parent_payload_sha256,
            hash(&parent.payload)?.to_hex()
        );
        assert!(evaluation.score.value.is_some_and(|v| v > 1e-12));
        assert!(custody.missing_evaluation_sha256.is_empty());
        assert!(!preview.warning_capability && !preview.protective_action_capability);
        if elapsed == 0 {
            assert_eq!(preview.history.len(), 1);
            assert_eq!(preview.history[0].action, DecisionAction::Issue);
        } else {
            assert_eq!(preview.history.len(), 2);
            let expired = &preview.history[1];
            assert_eq!(expired.action, DecisionAction::Expire);
            assert_eq!(expired.generated_at_monotonic.nanos(), 546_000_000_000);
            assert_eq!(
                expired.generated_at_utc.utc().unix_nanos(),
                origin.unix_nanos() + 1_000_000_000
            );
            assert!(runtime.owner.records().all(|r| r.state.is_terminal()));
        }
        for output in outputs {
            products.apply(Operation::Upsert, output)?;
        }
        for original in &snapshot.products {
            assert_eq!(products.get(&original.product_id), Some(original));
        }
    }
    Ok(())
}

#[test]
fn lease_caps_data_age_expiry_and_suppression_until_new_input_are_explicit() {
    let mut store = store();
    let site = site();
    physical(&mut store, 1.1, 1);
    let mut p = profile(DecisionPolicyClass::FixedAsset);
    p.maximum_lease_nanos = 1_000_000_000;
    let mut runtime = Runtime::new(
        PolicyConfig { profiles: vec![p] },
        "authored.expiry",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let issued = advance(&mut runtime, &mut store, &site, 2_000_000_000);
    let record = issued
        .recorded_owner()
        .unwrap()
        .unwrap()
        .records()
        .next()
        .unwrap()
        .clone();
    assert_eq!(record.expires_at_monotonic.nanos(), 3_000_000_000);
    let expired = advance(&mut runtime, &mut store, &site, 3_000_000_000);
    assert_eq!(
        expired.history.last().unwrap().action,
        DecisionAction::Expire
    );
    let latest = expired
        .recorded_owner()
        .unwrap()
        .unwrap()
        .records()
        .next()
        .unwrap()
        .clone();
    assert_eq!(latest.identity, expired.rows[0].decision.unwrap());
    assert!(latest.state.is_terminal());
    let repeated = advance(&mut runtime, &mut store, &site, 3_100_000_000);
    assert_eq!(
        repeated.history.len(),
        expired.history.len(),
        "unchanged evidence must not resurrect an expired episode"
    );
    physical(&mut store, 1.2, 2);
    let renewed = advance(&mut runtime, &mut store, &site, 3_100_000_001);
    assert_eq!(
        renewed.history.last().unwrap().action,
        DecisionAction::Issue
    );
    assert_eq!(
        renewed
            .history
            .last()
            .unwrap()
            .identity
            .decision_id
            .sequence,
        2
    );
}

#[test]
fn retained_point_reference_cannot_extend_the_original_data_age_deadline() {
    let mut store = store();
    let site = site();
    physical(&mut store, 1.1, 1);
    let mut original = store
        .get(&identity("direct.authored").unwrap())
        .unwrap()
        .clone();
    let mut frame: DirectMotionNowcast = serde_json::from_value(original.payload).unwrap();
    frame.config.maximum_data_age_nanos = 3_000_000_000;
    frame.revision = 2;
    original.revision = Revision::new(2).unwrap();
    original.payload = serde_json::to_value(frame).unwrap();
    store.apply(Operation::Upsert, original).unwrap();
    let mut runtime = Runtime::new(
        PolicyConfig {
            profiles: vec![profile(DecisionPolicyClass::Human)],
        },
        "authored.retained.point",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let initial = advance(&mut runtime, &mut store, &site, 2_000_000_000);
    let deadline = initial.history.last().unwrap().expires_at_monotonic;
    assert_eq!(deadline.nanos(), 4_980_000_000);
    // Simulate a point-reference publication delayed by message pressure while
    // the policy owner advances. Its old age must include elapsed replay UTC.
    let envelope = runtime
        .product(
            &store,
            &[&site],
            &producer(),
            instant(2_500_000_000),
            2_500_000_000,
            1_048_576,
        )
        .unwrap()
        .unwrap();
    let retained: PolicyPreview = serde_json::from_value(envelope.payload).unwrap();
    retained.recorded_owner().unwrap();
    assert_eq!(
        retained.history.last().unwrap().expires_at_monotonic,
        deadline
    );
}

#[test]
fn conditional_source_probability_retains_original_sigma_and_unknown_physical_opportunity() {
    let mut store = store();
    let site = site();
    for e in authored_parents() {
        store.apply(Operation::Upsert, e).unwrap();
    }
    let original = store
        .products()
        .into_iter()
        .find(|e| {
            e.payload_schema_version == eew_products::source_prediction::FIELD_SCHEMA
                && e.payload["measure"]["measure"] == "pga"
        })
        .unwrap();
    let field: SourcePredictionField = serde_json::from_value(original.payload.clone()).unwrap();
    let point = GeoPoint::new(site.latitude_degrees, site.longitude_degrees, 0.0).unwrap();
    let prediction = eew_source::ground_motion::predict_point(
        &field.config,
        &field.source,
        &point,
        Measure::Pga,
    )
    .unwrap()
    .prediction
    .unwrap();
    let mut p = profile(DecisionPolicyClass::Human);
    p.policy_id = "authored.conditional.source".to_owned();
    p.rule = PolicyRule::ConditionalSource {
        exceedance_threshold_si: prediction.median_si,
        minimum_nominal_lead_s: 0.0,
        velocity_model: VelocityModel::new("authored constant velocity", 6.0, 3.5, 0.1).unwrap(),
    };
    p.levels = vec![PolicyLevel {
        ordinal: 1,
        issue_score: 0.5,
        retain_score: 0.4,
    }];
    let mut runtime = Runtime::new(
        PolicyConfig { profiles: vec![p] },
        "authored.source",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let preview = advance(&mut runtime, &mut store, &site, 2_000_000_000);
    assert_eq!(preview.rows.len(), 1);
    assert_eq!(preview.rows[0].evaluation.score.value, Some(0.5));
    assert_eq!(
        preview.rows[0]
            .evaluation
            .score
            .source_model_aleatory_sigma_ln,
        Some(prediction.model_aleatory_sigma_ln)
    );
    assert_eq!(
        preview.history.last().unwrap().action,
        DecisionAction::Issue
    );
    assert!(preview.history.last().unwrap().expires_at_monotonic.nanos() < 3_000_000_000);
    let passed = advance(&mut runtime, &mut store, &site, 3_000_000_000);
    assert_eq!(
        passed.rows[0].evaluation.score.unavailable,
        Some(ConditionUnavailable::NominalLeadRequirementNotMet)
    );
    assert_eq!(passed.rows[0].evaluation.score.physically_unwarnable, None);
    assert_eq!(
        passed.history.last().unwrap().action,
        DecisionAction::Expire
    );
}

#[test]
fn pressure_refuses_prefix_without_adopting_decisions_and_evidence_class_cannot_inflate() {
    let mut store = store();
    let site = site();
    physical(&mut store, 1.1, 1);
    for (operation, e) in motion::products(
        &store,
        &[&site],
        &producer(),
        instant(2_000_000_000),
        2_000_000_000,
        1_048_576,
        None,
    )
    .unwrap()
    {
        store.apply(operation, e).unwrap();
    }
    let mut runtime = Runtime::new(
        PolicyConfig {
            profiles: vec![profile(DecisionPolicyClass::ProtectiveAction)],
        },
        "authored.pressure",
        EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let original = runtime.owner.checkpoint_bytes().unwrap();
    assert!(
        runtime
            .product(
                &store,
                &[&site],
                &producer(),
                instant(2_000_000_000),
                2_000_000_000,
                1
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(runtime.owner.checkpoint_bytes().unwrap(), original);
    let preview = advance(&mut runtime, &mut store, &site, 2_000_000_000);
    let mut bad = serde_json::to_value(&preview).unwrap();
    bad["evidence_class"] = serde_json::json!("historical_scientific_replay");
    assert!(
        serde_json::from_value::<PolicyPreview>(bad)
            .unwrap()
            .recorded_owner()
            .is_err()
    );
    let mut other = Runtime::new(
        preview.config,
        "authored.mismatch",
        EvidenceClass::HistoricalScientificReplay,
    )
    .unwrap();
    let refused = advance(&mut other, &mut store, &site, 2_000_000_001);
    assert!(refused.history.is_empty());
    assert_eq!(
        refused.rows[0].evaluation.score.unavailable,
        Some(ConditionUnavailable::EvidenceClassMismatch)
    );
}
