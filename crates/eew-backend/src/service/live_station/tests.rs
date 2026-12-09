use crate::live_station::{
    DevelopmentStationProcessor,
    view::{Channel, Health, InputMode, SCHEMA, View},
};
use eew_core::{Clock, ManualClock};
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp};
use eew_protocol::{BackendMode, ClockRunState, ProductKind, ProtocolTimestamp};
use std::{error::Error, sync::Arc};

pub(super) fn fixture() -> Result<(super::BackendService, ManualClock, View), Box<dyn Error>> {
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
        count_lane: None,
        vertical_motion: None,
        display_ratio: None,
        waveform_support: Vec::new(),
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
fn count_window_keeps_its_98_of_98_warmup_parent_and_withholds_after_loss()
-> Result<(), Box<dyn Error>> {
    use crate::{
        LinkState,
        live_station::{count_window, monitor},
        waveform::LiveWaveformHistory,
    };
    use eew_ingest::SeedLinkStationKey;
    use eew_protocol::{OpaqueId, Sha256Hex};

    // The authored window carries the 98-sample warmup shape and its own parent.
    let source = "FDSN:CI_PASC_00_H_H_Z";
    let session = "authored-count-window";
    let metadata_snapshot = Sha256Hex::parse(&"11".repeat(32))?;
    let metadata_epoch = Sha256Hex::parse(&"22".repeat(32))?;
    let (mut service, clock, mut view) = fixture()?;
    clock.advance(DurationNanos::from_nanos(3_300_000_000 - 10))?;
    let witness = count_window::Observation {
        capture_record_id: OpaqueId::new("capture_record_id", "33".repeat(32))?,
        capture_chunk_sha256: Sha256Hex::parse(&"44".repeat(32))?,
        miniseed_sha256: Sha256Hex::parse(&"55".repeat(32))?,
        transport_session: session.to_owned(),
        metadata_snapshot_sha256: metadata_snapshot,
        metadata_epoch_sha256: metadata_epoch,
        configuration_sha256: Sha256Hex::parse(&"66".repeat(32))?,
        receipt_monotonic: MonotonicTimestamp::from_nanos(2_989_000_000),
        detector_input_completed_monotonic: MonotonicTimestamp::from_nanos(3_300_000_000),
        start_utc: ProtocolTimestamp::parse("2026-10-11T00:00:01.010Z")?.utc(),
        end_exclusive_utc: ProtocolTimestamp::parse("2026-10-11T00:00:01.990Z")?.utc(),
        source_first_sample_index: 153,
        window_first_sample_index: 0,
        source_sample_count: 98,
        samples_offered: 98,
        warmup_samples: 98,
        opening_tests: 0,
        detector_samples_since_reset: None,
        detector_startup_samples: None,
        peak_tested_ratio_millis: None,
        opening_threshold_millis: None,
    };
    let refused = |record: String,
                   chunk: String,
                   start: &str,
                   end: &str|
     -> Result<count_window::CompletedWindow, Box<dyn Error>> {
        let mut observation = witness.clone();
        observation.capture_record_id = OpaqueId::new("capture_record_id", record)?;
        observation.capture_chunk_sha256 = Sha256Hex::parse(&chunk)?;
        observation.start_utc = ProtocolTimestamp::parse(start)?.utc();
        observation.end_exclusive_utc = ProtocolTimestamp::parse(end)?.utc();
        observation.source_first_sample_index = 0;
        observation.source_sample_count = u32::try_from(
            (observation.end_exclusive_utc.unix_nanos() - observation.start_utc.unix_nanos())
                / 10_000_000,
        )?;
        observation.samples_offered = 0;
        observation.warmup_samples = 0;
        Ok(count_window::CompletedWindow {
            observation,
            disposition: Some(count_window::Disposition::InputRefused {
                reason: count_window::QualifiedCountUnavailableReason::ComponentProcessingBasisUnavailable,
            }),
        })
    };
    let earlier = [
        refused(
            "77".repeat(32),
            "88".repeat(32),
            "2026-10-11T00:00:00.800Z",
            "2026-10-11T00:00:00.910Z",
        )?,
        refused(
            "99".repeat(32),
            "aa".repeat(32),
            "2026-10-11T00:00:00.810Z",
            "2026-10-11T00:00:00.950Z",
        )?,
    ];
    let latest = count_window::CompletedWindow {
        observation: witness.clone(),
        disposition: Some(count_window::Disposition::Offered),
    };
    view.count_lane = Some(crate::live_station::view::RegionalCountLane {
        canonical_source: source.to_owned(),
        last_completed: Some(count_window::CompletedBatch::from_windows(
            latest.clone(),
            earlier.iter(),
        )),
        latest_closed_prefix: None,
    });
    view.active_transport_session = Some(Arc::from(session));
    view.health.observed = clock.now()?;
    view.health.configured_sources = vec![source.to_owned()];
    let intake = &mut view.health.channels[0];
    intake.canonical_source = source.to_owned();
    intake.snapshot_sha256 = metadata_snapshot.to_hex();
    intake.epoch_sha256 = metadata_epoch.to_hex();
    intake.transport_session = session.to_owned();
    intake.capture_record_id = "capture.newer-intake".to_owned();
    intake.receipt_monotonic = MonotonicTimestamp::from_nanos(3_299_000_000);

    let roster = super::identity(monitor::PRODUCT_ID)?;
    let diagnostics = super::identity(count_window::PRODUCT_ID)?;
    let details_id = super::identity(count_window::DETAILS_PRODUCT_ID)?;
    let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
    service.attach_development_regional_station_monitor(vec![monitor::Subscription {
        station: SeedLinkStationKey::new("CI", "PASC")?,
        receiver,
        waveforms: LiveWaveformHistory::default(),
    }])?;
    let before = service
        .store
        .get(&diagnostics)
        .ok_or("first detector cut")?;
    assert_eq!(
        before.revision,
        service.store.get(&roster).ok_or("roster")?.revision
    );
    assert_eq!(before.lineage, [witness.capture_parent()]);
    let initial: count_window::Windows = serde_json::from_value(before.payload.clone())?;
    assert_eq!(initial.lanes[0].last_completed.as_ref(), Some(&witness));
    let companion = service.store.get(&details_id).ok_or("first detail cut")?;
    assert_eq!(companion.revision, before.revision);
    assert_eq!(companion.producer, before.producer);
    assert_eq!(companion.created_utc, before.created_utc);
    assert_eq!(companion.effective_utc, before.effective_utc);
    assert_eq!(
        companion.lineage,
        [
            witness.capture_parent(),
            earlier[0].observation.capture_parent(),
            earlier[1].observation.capture_parent()
        ]
    );
    let details: count_window::Details = serde_json::from_value(companion.payload.clone())?;
    assert_eq!(details.observations(), initial);
    let published = details.lanes[0]
        .last_completed
        .as_ref()
        .ok_or("completed batch")?;
    assert_eq!(published.latest, latest);
    assert_eq!(published.earlier_refusals, earlier);
    assert!(!published.earlier_refusals_truncated);
    let monitor: monitor::Monitor =
        serde_json::from_value(service.store.get(&roster).ok_or("roster")?.payload.clone())?;
    assert_eq!(
        monitor.stations[0].health.channels[0].capture_record_id,
        "capture.newer-intake"
    );

    // Even a still-held window cannot survive the selected route's loss.
    view.version += 1;
    view.health.transport_link = LinkState::Lost;
    view.active_transport_session = None;
    sender.send_replace(Arc::new(view));
    let loss = service
        .poll_development_live_station()?
        .ok_or("loss commit")?;
    let held = service.store.get(&diagnostics).ok_or("loss detector cut")?;
    assert_eq!(
        held.revision,
        service.store.get(&roster).ok_or("loss roster")?.revision
    );
    let cleared: count_window::Windows = serde_json::from_value(held.payload.clone())?;
    assert!(cleared.lanes[0].last_completed.is_none());
    let companion = service
        .store
        .get(&details_id)
        .ok_or("withdrawn detail cut")?;
    assert_eq!(companion.revision, held.revision);
    assert!(companion.lineage.is_empty());
    let details: count_window::Details = serde_json::from_value(companion.payload.clone())?;
    assert_eq!(details.observations(), cleared);
    assert!(held.lineage.is_empty());
    assert!(
        loss.changes
            .iter()
            .any(|change| change.product.product_id == diagnostics)
    );
    assert!(
        loss.changes
            .iter()
            .any(|change| change.product.product_id == roster)
    );
    Ok(())
}

#[test]
fn regional_monitor_keeps_closed_prefix_only_for_the_exact_current_receipt()
-> Result<(), Box<dyn Error>> {
    use crate::{
        LinkState,
        live_station::{count_window, monitor, view::RegionalCountLane},
        waveform::LiveWaveformHistory,
    };
    use eew_ingest::SeedLinkStationKey;
    use eew_protocol::{OpaqueId, Sha256Hex};

    let (_, _, mut view) = fixture()?;
    let source = "FDSN:CI_GSC__H_N_Z";
    view.health.configured_sources = vec![source.to_owned()];
    let channel = &mut view.health.channels[0];
    channel.canonical_source = source.to_owned();
    channel.capture_record_id = "a".repeat(64);
    let witness = count_window::ClosedPrefix {
        canonical_source: source.to_owned(),
        capture_record_id: OpaqueId::new("capture_record_id", &channel.capture_record_id)?,
        capture_chunk_sha256: Sha256Hex::parse(&"b".repeat(64))?,
        capture_payload_sha256: Sha256Hex::parse(&channel.payload_sha256)?,
        miniseed_sha256: Sha256Hex::parse(&"c".repeat(64))?,
        transport_session: channel.transport_session.clone(),
        metadata_snapshot_sha256: Sha256Hex::parse(&channel.snapshot_sha256)?,
        metadata_epoch_sha256: Sha256Hex::parse(&channel.epoch_sha256)?,
        receipt_monotonic: channel.receipt_monotonic,
        record_start_utc: channel.sample_start_utc,
        source_sample_count: 100,
        closed_prefix_samples: 28,
        finalized_through_start_utc: channel.sample_start_utc,
    };
    let completed = count_window::CompletedBatch::from_windows(
        count_window::CompletedWindow {
            observation: count_window::Observation {
                capture_record_id: OpaqueId::new("capture_record_id", "4".repeat(64))?,
                capture_chunk_sha256: Sha256Hex::parse(&"5".repeat(64))?,
                miniseed_sha256: Sha256Hex::parse(&"6".repeat(64))?,
                transport_session: witness.transport_session.clone(),
                metadata_snapshot_sha256: witness.metadata_snapshot_sha256,
                metadata_epoch_sha256: witness.metadata_epoch_sha256,
                configuration_sha256: Sha256Hex::parse(&"7".repeat(64))?,
                receipt_monotonic: MonotonicTimestamp::from_nanos(8),
                detector_input_completed_monotonic: MonotonicTimestamp::from_nanos(9),
                start_utc: eew_domain::UtcTimestamp::from_unix_nanos(
                    witness.record_start_utc.unix_nanos() - 720_000_000,
                )?,
                end_exclusive_utc: witness.record_start_utc,
                source_first_sample_index: 0,
                window_first_sample_index: 0,
                source_sample_count: 72,
                samples_offered: 0,
                warmup_samples: 0,
                opening_tests: 0,
                detector_samples_since_reset: None,
                detector_startup_samples: None,
                peak_tested_ratio_millis: None,
                opening_threshold_millis: None,
            },
            disposition: Some(count_window::Disposition::FilterWarmup {
                samples_after_frame: 72,
                required_samples: 150,
            }),
        },
        std::iter::empty(),
    );
    view.count_lane = Some(RegionalCountLane {
        canonical_source: source.to_owned(),
        last_completed: Some(completed.clone()),
        latest_closed_prefix: Some(witness.clone()),
    });
    let intake_id = super::identity(count_window::INTAKE_PRODUCT_ID)?;
    let roster_id = super::identity(monitor::PRODUCT_ID)?;
    let windows_id = super::identity(count_window::PRODUCT_ID)?;
    let details_id = super::identity(count_window::DETAILS_PRODUCT_ID)?;
    let check = |service: &super::BackendService,
                 expected_prefixes: &[count_window::ClosedPrefix],
                 expected_window: Option<&count_window::CompletedBatch>| {
        let intake = service.store.get(&intake_id).unwrap();
        let roster = service.store.get(&roster_id).unwrap();
        let windows = service.store.get(&windows_id).unwrap();
        let details = service.store.get(&details_id).unwrap();
        for product in [intake, windows, details] {
            assert_eq!(product.revision, roster.revision);
            assert_eq!(product.created_utc, roster.created_utc);
            assert_eq!(product.effective_utc, roster.effective_utc);
            assert_eq!(product.producer, roster.producer);
        }
        let expected_observation = expected_window.map(|batch| &batch.latest.observation);
        let completed_parents = expected_observation
            .map(count_window::Observation::capture_parent)
            .into_iter()
            .collect::<Vec<_>>();
        let legacy: count_window::Windows =
            serde_json::from_value(windows.payload.clone()).unwrap();
        let detailed: count_window::Details =
            serde_json::from_value(details.payload.clone()).unwrap();
        assert_eq!(
            legacy.lanes[0].last_completed.as_ref(),
            expected_observation
        );
        assert_eq!(detailed.lanes[0].last_completed.as_ref(), expected_window);
        assert_eq!(windows.lineage, completed_parents);
        assert_eq!(details.lineage, completed_parents);

        let product: count_window::Intake = serde_json::from_value(intake.payload.clone()).unwrap();
        assert_eq!(product.prefixes, expected_prefixes);
        assert_eq!(product.capture_parents(), intake.lineage);
    };
    // Each successor starts from the same published cut with both parents.
    for case in ["accepted_clean", "wrong_receipt", "different_epoch", "loss"] {
        let (mut service, clock, _) = fixture()?;
        let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
        service.attach_development_regional_station_monitor(vec![monitor::Subscription {
            station: SeedLinkStationKey::new("CI", "GSC")?,
            receiver,
            waveforms: LiveWaveformHistory::default(),
        }])?;
        check(&service, std::slice::from_ref(&witness), Some(&completed));

        clock.advance(DurationNanos::from_nanos(1))?;
        let mut next = view.clone();
        next.version += 1;
        next.health.observed = clock.now()?;
        let expected_window = match case {
            "accepted_clean" | "wrong_receipt" => {
                let channel = &mut next.health.channels[0];
                channel.capture_record_id = "d".repeat(64);
                channel.payload_sha256 = "8".repeat(64);
                channel.sample_start_utc = channel.sample_end_utc;
                channel.sample_end_utc = eew_domain::UtcTimestamp::from_unix_nanos(
                    channel.sample_start_utc.unix_nanos() + 1_000_000_000,
                )?;
                channel.receipt_utc = next.health.observed.utc;
                channel.receipt_monotonic = next.health.observed.monotonic;
                if case == "accepted_clean" {
                    next.count_lane.as_mut().unwrap().latest_closed_prefix = None;
                }
                Some(&completed)
            }
            "different_epoch" => {
                next.health.channels[0].epoch_sha256 = "e".repeat(64);
                None
            }
            "loss" => {
                next.health.transport_link = LinkState::Lost;
                next.active_transport_session = None;
                None
            }
            _ => unreachable!(),
        };
        sender.send_replace(Arc::new(next));
        assert!(service.poll_development_live_station()?.is_some());
        check(&service, &[], expected_window);
    }
    Ok(())
}

#[test]
fn regional_monitor_publishes_vertical_lanes_only_while_connected() -> Result<(), Box<dyn Error>> {
    use crate::{
        LinkState,
        live_station::{monitor, vertical_motion},
        waveform::LiveWaveformHistory,
    };
    use eew_ingest::SeedLinkStationKey;

    let (_, _, mut view) = fixture()?;
    let source = "FDSN:CI_GSC__H_N_Z";
    view.health.configured_sources = vec![source.to_owned()];
    view.health.channels[0].canonical_source = source.to_owned();
    let start = view.health.channels[0].sample_start_utc;
    let peak = |value: Option<f64>, unit: &str| vertical_motion::Peak {
        unit: serde_json::json!(unit),
        value,
        unavailable: value
            .is_none()
            .then(|| serde_json::json!("conversion_warmup")),
        method: "native".to_owned(),
        valid_sample_count: 50,
    };
    let lane = vertical_motion::Lane {
        canonical_source: source.to_owned(),
        component_basis: vertical_motion::COMPONENT_BASIS.to_owned(),
        response_profile: serde_json::json!("compensated_anchor_v5"),
        method: eew_core::VERTICAL_MOTION_IDENTITY.to_owned(),
        counters: vertical_motion::Counters {
            records_admitted: 4,
            windows: 1,
            pga_available: 1,
            ..vertical_motion::Counters::default()
        },
        windows: vec![vertical_motion::Window {
            window_index: 0,
            window_start_utc: start,
            window_end_exclusive_utc: eew_domain::UtcTimestamp::from_unix_nanos(
                start.unix_nanos() + 1_000_000_000,
            )?,
            reference_capture_record_id: view.health.channels[0].capture_record_id.clone(),
            pga: peak(Some(0.02), "metres_per_second_squared"),
            pgv: peak(None, "metres_per_second"),
            reset: true,
        }],
        warning_capability: false,
    };
    view.vertical_motion = Some(lane.clone());
    let subscription = |receiver| -> Result<_, Box<dyn Error>> {
        Ok(vec![monitor::Subscription {
            station: SeedLinkStationKey::new("CI", "GSC")?,
            receiver,
            waveforms: LiveWaveformHistory::default(),
        }])
    };
    let product_id = super::identity(vertical_motion::PRODUCT_ID)?;
    let roster_id = super::identity(monitor::PRODUCT_ID)?;
    let published = |service: &super::BackendService| -> Result<_, Box<dyn Error>> {
        let product = service
            .store
            .get(&product_id)
            .ok_or("no vertical product")?;
        let roster = service.store.get(&roster_id).ok_or("no roster")?;
        assert_eq!(product.revision, roster.revision);
        assert_eq!(product.payload_schema_version, vertical_motion::SCHEMA);
        let details: vertical_motion::Details = serde_json::from_value(product.payload.clone())?;
        assert!(details.valid());
        Ok(details.lanes)
    };

    let (mut service, clock, _) = fixture()?;
    let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
    service.attach_development_regional_station_monitor(subscription(receiver)?)?;
    assert_eq!(published(&service)?, vec![lane.clone()]);

    // A lost link withholds the windows instead of leaving them on display.
    clock.advance(DurationNanos::from_nanos(1))?;
    let mut lost = view.clone();
    lost.version += 1;
    lost.health.observed = clock.now()?;
    lost.health.transport_link = LinkState::Lost;
    lost.active_transport_session = None;
    sender.send_replace(Arc::new(lost));
    assert!(service.poll_development_live_station()?.is_some());
    assert!(published(&service)?.is_empty());

    // A lane outside the station's configured sources is refused.
    let mut foreign = view.clone();
    if let Some(lane) = foreign.vertical_motion.as_mut() {
        lane.canonical_source = "FDSN:CI_XYZ__H_H_Z".to_owned();
    }
    let (mut refused, _, _) = fixture()?;
    let (_sender, receiver) = tokio::sync::watch::channel(Arc::new(foreign));
    assert!(
        refused
            .attach_development_regional_station_monitor(subscription(receiver)?)
            .is_err()
    );
    Ok(())
}

#[test]
fn a_rolling_successor_replaces_the_regional_monitor_at_a_fresh_epoch() -> Result<(), Box<dyn Error>>
{
    use crate::{
        live_station::{monitor, nowcast::tests::regional_desktop_motion_fixture},
        waveform::LiveWaveformHistory,
    };
    use eew_ingest::SeedLinkStationKey;

    let mut senders = Vec::new();
    let mut subscription = |view: &View| -> Result<_, Box<dyn Error>> {
        let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
        senders.push(sender);
        Ok(vec![monitor::Subscription {
            station: SeedLinkStationKey::new("CI", "GSC")?,
            receiver,
            waveforms: LiveWaveformHistory::default(),
        }])
    };
    let (mut service, clock, mut view) = fixture()?;
    let source = "FDSN:CI_GSC__H_N_Z";
    view.health.configured_sources = vec![source.to_owned()];
    view.health.channels[0].canonical_source = source.to_owned();
    assert!(
        service
            .replace_development_regional_station_monitor(subscription(&view)?)
            .is_err(),
        "nothing to replace yet"
    );
    service.attach_development_regional_station_monitor(subscription(&view)?)?;
    let (motion, _) = regional_desktop_motion_fixture(&clock)?;
    let (_first_run, nowcast) = motion.regional_publication_channel()?;
    service.attach_development_regional_nowcast(nowcast)?;
    let first_epoch = service.stream_epoch.clone();
    let first_generation = service.stream_generation;

    // A successor run starts its own views from version zero.
    clock.advance(DurationNanos::from_nanos(1))?;
    let mut successor = view.clone();
    successor.health.observed = clock.now()?;
    service.replace_development_regional_station_monitor(subscription(&successor)?)?;
    assert_ne!(service.stream_epoch, first_epoch);
    assert_eq!(service.stream_generation, first_generation + 1);
    assert!(service.pending_resnapshot);
    assert!(service.regional_station_monitor_attached());
    // The finished run's direct-motion owner went with it, so the
    // successor's own attaches without a conflict.
    let (motion, _) = regional_desktop_motion_fixture(&clock)?;
    let (_successor_run, nowcast) = motion.regional_publication_channel()?;
    service.attach_development_regional_nowcast(nowcast)?;

    // A refused successor leaves the current attachment in place.
    let epoch = service.stream_epoch.clone();
    let mut broken = successor.clone();
    broken.health.configured_sources.clear();
    assert!(
        service
            .replace_development_regional_station_monitor(subscription(&broken)?)
            .is_err()
    );
    assert_eq!(service.stream_epoch, epoch);
    assert!(service.regional_station_monitor_attached());
    Ok(())
}

#[test]
fn regional_monitor_publishes_full_capacity_and_commits_loss_and_rebuild_as_one_cut()
-> Result<(), Box<dyn Error>> {
    use crate::{
        LinkState,
        live_station::monitor::{MAX_STATIONS, Monitor, PRODUCT_ID, Subscription},
        waveform::LiveWaveformHistory,
    };
    use eew_ingest::SeedLinkStationKey;

    let (mut service, _, view) = fixture()?;
    let mut senders = Vec::new();
    let mut subscriptions = Vec::new();
    for index in 0..MAX_STATIONS {
        let code = format!("REG{index:02}");
        let mut view = view.clone();
        view.health.channels.clear();
        view.health.configured_sources = vec![format!("FDSN:XF_{code}_00_H_H_Z")];
        let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view));
        senders.push(sender);
        subscriptions.push(Subscription {
            station: SeedLinkStationKey::new("XF", code)?,
            receiver,
            waveforms: LiveWaveformHistory::default(),
        });
    }
    service.attach_development_regional_station_monitor(subscriptions)?;
    let id = super::identity(PRODUCT_ID)?;
    let held = service
        .store
        .get(&id)
        .ok_or("initial regional monitor missing")?
        .clone();
    let initial: Monitor = serde_json::from_value(held.payload.clone())?;
    assert_eq!(initial.stations.len(), MAX_STATIONS);
    assert_eq!(initial.stations[63].station, "REG63");
    assert!(service.poll_development_live_station()?.is_none());

    drop(senders.pop());
    let before = service.store.sequence();
    service.limits.maximum_delta_changes = 2;
    assert!(service.poll_development_live_station().is_err());
    assert_eq!(service.store.sequence(), before);
    assert_eq!(service.store.get(&id), Some(&held));
    service.limits.maximum_delta_changes = 3;
    let update = service
        .poll_development_live_station()?
        .ok_or("monitor closure update missing")?;
    assert_eq!(update.previous_sequence, before);
    let product = service
        .store
        .get(&id)
        .ok_or("updated regional monitor missing")?;
    assert_eq!(product.revision.get(), 2);
    let changed: Monitor = serde_json::from_value(product.payload.clone())?;
    assert_eq!(changed.stations[..63], initial.stations[..63]);
    assert_eq!(changed.stations[63].health.transport_link, LinkState::Lost);
    assert!(changed.stations[63].active_transport_session.is_none());

    let old_epoch = service.stream_epoch.clone();
    service.reset_stream(0)?;
    assert_ne!(service.stream_epoch, old_epoch);
    let product = service
        .store
        .get(&id)
        .ok_or("rebuilt regional monitor missing")?;
    assert_eq!(product.revision, super::Revision::FIRST);
    assert_eq!(
        serde_json::from_value::<Monitor>(product.payload.clone())?,
        changed
    );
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

