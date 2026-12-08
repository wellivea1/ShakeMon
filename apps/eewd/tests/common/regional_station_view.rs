//! Live regional station views presented by the existing backend product reader.

use super::*;
use eew_backend::{
    BackendService, ClockQuality, CommandOutcome, FeedHealth, LatencyBasis, LinkState, Reduction,
    Representation, ViewportRequest, WaveformViewport,
    live_station::{
        monitor,
        view::{Channel, Health, SCHEMA, View},
    },
    waveform::{GapSpan, LiveWaveformHistory},
};
use eew_core::Clock;
use eew_protocol::{
    BackendMode, COMMAND_SCHEMA, Command, CommandArguments, CommandStatus, CommandType, Limits,
    LineageKind, LineageReference, OpaqueId, PROTOCOL_VERSION, ProductKind, ProtocolTimestamp,
    Sha256Hex, WaveformRepresentation, WaveformViewportRequest,
};
use tokio::sync::oneshot;

#[path = "regional_scale.rs"]
mod regional_scale;

const WAVEFORM_SUPPORT_PRODUCT_ID: &str = "development.station.waveform-support";

async fn wait_for_view(
    receiver: &mut watch::Receiver<Arc<View>>,
    wanted: impl Fn(&View) -> bool,
) -> Result<Arc<View>, Box<dyn Error>> {
    Ok(
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            loop {
                let view = Arc::clone(&receiver.borrow_and_update());
                if wanted(&view) {
                    return Ok::<_, watch::error::RecvError>(view);
                }
                receiver.changed().await?;
            }
        })
        .await??,
    )
}

async fn two_sessions(
    listener: TcpListener,
    station: &'static str,
    drop_first: oneshot::Receiver<()>,
    send_successor: oneshot::Receiver<()>,
    mut stopped: watch::Receiver<bool>,
    successor: Option<Arc<tokio::sync::Notify>>,
) -> Result<(), PeerError> {
    let offset = if station == STATIONS[0] { 0 } else { 20 };
    let (mut first, _) = listener.accept().await?;
    let commands = negotiate(&mut first).await?;
    assert!(
        commands
            .iter()
            .any(|command| command.starts_with(&format!("STATION XF_{station}")))
    );
    first
        .write_all(&frame(station, "HHZ", 0, 1, offset).map_err(|error| error.to_string())?)
        .await?;
    drop_first.await?;
    drop(first);
    let (mut next, _) = listener.accept().await?;
    let commands = negotiate(&mut next).await?;
    assert!(
        commands.iter().any(|command| command.starts_with("DATA ")),
        "{commands:?}"
    );
    if let Some(successor) = successor {
        successor.notify_one();
    }
    send_successor.await?;
    next.write_all(&frame(station, "HHZ", 1, 2, offset + 10).map_err(|error| error.to_string())?)
        .await?;
    stopped.wait_for(|stopped| *stopped).await?;
    Ok(())
}

fn snapshot(service: &mut BackendService) -> Result<(Health, FeedHealth), Box<dyn Error>> {
    service.poll_development_live_station()?;
    let snapshot = service.snapshot();
    assert_eq!(snapshot.mode, BackendMode::LiveShadow);
    let station = snapshot
        .products
        .iter()
        .find(|p| p.payload_schema_version == SCHEMA)
        .ok_or("missing station health product")?;
    let feed = snapshot
        .products
        .iter()
        .find(|p| p.product_kind == ProductKind::FeedHealth)
        .ok_or("missing feed health product")?;
    Ok((
        serde_json::from_value(station.payload.clone())?,
        serde_json::from_value(feed.payload.clone())?,
    ))
}

pub(super) fn backend(
    clock: Arc<dyn Clock>,
    receiver: watch::Receiver<Arc<View>>,
    history: LiveWaveformHistory,
    sites: Option<eew_backend::site::SiteRegistry>,
) -> Result<BackendService, Box<dyn Error>> {
    let mut service = if let Some(sites) = sites {
        backend_with_sites(clock, sites)?
    } else {
        empty_backend(clock)?
    };
    service.attach_development_live_station_with_waveforms(receiver, history)?;
    Ok(service)
}

fn empty_backend(clock: Arc<dyn Clock>) -> Result<BackendService, Box<dyn Error>> {
    backend_with_sites(clock, eew_backend::site::SiteRegistry::ephemeral(32)?)
}

fn backend_with_sites(
    clock: Arc<dyn Clock>,
    sites: eew_backend::site::SiteRegistry,
) -> Result<BackendService, Box<dyn Error>> {
    Ok(
        BackendService::new_with_site_registry_and_publication_clock(
            "fixture.regional-view",
            "fixture.regional-view.epoch",
            producer()?,
            ProtocolTimestamp::from_utc(clock.now()?.utc.utc()),
            Limits {
                maximum_message_bytes: 16_777_216,
                maximum_snapshot_products: 256,
                maximum_delta_changes: 256,
                maximum_waveform_viewport_samples: 8192,
                journal_capacity: 256,
                maximum_monitored_sites: 32,
            },
            sites,
            clock,
        )?,
    )
}

