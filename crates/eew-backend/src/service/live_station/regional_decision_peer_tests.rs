//! Authored ordinary desktop relay coverage after a site decision is withdrawn.
use crate::{
    LinkState,
    live_station::{
        monitor::Subscription,
        nowcast::{Publisher, tests::regional_desktop_motion_fixture},
    },
    site::policy::{HostAssessment, HostObservedPolicy, current::regional_publication_channel},
    waveform::LiveWaveformHistory,
};
use eew_core::{
    Clock, ClockReading, DecisionBasis, DecisionDraft, DecisionLifecycleCommand,
    DecisionLifecycleLimits, DecisionLifecycleOwner, DecisionPolicyClass,
};
use eew_domain::{ContentHash, DurationNanos, EvidenceClass, UtcTimestamp};
use eew_ingest::SeedLinkStationKey;
use eew_products::ground_motion_v2::MotionPeaks;
use eew_protocol::{
    LocationSource, MonitoredSiteDraft, OpaqueId, ProductEnvelope, ProtocolTimestamp,
    SitePersistencePolicy, SitePrivacyPolicy,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{error::Error, sync::Arc};

use super::{
    BackendService, CurrentSiteDecision, DirectMotionParent, PRODUCT_ID, Reason, Status,
    below_issue_threshold,
};

fn assessment_hash(evaluation: &HostAssessment) -> Result<ContentHash, serde_json::Error> {
    Ok(ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(evaluation)?).into(),
    ))
}

fn current_status(service: &mut BackendService) -> Result<Status, Box<dyn Error>> {
    let snapshot = service.snapshot();
    let product = snapshot
        .products
        .iter()
        .find(|product| product.product_id.as_str() == PRODUCT_ID)
        .ok_or("missing current site product")?;
    let decision: CurrentSiteDecision = serde_json::from_value(product.payload.clone())?;
    assert!(!decision.warning_capability && !decision.protective_action_capability);
    Ok(decision.status)
}

fn weak_motion(product: &mut ProductEnvelope) -> Result<(), serde_json::Error> {
    for measure in ["pga", "pgv"] {
        product.payload[measure]["peaks"] = serde_json::to_value(MotionPeaks {
            z_up: 0.0,
            north: 0.0,
            east: 0.2,
            horizontal_vector: 0.2,
            three_component_vector: 0.2,
        })?;
    }
    Ok(())
}

fn complete_motion(product: &mut ProductEnvelope, now: ClockReading) -> Result<(), Box<dyn Error>> {
    let utc = now.utc.utc().unix_nanos();
    product.created_utc = ProtocolTimestamp::from_utc(now.utc.utc());
    product.effective_utc = product.created_utc;
    product.expiry_utc = Some(ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
        utc + 30_000_000_000,
    )?));
    product.payload["available_at_utc"] = serde_json::to_value(now.utc.utc())?;
    product.payload["motion_processing_completed"] = serde_json::to_value(now)?;
    for measure in ["pga", "pgv"] {
        product.payload[measure]["valid_grid_start_utc"] =
            serde_json::to_value(UtcTimestamp::from_unix_nanos(utc - 20_000_000)?)?;
        product.payload[measure]["valid_grid_end_exclusive_utc"] =
            serde_json::to_value(now.utc.utc())?;
    }
    Ok(())
}