#[test]
fn live_waveform_command_reports_counts_and_gaps_only_for_configured_channels()
-> Result<(), Box<dyn Error>> {
    use crate::waveform::{LiveWaveformHistory, SampleRun, WaveformViewport};
    use eew_domain::{ContentHash, UtcTimestamp};
    use eew_protocol::{
        COMMAND_SCHEMA, Command, CommandArguments, CommandStatus, CommandType, OpaqueId,
        PROTOCOL_VERSION, WaveformRepresentation, WaveformViewportRequest,
    };

    let (mut service, clock, view) = fixture()?;
    let source = view.health.configured_sources[0].clone();
    let other_source = "FDSN:XF_OTHER_00_H_H_Z";
    let start = view.health.channels[0].sample_start_utc;
    let offset = |nanos| UtcTimestamp::from_unix_nanos(start.unix_nanos() + nanos);
    let (_sender, receiver) = tokio::sync::watch::channel(Arc::new(view));
    let (mut without_history, _, _) = fixture()?;
    without_history.attach_development_live_station(receiver.clone())?;
    assert!(
        !without_history
            .capabilities()
            .commands
            .contains(&CommandType::RequestWaveformViewport)
    );

    let history = LiveWaveformHistory::default();
    for (channel, position, values, hash) in [
        (source.as_str(), 0, vec![500.0, -80.0], 1),
        (source.as_str(), 30_000_000, vec![5.0, -3.0], 2),
        (other_source, 0, vec![2.0, 1.0], 3),
    ] {
        history.retain_authored_run(
            channel,
            ContentHash::from_bytes([hash; 32]),
            SampleRun {
                start_utc: offset(position)?,
                sample_rate_hz: 100.0,
                values,
            },
        )?;
    }
    service.attach_development_live_station_with_waveforms(receiver, history)?;
    assert!(
        service
            .capabilities()
            .commands
            .contains(&CommandType::RequestWaveformViewport)
    );
    clock.advance(DurationNanos::from_nanos(60_000_000))?;
    let mut command = Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: OpaqueId::new("message_id", "message.live.waveform")?,
        command_id: OpaqueId::new("command_id", "command.live.waveform")?,
        generated_utc: ProtocolTimestamp::from_utc(clock.now()?.utc.utc()),
        client_instance_id: OpaqueId::new("client_instance_id", "console.test")?,
        expected_service_instance_id: service.service_instance_id.clone(),
        expected_stream_epoch: service.stream_epoch.clone(),
        command_type: CommandType::RequestWaveformViewport,
        arguments: CommandArguments {
            viewport: Some(WaveformViewportRequest {
                request_id: OpaqueId::new("request_id", "request.live.waveform")?,
                canonical_source: source.clone(),
                representation: WaveformRepresentation::RawCounts,
                start_utc: ProtocolTimestamp::from_utc(start),
                end_utc: ProtocolTimestamp::from_utc(offset(50_000_000)?),
                maximum_points: 100,
                display_filter: None,
            }),
            ..CommandArguments::default()
        },
    };

    let outcome = service.handle(&command)?;
    assert_eq!(outcome.result.status, CommandStatus::Completed);
    assert!(outcome.snapshot.is_some());
    let product = service
        .store()
        .products()
        .into_iter()
        .find(|product| product.product_kind == ProductKind::WaveformViewport)
        .ok_or("missing live waveform product")?;
    assert_eq!(product.created_utc, command.generated_utc);
    assert_eq!(product.lineage.len(), 2);
    for (capture, expected) in product.lineage.iter().zip([1, 2]) {
        assert_eq!(capture.kind, eew_protocol::LineageKind::CaptureSegment);
        assert_eq!(
            capture.id.as_str(),
            ContentHash::from_bytes([expected; 32]).to_hex()
        );
    }
    let viewport: WaveformViewport = serde_json::from_value(product.payload.clone())?;
    assert_eq!(viewport.canonical_source, source);
    assert_eq!(viewport.units.as_deref(), Some("counts"));
    assert_eq!(viewport.input_sample_count, 4);
    assert_eq!(viewport.gaps.len(), 1);
    assert_eq!(
        viewport.gaps[0].start_unix_nanos,
        offset(20_000_000)?.unix_nanos()
    );
    assert_eq!(
        viewport.gaps[0].end_exclusive_unix_nanos,
        offset(30_000_000)?.unix_nanos()
    );

    command.command_id = OpaqueId::new("command_id", "command.live.waveform.scaled")?;
    command
        .arguments
        .viewport
        .as_mut()
        .ok_or("missing request")?
        .representation = WaveformRepresentation::PhysicalScaled;
    assert_eq!(
        service.handle(&command)?.result.status,
        CommandStatus::Rejected
    );

    command.command_id = OpaqueId::new("command_id", "command.live.waveform.other")?;
    let request = command
        .arguments
        .viewport
        .as_mut()
        .ok_or("missing request")?;
    request.representation = WaveformRepresentation::RawCounts;
    request.canonical_source = other_source.to_owned();
    assert_eq!(
        service.handle(&command)?.result.status,
        CommandStatus::Rejected
    );
    Ok(())
}