#[tokio::test]
async fn localhost_regional_monitor_relays_original_direct_motion_without_source()
-> Result<(), Box<dyn Error>> {
    use eew_core::ManualClock;
    use eew_domain::{DurationNanos, MonotonicTimestamp};
    use eew_products::direct_motion::{DirectMotionNowcast, LIVE_SCHEMA, MotionMeasure};
    use std::time::Duration;

    let root = TempDir::new()?;
    let peer = TcpListener::bind("127.0.0.1:0").await?;
    let port = peer.local_addr()?.port();
    let station = STATIONS[0];
    let path = pooled_descriptor(
        root.path(),
        port,
        port,
        &STATIONS[..2],
        &metadata("2000", "Authored direct-motion station view"),
    )?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["stations"]
        .as_array_mut()
        .ok_or("stations")?
        .truncate(1);
    config["connections"]
        .as_array_mut()
        .ok_or("connections")?
        .truncate(1);
    config["verified_station_assembly"] = json!({
        "maximum_wait_nanos": 2_000_000_000_u64,
        "release": "complete_triplet_or_deadline",
        "triplets": [CHANNELS.map(|channel| format!("FDSN:XF_{station}_00_H_H_{}", &channel[2..]))],
    });
    let original = root.path().join("motion.json");
    let bytes = serde_json::to_vec(&json!({
        "grid": {"grid_id":"authored-local-motion","crs":"EPSG:4326","rows":3,"columns":3,
            "min_latitude_deg":33.75,"max_latitude_deg":34.25,
            "min_longitude_deg":-118.25,"max_longitude_deg":-117.75},
        "radius_km":20.0,"extrapolation_radius_km":12.0,"decay_exponent":1.0,
        "maximum_data_age_nanos":60_000_000_000_u64,
    }))?;
    fs::write(&original, &bytes)?;
    config["verified_direct_motion"] = json!({
        "path":original,"sha256":format!("{:x}",Sha256::digest(&bytes)),
        "authority":"authored.regional.local-motion","maximum_cell_comparisons":100_000,
    });
    fs::write(&path, serde_json::to_vec(&config)?)?;
    for (old, new) in [
        ("max_records = 18", "max_records = 60"),
        ("max_file_count = 64", "max_file_count = 256"),
        ("max_duration_millis = 5000", "max_duration_millis = 30000"),
        ("frame_timeout_ms = 5000", "frame_timeout_ms = 15000"),
    ] {
        replace_profile_limits(&path, old, new)?;
    }
    let journal = root.path().join("runs/a/regional.jsonl");
    let packets = frames(&[station], 12)?;
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_484_006_425_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    ));
    let (release, released) = oneshot::channel();
    let peer_clock = clock.clone();
    let peer = tokio::spawn(async move {
        let (mut stream, _) = peer.accept().await?;
        negotiate(&mut stream).await?;
        let mut progress = StationDeliveryProgress::default();
        for (second, triplet) in packets.chunks_exact(CHANNELS.len()).enumerate() {
            peer_clock.advance(DurationNanos::from_nanos(250_000_000))?;
            for packet in triplet {
                stream.write_all(packet).await?;
            }
            progress
                .wait(&journal, (second + 1) * CHANNELS.len())
                .await?;
        }
        released.await?;
        stream.shutdown().await?;
        Ok::<_, PeerError>(())
    });
    let (request, ready) = eewd::development_regional::StationViewRequest::monitor();
    let (request, source_ready) = request.with_regional_source();
    let (request, nowcast_ready) = request.with_regional_nowcast();
    let (stop, shutdown) = watch::channel(false);
    let run = {
        let clock = clock.clone();
        let context = ConfigValidationContext::new(None, root.path().to_owned());
        let producer = producer()?;
        tokio::spawn(async move {
            eewd::development_regional::run_with_admission(
                &path,
                &context,
                producer,
                clock,
                shutdown,
                eewd::development_regional::RegionalRunOptions {
                    working_retirement: true,
                    station_motion: true,
                    ..Default::default()
                },
                eewd::development_regional::RegionalRunAdmission {
                    station_view: Some(request),
                    ..Default::default()
                },
            )
            .await
        })
    };
    let is_direct = |p: &eew_protocol::ProductEnvelope| {
        p.payload_schema_version == LIVE_SCHEMA && p.lifecycle.is_current()
    };
    let active = tokio::time::timeout(Duration::from_secs(16), async {
        let mut service = empty_backend(clock)?;
        service.attach_development_regional_station_monitor(ready.await?)?;
        assert!(source_ready.await?.is_none());
        service.attach_development_regional_nowcast(
            nowcast_ready
                .await?
                .ok_or("configured direct-motion owner")?,
        )?;
        loop {
            service.drive_lifecycle()?;
            let products = service.snapshot().products;
            let fields = products.iter().filter(|p| is_direct(p)).collect::<Vec<_>>();
            if fields.len() == 2 {
                let supported = fields
                    .iter()
                    .map(|p| serde_json::from_value::<DirectMotionNowcast>(p.payload.clone()))
                    .collect::<Result<Vec<_>, _>>()?;
                if [MotionMeasure::Pga, MotionMeasure::Pgv]
                    .iter()
                    .all(|measure| {
                        supported.iter().any(|field| {
                            field.measure == *measure
                                && field.cells.iter().any(|cell| cell.value_si.is_some())
                                && field.cells.iter().any(|cell| cell.value_si.is_none())
                        })
                    })
                {
                    let active = fields.into_iter().cloned().collect::<Vec<_>>();
                    release
                        .send(())
                        .map_err(|()| "loopback peer already ended")?;
                    loop {
                        service.drive_lifecycle()?;
                        if !service.snapshot().products.iter().any(is_direct) {
                            return Ok::<_, Box<dyn Error>>(active);
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    stop.send_replace(true);
    let active = active??;
    peer.await?.map_err(|error| error.to_string())?;
    let result = run.await??;
    let direct = &result["verified_direct_motion"];
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert_eq!(direct["journal_terminal_state"], "closed", "{direct:#}");
    let rows = journal_rows(
        &root.path().join("runs/a/regional-direct-motion.jsonl"),
        &direct["journal"],
        Some(8 * 1024 * 1024),
    )?;
    for original in active {
        let wire = serde_json::to_value(&original)?;
        assert!(
            rows.iter()
                .filter_map(|row| row["products"].as_array())
                .flatten()
                .any(|p| *p == wire)
        );
    }
    Ok(())
}

fn check_original_receipts(
    root: &Path,
    run: &str,
    observations: &[(&Channel, &PublishedViewport)],
) -> Result<(), Box<dyn Error>> {
    let storage = FilesystemCaptureStorage::new(root.join("runs").join(run).join("raw"))?;
    let captures = verify_capture_directory(&storage)?;
    assert_eq!(captures.len(), observations.len());
    for (channel, published) in observations {
        let capture = captures
            .iter()
            .find(|capture| capture.receipt().record_id == channel.capture_record_id)
            .ok_or("published channel needs a verified original")?;
        let metadata = capture.record().metadata();
        assert_eq!(capture.receipt().payload_sha256, channel.payload_sha256);
        assert_eq!(
            metadata.identity().session().as_str(),
            channel.transport_session
        );
        assert_eq!(metadata.arrival_monotonic(), channel.receipt_monotonic);
        assert_eq!(metadata.arrival_utc(), channel.receipt_utc);
        let [lineage] = published.lineage.as_slice() else {
            return Err("one authored interval needs one verified capture lineage".into());
        };
        assert_eq!(lineage.kind, LineageKind::CaptureSegment);
        assert_eq!(lineage.id.as_str(), capture.receipt().record_id);
        assert_eq!(
            lineage.sha256,
            Some(Sha256Hex::parse(&capture.receipt().chunk_id)?)
        );
        let record = decode_original(capture.record().payload())?;
        let eew_ingest::MiniSeedSamples::Integer(counts) = record.samples() else {
            return Err("expected original authored integer counts".into());
        };
        let originals: Vec<_> = counts.iter().copied().map(f64::from).collect();
        let viewport = &published.viewport;
        let first_sample = record.start_time_utc().unix_nanos();
        let next_sample = record.expected_next_sample_time_utc().unix_nanos();
        let period = (next_sample - first_sample) / i64::try_from(counts.len())?;
        assert_eq!(viewport.canonical_source, channel.canonical_source);
        assert_eq!(viewport.samples, originals);
        assert_eq!(viewport.returned_start_unix_nanos, first_sample);
        assert_eq!(viewport.requested_end_exclusive_unix_nanos, next_sample);
        // The returned interval includes the last sample instant.
        assert_eq!(
            viewport.returned_end_exclusive_unix_nanos,
            next_sample - period + 1
        );
        assert_eq!(viewport.reduction, Reduction::ExactSamples);
        assert_eq!(viewport.units.as_deref(), Some("counts"));
        assert!(viewport.gaps.is_empty());
    }
    Ok(())
}

fn decode_original(payload: &[u8]) -> Result<eew_ingest::AdmittedMiniSeedRecord, Box<dyn Error>> {
    let frame = eew_ingest::parse_exact_frame(
        eew_ingest::SeedLinkProtocol::V4,
        payload,
        eew_ingest::FrameLimits::default(),
    )?;
    Ok(eew_ingest::admit_miniseed(
        frame.payload(),
        eew_ingest::MiniSeedLimits::default(),
    )?)
}

fn check_unselected_capture(
    root: &Path,
    service: &mut BackendService,
) -> Result<(), Box<dyn Error>> {
    let storage = FilesystemCaptureStorage::new(root.join("runs/b/raw"))?;
    let captures = verify_capture_directory(&storage)?;
    let capture = captures.first().ok_or("expected an unrelated original")?;
    let original = decode_original(capture.record().payload())?;
    assert_eq!(original.source().station(), STATIONS[1]);
    let other = ViewportRequest {
        canonical_source: original.source().source().canonical().to_owned(),
        representation: Representation::RawCounts,
        start_utc: original.start_time_utc(),
        end_exclusive_utc: original.expected_next_sample_time_utc(),
        maximum_points: 256,
        display_filter: None,
    };
    let refused = viewport_command(service, other, "other")?;
    assert_eq!(refused.result.status, CommandStatus::Rejected);
    assert!(
        refused
            .result
            .error
            .is_some_and(|error| error.message.contains("does not carry"))
    );
    Ok(())
}

fn viewport_command(
    service: &mut BackendService,
    request: ViewportRequest,
    label: &str,
) -> Result<CommandOutcome, Box<dyn Error>> {
    let snapshot = service.snapshot();
    Ok(service.handle(&Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: OpaqueId::new("message_id", format!("message.fixture.{label}"))?,
        command_id: OpaqueId::new("command_id", format!("command.fixture.{label}"))?,
        generated_utc: snapshot.generated_utc,
        client_instance_id: OpaqueId::new("client_instance_id", "console.fixture")?,
        expected_service_instance_id: snapshot.service_instance_id,
        expected_stream_epoch: snapshot.stream_epoch,
        command_type: CommandType::RequestWaveformViewport,
        arguments: CommandArguments {
            viewport: Some(WaveformViewportRequest {
                request_id: OpaqueId::new("request_id", format!("request.fixture.{label}"))?,
                canonical_source: request.canonical_source,
                representation: WaveformRepresentation::RawCounts,
                start_utc: ProtocolTimestamp::from_utc(request.start_utc),
                end_utc: ProtocolTimestamp::from_utc(request.end_exclusive_utc),
                maximum_points: request.maximum_points,
                display_filter: None,
            }),
            ..CommandArguments::default()
        },
    })?)
}

#[derive(Debug, PartialEq)]
struct PublishedViewport {
    viewport: WaveformViewport,
    lineage: Vec<LineageReference>,
}

fn request_viewport(
    service: &mut BackendService,
    channel: &Channel,
    label: &str,
) -> Result<PublishedViewport, Box<dyn Error>> {
    request_viewport_range(service, viewport_for(channel), label)
}

fn request_viewport_range(
    service: &mut BackendService,
    request: ViewportRequest,
    label: &str,
) -> Result<PublishedViewport, Box<dyn Error>> {
    let outcome = viewport_command(service, request, label)?;
    assert_eq!(
        outcome.result.status,
        CommandStatus::Completed,
        "{:?}",
        outcome.result.error
    );
    let is_viewport = |product: &eew_protocol::ProductEnvelope| {
        product.product_kind == ProductKind::WaveformViewport
    };
    let product = outcome
        .snapshot
        .and_then(|snapshot| snapshot.products.into_iter().find(is_viewport))
        .or_else(|| {
            outcome
                .delta?
                .changes
                .into_iter()
                .map(|change| change.product)
                .find(is_viewport)
        })
        .ok_or("viewport command did not answer with a raw-count product")?;
    Ok(PublishedViewport {
        viewport: serde_json::from_value(product.payload)?,
        lineage: product.lineage,
    })
}

fn viewport_for(channel: &Channel) -> ViewportRequest {
    ViewportRequest {
        canonical_source: channel.canonical_source.clone(),
        representation: Representation::RawCounts,
        start_utc: channel.sample_start_utc,
        end_exclusive_utc: channel.sample_end_utc,
        maximum_points: 256,
        display_filter: None,
    }
}

#[tokio::test]
async fn localhost_regional_station_view_uses_only_its_selected_transport_and_receipts()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let a = TcpListener::bind(("127.0.0.1", 0)).await?;
    let b = TcpListener::bind(("127.0.0.1", 0)).await?;
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        &STATIONS[..2],
        &metadata("2000", "Authored station view"),
    )?;
    let clock = Arc::new(SystemClock::new());
    let (stop, stopped) = watch::channel(false);
    let (drop_a, dropped_a) = oneshot::channel();
    let (drop_b, dropped_b) = oneshot::channel();
    let (send_a, sending_a) = oneshot::channel();
    let (send_b, sending_b) = oneshot::channel();
    let b_reconnected = Arc::new(tokio::sync::Notify::new());
    let peer_a = tokio::spawn(two_sessions(
        a,
        STATIONS[0],
        dropped_a,
        sending_a,
        stopped.clone(),
        None,
    ));
    let peer_b = tokio::spawn(two_sessions(
        b,
        STATIONS[1],
        dropped_b,
        sending_b,
        stopped.clone(),
        Some(b_reconnected.clone()),
    ));
    let (request, ready) = eewd::development_regional::StationViewRequest::new(
        eew_ingest::SeedLinkStationKey::new("XF", STATIONS[0])?,
    );
    let history = LiveWaveformHistory::default();
    let (request, source_ready) = request
        .with_waveforms(history.clone())
        .with_regional_source();
    let (request, nowcast_ready) = request.with_regional_nowcast();
    let context = ConfigValidationContext::new(None, root.path().to_owned());
    let run_producer = producer()?;
    let run_clock = clock.clone();
    let run = tokio::spawn(async move {
        eewd::development_regional::run_with_admission(
            &path,
            &context,
            run_producer,
            run_clock,
            stopped,
            Default::default(),
            eewd::development_regional::RegionalRunAdmission {
                station_view: Some(request),
                ..Default::default()
            },
        )
        .await
    });
    let mut receiver = tokio::time::timeout(std::time::Duration::from_secs(8), ready).await??;
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(8), source_ready)
            .await??
            .is_none()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(8), nowcast_ready)
            .await??
            .is_none()
    );
    let mut service = backend(clock, receiver.clone(), history, None)?;
    assert!(
        service
            .capabilities()
            .commands
            .contains(&CommandType::RequestWaveformViewport)
    );
    assert!(
        !service
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|schema| schema == monitor::SCHEMA)
    );
    wait_for_view(&mut receiver, |view| !view.health.channels.is_empty()).await?;
    let (first_health, first_feed) = snapshot(&mut service)?;
    assert_eq!(first_health.configured_sources.len(), 3);
    assert!(
        first_health
            .configured_sources
            .iter()
            .all(|source| source.starts_with(&format!("FDSN:XF_{}_", STATIONS[0])))
    );
    let [first] = first_health.channels.as_slice() else {
        return Err("selected route did not publish exactly one authored channel".into());
    };
    assert_eq!(first_health.processing.records_consumed, 1);
    assert_eq!(first_feed.stations.delivering, 1);
    assert_eq!(
        first_feed.newest_data_utc,
        Some(ProtocolTimestamp::from_utc(first.sample_end_utc).render()?)
    );
    assert!(first.receipt_monotonic <= first_health.observed.monotonic);
    let first_trace = request_viewport(&mut service, first, "initial")?;

    drop_b
        .send(())
        .map_err(|()| "unrelated first peer closed")?;
    tokio::time::timeout(std::time::Duration::from_secs(4), b_reconnected.notified()).await?;
    send_b.send(()).map_err(|()| "unrelated successor closed")?;
    let (unaffected, still_active) = snapshot(&mut service)?;
    assert_eq!(unaffected.known_loss_events, 0);
    assert_eq!(unaffected.channels, first_health.channels);
    assert_eq!(still_active.stations.delivering, 1);
    drop_a.send(()).map_err(|()| "selected first peer closed")?;
    wait_for_view(&mut receiver, |view| {
        view.health.known_loss_events == 1
            && view
                .active_transport_session
                .as_deref()
                .is_some_and(|id| id != first.transport_session)
    })
    .await?;
    let (reconnected, waiting) = snapshot(&mut service)?;
    assert_eq!(waiting.link_state, LinkState::Connected);
    assert_eq!(waiting.stations.delivering, 0);
    assert_eq!(waiting.newest_data_utc, first_feed.newest_data_utc);
    assert_eq!(reconnected.channels, first_health.channels);
    assert_eq!(
        request_viewport(&mut service, first, "retained")?,
        first_trace
    );
    send_a.send(()).map_err(|()| "selected successor closed")?;
    wait_for_view(&mut receiver, |view| {
        view.health.channels[0].transport_session != first.transport_session
    })
    .await?;
    let (active, feed) = snapshot(&mut service)?;
    assert_eq!(feed.stations.delivering, 1);
    assert_eq!(feed.clock_quality, ClockQuality::HostUnqualified);
    assert_eq!(feed.latency_basis, LatencyBasis::Unavailable);
    assert!(!feed.warning_capability);
    assert_eq!(active.known_loss_events, 1);
    assert!(!active.data_age_qualified);
    assert!(!active.warning_capability);
    assert_ne!(
        active.channels[0].capture_record_id,
        first.capture_record_id
    );
    let latest_trace = request_viewport(&mut service, &active.channels[0], "fresh")?;
    assert_ne!(latest_trace.viewport.samples, first_trace.viewport.samples);

    stop.send_replace(true);
    let result = run.await??;
    assert_eq!(result["status"], "stopped");
    peer_a.await?.map_err(|error| error.to_string())?;
    peer_b.await?.map_err(|error| error.to_string())?;
    let (final_health, final_feed) = snapshot(&mut service)?;
    assert!(final_health.finished);
    assert_eq!(final_health.channels, active.channels);
    assert_eq!(final_feed.link_state, LinkState::Lost);
    assert_eq!(final_feed.stations.delivering, 0);
    check_original_receipts(
        root.path(),
        "a",
        &[(first, &first_trace), (&active.channels[0], &latest_trace)],
    )?;
    check_unselected_capture(root.path(), &mut service)?;
    Ok(())
}

