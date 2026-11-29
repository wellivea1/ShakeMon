//! One live selected station presented by the existing backend product reader.

use super::*;
use eew_backend::{
    BackendService, ClockQuality, FeedHealth, LatencyBasis, LinkState,
    live_station::view::{Channel, Health, SCHEMA, View},
};
use eew_core::Clock;
use eew_protocol::{BackendMode, Limits, ProductKind, ProtocolTimestamp};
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
    let (mut first, _) = listener.accept().await?;
    let commands = negotiate(&mut first).await?;
    assert!(
        commands
            .iter()
            .any(|command| command.starts_with(&format!("STATION XF_{station}")))
    );
    first
        .write_all(&frame(station, "HHZ", 0, 1, 0).map_err(|error| error.to_string())?)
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
    next.write_all(&frame(station, "HHZ", 1, 2, 0).map_err(|error| error.to_string())?)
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

fn backend(
    clock: Arc<SystemClock>,
    receiver: watch::Receiver<Arc<View>>,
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
    service.attach_development_live_station(receiver)?;
    Ok(service)
}

fn check_original_receipts(root: &Path, channels: [&Channel; 2]) -> Result<(), Box<dyn Error>> {
    let storage = FilesystemCaptureStorage::new(root.join("runs/a/raw"))?;
    let captures = verify_capture_directory(&storage)?;
    assert_eq!(captures.len(), channels.len());
    for channel in channels {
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
    }
    Ok(())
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
    let mut service = backend(clock, receiver.clone())?;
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
    check_original_receipts(root.path(), [first, &active.channels[0]])?;
    Ok(())
}