#[test]
fn regional_source_desktop_relay_keeps_original_publishers_atomic() -> Result<(), Box<dyn Error>> {
    use crate::source::live::{SOURCE_MAGNITUDE_SCHEMA, tests::regional_desktop_fixture};
    use eew_protocol::Lifecycle;

    let (mut service, clock, view) = fixture()?;
    let (_station, station_view) = tokio::sync::watch::channel(Arc::new(view));
    service.attach_development_live_station(station_view)?;
    let (publisher, batch) = regional_desktop_fixture(&clock)?;
    let (sender, receiver) = publisher.regional_publication_channel()?;
    service.attach_development_regional_source(receiver)?;
    assert!(
        service
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|schema| schema == SOURCE_MAGNITUDE_SCHEMA)
    );
    let initial = service.store.sequence();
    sender.offer_admitted(&batch)?;
    let update = service
        .drive_lifecycle()?
        .ok_or("no desktop regional delta")?;
    assert_eq!(update.previous_sequence, initial);
    assert_eq!(update.changes.len(), batch.len());
    for (change, product) in update.changes.iter().zip(&batch) {
        assert_eq!(&change.product, product);
        assert_eq!(service.store.get(&product.product_id), Some(product));
    }
    assert_eq!(
        batch
            .iter()
            .filter(|p| p.product_kind == ProductKind::ArrivalField)
            .count(),
        2
    );
    assert_eq!(
        batch
            .iter()
            .filter(|p| p.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA)
            .count(),
        1
    );
    let old_epoch = service.stream_epoch.clone();
    service.reset_stream(0)?;
    assert_ne!(service.stream_epoch, old_epoch);
    for product in &batch {
        assert_eq!(service.store.get(&product.product_id), Some(product));
    }

    let exact_terminal = crate::live_station::motion::withdrawals(
        &batch,
        clock.now()?,
        "authored regional owner stopped",
    )?;
    sender.offer_admitted(&exact_terminal)?;
    drop(sender);
    let update = service.drive_lifecycle()?.ok_or("no terminal delta")?;
    for (change, original) in update.changes.iter().zip(&exact_terminal) {
        assert_eq!(&change.product, original);
        assert_eq!(change.product.lifecycle, Lifecycle::Expired);
        assert_eq!(service.store.get(&original.product_id), Some(original));
    }
    assert_eq!(update.changes.len(), batch.len());
    assert!(
        service
            .store
            .current_products()
            .iter()
            .all(|p| !batch.iter().any(|b| b.product_id == p.product_id))
    );
    Ok(())
}