fn monitor_cut(service: &mut BackendService) -> Result<monitor::Monitor, Box<dyn Error>> {
    service.poll_development_live_station()?;
    let cut = service.snapshot();
    assert_eq!(cut.mode, BackendMode::LiveShadow);
    let product = cut
        .products
        .iter()
        .find(|product| {
            product.product_kind == ProductKind::StationState
                && product.product_id.as_str() == monitor::PRODUCT_ID
        })
        .ok_or("missing regional monitor")?;
    assert_eq!(product.payload_schema_version, monitor::SCHEMA);
    let monitor: monitor::Monitor = serde_json::from_value(product.payload.clone())?;
    monitor.validate()?;
    Ok(monitor)
}

fn retained_waveform_support(
    service: &mut BackendService,
    source: &str,
) -> Result<(u64, UtcTimestamp), Box<dyn Error>> {
    const SCHEMA: &str = "eew.product.live-waveform-support/1";
    let snapshot = service.snapshot();
    let product = snapshot
        .products
        .iter()
        .find(|product| product.product_id.as_str() == WAVEFORM_SUPPORT_PRODUCT_ID)
        .ok_or("missing live waveform support")?;
    assert_eq!(product.product_kind, ProductKind::StationState);
    assert_eq!(product.payload_schema_version, SCHEMA);
    assert_eq!(product.payload["schema_version"], SCHEMA);
    let channel = product.payload["channels"]
        .as_array()
        .and_then(|channels| {
            channels
                .iter()
                .find(|channel| channel["canonical_source"] == source)
        })
        .ok_or("missing retained waveform channel")?;
    Ok((
        channel["retained_revision"]
            .as_u64()
            .ok_or("missing retained waveform revision")?,
        serde_json::from_value(channel["end_exclusive_utc"].clone())?,
    ))
}

