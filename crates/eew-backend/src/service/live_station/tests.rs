use crate::live_station::{
    DevelopmentStationProcessor,
    view::{Channel, Health, InputMode, SCHEMA, View},
};
use eew_core::{Clock, ManualClock};
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp};
use eew_protocol::{BackendMode, ClockRunState, ProductKind, ProtocolTimestamp};
use std::{error::Error, sync::Arc};

fn fixture() -> Result<(super::BackendService, ManualClock, View), Box<dyn Error>> {
    let utc = ProtocolTimestamp::parse("2026-10-11T00:00:00Z")?.utc();
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(utc),
        MonotonicTimestamp::from_nanos(10),
    );
    let producer = eew_protocol::ProducerIdentity {
        component: "eew-backend".to_owned(),
        build: eew_protocol::BuildIdentity {
            build_id: eew_protocol::OpaqueId::new("build_id", "build.test")?,
            commit_sha: "0".repeat(40),
            version: "0.1.0".to_owned(),
            target: "test".to_owned(),
            dirty: true,
        },
        configuration_sha256: eew_protocol::Sha256Hex::parse(&"0".repeat(64))?,
    };
    let service = super::BackendService::new_with_publication_clock(
        "service.test",
        "epoch.test",
        producer,
        ProtocolTimestamp::from_utc(utc),
        super::Limits {
            maximum_message_bytes: 16_777_216,
            maximum_snapshot_products: 10_000,
            maximum_delta_changes: 1_024,
            maximum_waveform_viewport_samples: 262_144,
            journal_capacity: 100_000,
            maximum_monitored_sites: 32,
        },
        Arc::new(clock.clone()),
    )?;
    let processing = DevelopmentStationProcessor::new(service.producer.clone())?
        .summary()
        .clone();
    let view = View {
        version: 0,
        products: Arc::from([]),
        active_transport_session: Some(Arc::from("authored.1")),
        health: Health {
            observed: clock.now()?,
            schema_version: SCHEMA.to_owned(),
            input_mode: InputMode::InjectedFixture,
            processing,
            motion: None,
            nowcast: None,
            source: None,
            channels: vec![Channel {
                canonical_source: "FDSN:XF_DIF01_00_H_H_Z".to_owned(),
                provider: "fixture".to_owned(),
                endpoint: "loopback".to_owned(),
                transport_session: "authored.1".to_owned(),
                capture_record_id: "capture.1".to_owned(),
                payload_sha256: "1".repeat(64),
                snapshot_sha256: "2".repeat(64),
                epoch_sha256: "3".repeat(64),
                latitude_degrees: 34.0,
                longitude_degrees: -118.0,
                elevation_meters: 100.0,
                sample_start_utc: utc,
                sample_end_utc: eew_domain::UtcTimestamp::from_unix_nanos(
                    utc.unix_nanos() + 1_000_000_000,
                )?,
                receipt_utc: ServerReceiptTimestamp::new(utc),
                receipt_monotonic: MonotonicTimestamp::from_nanos(10),
                evidence_class: eew_domain::EvidenceClass::SyntheticFaultInjection,
            }],
            configured_sources: vec!["FDSN:XF_DIF01_00_H_H_Z".to_owned()],
            receipt_stale_after_nanos: 5,
            transport_link: crate::LinkState::Connected,
            known_loss_events: 0,
            retained_products: 0,
            discarded_batches: 0,
            failure_category: None,
            finished: false,
            clock_quality: crate::ClockQuality::HostUnqualified,
            data_age_qualified: false,
            warning_capability: false,
        },
    };
    Ok((service, clock, view))
}

#[test]
fn live_station_attachment_replaces_demo_at_fresh_epoch_and_idle_does_not_churn()
-> Result<(), Box<dyn Error>> {
    let (mut service, _, view) = fixture()?;
    let old_epoch = service.stream_epoch.clone();
    // The retained health/feed pair fits exactly, including subsequent updates.
    service.limits.maximum_snapshot_products = 2;
    let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
    service.attach_development_live_station(receiver)?;
    assert_ne!(service.stream_epoch, old_epoch);
    assert_eq!(service.capabilities().modes, vec![BackendMode::LiveShadow]);
    assert_eq!(service.clock().state, ClockRunState::Paused);
    assert!(service.clock().replay_position_ns.is_none());
    assert_eq!(service.snapshot().products.len(), 2);
    assert!(service.snapshot().products.iter().all(|p| matches!(
        p.product_kind,
        ProductKind::StationState | ProductKind::FeedHealth
    )));
    let sequence = service.store.sequence();
    assert!(service.poll_development_live_station()?.is_none());
    let mut changed = view;
    changed.version = 2; // A coalesced publisher may skip an intermediate view.
    changed.health.known_loss_events = 1;
    sender.send_replace(Arc::new(changed));
    let delta = service
        .poll_development_live_station()?
        .ok_or("missing update")?;
    assert_eq!(delta.previous_sequence, sequence);
    assert_eq!(delta.sequence, service.store.sequence());
    assert_eq!(service.store.products().len(), 2);
    assert!(service.poll_development_live_station()?.is_none());
    Ok(())
}