#[test]
fn regional_source_desktop_relay_rejects_incomplete_cuts_and_withholds_at_the_lease()
-> Result<(), Box<dyn Error>> {
    use crate::source::live::{regional_publication_expiry, tests::regional_desktop_fixture};
    use eew_protocol::Lifecycle;

    let setup = || -> Result<_, Box<dyn Error>> {
        let (mut service, clock, view) = fixture()?;
        let (station, station_view) = tokio::sync::watch::channel(Arc::new(view));
        service.attach_development_live_station(station_view)?;
        let (publisher, batch) = regional_desktop_fixture(&clock)?;
        let (sender, receiver) = publisher.regional_publication_channel()?;
        service.attach_development_regional_source(receiver)?;
        Ok((service, clock, station, sender, batch))
    };

    let (mut incomplete, _, _station, sender, batch) = setup()?;
    let mut malformed = batch.clone();
    let index = malformed
        .iter()
        .position(|p| p.product_kind == ProductKind::ArrivalField)
        .ok_or("arrival missing")?;
    malformed.remove(index);
    sender.offer_admitted(&malformed)?;
    incomplete.drive_lifecycle()?;
    assert!(
        batch
            .iter()
            .all(|product| incomplete.store.get(&product.product_id).is_none())
    );
    assert!(sender.offer_admitted(&batch).is_err());

    let (mut late, clock, _station, sender, batch) = setup()?;
    sender.offer_admitted(&batch)?;
    assert_eq!(
        late.drive_lifecycle()?
            .ok_or("initial source")?
            .changes
            .len(),
        batch.len()
    );
    let expiry = batch
        .iter()
        .map(|p| regional_publication_expiry(p, &batch))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .min()
        .ok_or("no source lease")?;
    let previous = clock.now()?.monotonic;
    clock.advance(DurationNanos::from_nanos(expiry.nanos() - previous.nanos()))?;
    let expired = late.drive_lifecycle()?.ok_or("lease withhold delta")?;
    assert_eq!(expired.changes.len(), batch.len());
    for change in expired.changes {
        let p = change.product;
        let old = batch
            .iter()
            .find(|old| old.product_id == p.product_id)
            .ok_or("original")?;
        assert_eq!(p.lifecycle, Lifecycle::Expired);
        assert_eq!(p.revision, old.revision.next().ok_or("revision")?);
        assert_eq!(p.payload, old.payload);
        assert!(
            p.status_reason
                .as_ref()
                .is_some_and(|reason| reason.contains("desktop lease elapsed"))
        );
    }
    assert!(sender.offer_admitted(&batch).is_err());
    Ok(())
}