async fn wait_for_sample_end(
    receiver: &mut watch::Receiver<Arc<View>>,
    end_utc: UtcTimestamp,
) -> Result<(), Box<dyn Error>> {
    wait_for_view(receiver, |view| {
        view.health
            .channels
            .first()
            .is_some_and(|channel| channel.sample_end_utc == end_utc)
    })
    .await?;
    Ok(())
}

fn original_timed_counts(
    record: &eew_ingest::AdmittedMiniSeedRecord,
) -> Result<Vec<(i64, f64)>, Box<dyn Error>> {
    let eew_ingest::MiniSeedSamples::Integer(counts) = record.samples() else {
        return Err("expected original authored integer counts".into());
    };
    let start = record.start_time_utc().unix_nanos();
    let period = (record.expected_next_sample_time_utc().unix_nanos() - start)
        / i64::try_from(counts.len())?;
    Ok((start..)
        .step_by(usize::try_from(period)?)
        .zip(counts.iter().copied().map(f64::from))
        .collect())
}

#[tokio::test]
async fn localhost_regional_monitor_fills_a_late_waveform_gap_at_the_retained_frontier()
-> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    let root = TempDir::new()?;
    let a = TcpListener::bind(("127.0.0.1", 0)).await?;
    let b = TcpListener::bind(("127.0.0.1", 0)).await?;
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        &STATIONS[..2],
        &metadata("2000", "Authored late waveform gap"),
    )?;
    replace_profile_limits(
        &path,
        "max_duration_millis = 5000",
        "max_duration_millis = 20000",
    )?;
    replace_profile_limits(&path, "frame_timeout_ms = 5000", "frame_timeout_ms = 15000")?;
    let station = STATIONS[1];
    let early = frame(station, "HHZ", 0, 1, 10)?;
    let newer = frame(station, "HHZ", 2, 2, 30)?;
    let late = frame(station, "HHZ", 1, 3, 20)?;
    let early_original = decode_original(&early)?;
    let newer_original = decode_original(&newer)?;
    let late_original = decode_original(&late)?;

    let clock = Arc::new(SystemClock::new());
    let (stop, stopped) = watch::channel(false);
    let (request, ready) = eewd::development_regional::StationViewRequest::monitor();
    let run_clock = clock.clone();
    let context = ConfigValidationContext::new(None, root.path().to_owned());
    let producer = producer()?;
    let run = tokio::spawn(async move {
        eewd::development_regional::run_with_admission(
            &path,
            &context,
            producer,
            run_clock,
            stopped,
            Default::default(),
            eewd::development_regional::RegionalRunAdmission {
                station_view: Some(request),
                ..Default::default()
            },
        )
        .await
    });
    let connect = async |listener: TcpListener| -> Result<_, Box<dyn Error>> {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream)
            .await
            .map_err(|error| error.to_string())?;
        Ok(stream)
    };
    let (subscriptions, _primary_peer, mut peer) =
        tokio::time::timeout(Duration::from_secs(8), async {
            tokio::try_join!(async { Ok(ready.await?) }, connect(a), connect(b))
        })
        .await??;
    let mut receiver = subscriptions
        .iter()
        .find(|subscription| subscription.station.station() == station)
        .ok_or("missing secondary station subscription")?
        .receiver
        .clone();
    let mut service = empty_backend(clock)?;
    service.attach_development_regional_station_monitor(subscriptions)?;

    peer.write_all(&early).await?;
    peer.write_all(&newer).await?;
    let end_exclusive_utc = newer_original.expected_next_sample_time_utc();
    wait_for_sample_end(&mut receiver, end_exclusive_utc).await?;
    let before = monitor_cut(&mut service)?;
    let newer_channel = &before.stations[1].health.channels[0];
    assert_eq!(
        newer_channel.canonical_source,
        newer_original.source().source().canonical()
    );
    let (initial_revision, initial_frontier) =
        retained_waveform_support(&mut service, &newer_channel.canonical_source)?;
    assert_eq!(initial_frontier, newer_channel.sample_end_utc);
    let request = ViewportRequest {
        canonical_source: newer_channel.canonical_source.clone(),
        representation: Representation::RawCounts,
        start_utc: early_original.start_time_utc(),
        end_exclusive_utc,
        maximum_points: 300,
        display_filter: None,
    };
    let gapped = request_viewport_range(&mut service, request.clone(), "gapped")?;

    peer.write_all(&late).await?;
    wait_for_sample_end(&mut receiver, late_original.expected_next_sample_time_utc()).await?;
    let delta = service
        .poll_development_live_station()?
        .ok_or("late record must publish a new station cut")?;
    assert!(
        delta
            .changes
            .iter()
            .any(|change| { change.product.product_id.as_str() == WAVEFORM_SUPPORT_PRODUCT_ID })
    );
    let after = monitor_cut(&mut service)?;
    let late_channel = &after.stations[1].health.channels[0];
    assert!(!after.stations[1].health.warning_capability);
    assert_eq!(
        late_channel.canonical_source,
        newer_channel.canonical_source
    );
    assert!(late_channel.receipt_monotonic > newer_channel.receipt_monotonic);
    assert!(late_channel.sample_end_utc < newer_channel.sample_end_utc);
    assert_eq!(
        late_channel.transport_session,
        newer_channel.transport_session
    );
    let (after_revision, after_frontier) =
        retained_waveform_support(&mut service, &late_channel.canonical_source)?;
    assert!(after_revision > initial_revision);
    assert_eq!(after_frontier, initial_frontier);
    let filled = request_viewport_range(&mut service, request.clone(), "filled")?;

    stop.send_replace(true);
    assert_eq!(run.await??["status"], "stopped");

    let early_counts = original_timed_counts(&early_original)?;
    let newer_counts = original_timed_counts(&newer_original)?;
    let late_counts = original_timed_counts(&late_original)?;
    assert_eq!(gapped.viewport.reduction, Reduction::MinMaxEnvelope);
    assert_eq!(gapped.viewport.input_sample_count, 200);
    assert_eq!(
        gapped.viewport.gaps,
        [GapSpan {
            start_unix_nanos: early_original.expected_next_sample_time_utc().unix_nanos(),
            end_exclusive_unix_nanos: newer_original.start_time_utc().unix_nanos(),
        }]
    );
    let columns = gapped.viewport.columns.iter().map(|column| {
        assert_eq!(column.sample_count, 1);
        assert_eq!(column.minimum, column.maximum);
        (column.start_unix_nanos, column.minimum)
    });
    assert!(
        columns.eq(early_counts.iter().chain(&newer_counts).copied()),
        "gapped envelope changed original counts or sample times"
    );
    assert_eq!(filled.viewport.reduction, Reduction::ExactSamples);
    assert_eq!(filled.viewport.input_sample_count, 300);
    assert!(filled.viewport.gaps.is_empty());
    let filled_counts = (filled.viewport.returned_start_unix_nanos..)
        .step_by(10_000_000)
        .zip(filled.viewport.samples.iter().copied());
    assert!(
        filled_counts.eq(early_counts
            .into_iter()
            .chain(late_counts)
            .chain(newer_counts)),
        "gap fill changed original counts or sample times"
    );
    for trace in [&gapped.viewport, &filled.viewport] {
        assert_eq!(trace.canonical_source, request.canonical_source);
        assert_eq!(trace.units.as_deref(), Some("counts"));
        assert_eq!(trace.sample_rate_hz, 100.0);
        assert_eq!(
            trace.requested_start_unix_nanos,
            request.start_utc.unix_nanos()
        );
        assert_eq!(
            trace.requested_end_exclusive_unix_nanos,
            after_frontier.unix_nanos()
        );
        assert_eq!(
            trace.returned_end_exclusive_unix_nanos,
            after_frontier.unix_nanos() - 10_000_000 + 1
        );
    }

    let storage = FilesystemCaptureStorage::new(root.path().join("runs/b/raw"))?;
    let captures = verify_capture_directory(&storage)?;
    assert_eq!(captures.len(), 3);
    assert_eq!(gapped.lineage.len(), 2);
    assert_eq!(filled.lineage.len(), 3);
    for (packet, channel) in [
        (&early, None),
        (&newer, Some(newer_channel)),
        (&late, Some(late_channel)),
    ] {
        let original = captures
            .iter()
            .find(|capture| capture.record().payload() == packet.as_slice())
            .ok_or("missing byte-exact authored capture")?;
        let receipt = original.receipt();
        let lineage = LineageReference {
            kind: LineageKind::CaptureSegment,
            id: OpaqueId::new("capture_record_id", &receipt.record_id)?,
            sha256: Some(Sha256Hex::parse(&receipt.chunk_id)?),
        };
        assert!(filled.lineage.contains(&lineage));
        assert_eq!(gapped.lineage.contains(&lineage), packet != &late);
        if let Some(channel) = channel {
            let metadata = original.record().metadata();
            assert_eq!(channel.capture_record_id, receipt.record_id);
            assert_eq!(channel.payload_sha256, receipt.payload_sha256);
            assert_eq!(channel.receipt_monotonic, metadata.arrival_monotonic());
            assert_eq!(channel.receipt_utc, metadata.arrival_utc());
        }
    }
    Ok(())
}