#[test]
fn live_station_stale_receipts_and_closed_owner_remain_explicit() -> Result<(), Box<dyn Error>> {
    let (mut service, clock, view) = fixture()?;
    let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view));
    service.attach_development_live_station(receiver)?;
    clock.advance(DurationNanos::from_nanos(6))?;
    service
        .poll_development_live_station()?
        .ok_or("missing stale transition")?;
    let feed: crate::FeedHealth = serde_json::from_value(service.feed.payload.clone())?;
    assert_eq!(feed.stations.delivering, 0);
    assert_eq!(feed.stations.silent, 1);
    assert_eq!(feed.link_state, crate::LinkState::Connected); // Actual connection signal, distinct from receipt silence.
    assert!(service.poll_development_live_station()?.is_none());
    drop(sender);
    service
        .poll_development_live_station()?
        .ok_or("missing owner closure")?;
    let feed: crate::FeedHealth = serde_json::from_value(service.feed.payload.clone())?;
    assert_eq!(feed.link_state, crate::LinkState::Lost);
    assert_eq!(feed.clock_quality, crate::ClockQuality::HostUnqualified);
    assert_eq!(feed.latency_basis, crate::LatencyBasis::Unavailable);
    assert!(!feed.warning_capability);
    Ok(())
}

#[test]
fn live_station_failures_withhold_current_delivery_and_keep_original_receipts()
-> Result<(), Box<dyn Error>> {
    for processor_failed in [false, true] {
        let (mut service, _, mut view) = fixture()?;
        let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
        service.attach_development_live_station(receiver)?;
        let initial: crate::FeedHealth = serde_json::from_value(service.feed.payload.clone())?;
        assert_eq!(initial.link_state, crate::LinkState::Connected);
        assert_eq!(initial.stations.delivering, 1);
        assert!(initial.newest_data_utc.is_some());

        view.version += 1;
        if processor_failed {
            view.health.processing.failure = Some("authored_processing_failure".to_owned());
        } else {
            view.health.failure_category = Some("station_output_persistence".to_owned());
        }
        sender.send_replace(Arc::new(view.clone()));
        service
            .poll_development_live_station()?
            .ok_or("missing failure cut")?;
        let snapshot = service.snapshot();
        let product = snapshot
            .products
            .iter()
            .find(|product| product.product_kind == ProductKind::FeedHealth)
            .ok_or("missing feed health")?;
        let failed: crate::FeedHealth = serde_json::from_value(product.payload.clone())?;
        assert_eq!(failed.link_state, crate::LinkState::Lost);
        assert_eq!(
            failed.stations,
            crate::StationCensus {
                named: 1,
                delivering: 0,
                degraded: 0,
                silent: 1,
            }
        );
        assert_eq!(failed.newest_data_utc, initial.newest_data_utc);
        assert_eq!(failed.clock_quality, crate::ClockQuality::HostUnqualified);
        assert_eq!(failed.latency_basis, crate::LatencyBasis::Unavailable);
        assert!(!failed.warning_capability);
        let station = snapshot
            .products
            .iter()
            .find(|product| product.product_kind == ProductKind::StationState)
            .ok_or("missing station health")?;
        let health: Health = serde_json::from_value(station.payload.clone())?;
        assert_eq!(health.channels, view.health.channels);
        assert_eq!(health.transport_link, crate::LinkState::Connected);
        assert_eq!(health.failure_category, view.health.failure_category);
        assert_eq!(health.processing.failure, view.health.processing.failure);
        assert!(service.poll_development_live_station()?.is_none());
    }
    Ok(())
}