#[test]
fn regional_site_desktop_requires_exact_sites_and_current_parents_and_keeps_original_terminal()
-> Result<(), Box<dyn Error>> {
    use crate::{
        site::{SiteRegistry, arrival},
        source::live::tests::{regional_desktop_fixture, revise_regional_desktop_fixture},
    };
    use eew_products::site_arrival::{NominalSiteArrivals, SCHEMA};
    use eew_protocol::{
        Lifecycle, LocationSource, MonitoredSiteDraft, SitePersistencePolicy, SitePrivacyPolicy,
    };
    use std::collections::BTreeMap;

    for exact_terminal in [true, false] {
        let (mut service, clock, view) = fixture()?;
        let directory = tempfile::tempdir()?;
        service.sites = SiteRegistry::load_local_file(directory.path().join("sites.json"), 32)?;
        let now = ProtocolTimestamp::from_utc(clock.now()?.utc.utc());
        let draft = MonitoredSiteDraft {
            label: "Authored site".to_owned(),
            latitude_degrees: 34.0,
            longitude_degrees: -118.0,
            elevation_metres: None,
            horizontal_uncertainty_metres: 100.0,
            location_source: LocationSource::Manual,
            location_provider: None,
            acquired_utc: now,
            persistence: SitePersistencePolicy::LocalFile,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: None,
        };
        let target = service.sites.create(draft.clone(), now)?;
        let mut mismatched = service.sites.create(draft, now)?;
        mismatched.latitude_degrees = 34.01;
        let sites = [&target, &mismatched];
        let (_station, station_view) = tokio::sync::watch::channel(Arc::new(view));
        service.attach_development_live_station(station_view)?;
        let (mut source, first) = regional_desktop_fixture(&clock)?;
        let (source_tx, source_rx) = source.regional_publication_channel()?;
        service.attach_development_regional_source(source_rx)?;
        let mut site_owner = crate::test_support::producer();
        site_owner.component = "eewd/regional-site-arrivals".to_owned();
        let (site_tx, site_rx) = arrival::regional_publication_channel(
            &site_owner,
            &source.summary,
            &[target.clone(), mismatched.clone()],
        )?;
        service.attach_development_regional_site_arrivals(site_rx)?;
        assert!(
            service
                .capabilities()
                .product_schema_versions
                .iter()
                .any(|schema| schema == SCHEMA)
        );

        let initial_sites = arrival::regional_products(
            &first,
            &BTreeMap::new(),
            &sites,
            &site_owner,
            &source.summary,
            &clock,
            1_048_576,
        )?;
        assert_eq!(initial_sites.len(), 2);
        site_tx.offer_admitted(&initial_sites)?;
        service.drive_lifecycle()?;
        assert!(
            initial_sites
                .iter()
                .all(|product| service.store.get(&product.product_id).is_none())
        );

        let successor = revise_regional_desktop_fixture(&mut source, &clock)?;
        source_tx.offer_admitted(&first)?;
        source_tx.offer_admitted(&successor)?;
        service.drive_lifecycle()?;
        service.drive_lifecycle()?;
        site_tx.offer_admitted(&initial_sites)?;
        service.drive_lifecycle()?;
        assert!(
            initial_sites
                .iter()
                .all(|product| service.store.get(&product.product_id).is_none())
        );

        let previous = initial_sites
            .iter()
            .map(|p| (p.product_id.clone(), p.clone()))
            .collect();
        let current_sites = arrival::regional_products(
            &successor,
            &previous,
            &sites,
            &site_owner,
            &source.summary,
            &clock,
            1_048_576,
        )?;
        let [matched, omitted] = current_sites.as_slice() else {
            return Err("expected two original site references".into());
        };
        let reference: NominalSiteArrivals = serde_json::from_value(matched.payload.clone())?;
        assert_eq!(reference.site_id, target.site_id.as_str());
        assert_eq!(reference.site_revision, target.revision.get());
        let [parent] = reference.sources.as_slice() else {
            return Err("expected one exact source reference".into());
        };
        assert!(parent.values.is_some(), "{parent:?}");
        assert!(parent.original_arrivals.iter().all(Option::is_some));
        site_tx.offer_admitted(&current_sites)?;
        let displayed = service.drive_lifecycle()?.ok_or("original site missing")?;
        assert_eq!(displayed.changes.len(), 1);
        assert_eq!(&displayed.changes[0].product, matched);
        assert!(service.store.get(&omitted.product_id).is_none());
        service.reset_stream(0)?;
        assert_eq!(service.store.get(&matched.product_id), Some(matched));

        let original_terminal = arrival::regional_withdrawals(
            &current_sites,
            clock.now()?,
            "authored site owner stopped",
        )?;
        let before = service.stream_epoch.clone();
        if exact_terminal {
            site_tx.offer_admitted(&original_terminal)?;
        }
        drop(site_tx);
        let update = service.drive_lifecycle()?;
        if exact_terminal {
            let update = update.ok_or("original terminal missing")?;
            assert_eq!(update.changes.len(), 1);
            assert_eq!(update.changes[0].product, original_terminal[0]);
            assert_eq!(update.changes[0].product.lifecycle, Lifecycle::Expired);
            assert_eq!(service.stream_epoch, before);
        } else {
            assert!(update.is_none());
            assert_ne!(service.stream_epoch, before);
            assert!(service.store.get(&matched.product_id).is_none());
        }
        assert!(
            successor
                .iter()
                .all(|product| service.store.get(&product.product_id) == Some(product))
        );
    }
    Ok(())
}