async fn station_batch(
    stream: &mut tokio::net::TcpStream,
    stations: &[&str],
    second: u8,
) -> Result<(), PeerError> {
    let commands = negotiate(stream).await?;
    for (index, station) in stations.iter().enumerate() {
        assert!(
            commands
                .iter()
                .any(|command| command.starts_with(&format!("STATION XF_{station}")))
        );
        let offset = i32::try_from(index).map_err(|error| error.to_string())? * 20;
        stream
            .write_all(
                &frame(station, "HHZ", second, u64::from(second) + 1, offset)
                    .map_err(|error| error.to_string())?,
            )
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn localhost_regional_monitor_and_peers_wait_for_the_full_initial_checkpoint()
-> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    let root = TempDir::new()?;
    let a = TcpListener::bind(("127.0.0.1", 0)).await?;
    let b = TcpListener::bind(("127.0.0.1", 0)).await?;
    let stations = &STATIONS[..2];
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        stations,
        &metadata("2000", "Authored regional checkpoint readiness"),
    )?;
    let (request, ready) = eewd::development_regional::StationViewRequest::monitor();
    let (stop, stopped) = watch::channel(false);
    let context = ConfigValidationContext::new(None, root.path().to_owned());
    let run_producer = producer()?;
    let run = tokio::spawn(async move {
        eewd::development_regional::run_with_admission(
            &path,
            &context,
            run_producer,
            Arc::new(SystemClock::new()),
            stopped,
            eewd::development_regional::RegionalRunOptions {
                working_retirement: true,
                checkpoint: true,
                ..Default::default()
            },
            eewd::development_regional::RegionalRunAdmission {
                station_view: Some(request),
                ..Default::default()
            },
        )
        .await
    });
    let checkpoint = root.path().join("runs/a/checkpoint.json");
    let observe_peer = |listener: TcpListener| {
        let checkpoint = &checkpoint;
        async move {
            let (mut stream, _) = listener.accept().await?;
            let bytes = fs::read(checkpoint)?;
            negotiate(&mut stream)
                .await
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            Ok::<_, anyhow::Error>((stream, bytes))
        }
    };
    let observe_monitor = async {
        let subscriptions = ready.await?;
        Ok::<_, anyhow::Error>((subscriptions, fs::read(&checkpoint)?))
    };
    let observations = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::try_join!(observe_monitor, observe_peer(a), observe_peer(b))
    })
    .await;
    stop.send_replace(true);
    let result = run.await??;
    let ((subscriptions, monitor_pin), (_a, a_pin), (_b, b_pin)) = observations??;
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert_eq!(
        subscriptions
            .iter()
            .map(|subscription| subscription.station.station())
            .collect::<Vec<_>>(),
        stations
    );
    for bytes in [monitor_pin, a_pin, b_pin] {
        let checkpoint: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(checkpoint["state"], "confirmed_native_progress");
        let rows = checkpoint["stations"]
            .as_array()
            .ok_or("checkpoint roster")?;
        assert_eq!(rows.len(), stations.len());
        for (row, station) in rows.iter().zip(stations) {
            assert_eq!(row["network"], "XF");
            assert_eq!(row["station"], *station);
        }
    }
    Ok(())
}