#[test]
fn current_site_can_follow_a_new_quiet_grid_after_a_recorded_cancellation()
-> Result<(), Box<dyn Error>> {
    let (mut service, clock, station) = super::super::tests::fixture()?;
    let (mut publisher, [mut healthy, mut strong, _]) = regional_desktop_motion_fixture(&clock)?;
    weak_motion(&mut healthy)?;
    healthy.payload["evidence_class"] = json!(EvidenceClass::ComponentOnly);
    strong.payload["evidence_class"] = json!(EvidenceClass::ComponentOnly);

    let mut station_senders = Vec::new();
    let mut monitors = Vec::new();
    for name in ["AUTH1", "AUTH2"] {
        let mut station = station.clone();
        station.health.channels.clear();
        station.health.configured_sources = vec![format!("FDSN:XF_{name}_00_H_H_Z")];
        let (sender, receiver) = tokio::sync::watch::channel(Arc::new(station));
        station_senders.push(sender);
        monitors.push(Subscription {
            station: SeedLinkStationKey::new("XF", name)?,
            receiver,
            waveforms: LiveWaveformHistory::default(),
        });
    }
    let update_secondary = |link, session: Option<&str>, observed| {
        let previous = Arc::clone(&station_senders[1].borrow());
        let mut next = previous.as_ref().clone();
        next.version += 1;
        next.active_transport_session = session.map(Arc::from);
        next.health.observed = observed;
        next.health.transport_link = link;
        next.health.known_loss_events = 1;
        station_senders[1].send_replace(Arc::new(next));
    };
    let started = clock.now()?;
    let time = ProtocolTimestamp::from_utc(started.utc.utc());
    let site = service.sites.create(
        MonitoredSiteDraft {
            label: "Authored peer site".to_owned(),
            latitude_degrees: 35.0,
            longitude_degrees: -117.0,
            elevation_metres: None,
            horizontal_uncertainty_metres: 0.0,
            location_source: LocationSource::Manual,
            location_provider: None,
            acquired_utc: time,
            persistence: SitePersistencePolicy::SessionOnly,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: Some(OpaqueId::new(
                "local_decision_profile_id",
                "test.peak",
            )?),
        },
        time,
    )?;
    let policy = HostObservedPolicy::new(
        &serde_json::to_vec(&json!({
            "site":site,
            "policy":{"profiles":[{"policy_id":"test.peak","policy_class":"human","measure":"pga",
                "rule":{"kind":"observed_finite_window"},
                "levels":[{"ordinal":1,"issue_score":1.0,"retain_score":0.8}],
                "maximum_lease_nanos":2_000_000_000_u64}]},
            "evidence_class":"component_only",
        }))?,
        started,
    )?;
    service.attach_development_regional_station_monitor(monitors)?;
    let (grid_tx, grid_rx) = publisher.regional_publication_channel()?;
    service.attach_development_regional_nowcast(grid_rx)?;
    let mut decisions = DecisionLifecycleOwner::new(
        ContentHash::from_bytes([1; 32]),
        ContentHash::from_bytes([2; 32]),
        EvidenceClass::ComponentOnly,
        DecisionLifecycleLimits::new(1, 1, 2, 0)?,
    );
    let (decision_tx, decision_rx) =
        regional_publication_channel(&policy, &decisions, started.monotonic);
    service.attach_development_regional_decision(decision_rx)?;

    // A healthy worker still publishes its clock when there is no alert or
    // usable assessment for the console to display.
    for reason in [Reason::AwaitingDecision, Reason::ParentUnavailable] {
        let waiting = Status::Unavailable { reason };
        if reason == Reason::ParentUnavailable {
            decision_tx.offer_admitted(waiting.clone());
        }
        assert!(service.poll_development_regional_decision()?.is_some());
        let _ = service.take_execution_snapshot();
        assert_eq!(current_status(&mut service)?, waiting);
        assert!(service.poll_development_regional_decision()?.is_none());
        clock.advance(DurationNanos::from_nanos(250_000_000))?;
        decision_tx.progress(clock.now()?.monotonic);
        let heartbeat = service
            .poll_development_regional_decision()?
            .ok_or("waiting status heartbeat")?;
        assert!(heartbeat.changes.is_empty());
        assert_eq!(heartbeat.sequence, heartbeat.previous_sequence);
        assert_eq!(current_status(&mut service)?, waiting);
    }
    let started = clock.now()?;

    let grids = publisher.update(&[healthy.clone(), strong.clone()], &clock)?;
    let initial = DirectMotionParent::of(grids.first().ok_or("original PGA grid")?)?;
    let (_, evaluated) = policy.assess(&grids, started)?;
    assert_eq!(
        evaluated.parent_payload_sha256,
        Some(initial.payload_sha256)
    );
    assert!(evaluated.score.value.is_some_and(|score| score > 1.0));
    let deadline = evaluated
        .valid_until_monotonic
        .ok_or("initial policy lease")?;
    let basis = |evaluation: &HostAssessment, parent: &DirectMotionParent| {
        Ok::<_, serde_json::Error>(DecisionBasis {
            policy_sha256: policy.policy_sha256(),
            evaluation_sha256: assessment_hash(evaluation)?,
            policy_class: DecisionPolicyClass::Human,
            targets: vec![policy.target()],
            evidence_refs: vec![parent.payload_sha256],
            event_refs: Vec::new(),
        })
    };
    let issued = decisions
        .apply_at(
            DecisionLifecycleCommand::Issue(DecisionDraft {
                basis: basis(&evaluated, &initial)?,
                level: 1,
                lease: deadline.duration_since(started.monotonic)?,
            }),
            started,
        )?
        .pop()
        .ok_or("initial issue")?;
    decision_tx.offer_admitted(Status::Active {
        record: issued.clone(),
        parent: initial,
        cut_sha256: ContentHash::from_bytes([3; 32]),
        valid_until_monotonic: deadline,
        valid_until_utc_nanos: evaluated
            .valid_until_utc_nanos
            .ok_or("initial policy UTC lease")?,
    });
    grid_tx.offer_admitted(&publisher, &grids)?;
    service
        .poll_development_regional_nowcast()?
        .ok_or("initial field IPC")?;
    assert!(
        matches!(current_status(&mut service)?, Status::Active { record, .. } if record == issued)
    );

    clock.advance(DurationNanos::from_nanos(100_000_000))?;
    let loss = clock.now()?;
    update_secondary(LinkState::Reconnecting, None, loss);
    service
        .poll_development_live_station()?
        .ok_or("secondary transport loss")?;
    let withdrawn = crate::live_station::motion::withdrawals(
        std::slice::from_ref(&strong),
        loss,
        "authored transport loss",
    )?;
    let remaining = publisher.update(&withdrawn, &clock)?;
    let remaining_parent = DirectMotionParent::of(remaining.first().ok_or("peer-only PGA grid")?)?;
    let (_, evaluated) = policy.assess(&remaining, loss)?;
    assert!(evaluated.score.value.is_some_and(|score| score < 0.8));
    let cancelled = decisions
        .apply_at(
            DecisionLifecycleCommand::Cancel {
                expected: issued.identity,
                basis: basis(&evaluated, &remaining_parent)?,
            },
            loss,
        )?
        .pop()
        .ok_or("site cancellation")?;
    let terminal = Status::Terminal {
        record: cancelled.clone(),
        cut_sha256: ContentHash::from_bytes([4; 32]),
    };
    decision_tx.offer_admitted(terminal.clone());
    grid_tx.offer_admitted(&publisher, &remaining)?;
    service
        .poll_development_regional_nowcast()?
        .ok_or("withdrawal field IPC")?;
    assert_eq!(current_status(&mut service)?, terminal);
    assert_eq!(
        current_status(&mut service)?,
        terminal,
        "empty reconnect keeps original terminal"
    );

    // A later current cut contains the continuing healthy peer and a new
    // lower-amplitude observation from the reconnected station.
    clock.advance(DurationNanos::from_nanos(100_000_000))?;
    let recovered = clock.now()?;
    update_secondary(LinkState::Connected, Some("authored.2"), recovered);
    service
        .poll_development_live_station()?
        .ok_or("secondary successor session")?;
    assert_eq!(
        current_status(&mut service)?,
        terminal,
        "transport-only recovery keeps the terminal"
    );
    let mut fresh = strong;
    fresh.product_id = OpaqueId::new("motion", "motion.regional.2.reconnected")?;
    fresh.payload["observation_id"] = json!(fresh.product_id.as_str());
    weak_motion(&mut fresh)?;
    complete_motion(&mut fresh, recovered)?;
    healthy.revision = healthy.revision.next().ok_or("healthy peer revision")?;
    complete_motion(&mut healthy, recovered)?;
    let grids = publisher.update(&[healthy.clone(), fresh.clone()], &clock)?;
    let recovered_grid = grids.first().ok_or("recovered PGA grid")?;
    let parent = DirectMotionParent::of(recovered_grid)?;
    let inputs = recovered_grid.payload["inputs"]
        .as_array()
        .ok_or("recovered parents")?;
    assert_eq!(inputs.len(), 2);
    for motion in [healthy, fresh] {
        assert!(inputs.iter().any(|input| input["motion"]["observation_id"]
            == motion.product_id.as_str()
            && input["revision"] == motion.revision.get()));
    }
    let (_, evaluated) = policy.assess(&grids, recovered)?;
    assert_eq!(evaluated.parent_payload_sha256, Some(parent.payload_sha256));
    let score = evaluated.score.value.ok_or("fresh supported assessment")?;
    assert!(below_issue_threshold(score, 1.0));
    assert!(recovered.monotonic > cancelled.generated_at_monotonic);
    let expected = Status::EvaluatedBelowThreshold {
        parent,
        cut_sha256: ContentHash::from_bytes([5; 32]),
        evaluation_sha256: assessment_hash(&evaluated)?,
        score,
        issue_score: 1.0,
        evaluated_at: recovered,
        valid_until_monotonic: evaluated
            .valid_until_monotonic
            .ok_or("quiet original lease")?,
        valid_until_utc_nanos: evaluated.valid_until_utc_nanos.ok_or("quiet UTC lease")?,
    };
    decision_tx.progress(recovered.monotonic);
    decision_tx.offer_admitted(expected.clone());
    grid_tx.offer_admitted(&publisher, &grids)?;
    service
        .poll_development_regional_nowcast()?
        .ok_or("recovered field IPC")?;
    assert_eq!(
        service.store.get(&recovered_grid.product_id),
        Some(recovered_grid)
    );
    assert_eq!(
        decisions.record(cancelled.identity.decision_id),
        Some(&cancelled)
    );
    assert_eq!(current_status(&mut service)?, expected);
    Ok(())
}