#[test]
fn live_station_reconnect_requires_a_receipt_from_the_new_transport_session()
-> Result<(), Box<dyn Error>> {
    let (mut service, _, mut view) = fixture()?;
    let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
    service.attach_development_live_station(receiver)?;
    let initial: crate::FeedHealth = serde_json::from_value(service.feed.payload.clone())?;
    assert_eq!(initial.stations.delivering, 1);

    // The watch can coalesce the reconnecting cut. The latest channel witness is
    // still from the prior connection and is within the monotonic silence bound.
    const NEW_SESSION: &str = "authored.2";
    view.version += 2;
    view.health.known_loss_events += 1;
    view.active_transport_session = Some(Arc::from(NEW_SESSION));
    sender.send_replace(Arc::new(view.clone()));
    service
        .poll_development_live_station()?
        .ok_or("missing reconnected cut")?;
    let reconnected: crate::FeedHealth = serde_json::from_value(service.feed.payload.clone())?;
    assert_eq!(reconnected.link_state, crate::LinkState::Connected);
    assert_eq!(reconnected.stations.delivering, 0);
    assert_eq!(reconnected.stations.silent, 1);
    assert_eq!(reconnected.newest_data_utc, initial.newest_data_utc);
    let snapshot = service.snapshot();
    let station = snapshot
        .products
        .iter()
        .find(|product| product.product_kind == ProductKind::StationState)
        .ok_or("missing station health")?;
    let health: Health = serde_json::from_value(station.payload.clone())?;
    assert_eq!(health.channels, view.health.channels);
    assert!(station.payload.get("active_transport_session").is_none());

    view.version += 1;
    view.health.channels[0].transport_session = NEW_SESSION.to_owned();
    view.health.channels[0].capture_record_id = "capture.2".to_owned();
    sender.send_replace(Arc::new(view));
    service
        .poll_development_live_station()?
        .ok_or("missing first new-session receipt cut")?;
    let active: crate::FeedHealth = serde_json::from_value(service.feed.payload.clone())?;
    assert_eq!(active.link_state, crate::LinkState::Connected);
    assert_eq!(active.stations.delivering, 1);
    assert_eq!(active.stations.silent, 0);
    assert_eq!(active.clock_quality, crate::ClockQuality::HostUnqualified);
    assert_eq!(active.latency_basis, crate::LatencyBasis::Unavailable);
    assert!(!active.warning_capability);
    Ok(())
}

#[test]
fn live_station_refused_attachment_and_changed_view_are_atomic() -> Result<(), Box<dyn Error>> {
    let (mut service, _, mut view) = fixture()?;
    let before = service.snapshot();
    view.health.warning_capability = true;
    let (_, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
    assert!(service.attach_development_live_station(receiver).is_err());
    assert_eq!(service.mode(), BackendMode::OfflineDemo);
    assert_eq!(service.snapshot().products, before.products);
    assert_eq!(service.stream_epoch, before.stream_epoch);
    view.health.warning_capability = false;
    service.limits.maximum_snapshot_products = 1;
    let (_, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
    assert!(service.attach_development_live_station(receiver).is_err());
    assert_eq!(service.snapshot().products, before.products);
    service.limits.maximum_snapshot_products = 2;
    let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
    service.attach_development_live_station(receiver)?;
    let accepted = service.snapshot();
    view.health.known_loss_events = 1; // Reusing a version cannot rewrite a cut.
    sender.send_replace(Arc::new(view));
    assert!(service.poll_development_live_station().is_err());
    assert_eq!(service.snapshot().products, accepted.products);
    assert_eq!(service.store.sequence(), accepted.sequence);
    Ok(())
}

#[test]
fn live_station_rejects_replay_reconstruction_authority() -> Result<(), Box<dyn Error>> {
    let (mut service, _, view) = fixture()?;
    let directory = tempfile::tempdir()?;
    service.sites = crate::SiteRegistry::load_local_file(directory.path().join("sites.json"), 32)?;
    let (_sender, receiver) = tokio::sync::watch::channel(Arc::new(view));
    service.attach_development_live_station(receiver)?;
    let (file, _) = crate::reconstruction::ReconstructionFile::open(
        &directory.path().join("replay.json"),
        eew_domain::ContentHash::from_bytes([3; 32]),
    )?;
    let before = service.snapshot();
    assert!(service.attach_reconstruction_file(file, None).is_err());
    assert!(service.reconstruction_file.is_none());
    assert_eq!(service.snapshot().products, before.products);
    Ok(())
}
