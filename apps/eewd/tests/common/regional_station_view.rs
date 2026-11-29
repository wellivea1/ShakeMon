//! One live selected station presented by the existing backend product reader.

use super::*;
use eew_backend::{
    BackendService, ClockQuality, CommandOutcome, FeedHealth, LatencyBasis, LinkState, Reduction,
    Representation, ViewportRequest, WaveformViewport,
    live_station::view::{Channel, Health, SCHEMA, View},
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
) -> Result<BackendService, Box<dyn Error>> {
    let mut service = BackendService::new_with_publication_clock(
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
        clock,
    )?;
    service.attach_development_live_station_with_waveforms(receiver, history)?;
    Ok(service)
}

fn check_original_receipts(
    root: &Path,
    observations: [(&Channel, &PublishedViewport); 2],
) -> Result<(), Box<dyn Error>> {
    let storage = FilesystemCaptureStorage::new(root.join("runs/a/raw"))?;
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
    let mut service = backend(clock, receiver.clone(), history)?;
    assert!(
        service
            .capabilities()
            .commands
            .contains(&CommandType::RequestWaveformViewport)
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
        [(first, &first_trace), (&active.channels[0], &latest_trace)],
    )?;
    check_unselected_capture(root.path(), &mut service)?;
    Ok(())
}