#[test]
fn regional_prediction_desktop_keeps_native_successor_in_the_same_epoch()
-> Result<(), Box<dyn Error>> {
    use crate::source::{
        live::tests::{regional_desktop_fixture, revise_regional_desktop_fixture},
        prediction::{RegionalPredictionRequest, regional_withdrawals},
    };
    use eew_products::{
        grid::Grid,
        source_prediction::{FIELD_SCHEMA, MODEL_ID, SourcePredictionField, UnavailableReason},
        source_v2::SourceRevisionV2,
    };
    use eew_protocol::{Lifecycle, ProductEnvelope, ProductStore};

    fn parent(cut: &[ProductEnvelope]) -> &ProductEnvelope {
        cut.iter()
            .find(|p| p.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA)
            .expect("authored source")
    }

    fn held(store: &ProductStore, products: &[ProductEnvelope]) {
        for product in products {
            assert_eq!(store.get(&product.product_id), Some(product));
        }
    }

    for exact_terminal in [true, false] {
        let (mut service, clock, view) = fixture()?;
        let (_station, station_view) = tokio::sync::watch::channel(Arc::new(view));
        service.attach_development_live_station(station_view)?;
        let (mut publisher, first) = regional_desktop_fixture(&clock)?;
        let (source_tx, source_rx) = publisher.regional_publication_channel()?;
        service.attach_development_regional_source(source_rx)?;

        let bytes = serde_json::to_vec(&serde_json::json!({
            "model_id": MODEL_ID, "grid": Grid::new("authored", 33.9, 34.1, -118.1, -117.9, 2, 2)?,
            "region": "western_north_america_active_shallow_crust", "fault_style": "unspecified",
            "distance_basis": "point_surface_projection_scenario",
            "reference_site": {"vs30_mps":760.0,"label":"authored uniform reference"},
            "selected_sa_periods_s": [],
        }))?;
        let owner = RegionalPredictionRequest::from_bytes(&bytes)?.bind(&publisher.summary);
        let (prediction_tx, prediction_rx) = owner.regional_publication_channel();
        service.attach_development_regional_prediction(prediction_rx)?;
        assert!(
            service
                .capabilities()
                .product_schema_versions
                .iter()
                .any(|s| s == FIELD_SCHEMA)
        );

        let earlier = owner.products(parent(&first), &clock)?;
        assert_eq!(earlier.len(), 2);
        for envelope in &earlier {
            let field: SourcePredictionField = serde_json::from_value(envelope.payload.clone())?;
            assert!(field.cells.iter().all(|cell| cell.unavailable_reason
                == Some(UnavailableReason::IncompatibleMagnitude)
                && cell.prediction.is_none()));
        }

        // A forecast may arrive before its source desktop cut. It cannot fill in
        // the authoritative parent from its embedded copy.
        prediction_tx.offer_admitted(&earlier)?;
        service.drive_lifecycle()?;
        assert!(
            earlier
                .iter()
                .all(|p| service.store.get(&p.product_id).is_none())
        );
        source_tx.offer_admitted(&first)?;
        service.drive_lifecycle()?.ok_or("first source cut")?;
        let mut wrong_pin = earlier[0].clone();
        wrong_pin
            .lineage
            .iter_mut()
            .find(|pin| pin.id == parent(&first).product_id)
            .ok_or("original full-envelope pin")?
            .sha256 = Some(eew_protocol::Sha256Hex::parse(&"f".repeat(64))?);
        let station = service.live_station.as_ref().ok_or("station")?;
        let prediction = station
            .regional_prediction
            .as_ref()
            .ok_or("forecast receiver")?;
        let source = station.regional_source.as_ref().ok_or("source receiver")?;
        assert!(
            prediction
                .admit(&wrong_pin, source, &service.store, clock.now()?)
                .is_err()
        );

        prediction_tx.offer_admitted(&earlier)?;
        let station_clock = service.clock().data_time_utc;
        let delta = service.drive_lifecycle()?.ok_or("first forecast cut")?;
        assert!(station_clock.is_some());
        assert_eq!(delta.clock.data_time_utc, station_clock);
        assert_eq!(
            delta
                .changes
                .into_iter()
                .map(|c| c.product)
                .collect::<Vec<_>>(),
            earlier
        );
        held(&service.store, &earlier);
        let epoch = service.stream_epoch.clone();

        let second = revise_regional_desktop_fixture(&mut publisher, &clock)?;
        let now = clock.now()?;
        let late = owner.products(parent(&first), &clock)?;
        let successor = owner.products(parent(&second), &clock)?;
        assert!(
            late.iter()
                .all(|p| p.created_utc == ProtocolTimestamp::from_utc(now.utc.utc()))
        );
        assert_ne!(late, earlier);
        assert_eq!(
            parent(&first).revision.next(),
            Some(parent(&second).revision)
        );
        for (a, b) in earlier.iter().zip(&successor) {
            assert_eq!(a.product_id, b.product_id);
            assert_eq!(a.revision.next(), Some(b.revision));
        }

        // Independently completed old work is still within its original lease.
        // Source publication takes priority over forecast input in this tick.
        prediction_tx.offer_admitted(&late)?;
        prediction_tx.offer_admitted(&successor)?;
        source_tx.offer_admitted(&second)?;
        service.drive_lifecycle()?.ok_or("new source cut")?;
        assert_eq!(
            service.store.get(&parent(&second).product_id),
            Some(parent(&second))
        );
        held(&service.store, &earlier);
        let stale = service.drive_lifecycle()?;
        assert!(stale.is_none_or(|d| {
            d.changes
                .iter()
                .all(|c| c.product.payload_schema_version != FIELD_SCHEMA)
        }));
        held(&service.store, &earlier);
        assert_eq!(service.stream_epoch, epoch);

        let adopted = service
            .drive_lifecycle()?
            .ok_or("original successor field cut")?;
        assert_eq!(
            adopted
                .changes
                .into_iter()
                .map(|c| c.product)
                .collect::<Vec<_>>(),
            successor
        );
        held(&service.store, &successor);
        assert_eq!(service.stream_epoch, epoch);

        if exact_terminal {
            let terminal = regional_withdrawals(&successor, now, "authored forecast ended")?;
            prediction_tx.offer_admitted(&terminal)?;
            drop(prediction_tx);
            let adopted = service
                .drive_lifecycle()?
                .ok_or("original forecast terminal cut")?;
            assert_eq!(
                adopted
                    .changes
                    .into_iter()
                    .map(|c| c.product)
                    .collect::<Vec<_>>(),
                terminal
            );
            held(&service.store, &terminal);
            assert!(terminal.iter().all(|p| p.lifecycle == Lifecycle::Expired));
            assert_eq!(service.stream_epoch, epoch);
        } else {
            drop(prediction_tx);
            assert!(service.drive_lifecycle()?.is_none());
            assert_ne!(service.stream_epoch, epoch);
            assert!(
                successor
                    .iter()
                    .all(|p| service.store.get(&p.product_id).is_none())
            );
            assert_eq!(
                service.store.get(&parent(&second).product_id),
                Some(parent(&second))
            );
        }
    }
    Ok(())
}