#[tokio::test]
async fn localhost_regional_monitor_covers_multiplexed_stations_and_scopes_loss_and_waveforms()
-> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    let root = TempDir::new()?;
    let a = TcpListener::bind(("127.0.0.1", 0)).await?;
    let b = TcpListener::bind(("127.0.0.1", 0)).await?;
    let stations = &STATIONS[..4];
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        stations,
        &metadata("2000", "Authored regional monitor"),
    )?;
    let (start, started) = watch::channel(false);
    let (stop, stopped) = watch::channel(false);
    let (down_a, dropped_a) = oneshot::channel();
    let (reopen_a, reopening_a) = oneshot::channel();
    let (send_a, sending_a) = oneshot::channel();
    let mut a_started = started.clone();
    let mut a_stopped = stopped.clone();
    let mut b_started = started;
    let mut b_stopped = stopped.clone();
    let peer_a = tokio::spawn(async move {
        a_started.wait_for(|started| *started).await?;
        let (mut first, _) = a.accept().await?;
        station_batch(&mut first, &STATIONS[..2], 0).await?;
        dropped_a.await?;
        drop(first);
        reopening_a.await?;
        let (mut successor, _) = a.accept().await?;
        let commands = negotiate(&mut successor).await?;
        assert_eq!(
            commands
                .iter()
                .filter(|command| command.starts_with("DATA "))
                .count(),
            2
        );
        sending_a.await?;
        for (index, station) in STATIONS[..2].iter().enumerate() {
            let offset = i32::try_from(index).map_err(|error| error.to_string())? * 20 + 10;
            successor
                .write_all(&frame(station, "HHZ", 1, 2, offset).map_err(|error| error.to_string())?)
                .await?;
        }
        a_stopped.wait_for(|stopped| *stopped).await?;
        Ok::<(), PeerError>(())
    });
    let peer_b = tokio::spawn(async move {
        b_started.wait_for(|started| *started).await?;
        let (mut first, _) = b.accept().await?;
        station_batch(&mut first, &STATIONS[2..4], 0).await?;
        b_stopped.wait_for(|stopped| *stopped).await?;
        Ok::<(), PeerError>(())
    });
    let clock = Arc::new(SystemClock::new());
    let (request, ready) = eewd::development_regional::StationViewRequest::monitor();
    let context = ConfigValidationContext::new(None, root.path().to_owned());
    let run_clock = clock.clone();
    let run_producer = producer()?;
    let run = tokio::spawn(async move {
        eewd::development_regional::run_with_admission(
            &path,
            &context,
            run_producer,
            run_clock,
            stopped,
            Default::default(),
            eewd::development_regional::RegionalRunAdmission {
                station_view: Some(request),
                ..Default::default()
            },
        )
        .await
    });
    let subscriptions = tokio::time::timeout(Duration::from_secs(8), ready).await??;
    let mut receivers: Vec<_> = subscriptions
        .iter()
        .map(|subscription| subscription.receiver.clone())
        .collect();
    let mut service = empty_backend(clock)?;
    service.attach_development_regional_station_monitor(subscriptions)?;
    assert!(
        service
            .capabilities()
            .commands
            .contains(&CommandType::RequestWaveformViewport)
    );
    assert!(
        service
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|schema| schema == monitor::SCHEMA)
    );
    let unobserved = monitor_cut(&mut service)?;
    assert_eq!(
        unobserved
            .stations
            .iter()
            .map(|s| s.station.as_str())
            .collect::<Vec<_>>(),
        stations
    );
    for station in &unobserved.stations {
        assert_eq!(station.network, "XF");
        assert_eq!(station.health.configured_sources.len(), 3);
        assert!(station.health.channels.is_empty());
        assert!(station.active_transport_session.is_none());
    }

    start.send_replace(true);
    for receiver in &mut receivers {
        wait_for_view(receiver, |view| view.health.channels.len() == 1).await?;
    }
    let first = monitor_cut(&mut service)?;
    let mut traces = Vec::new();
    for station in &first.stations {
        let channel = &station.health.channels[0];
        assert_eq!(station.health.transport_link, LinkState::Connected);
        assert_eq!(
            station.active_transport_session.as_deref(),
            Some(channel.transport_session.as_str())
        );
        assert_eq!(station.health.processing.records_consumed, 1);
        assert!(channel.receipt_monotonic <= station.health.observed.monotonic);
        assert!(!station.health.data_age_qualified);
        assert!(!station.health.warning_capability);
        traces.push(request_viewport(&mut service, channel, &station.station)?);
    }

    down_a
        .send(())
        .map_err(|()| "first multiplexed transport closed")?;
    for receiver in &mut receivers[..2] {
        wait_for_view(receiver, |view| {
            view.health.known_loss_events == 1 && view.active_transport_session.is_none()
        })
        .await?;
    }
    let lost = monitor_cut(&mut service)?;
    for (station, old) in lost.stations[..2].iter().zip(&first.stations[..2]) {
        assert!(matches!(
            station.health.transport_link,
            LinkState::Lost | LinkState::Reconnecting
        ));
        assert_eq!(station.health.known_loss_events, 1);
        assert_eq!(station.health.channels, old.health.channels);
        assert!(station.active_transport_session.is_none());
    }
    assert_eq!(lost.stations[2..], first.stations[2..]);

    reopen_a.send(()).map_err(|()| "reconnect peer closed")?;
    for receiver in &mut receivers[..2] {
        wait_for_view(receiver, |view| {
            view.health.transport_link == LinkState::Connected
        })
        .await?;
    }
    let awaiting = monitor_cut(&mut service)?;
    for (station, old) in awaiting.stations[..2].iter().zip(&first.stations[..2]) {
        assert!(station.active_transport_session.is_some());
        assert_ne!(
            station.active_transport_session,
            old.active_transport_session
        );
        assert_eq!(station.health.channels, old.health.channels);
    }
    assert_eq!(awaiting.stations[2..], first.stations[2..]);

    send_a.send(()).map_err(|()| "successor peer closed")?;
    for receiver in &mut receivers[..2] {
        wait_for_view(receiver, |view| {
            view.health.channels.first().is_some_and(|channel| {
                view.active_transport_session.as_deref() == Some(channel.transport_session.as_str())
            })
        })
        .await?;
    }
    let successor = monitor_cut(&mut service)?;
    let mut replacements = Vec::new();
    for (station, old) in successor.stations[..2].iter().zip(&first.stations[..2]) {
        assert_eq!(station.health.known_loss_events, 1);
        let channel = &station.health.channels[0];
        assert_eq!(
            station.active_transport_session.as_deref(),
            Some(channel.transport_session.as_str())
        );
        assert_ne!(
            channel.capture_record_id,
            old.health.channels[0].capture_record_id
        );
        replacements.push(request_viewport(
            &mut service,
            channel,
            &format!("successor.{}", station.station),
        )?);
    }
    assert_eq!(successor.stations[2..], first.stations[2..]);
    let mut another_route = viewport_for(&first.stations[0].health.channels[0]);
    another_route.canonical_source = "FDSN:AF_REG01_00_H_H_Z".to_owned();
    assert_eq!(
        viewport_command(&mut service, another_route, "wrong-network")?
            .result
            .status,
        CommandStatus::Rejected
    );

    stop.send_replace(true);
    assert_eq!(run.await??["status"], "stopped");
    peer_a.await?.map_err(|error| error.to_string())?;
    peer_b.await?.map_err(|error| error.to_string())?;
    assert!(monitor_cut(&mut service)?.stations.iter().all(|station| {
        station.health.finished
            && station.health.transport_link == LinkState::Lost
            && station.active_transport_session.is_none()
    }));
    check_original_receipts(
        root.path(),
        "a",
        &[
            (&first.stations[0].health.channels[0], &traces[0]),
            (&first.stations[1].health.channels[0], &traces[1]),
            (&successor.stations[0].health.channels[0], &replacements[0]),
            (&successor.stations[1].health.channels[0], &replacements[1]),
        ],
    )?;
    check_original_receipts(
        root.path(),
        "b",
        &[
            (&first.stations[2].health.channels[0], &traces[2]),
            (&first.stations[3].health.channels[0], &traces[3]),
        ],
    )?;
    Ok(())
}

#[cfg(windows)]
type LocalMonitorStream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(not(windows))]
type LocalMonitorStream = tokio::net::UnixStream;

pub(super) async fn connect_local_monitor(
    endpoint: &str,
) -> Result<(LocalMonitorStream, eew_protocol::Snapshot, OpaqueId), Box<dyn Error>> {
    use eew_backend::{DEFAULT_MAX_FRAME_BYTES, client_hello, read_frame, write_frame};
    use eew_protocol::LogicalMessage;
    use std::time::Duration;

    let mut stream = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            #[cfg(windows)]
            let next = tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint);
            #[cfg(not(windows))]
            let next = tokio::net::UnixStream::connect(endpoint).await;
            if let Ok(stream) = next {
                return stream;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let hello = client_hello(
        "console.cold-regional-monitor",
        producer()?.build,
        ProtocolTimestamp::from_utc(SystemClock::new().now()?.utc.utc()),
        u64::from(DEFAULT_MAX_FRAME_BYTES),
    )?;
    let client = hello.client_instance_id.clone();
    let first = tokio::time::timeout(Duration::from_secs(8), async {
        write_frame(
            &mut stream,
            &LogicalMessage::ClientHello(Box::new(hello)),
            DEFAULT_MAX_FRAME_BYTES,
        )
        .await?;
        let LogicalMessage::ServerHello(server) =
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
        else {
            return Err("regional daemon did not send a server hello".into());
        };
        assert_eq!(server.mode, BackendMode::LiveShadow);
        let LogicalMessage::Snapshot(snapshot) =
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
        else {
            return Err("regional daemon did not send a coherent snapshot".into());
        };
        assert_eq!(snapshot.service_instance_id, server.service_instance_id);
        assert_eq!(snapshot.stream_epoch, server.stream_epoch);
        Ok::<_, Box<dyn Error>>(*snapshot)
    })
    .await??;
    Ok((stream, first, client))
}

