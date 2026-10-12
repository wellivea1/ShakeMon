use super::*;
use crate::{
    site::motion::tests::{direct_parent, instant, site, store},
    test_support::producer,
};
use eew_protocol::Operation;

fn window(amplitude: f64, revision: u64) -> ScheduledProduct {
    let mut envelope = direct_parent(amplitude);
    envelope.revision = Revision::new(revision).unwrap();
    envelope.payload["revision"] = serde_json::json!(revision);
    ScheduledProduct {
        at_ns: 2_000_000_000,
        operation: Operation::Upsert,
        envelope,
    }
}
fn render(
    windows: &[ScheduledProduct],
    sites: &[&MonitoredSite],
    budget: usize,
) -> ProductEnvelope {
    product(
        "authored.review",
        eew_domain::EvidenceClass::SyntheticFaultInjection,
        instant(0).unix_nanos(),
        instant(3_000_000_000).unix_nanos(),
        windows,
        sites,
        None,
        &producer(),
        instant(3_000_000_000),
        budget,
    )
    .unwrap()
    .unwrap()
}
#[test]
fn site_review_keeps_first_equal_maximum_zero_missing_support_and_original_payloads() {
    let target = site();
    let windows = vec![
        window(0.0, 1),
        window(2.0, 2),
        window(2.0, 3),
        window(0.5, 4),
    ];
    let envelope = render(&windows, &[&target], 1_048_576);
    let review = Review::from_envelope(&envelope).unwrap();
    assert_eq!(review.native_windows, 4);
    let track = &review.sites[0].tracks[0];
    assert_eq!((track.submitted_windows, track.supported_windows), (4, 4));
    assert_eq!(value(&track.peak.as_ref().unwrap().track), Some(2.0));
    assert_eq!(review.inputs.len(), 1);
    assert_eq!(review.inputs[0], windows[1].envelope);
    let zero = Review::from_envelope(&render(&windows[..1], &[&target], 1_048_576)).unwrap();
    assert_eq!(
        value(&zero.sites[0].tracks[0].peak.as_ref().unwrap().track),
        Some(0.0)
    );
    let mut far = target.clone();
    far.latitude_degrees = 0.0;
    far.longitude_degrees = 0.0;
    let missing = Review::from_envelope(&render(&windows, &[&far], 1_048_576)).unwrap();
    assert_eq!(missing.sites[0].tracks[0].supported_windows, 0);
    assert!(missing.sites[0].tracks[0].peak.is_none() && missing.inputs.is_empty());
    let mut corrupt = review.clone();
    corrupt.warning_capability = true;
    assert!(corrupt.validate().is_err());
    corrupt = review.clone();
    corrupt.sites[0].tracks[0].supported_windows = 5;
    assert!(corrupt.validate().is_err());
    corrupt = review;
    corrupt.inputs[0].payload["available_at_unix_nanos"] =
        serde_json::json!(instant(1).unix_nanos());
    assert!(corrupt.validate().is_err());
}
#[test]
fn site_review_keeps_source_scenarios_mmi_and_direct_tracks_separate() {
    let target = site();
    let mut windows: Vec<_> = crate::site::motion::tests::authored_parents()
        .into_iter()
        .map(|envelope| ScheduledProduct {
            at_ns: 2_000_000_000,
            operation: Operation::Upsert,
            envelope,
        })
        .collect();
    windows.push(window(0.0, 1));
    let review = Review::from_envelope(&render(&windows, &[&target], 1_048_576)).unwrap();
    assert_eq!(review.sites[0].tracks.len(), 5);
    assert_eq!(review.inputs.len(), 5);
    assert_eq!(
        review.sites[0]
            .tracks
            .iter()
            .filter(|t| t.parent_schema == eew_products::source_prediction::FIELD_SCHEMA)
            .count(),
        2
    );
    assert_eq!(
        review.sites[0]
            .tracks
            .iter()
            .filter(|t| t.parent_schema == eew_products::source_intensity::FIELD_SCHEMA)
            .count(),
        2
    );
    assert!(
        review.sites[0]
            .tracks
            .iter()
            .all(|t| t.supported_windows == 1 && t.peak.is_some())
    );
}
#[test]
fn site_review_waits_for_complete_clock_refuses_capacity_and_budget_without_prefix() {
    let target = site();
    let windows = vec![window(1.0, 1)];
    assert!(
        product(
            "authored.review",
            eew_domain::EvidenceClass::SyntheticFaultInjection,
            instant(0).unix_nanos(),
            instant(3_000_000_000).unix_nanos(),
            &windows,
            &[&target],
            None,
            &producer(),
            instant(3_000_000_000 - 1),
            1_048_576
        )
        .unwrap()
        .is_none()
    );
    assert!(
        product(
            "authored.review",
            eew_domain::EvidenceClass::SyntheticFaultInjection,
            instant(0).unix_nanos(),
            instant(3_000_000_000).unix_nanos(),
            &windows,
            &[&target],
            None,
            &producer(),
            instant(3_000_000_000),
            10
        )
        .unwrap()
        .is_none()
    );
    let overflow = vec![windows[0].clone(); MAX_FIELDS + 1];
    let refused = Review::from_envelope(&render(&overflow, &[&target], 1_048_576)).unwrap();
    assert_eq!(refused.scope, ReviewScope::InputCapacityExceeded);
    assert!(refused.inputs.is_empty() && refused.sites[0].tracks.is_empty());
}
#[test]
fn site_review_retains_original_policy_body_and_does_not_rewrite_earlier_score() {
    use crate::site::policy::{
        EVALUATIONS_SCHEMA, PolicyConfig, PolicyLevel, PolicyProfile, PolicyRule, Runtime,
    };
    let target = site();
    let first = window(1.1, 1);
    let later = window(3.1, 2);
    let mut held = store();
    held.apply(Operation::Upsert, first.envelope.clone())
        .unwrap();
    let now = instant(2_000_000_001);
    for (operation, e) in motion::products(
        &held,
        &[&target],
        &producer(),
        now,
        2_000_000_001,
        1_048_576,
        None,
    )
    .unwrap()
    {
        held.apply(operation, e).unwrap();
    }
    let mut runtime = Runtime::new(
        PolicyConfig {
            profiles: vec![PolicyProfile {
                policy_id: "authored.human".to_owned(),
                policy_class: eew_core::DecisionPolicyClass::Human,
                measure: eew_products::direct_motion::MotionMeasure::Pga,
                rule: PolicyRule::ObservedFiniteWindow,
                levels: vec![PolicyLevel {
                    ordinal: 1,
                    issue_score: 1.0,
                    retain_score: 0.8,
                }],
                maximum_lease_nanos: 10_000_000_000,
            }],
        },
        "authored.review",
        eew_domain::EvidenceClass::SyntheticFaultInjection,
    )
    .unwrap();
    let pair = runtime
        .products(
            &held,
            &[&target],
            &producer(),
            now,
            2_000_000_001,
            (1_048_576, 2),
        )
        .unwrap();
    let preview: PolicyPreview = serde_json::from_value(pair[0].payload.clone()).unwrap();
    let original = preview.rows[0].evaluation.clone();
    let history = EvaluationHistory::from_envelope(
        pair.iter()
            .find(|e| e.payload_schema_version == EVALUATIONS_SCHEMA)
            .unwrap(),
        &preview,
    )
    .unwrap();
    let cut = OriginalPolicyCut {
        preview,
        original_evaluations: Some(history),
    };
    let before = serde_json::to_value(&cut).unwrap();
    let envelope = product(
        "authored.review",
        eew_domain::EvidenceClass::SyntheticFaultInjection,
        instant(0).unix_nanos(),
        instant(3_000_000_000).unix_nanos(),
        &[first, later],
        &[&target],
        Some(cut),
        &producer(),
        instant(3_000_000_000),
        1_048_576,
    )
    .unwrap()
    .unwrap();
    let review = Review::from_envelope(&envelope).unwrap();
    assert_eq!(
        serde_json::to_value(&review.original_policy).unwrap(),
        before
    );
    assert_eq!(
        review
            .original_policy
            .as_ref()
            .unwrap()
            .original_evaluations
            .as_ref()
            .unwrap()
            .evaluation_for(original.content_hash().unwrap()),
        Some(&original)
    );
    assert_eq!(original.score.value, Some(1.1));
    assert_eq!(
        value(&review.sites[0].tracks[0].peak.as_ref().unwrap().track),
        Some(3.1)
    );
}