#[test]
fn a_grid_and_the_site_status_evaluated_on_it_are_published_together() -> Result<(), Box<dyn Error>>
{
    let (mut service, clock, station) = super::super::tests::fixture()?;
    let (mut publisher, [mut healthy, _, _]) = regional_desktop_motion_fixture(&clock)?;
    weak_motion(&mut healthy)?;
    healthy.payload["evidence_class"] = json!(EvidenceClass::ComponentOnly);
    let mut station = station;
    station.health.channels.clear();
    station.health.configured_sources = vec!["FDSN:XF_AUTH1_00_H_H_Z".to_owned()];
    let (_station_tx, receiver) = tokio::sync::watch::channel(Arc::new(station));
    service.attach_development_regional_station_monitor(vec![Subscription {
        station: SeedLinkStationKey::new("XF", "AUTH1")?,
        receiver,
        waveforms: LiveWaveformHistory::default(),
    }])?;
    let started = clock.now()?;
    let time = ProtocolTimestamp::from_utc(started.utc.utc());
    let site = service.sites.create(
        MonitoredSiteDraft {
            label: "Authored paired site".to_owned(),
            latitude_degrees: 35.0,
            longitude_degrees: -117.0,
            elevation_metres: None,
            horizontal_uncertainty_metres: 0.0,
            location_source: LocationSource::Manual,
            location_provider: None,
            acquired_utc: time,
            persistence: SitePersistencePolicy::SessionOnly,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: Some(OpaqueId::new(
                "local_decision_profile_id",
                "test.peak",
            )?),
        },
        time,
    )?;
    let policy = HostObservedPolicy::new(
        &serde_json::to_vec(&json!({
            "site":site,
            "policy":{"profiles":[{"policy_id":"test.peak","policy_class":"human","measure":"pga",
                "rule":{"kind":"observed_finite_window"},
                "levels":[{"ordinal":1,"issue_score":1.0,"retain_score":0.8}],
                "maximum_lease_nanos":2_000_000_000_u64}]},
            "evidence_class":"component_only",
        }))?,
        started,
    )?;
    let (grid_tx, grid_rx) = publisher.regional_publication_channel()?;
    service.attach_development_regional_nowcast(grid_rx)?;
    let decisions = DecisionLifecycleOwner::new(
        ContentHash::from_bytes([1; 32]),
        ContentHash::from_bytes([2; 32]),
        EvidenceClass::ComponentOnly,
        DecisionLifecycleLimits::new(1, 1, 2, 0)?,
    );
    let (decision_tx, decision_rx) =
        regional_publication_channel(&policy, &decisions, started.monotonic);
    service.attach_development_regional_decision(decision_rx)?;

    // Each step is a fresh observation, a new grid revision and its quiet status.
    let step =
        |publisher: &mut Publisher, healthy: &mut ProductEnvelope| -> Result<_, Box<dyn Error>> {
            clock.advance(DurationNanos::from_nanos(100_000_000))?;
            let now = clock.now()?;
            decision_tx.progress(now.monotonic);
            healthy.revision = healthy.revision.next().ok_or("observation revision")?;
            complete_motion(healthy, now)?;
            let grids = publisher.update(std::slice::from_ref(healthy), &clock)?;
            let grid = grids.first().ok_or("PGA grid")?.clone();
            let (_, evaluated) = policy.assess(&grids, now)?;
            let score = evaluated.score.value.ok_or("supported assessment")?;
            assert!(below_issue_threshold(score, 1.0));
            let quiet = Status::EvaluatedBelowThreshold {
                parent: DirectMotionParent::of(&grid)?,
                cut_sha256: ContentHash::from_bytes([5; 32]),
                evaluation_sha256: assessment_hash(&evaluated)?,
                score,
                issue_score: 1.0,
                evaluated_at: now,
                valid_until_monotonic: evaluated.valid_until_monotonic.ok_or("lease")?,
                valid_until_utc_nanos: evaluated.valid_until_utc_nanos.ok_or("UTC lease")?,
            };
            Ok((grids, grid, quiet))
        };
    let in_delta = |delta: &eew_protocol::Delta, id: &str| {
        delta
            .changes
            .iter()
            .any(|change| change.product.product_id.as_str() == id)
    };

    let (grids, first, quiet) = step(&mut publisher, &mut healthy)?;
    grid_tx.offer_admitted(&publisher, &grids)?;
    decision_tx.offer_admitted(quiet.clone());
    let delta = service
        .poll_development_regional_nowcast()?
        .ok_or("first grid")?;
    assert!(in_delta(&delta, first.product_id.as_str()) && in_delta(&delta, PRODUCT_ID));
    assert_eq!(current_status(&mut service)?, quiet);

    // The grid is admitted before the worker has evaluated it. It waits, and
    // the console keeps the previous consistent pair.
    let (grids, second, second_quiet) = step(&mut publisher, &mut healthy)?;
    grid_tx.offer_admitted(&publisher, &grids)?;
    assert!(service.poll_development_regional_nowcast()?.is_none());
    assert_eq!(service.store.get(&first.product_id), Some(&first));
    assert!(
        service
            .poll_development_regional_decision()?
            .is_none_or(|delta| delta.changes.is_empty())
    );
    assert_eq!(current_status(&mut service)?, quiet);

    // The status arrives; the decision poll leaves it for its grid, and the
    // next nowcast poll publishes both in one delta.
    decision_tx.offer_admitted(second_quiet.clone());
    assert!(
        service
            .poll_development_regional_decision()?
            .is_none_or(|delta| delta.changes.is_empty())
    );
    assert_eq!(current_status(&mut service)?, quiet);
    let delta = service
        .poll_development_regional_nowcast()?
        .ok_or("paired grid")?;
    assert!(in_delta(&delta, second.product_id.as_str()) && in_delta(&delta, PRODUCT_ID));
    assert_eq!(service.store.get(&second.product_id), Some(&second));
    assert_eq!(current_status(&mut service)?, second_quiet);

    // The wait is bounded: a grid whose status does not arrive is published
    // after the pairing interval, and the stale status is then unavailable.
    let (grids, third, _) = step(&mut publisher, &mut healthy)?;
    grid_tx.offer_admitted(&publisher, &grids)?;
    assert!(service.poll_development_regional_nowcast()?.is_none());
    clock.advance(DurationNanos::from_nanos(
        crate::site::policy::current::PARENT_PAIRING_NANOS,
    ))?;
    decision_tx.progress(clock.now()?.monotonic);
    let delta = service
        .poll_development_regional_nowcast()?
        .ok_or("unpaired grid after the pairing interval")?;
    assert!(in_delta(&delta, third.product_id.as_str()));
    assert_eq!(
        current_status(&mut service)?,
        Status::Unavailable {
            reason: Reason::ParentUnavailable
        }
    );
    Ok(())
}
