//! Live regional station views presented by the existing backend product reader.

use super::*;
use eew_backend::{
    BackendService, ClockQuality, CommandOutcome, FeedHealth, LatencyBasis, LinkState, Reduction,
    Representation, ViewportRequest, WaveformViewport,
    live_station::{
        monitor,
        view::{Channel, Health, SCHEMA, View},
    },
    waveform::LiveWaveformHistory,
};
use eew_core::Clock;
use eew_protocol::{
    BackendMode, COMMAND_SCHEMA, Command, CommandArguments, CommandStatus, CommandType, Limits,
    LineageKind, LineageReference, OpaqueId, PROTOCOL_VERSION, ProductKind, ProtocolTimestamp,
    Sha256Hex, WaveformRepresentation, WaveformViewportRequest,
};
use tokio::sync::oneshot;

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
    let outcome = viewport_command(service, viewport_for(channel), label)?;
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