#[test]
fn regional_nowcast_desktop_is_source_independent_and_keeps_original_cells_and_lease()
-> Result<(), Box<dyn Error>> {
    use crate::live_station::nowcast::tests::regional_desktop_motion_fixture;
    use eew_products::direct_motion::{DirectMotionNowcast, LIVE_SCHEMA, MotionMeasure};
    use eew_protocol::Lifecycle;
    use sha2::{Digest, Sha256};

    let (mut service, clock, view) = fixture()?;
    let (_station, station_view) = tokio::sync::watch::channel(Arc::new(view));
    service.attach_development_live_station(station_view)?;
    let (mut publisher, originals) = regional_desktop_motion_fixture(&clock)?;
    let (sender, receiver) = publisher.regional_publication_channel()?;
    service.attach_development_regional_nowcast(receiver)?;
    assert!(
        service
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|s| s == LIVE_SCHEMA)
    );

    let first = publisher.update(&originals[..2], &clock)?;
    assert_eq!(first.len(), 2);
    let reading = clock.now()?;
    for (i, product) in first.iter().enumerate() {
        let grid: DirectMotionNowcast = serde_json::from_value(product.payload.clone())?;
        assert_eq!(grid.measure, [MotionMeasure::Pga, MotionMeasure::Pgv][i]);
        assert_eq!(grid.inputs.len(), 2);
        assert!(
            grid.cells
                .iter()
                .all(|cell| cell.value_si.is_some_and(|x| x > 0.0))
        );
        for (typed, original) in grid.inputs.iter().zip(&originals) {
            assert_eq!(typed.motion.observation_id, original.product_id.as_str());
            assert_eq!(
                typed.payload_sha256,
                format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&original.payload)?)
                )
            );
            assert_eq!(
                typed.expiry_unix_nanos,
                original.expiry_utc.ok_or("input lease")?.unix_nanos()
            );
        }
        let expiry = grid
            .live_timing
            .ok_or("original regional lease")?
            .expiry_monotonic;
        assert_eq!(expiry.nanos(), reading.monotonic.nanos() + 30_000_000_000);
    }
    sender.offer_admitted(&publisher, &first)?;
    let delta = service
        .drive_lifecycle()?
        .ok_or("regional direct motion desktop cut")?;
    assert_eq!(
        delta
            .changes
            .into_iter()
            .map(|c| c.product)
            .collect::<Vec<_>>(),
        first
    );
    assert!(service.store.products().iter().all(|p| !matches!(
        p.product_kind,
        ProductKind::SourceRevision | ProductKind::EventHypothesis
    )));
    assert!(
        originals
            .iter()
            .all(|p| service.store.get(&p.product_id).is_none())
    );
    service.reset_stream(0)?;
    for product in &first {
        assert_eq!(service.store.get(&product.product_id), Some(product));
    }

    // The existing owner recovery retains the actual terminal envelopes and
    // begins a genuinely new episode from the original still-leased inputs.
    let (closed, retry) = publisher.recover_regional_publication_lease(
        &first,
        reading,
        "authored admission lease miss",
    )?;
    assert!(retry);
    sender.offer_admitted(&publisher, &closed)?;
    let terminal = service
        .drive_lifecycle()?
        .ok_or("regional direct motion recovery cut")?;
    assert_eq!(
        terminal
            .changes
            .into_iter()
            .map(|c| c.product)
            .collect::<Vec<_>>(),
        closed
    );
    assert!(closed.iter().all(|p| p.lifecycle == Lifecycle::Expired));
    let fresh = publisher.update(&[], &clock)?;
    assert_eq!(fresh.len(), 2);
    assert!(
        fresh
            .iter()
            .zip(&first)
            .all(|(a, b)| a.product_id != b.product_id)
    );
    let epoch = service.stream_epoch.clone();
    sender.offer_admitted(&publisher, &fresh)?;
    let available = service
        .drive_lifecycle()?
        .ok_or("regional direct motion recovery grids")?;
    assert_eq!(
        available
            .changes
            .into_iter()
            .map(|c| c.product)
            .collect::<Vec<_>>(),
        fresh
    );
    assert_eq!(service.stream_epoch, epoch);

    assert!(matches!(
        publisher.update(&originals[2..], &clock),
        Err(crate::BackendError::DevelopmentDirectMotionCapacity { .. })
    ));
    let closed = publisher.withdraw_published(&fresh, reading, "authored projection pressure")?;
    sender.offer_admitted(&publisher, &closed)?;
    drop(sender);
    let terminal = service
        .drive_lifecycle()?
        .ok_or("regional direct motion pressure terminal cut")?;
    assert_eq!(
        terminal
            .changes
            .into_iter()
            .map(|c| c.product)
            .collect::<Vec<_>>(),
        closed
    );
    assert!(
        service
            .store
            .current_products()
            .iter()
            .all(|p| p.payload_schema_version != LIVE_SCHEMA)
    );
    assert_eq!(service.stream_epoch, epoch);
    assert!(service.development_live_station_attached());
    Ok(())
}