fn read_monitor_product(product: &eew_protocol::ProductEnvelope) -> bool {
    product.product_id.as_str() == monitor::PRODUCT_ID
        && product.payload_schema_version == monitor::SCHEMA
}

async fn monitor_over_local_pipe(
    stream: &mut LocalMonitorStream,
    wanted: impl Fn(&monitor::Monitor) -> bool,
) -> Result<monitor::Monitor, Box<dyn Error>> {
    use eew_backend::{DEFAULT_MAX_FRAME_BYTES, read_frame};
    use eew_protocol::LogicalMessage;
    use std::time::Duration;

    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let product = match read_frame(stream, DEFAULT_MAX_FRAME_BYTES).await? {
                LogicalMessage::Delta(delta) => delta
                    .changes
                    .into_iter()
                    .map(|change| change.product)
                    .find(read_monitor_product),
                LogicalMessage::Snapshot(snapshot) => {
                    snapshot.products.into_iter().find(read_monitor_product)
                }
                LogicalMessage::ProtocolError(error) => {
                    return Err(format!("regional monitor protocol failure: {error:?}").into());
                }
                _ => None,
            };
            if let Some(product) = product {
                let monitor: monitor::Monitor = serde_json::from_value(product.payload)?;
                monitor.validate()?;
                if wanted(&monitor) {
                    return Ok(monitor);
                }
            }
        }
    })
    .await?
}

async fn request_local_monitor_viewport(
    stream: &mut LocalMonitorStream,
    initial: eew_protocol::Snapshot,
    client_instance_id: OpaqueId,
    channel: &Channel,
) -> Result<PublishedViewport, Box<dyn Error>> {
    use eew_backend::{DEFAULT_MAX_FRAME_BYTES, read_frame, write_frame};
    use eew_protocol::LogicalMessage;
    use std::time::Duration;

    let command = Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: OpaqueId::new("message_id", "message.cold-regional-monitor")?,
        command_id: OpaqueId::new("command_id", "command.cold-regional-monitor")?,
        generated_utc: ProtocolTimestamp::from_utc(SystemClock::new().now()?.utc.utc()),
        client_instance_id,
        expected_service_instance_id: initial.service_instance_id,
        expected_stream_epoch: initial.stream_epoch,
        command_type: CommandType::RequestWaveformViewport,
        arguments: CommandArguments {
            viewport: Some(WaveformViewportRequest {
                request_id: OpaqueId::new("request_id", "request.cold-regional-monitor")?,
                canonical_source: channel.canonical_source.clone(),
                representation: WaveformRepresentation::RawCounts,
                start_utc: ProtocolTimestamp::from_utc(channel.sample_start_utc),
                end_utc: ProtocolTimestamp::from_utc(channel.sample_end_utc),
                maximum_points: 100,
                display_filter: None,
            }),
            ..Default::default()
        },
    };
    tokio::time::timeout(Duration::from_secs(8), async {
        write_frame(
            stream,
            &LogicalMessage::Command(Box::new(command.clone())),
            DEFAULT_MAX_FRAME_BYTES,
        )
        .await?;
        let mut completed = false;
        let mut viewport = None;
        let wanted = |product: &eew_protocol::ProductEnvelope| {
            product.product_kind == ProductKind::WaveformViewport
                && product.payload["canonical_source"] == channel.canonical_source
        };
        loop {
            let answer = match read_frame(stream, DEFAULT_MAX_FRAME_BYTES).await? {
                LogicalMessage::CommandResult(result)
                    if result.command_id == command.command_id =>
                {
                    if result.status != CommandStatus::Accepted {
                        assert_eq!(result.status, CommandStatus::Completed, "{result:?}");
                        completed = true;
                    }
                    None
                }
                LogicalMessage::Delta(delta) => delta
                    .changes
                    .into_iter()
                    .map(|change| change.product)
                    .find(wanted),
                LogicalMessage::Snapshot(snapshot) => snapshot.products.into_iter().find(wanted),
                LogicalMessage::ProtocolError(error) => {
                    return Err(format!("viewport protocol failure: {error:?}").into());
                }
                _ => None,
            };
            if let Some(answer) = answer {
                viewport = Some(PublishedViewport {
                    viewport: serde_json::from_value(answer.payload)?,
                    lineage: answer.lineage,
                });
            }
            if completed && let Some(viewport) = viewport.take() {
                return Ok(viewport);
            }
        }
    })
    .await?
}