#[test]
fn regional_nowcast_desktop_refuses_a_changed_admission_and_withholds_only_its_pair()
-> Result<(), Box<dyn Error>> {
    use crate::live_station::nowcast::tests::regional_desktop_motion_fixture;
    use eew_protocol::Lifecycle;

    let (mut service, clock, view) = fixture()?;
    let (_station, station_view) = tokio::sync::watch::channel(Arc::new(view));
    service.attach_development_live_station(station_view)?;
    let (mut publisher, originals) = regional_desktop_motion_fixture(&clock)?;
    let (sender, receiver) = publisher.regional_publication_channel()?;
    service.attach_development_regional_nowcast(receiver)?;
    let first = publisher.update(&originals[..2], &clock)?;
    sender.offer_admitted(&publisher, &first)?;
    service.drive_lifecycle()?.ok_or("approved nowcast")?;

    let mut changed = first.clone();
    changed[0].payload["inputs"][0]["payload_sha256"] = serde_json::json!("0".repeat(64));
    assert!(sender.offer_admitted(&publisher, &changed).is_err());
    let withdrawn = service
        .drive_lifecycle()?
        .ok_or("closed nowcast projection")?;
    assert_eq!(withdrawn.changes.len(), 2);
    for change in withdrawn.changes {
        let old = first
            .iter()
            .find(|p| p.product_id == change.product.product_id)
            .ok_or("original nowcast")?;
        assert_eq!(change.product.lifecycle, Lifecycle::Expired);
        assert_eq!(
            change.product.revision,
            old.revision.next().ok_or("revision")?
        );
        assert_eq!(change.product.payload, old.payload);
        assert_eq!(change.product.lineage, old.lineage);
    }
    assert!(sender.offer_admitted(&publisher, &first).is_err());
    assert!(service.development_live_station_attached());
    Ok(())
}

#[test]
fn regional_nowcast_desktop_rejects_a_rewritten_native_terminal() -> Result<(), Box<dyn Error>> {
    use crate::live_station::nowcast::tests::regional_desktop_motion_fixture;

    let (_service, clock, _view) = fixture()?;
    let (mut publisher, originals) = regional_desktop_motion_fixture(&clock)?;
    let (sender, _receiver) = publisher.regional_publication_channel()?;
    let original = publisher.update(&originals[..2], &clock)?;
    sender.offer_admitted(&publisher, &original)?;
    let terminal = publisher.withdraw_published(&original, clock.now()?, "native closing cut")?;
    let mut changed = terminal.clone();
    changed[0].status_reason = Some("rewritten reason".to_owned());
    assert!(sender.offer_admitted(&publisher, &changed).is_err());
    assert!(sender.offer_admitted(&publisher, &terminal).is_err());
    Ok(())
}

#[test]
fn regional_nowcast_desktop_skips_in_transit_expired_cut_and_resumes_on_fresh_successor()
-> Result<(), Box<dyn Error>> {
    use crate::live_station::nowcast::tests::regional_desktop_motion_fixture;
    use eew_domain::{DurationNanos, UtcTimestamp};
    use eew_protocol::{Lifecycle, ProtocolTimestamp};

    let (mut service, clock, view) = fixture()?;
    let (_station, station_view) = tokio::sync::watch::channel(Arc::new(view));
    service.attach_development_live_station(station_view)?;
    let (mut publisher, mut originals) = regional_desktop_motion_fixture(&clock)?;
    let (sender, receiver) = publisher.regional_publication_channel()?;
    service.attach_development_regional_nowcast(receiver)?;

    // First revision is published normally.
    let first = publisher.update(&originals[..1], &clock)?;
    sender.offer_admitted(&publisher, &first)?;
    assert!(service.drive_lifecycle()?.is_some());

    // Second revision is admitted by the publisher near the end of its 30 s
    // lease, then the clock crosses its lease while in transit to the desktop.
    clock.advance(DurationNanos::from_nanos(29_950_000_000))?;
    let late = publisher.update(&originals[1..2], &clock)?;
    sender.offer_admitted(&publisher, &late)?;
    clock.advance(DurationNanos::from_nanos(100_000_000))?;
    // The desktop withholds the expired active cut without stopping the owner.
    assert!(service.poll_development_regional_nowcast()?.is_none());
    assert!(
        !service
            .live_station
            .as_ref()
            .and_then(|s| s.regional_nowcast.as_ref())
            .ok_or("regional nowcast owner")?
            .stopped
    );

    // Next fresh observation arrives; the producer withdraws the expired episode
    // and opens a fresh episode, and the desktop resumes immediately.
    let fresh_now = clock.now()?;
    let utc = fresh_now.utc.utc().unix_nanos();
    let fresh = &mut originals[1];
    fresh.revision = fresh.revision.next().ok_or("revision")?;
    fresh.created_utc = ProtocolTimestamp::from_utc(fresh_now.utc.utc());
    fresh.effective_utc = fresh.created_utc;
    fresh.expiry_utc = Some(ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
        utc + 30_000_000_000,
    )?));
    fresh.payload["available_at_utc"] = serde_json::to_value(fresh_now.utc.utc())?;
    fresh.payload["motion_processing_completed"] = serde_json::to_value(fresh_now)?;
    for measure in ["pga", "pgv"] {
        fresh.payload[measure]["valid_grid_start_utc"] =
            serde_json::to_value(UtcTimestamp::from_unix_nanos(utc - 20_000_000)?)?;
        fresh.payload[measure]["valid_grid_end_exclusive_utc"] =
            serde_json::to_value(fresh_now.utc.utc())?;
    }
    let resumed = publisher.update(std::slice::from_ref(fresh), &clock)?;
    assert_eq!(resumed.len(), 4);
    sender.offer_admitted(&publisher, &resumed)?;
    let delta = service.drive_lifecycle()?.ok_or("resumed nowcast delta")?;
    assert_eq!(
        delta
            .changes
            .iter()
            .filter(|c| c.product.lifecycle == Lifecycle::Active)
            .count(),
        2
    );
    assert!(
        !service
            .live_station
            .as_ref()
            .and_then(|s| s.regional_nowcast.as_ref())
            .ok_or("regional nowcast owner")?
            .stopped
    );
    Ok(())
}