fn start_cold_monitor_daemon(
    root: &Path,
    descriptor: &Path,
    predecessor: &Path,
    predecessor_sha256: &str,
) -> Result<(InterruptedDaemon, String), Box<dyn Error>> {
    use std::{
        process::{Command as ProcessCommand, Stdio},
        time::{SystemTime, UNIX_EPOCH},
    };

    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    #[cfg(windows)]
    let endpoint = format!(r"\\.\pipe\eew-cold-monitor-{}-{nonce}", std::process::id());
    #[cfg(not(windows))]
    let endpoint = root
        .join("ipc")
        .join(format!("cold-{nonce}.sock"))
        .to_string_lossy()
        .into_owned();
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_eewd"));
    command
        .args([
            "--serve",
            "--endpoint",
            &endpoint,
            "--regional-station-monitor",
            "--regional-working-state",
            "--regional-checkpoint",
            "--development-regional",
        ])
        .arg(descriptor)
        .arg("--regional-predecessor")
        .arg(predecessor)
        .args(["--regional-predecessor-sha256", predecessor_sha256])
        .stdin(Stdio::null())
        .stdout(fs::File::create_new(root.join("monitor.stdout"))?)
        .stderr(fs::File::create_new(root.join("monitor.stderr"))?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok((InterruptedDaemon(command.spawn()?), endpoint))
}

#[tokio::test]
async fn localhost_regional_monitor_resumes_a_finalized_predecessor_in_a_new_daemon()
-> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    let root = TempDir::new()?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let station = STATIONS[0];
    let original = pooled_descriptor(
        root.path(),
        port,
        port,
        &STATIONS[..2],
        &metadata("2000", "Authored regional monitor cold restart"),
    )?;
    let mut descriptor: Value = serde_json::from_slice(&fs::read(&original)?)?;
    for key in ["connections", "stations"] {
        descriptor[key]
            .as_array_mut()
            .ok_or("authored descriptor roster")?
            .truncate(1);
    }
    let triplet = CHANNELS.map(|channel| format!("FDSN:XF_{station}_00_H_H_{}", &channel[2..]));
    descriptor["verified_station_assembly"] = json!({
        "maximum_wait_nanos": 2_000_000_000_u64,
        "release": "complete_triplet_or_deadline",
        "triplets": [triplet],
    });
    fs::write(&original, serde_json::to_vec(&descriptor)?)?;
    replace_profile_limits(&original, "max_records = 18", "max_records = 3")?;
    replace_profile_limits(
        &original,
        "max_duration_millis = 5000",
        "max_duration_millis = 20000",
    )?;
    replace_profile_limits(
        &original,
        "frame_timeout_ms = 5000",
        "frame_timeout_ms = 15000",
    )?;

    let provide = async {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream)
            .await
            .map_err(|error| error.to_string())?;
        for frame in frames(&[station], 1)? {
            stream.write_all(&frame).await?;
        }
        assert_eq!(stream.read(&mut [0]).await?, 0);
        Ok::<_, Box<dyn Error>>(())
    };
    let log = root.path().join("predecessor");
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::try_join!(
            daemon_process_profile(&original, None, &log, true, None, false),
            provide,
        )
    })
    .await??;
    let predecessor_root = root.path().join("runs/a");
    let predecessor = predecessor_root.join("result.json");
    let previous_bytes = fs::read(&predecessor)?;
    let previous_pin = format!("{:x}", Sha256::digest(&previous_bytes));
    let previous: Value = serde_json::from_slice(&previous_bytes)?;
    assert_eq!(
        previous["schema_version"],
        "eew.development-regional.result/5"
    );
    assert_eq!(previous["status"], "stopped");
    let previous_rows = verified_cold_journal(&predecessor_root, &previous)?;
    let previous_record = previous_rows
        .iter()
        .find(|row| row["record_type"] == "station_delivery" && row["station"] == station)
        .ok_or("previous station delivery")?;
    let previous_session = previous_record["normalization"]["session_id"]
        .as_str()
        .ok_or("previous transport session")?;
    let successor = continued_descriptor(root.path(), &original, None, "monitor")?;
    replace_profile_limits(&successor, "max_records = 3", "max_records = 5")?;
    let successor_root = root.path().join("runs/monitor-a");
    let interrupted = predecessor_root.join("checkpoint.json");
    let interrupted_pin = format!("{:x}", Sha256::digest(fs::read(&interrupted)?));
    let context = ConfigValidationContext::new(None, root.path().to_owned());
    for (result, sha256, reason) in [
        (
            predecessor.clone(),
            "0".repeat(64),
            "predecessor result SHA-256 mismatch",
        ),
        (
            interrupted,
            interrupted_pin,
            "requires a finalized predecessor",
        ),
    ] {
        let (monitor_request, mut refused) =
            eewd::development_regional::StationViewRequest::monitor();
        let (_, unused_stop) = watch::channel(false);
        let invalid = eewd::development_regional::run_with_admission(
            &successor,
            &context,
            producer()?,
            Arc::new(SystemClock::new()),
            unused_stop,
            eewd::development_regional::RegionalRunOptions {
                working_retirement: true,
                checkpoint: true,
                predecessor: Some(eewd::development_regional::PredecessorInput { result, sha256 }),
                ..Default::default()
            },
            eewd::development_regional::RegionalRunAdmission {
                station_view: Some(monitor_request),
                finalized_predecessor_only: true,
                ..Default::default()
            },
        )
        .await
        .err()
        .ok_or("the monitor scope admitted an invalid predecessor")?;
        assert!(invalid.to_string().contains(reason), "{invalid:#}");
        assert!(!successor_root.exists());
        assert!(matches!(
            refused.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
    }

    let (_monitor, endpoint) =
        start_cold_monitor_daemon(root.path(), &successor, &predecessor, &previous_pin)?;
    let (mut stream, initial, client) = connect_local_monitor(&endpoint).await?;
    let first = initial
        .products
        .iter()
        .find(|row| read_monitor_product(row))
        .ok_or("initial station monitor")?;
    let cold: monitor::Monitor = serde_json::from_value(first.payload.clone())?;
    cold.validate()?;
    let [cold_station] = cold.stations.as_slice() else {
        return Err("expected one configured monitor station".into());
    };
    assert_eq!(cold_station.station, station);
    assert!(cold_station.health.channels.is_empty());
    assert!(cold_station.active_transport_session.is_none());
    assert_eq!(cold_station.health.processing.frames_consumed, 0);
    assert!(
        initial
            .products
            .iter()
            .all(|row| row.product_kind != ProductKind::WaveformViewport)
    );
    let ready: Value = serde_json::from_slice(&fs::read(successor_root.join("checkpoint.json"))?)?;
    assert_eq!(ready["state"], "confirmed_native_progress");
    assert_eq!(ready["stations"][0]["station"], station);

    let (mut peer, _) = tokio::time::timeout(Duration::from_secs(8), listener.accept()).await??;
    tokio::time::timeout(Duration::from_secs(8), negotiate(&mut peer))
        .await?
        .map_err(|error| error.to_string())?;
    peer.write_all(&frame(station, "HHZ", 0, 1, 0)?).await?;
    let old = monitor_over_local_pipe(&mut stream, |cut| {
        cut.stations[0].health.channels.len() == 1
    })
    .await?;
    let channel = &old.stations[0].health.channels[0];
    assert_eq!(
        old.stations[0].active_transport_session.as_deref(),
        Some(channel.transport_session.as_str())
    );
    assert_ne!(channel.transport_session, previous_session);
    assert_eq!(
        channel.sample_start_utc.unix_nanos(),
        cold_fixture_sample_start(0)?
    );
    assert_eq!(old.stations[0].health.processing.frames_consumed, 0);
    for (index, component) in CHANNELS.iter().enumerate() {
        peer.write_all(&frame(station, component, 2, u64::try_from(index)? + 2, 0)?)
            .await?;
    }
    let fresh = monitor_over_local_pipe(&mut stream, |cut| {
        let health = &cut.stations[0].health;
        health.channels.len() == 3 && health.processing.frames_consumed == 1
    })
    .await?;
    let source = fresh.stations[0]
        .health
        .channels
        .iter()
        .find(|channel| channel.canonical_source == "FDSN:XF_REG01_00_H_H_Z")
        .ok_or("fresh vertical channel")?;
    assert_eq!(
        source.sample_start_utc.unix_nanos(),
        cold_fixture_sample_start(2)?
    );
    assert_eq!(
        fresh.stations[0].active_transport_session.as_deref(),
        Some(source.transport_session.as_str())
    );
    assert_eq!(source.transport_session, channel.transport_session);
    let viewport = request_local_monitor_viewport(&mut stream, initial, client, source).await?;
    let expected = decode_original(&frame(station, "HHZ", 2, 2, 0)?)?;
    let eew_ingest::MiniSeedSamples::Integer(counts) = expected.samples() else {
        return Err("authored original needs integer counts".into());
    };
    assert_eq!(
        viewport.viewport.samples,
        counts.iter().copied().map(f64::from).collect::<Vec<_>>()
    );
    assert!(viewport.viewport.gaps.is_empty());
    assert_eq!(viewport.viewport.units.as_deref(), Some("counts"));

    // Supply the last bounded capture record after the native client has its cut.
    peer.write_all(&frame(station, "HHZ", 0, 5, 0)?).await?;
    let result_path = successor_root.join("result.json");
    let stopped = wait_checkpoint_for(&result_path, |result| result["status"] == "stopped").await?;
    let result: Value = serde_json::from_slice(&stopped)?;
    let rows = verified_cold_journal(&successor_root, &result)?;
    assert_eq!(result["predecessor"]["mode"], "cold_finalized_predecessor");
    assert_eq!(result["predecessor"]["result_sha256"], previous_pin);
    assert_eq!(result["predecessor"]["old_monotonic_clock_restored"], false);
    assert_eq!(result["predecessor"]["provider_resume_restored"], false);
    assert_eq!(result["warning_capability"], false);
    let old_sample_start = cold_fixture_sample_start(0)?;
    let old = rows
        .iter()
        .filter(|row| {
            row["record_type"] == "station_delivery"
                && row["station"] == station
                && row["normalization"]["record_start_utc"] == old_sample_start
        })
        .collect::<Vec<_>>();
    assert_eq!(old.len(), 2);
    assert!(
        old.iter()
            .all(|row| row["input_observation"]["disposition"]["disposition"] == "late")
    );
    assert_eq!(
        result["stations"][0]["runtime"]["processing"]["frames_consumed"],
        1
    );
    let capture = verify_capture_directory(&FilesystemCaptureStorage::open_existing(
        successor_root.join("raw"),
    )?)?;
    assert_eq!(capture.len(), 5);
    let proof = capture
        .iter()
        .find(|item| item.receipt().record_id == source.capture_record_id)
        .ok_or("missing fresh viewport capture")?;
    assert_eq!(proof.receipt().payload_sha256, source.payload_sha256);
    assert_eq!(
        proof.record().metadata().arrival_monotonic(),
        source.receipt_monotonic
    );
    assert_eq!(
        proof.record().metadata().identity().session().as_str(),
        source.transport_session
    );
    assert_eq!(proof.record().payload(), frame(station, "HHZ", 2, 2, 0)?);
    let [lineage] = viewport.lineage.as_slice() else {
        return Err("exact fresh window needs one verified capture parent".into());
    };
    assert_eq!(lineage.id.as_str(), proof.receipt().record_id);
    assert_eq!(
        lineage.sha256,
        Some(Sha256Hex::parse(&proof.receipt().chunk_id)?)
    );
    assert_eq!(fs::read(predecessor)?, previous_bytes);
    Ok(())
}
